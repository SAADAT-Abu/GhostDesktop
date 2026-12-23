//! Linux system service that makes the login screen reachable.
//!
//! Desktop sessions only exist after somebody signed in, so this runs as root, captures through
//! the kernel (KMS) and injects through `/dev/uinput`. Because it is reachable before anybody
//! signed in, it is limited on purpose:
//! - only a permanent password is accepted, never the temporary PIN or a shared account;
//! - it shows the screen and takes input, nothing else: no files, terminal, port forwarding,
//!   clipboard or sound, because those would act with root rights;
//! - systemd takes away every root privilege except the one that capturing needs.
//!
//! @author kongweiguang

use std::{path::Path, sync::Arc};

use ghostdesk_application::{AppError, AssistAuthMode};
use ghostdesk_infrastructure::{
    DataDirLayout, LocalSealedKeyFileProvider, UnsupportedHostPlatformAdapter,
};
pub use ghostdesk_infrastructure::{
    LOGIN_SERVICE_PROGRAM, LOGIN_SERVICE_UNIT, MIN_LOGIN_PASSWORD_CHARS,
};
use ghostdesk_protocol::HostPlatformCapabilities;

use crate::{
    bulk_handler::SCREEN_ONLY_REFUSAL, headless_host::HeadlessHostConfig,
    terminal_ipc::RemoteTerminalBackend,
};

pub const LOGIN_SERVICE_STATE_DIR: &str = "/var/lib/ghostdesk";

/// Checks a new password for the login screen service.
pub fn validate_login_password(password: &str) -> Result<(), AppError> {
    if password.chars().count() < MIN_LOGIN_PASSWORD_CHARS {
        return Err(AppError::PermissionDenied(format!(
            "The password needs at least {MIN_LOGIN_PASSWORD_CHARS} characters"
        )));
    }
    if password.trim() != password || password.chars().any(char::is_control) {
        return Err(AppError::PermissionDenied(
            "The password must not start or end with a space or contain control characters"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Renders the systemd unit. `StateDirectory` makes the data folder the only writable place.
pub fn render_login_service_unit(program: &Path) -> String {
    format!(
        "[Unit]\n\
Description=GhostDesk login screen access\n\
Wants=network-online.target\n\
After=network-online.target systemd-logind.service\n\
\n\
[Service]\n\
ExecStart={program} --run-service\n\
Environment={variable}={value}\n\
StateDirectory=ghostdesk\n\
StateDirectoryMode=0700\n\
WorkingDirectory={LOGIN_SERVICE_STATE_DIR}\n\
Restart=on-failure\n\
RestartSec=3\n\
CapabilityBoundingSet=CAP_SYS_ADMIN\n\
NoNewPrivileges=true\n\
ProtectSystem=strict\n\
ProtectHome=true\n\
PrivateTmp=true\n\
ProtectKernelModules=true\n\
ProtectKernelLogs=true\n\
ProtectControlGroups=true\n\
RestrictSUIDSGID=true\n\
LockPersonality=true\n\
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK\n\
UMask=0077\n\
\n\
[Install]\n\
WantedBy=multi-user.target\n",
        program = program.display(),
        variable = ghostdesk_media::capture::linux_session::LINUX_CAPTURE_ENV_VAR,
        value = ghostdesk_media::capture::linux_session::LINUX_CAPTURE_KMS,
    )
}

/// Host settings of the login screen service: screen, keyboard and mouse, and nothing else.
pub fn login_host_config(layout: DataDirLayout, loopback_only: bool) -> HeadlessHostConfig {
    let mut config = HeadlessHostConfig::production(layout.clone(), loopback_only);
    config.master_key_provider = Some(Arc::new(LocalSealedKeyFileProvider::new(
        layout.local_vault_key_path(),
    )));
    config.screen_only = true;
    config.allow_file_transfer = false;
    config.enable_audio_capture = false;
    config.assist_auth_mode = Some(AssistAuthMode::UnattendedOnly);
    config.platform_capabilities_override = Some(HostPlatformCapabilities::default());
    // Refuses restart, shutdown, input lock and privacy screen requests.
    config.power_control_override = Some(Arc::new(UnsupportedHostPlatformAdapter::new()));
    config.terminal_backend = RemoteTerminalBackend::Disabled {
        reason: SCREEN_ONLY_REFUSAL.to_owned(),
    };
    config
}

#[cfg(target_os = "linux")]
pub use linux::{install, run, uninstall};

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        fs,
        io::{BufRead, IsTerminal, Write},
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        path::Path,
        process::Command,
        sync::Arc,
    };

    use ghostdesk_application::{
        AppError, ShutdownDeadline,
        directory::device_service::ShareTicket,
        ports::{
            storage::{SecretVault, SettingsStore},
            transport::{PeerAddress, RelayPolicy},
        },
    };
    use ghostdesk_domain::DeviceOs;
    use ghostdesk_infrastructure::{
        DataDirLayout, EncryptedSecretVault, HostAssistAuthModeDto, LOGIN_SERVICE_UNIT_DIR,
        LocalSealedKeyFileProvider, NodeIdentityStore, TomlSettingsStore, UnattendedPasswordStore,
        endpoint_id_from_ed25519_seed,
    };

    use super::{
        LOGIN_SERVICE_PROGRAM, LOGIN_SERVICE_STATE_DIR, LOGIN_SERVICE_UNIT, login_host_config,
        render_login_service_unit, validate_login_password,
    };
    use crate::{
        cli::HostCliOptions,
        headless_host::{HeadlessHostRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY},
        host_prefs::HostRuntimePrefs,
        service_runner::{DEFAULT_SHUTDOWN_TIMEOUT, build_tokio_runtime, wait_for_shutdown_signal},
        shared_peer::resolve_effective_device_name,
    };

    fn failed(action: &str, err: impl std::fmt::Display) -> AppError {
        AppError::Internal(format!("Could not {action}: {err}"))
    }

    fn require_root() -> Result<(), AppError> {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            return Err(AppError::PermissionDenied(
                "Run this with sudo: the login screen belongs to the system".to_owned(),
            ));
        }
        Ok(())
    }

    fn systemctl(args: &[&str]) -> Result<(), AppError> {
        let output = Command::new("systemctl")
            .args(args)
            .output()
            .map_err(|err| failed("run systemctl", err))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(failed(
                &format!("run systemctl {}", args.join(" ")),
                String::from_utf8_lossy(&output.stderr).trim(),
            ))
        }
    }

    /// Hides typed characters until dropped.
    struct HiddenInput(libc::termios);

    impl HiddenInput {
        fn start() -> Result<Self, AppError> {
            // SAFETY: `termios` is plain data that `tcgetattr` fills in before it is used.
            let mut state: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: stdin is a terminal (checked by the caller) and `state` is a live local.
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut state) } != 0 {
                return Err(failed("hide the password", std::io::Error::last_os_error()));
            }
            let mut hidden = state;
            hidden.c_lflag &= !libc::ECHO;
            // SAFETY: `hidden` is a valid terminal state derived from the current one.
            if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &hidden) } != 0 {
                return Err(failed("hide the password", std::io::Error::last_os_error()));
            }
            Ok(Self(state))
        }
    }

    impl Drop for HiddenInput {
        fn drop(&mut self) {
            // SAFETY: restores the state read in `start`.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &self.0) };
            println!();
        }
    }

    fn read_line() -> Result<String, AppError> {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|err| failed("read the password", err))?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    fn ask_hidden(question: &str) -> Result<String, AppError> {
        print!("{question}: ");
        std::io::stdout()
            .flush()
            .map_err(|err| failed("ask for the password", err))?;
        let _hidden = HiddenInput::start()?;
        read_line()
    }

    /// Returns `None` when the existing password should stay.
    fn read_new_password(has_password: bool) -> Result<Option<String>, AppError> {
        let password = if std::io::stdin().is_terminal() {
            let question = if has_password {
                "New password for login screen access (Enter keeps the current one)"
            } else {
                "Choose a password for login screen access"
            };
            let first = ask_hidden(question)?;
            if !first.is_empty() && ask_hidden("Repeat the password")? != first {
                return Err(AppError::PermissionDenied(
                    "The two passwords are different".to_owned(),
                ));
            }
            first
        } else {
            read_line()?
        };
        if password.is_empty() && has_password {
            return Ok(None);
        }
        validate_login_password(&password)?;
        Ok(Some(password))
    }

    /// Replaces a file in one step, so a running service never sees half of it.
    fn replace_file(path: &Path, mode: u32, content: &[u8]) -> Result<(), AppError> {
        let temporary = path.with_extension("new");
        let written = fs::write(&temporary, content)
            .and_then(|()| fs::set_permissions(&temporary, fs::Permissions::from_mode(mode)))
            .and_then(|()| fs::rename(&temporary, path));
        written.map_err(|err| failed(&format!("write {}", path.display()), err))
    }

    async fn configure(
        layout: &DataDirLayout,
        relay_url: Option<String>,
    ) -> Result<String, AppError> {
        let vault: Arc<dyn SecretVault> = Arc::new(EncryptedSecretVault::new(
            layout.vault_path(),
            Arc::new(LocalSealedKeyFileProvider::new(
                layout.local_vault_key_path(),
            )),
        ));
        let passwords = UnattendedPasswordStore::new(Arc::clone(&vault));
        if let Some(password) = read_new_password(passwords.is_configured().await?)? {
            passwords.set_password(&password).await?;
            vault
                .store_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY, password.as_bytes())
                .await?;
        }

        let store = TomlSettingsStore::from_layout(layout);
        let mut settings = store.load().await?;
        let revision = settings.revision;
        let computer = resolve_effective_device_name("");
        settings.device_name = format!("{computer} login");
        settings.access_policy.allow_incoming = true;
        settings.access_policy.allow_unattended = true;
        // Nobody is there to confirm at the login screen.
        settings.access_policy.require_confirmation_for_untrusted = false;
        if let Some(url) = relay_url {
            settings.relay_policy = RelayPolicy::Custom(vec![url]);
        }
        let settings = store.save_if_revision_matches(&settings, revision).await?;

        HostRuntimePrefs {
            assist_auth_mode: Some(HostAssistAuthModeDto::UnattendedOnly),
            allow_file_transfer: false,
            allow_same_account: false,
            ..HostRuntimePrefs::default()
        }
        .save_atomic(layout.root())
        .map_err(|err| failed("save the settings", err))?;

        let seed = NodeIdentityStore::new(vault).load_or_create_seed().await?;
        // Without direct addresses the ticket stays valid when the network changes.
        ShareTicket {
            address: PeerAddress {
                endpoint_id: endpoint_id_from_ed25519_seed(&seed)?,
                direct_addrs: Vec::new(),
                relay_url: match &settings.relay_policy {
                    RelayPolicy::Custom(urls) => urls.first().cloned(),
                    RelayPolicy::DefaultN0 | RelayPolicy::Disabled => None,
                },
            },
            device_name: Some(settings.device_name),
            os: Some(DeviceOs::Linux),
        }
        .encode()
    }

    /// Installs or updates the service, asks for its password and starts it.
    pub fn install(
        runtime: &tokio::runtime::Runtime,
        relay_url: Option<String>,
    ) -> Result<(), AppError> {
        require_root()?;
        let root = Path::new(LOGIN_SERVICE_STATE_DIR);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .and_then(|()| fs::set_permissions(root, fs::Permissions::from_mode(0o700)))
            .map_err(|err| failed(&format!("create {LOGIN_SERVICE_STATE_DIR}"), err))?;
        let layout = DataDirLayout::from_root(root)?;
        let ticket = runtime.block_on(configure(&layout, relay_url))?;

        let program = Path::new(LOGIN_SERVICE_PROGRAM);
        let current = std::env::current_exe().map_err(|err| failed("find this program", err))?;
        if current != program {
            let content = fs::read(&current).map_err(|err| failed("read this program", err))?;
            replace_file(program, 0o755, &content)?;
        }
        replace_file(
            &Path::new(LOGIN_SERVICE_UNIT_DIR).join(LOGIN_SERVICE_UNIT),
            0o644,
            render_login_service_unit(program).as_bytes(),
        )?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", LOGIN_SERVICE_UNIT])?;
        systemctl(&["restart", LOGIN_SERVICE_UNIT])?;
        println!(
            "\nLogin screen access is on, also after a restart.\n\
Connect with this ticket and the password you chose. The ticket does not change:\n\n{ticket}\n"
        );
        Ok(())
    }

    /// Runs the installed service until systemd stops it.
    pub fn run(options: HostCliOptions) -> Result<(), AppError> {
        let root = options
            .config_root
            .unwrap_or_else(|| LOGIN_SERVICE_STATE_DIR.into());
        let config = login_host_config(DataDirLayout::from_root(root)?, options.loopback_only);
        build_tokio_runtime()?.block_on(async move {
            let host =
                HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), config).await?;
            let ready = host.unattended_secret_loaded();
            if ready {
                tracing::info!("The login screen service is ready");
                wait_for_shutdown_signal().await;
            }
            host.shutdown(ShutdownDeadline::from_timeout(DEFAULT_SHUTDOWN_TIMEOUT))
                .await?;
            if ready {
                Ok(())
            } else {
                Err(AppError::PermissionDenied(
                    "No password is set. Run `sudo ghostdesk-host --install-service`".to_owned(),
                ))
            }
        })
    }

    /// Stops the service and removes the program, its password and its identity.
    pub fn uninstall() -> Result<(), AppError> {
        require_root()?;
        let unit = Path::new(LOGIN_SERVICE_UNIT_DIR).join(LOGIN_SERVICE_UNIT);
        if unit.exists() {
            systemctl(&["disable", "--now", LOGIN_SERVICE_UNIT])?;
            fs::remove_file(&unit).map_err(|err| failed("remove the service", err))?;
            systemctl(&["daemon-reload"])?;
        }
        if Path::new(LOGIN_SERVICE_PROGRAM).exists() {
            fs::remove_file(LOGIN_SERVICE_PROGRAM)
                .map_err(|err| failed("remove the program", err))?;
        }
        if Path::new(LOGIN_SERVICE_STATE_DIR).exists() {
            fs::remove_dir_all(LOGIN_SERVICE_STATE_DIR)
                .map_err(|err| failed("remove the service data", err))?;
        }
        println!("Login screen access was removed.");
        Ok(())
    }
}
