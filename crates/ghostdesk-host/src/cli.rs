//! @author kongweiguang

use std::path::PathBuf;

use ghostdesk_infrastructure::GHOSTDESK_SERVICE_NAME;

use crate::terminal_security::is_non_system_interactive_user_sid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostRunMode {
    RunConsole,
    RunService,
    RunWorker {
        session_id: Option<u32>,
        desktop: Option<String>,
    },
    RunTerminalHelper {
        session_id: u32,
        pipe_name: String,
        user_sid: String,
    },
    InstallService,
    UninstallService,
    SetupVdd {
        driver_dir: Option<PathBuf>,
    },
    UninstallVdd,
    SetupSteamAudio,
    ShowHelp,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostCliOptions {
    pub mode: HostRunMode,
    pub config_root: Option<PathBuf>,
    pub service_name: String,
    pub loopback_only: bool,
    pub disable_hw_codec: bool,
    pub terminal_pipe: Option<String>,
    /// Private relay for the Linux login screen service.
    pub relay_url: Option<String>,
}

impl Default for HostCliOptions {
    fn default() -> Self {
        Self {
            mode: HostRunMode::RunConsole,
            config_root: None,
            service_name: GHOSTDESK_SERVICE_NAME.to_owned(),
            loopback_only: false,
            disable_hw_codec: false,
            terminal_pipe: None,
            relay_url: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingModeTag {
    ShowHelp,
    RunConsole,
    RunService,
    RunWorker,
    RunTerminalHelper,
    InstallService,
    UninstallService,
    SetupVdd,
    UninstallVdd,
    SetupSteamAudio,
}

pub fn parse_cli_args<I, S>(args: I) -> Result<HostCliOptions, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut mode_tag: Option<PendingModeTag> = None;
    let mut config_root: Option<PathBuf> = None;
    let mut service_name = GHOSTDESK_SERVICE_NAME.to_owned();
    let mut loopback_only = false;
    let mut disable_hw_codec = false;
    let mut session_id: Option<u32> = None;
    let mut worker_desktop: Option<String> = None;
    let mut terminal_pipe: Option<String> = None;
    let mut helper_user_sid: Option<String> = None;
    let mut driver_dir: Option<PathBuf> = None;
    let mut relay_url: Option<String> = None;

    let mut iter = args.into_iter().map(|s| s.as_ref().to_owned());
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => set_exclusive_tag(&mut mode_tag, PendingModeTag::ShowHelp)?,
            "--run-console" => set_exclusive_tag(&mut mode_tag, PendingModeTag::RunConsole)?,
            "--run-service" => set_exclusive_tag(&mut mode_tag, PendingModeTag::RunService)?,
            "--worker" => set_exclusive_tag(&mut mode_tag, PendingModeTag::RunWorker)?,
            "--terminal-helper" => {
                set_exclusive_tag(&mut mode_tag, PendingModeTag::RunTerminalHelper)?;
            }
            "--install-service" => {
                set_exclusive_tag(&mut mode_tag, PendingModeTag::InstallService)?;
            }
            "--uninstall-service" => {
                set_exclusive_tag(&mut mode_tag, PendingModeTag::UninstallService)?;
            }
            "--setup-vdd" => {
                set_exclusive_tag(&mut mode_tag, PendingModeTag::SetupVdd)?;
            }
            "--uninstall-vdd" => {
                set_exclusive_tag(&mut mode_tag, PendingModeTag::UninstallVdd)?;
            }
            "--setup-steam-audio" => {
                set_exclusive_tag(&mut mode_tag, PendingModeTag::SetupSteamAudio)?;
            }
            "--driver-dir" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--driver-dir` argument is missing a directory path value".to_owned()
                })?;
                if raw.trim().is_empty() {
                    return Err("The `--driver-dir` directory path cannot be empty".to_owned());
                }
                driver_dir = Some(PathBuf::from(raw));
            }
            "--relay-url" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "The `--relay-url` argument is missing an address".to_owned())?;
                let trimmed = raw.trim().trim_end_matches('/');
                if !trimmed.starts_with("https://") || trimmed.len() <= "https://".len() {
                    return Err("The `--relay-url` address must start with https://".to_owned());
                }
                relay_url = Some(trimmed.to_owned());
            }
            "--loopback-only" => {
                loopback_only = true;
            }
            "--disable-hw-codec" => {
                disable_hw_codec = true;
            }
            "--config-root" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--config-root` argument is missing a directory path value".to_owned()
                })?;
                if raw.trim().is_empty() {
                    return Err("The `--config-root` directory path cannot be empty".to_owned());
                }
                config_root = Some(PathBuf::from(raw));
            }
            "--service-name" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--service-name` argument is missing a service name value".to_owned()
                })?;
                ghostdesk_infrastructure::validate_service_name(&raw)
                    .map_err(|err| format!("Invalid service name: {err}"))?;
                service_name = raw;
            }
            "--session-id" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--session-id` argument is missing a session number".to_owned()
                })?;
                let parsed = raw
                    .parse::<u32>()
                    .map_err(|_| format!("`--session-id` must be a non-negative integer: {raw}"))?;
                session_id = Some(parsed);
            }
            "--desktop" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--desktop` argument is missing a desktop name".to_owned()
                })?;
                if raw.trim().is_empty() {
                    return Err("The `--desktop` argument cannot be empty".to_owned());
                }
                worker_desktop = Some(raw);
            }
            "--terminal-pipe" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--terminal-pipe` argument is missing a named pipe path".to_owned()
                })?;
                if raw.trim().is_empty() {
                    return Err("The `--terminal-pipe` argument cannot be empty".to_owned());
                }
                terminal_pipe = Some(raw);
            }
            "--user-sid" => {
                let raw = iter.next().ok_or_else(|| {
                    "The `--user-sid` argument is missing the interactive logon user SID".to_owned()
                })?;
                if !is_non_system_interactive_user_sid(&raw) {
                    return Err(format!(
                        "Rejecting an illegal or privileged system `--user-sid` (SYSTEM elevation is strictly forbidden): {raw}"
                    ));
                }
                helper_user_sid = Some(raw);
            }
            other => {
                return Err(format!(
                    "Unknown command line argument: {other} (use `--help` to see usage)"
                ));
            }
        }
    }

    let selected_tag = mode_tag.unwrap_or(PendingModeTag::RunConsole);
    if driver_dir.is_some() && selected_tag != PendingModeTag::SetupVdd {
        return Err("`--driver-dir` can only be used with `--setup-vdd`".to_owned());
    }

    if relay_url.is_some() && selected_tag != PendingModeTag::InstallService {
        return Err("`--relay-url` can only be used with `--install-service`".to_owned());
    }

    let resolved_mode = match selected_tag {
        PendingModeTag::RunWorker => {
            if helper_user_sid.is_some() {
                return Err("`--user-sid` can only be used with `--terminal-helper`".to_owned());
            }
            HostRunMode::RunWorker {
                session_id,
                desktop: worker_desktop,
            }
        }
        PendingModeTag::RunTerminalHelper => {
            if worker_desktop.is_some() {
                return Err("`--desktop` can only be used with `--worker`".to_owned());
            }
            let sid = session_id
                .ok_or_else(|| "`--terminal-helper` requires `--session-id` as well".to_owned())?;
            let pipe = terminal_pipe.take().ok_or_else(|| {
                "`--terminal-helper` requires `--terminal-pipe` as well".to_owned()
            })?;
            let user_sid = helper_user_sid.ok_or_else(|| {
                "`--terminal-helper` requires a non-SYSTEM `--user-sid` as well".to_owned()
            })?;
            HostRunMode::RunTerminalHelper {
                session_id: sid,
                pipe_name: pipe,
                user_sid,
            }
        }
        other => {
            if session_id.is_some()
                || worker_desktop.is_some()
                || helper_user_sid.is_some()
                || terminal_pipe.is_some()
            {
                return Err(
                    "`--session-id`, `--desktop`, `--terminal-pipe` and `--user-sid` can only be used with `--worker` or `--terminal-helper`".to_owned(),
                );
            }
            match other {
                PendingModeTag::ShowHelp => HostRunMode::ShowHelp,
                PendingModeTag::RunConsole => HostRunMode::RunConsole,
                PendingModeTag::RunService => HostRunMode::RunService,
                PendingModeTag::InstallService => HostRunMode::InstallService,
                PendingModeTag::UninstallService => HostRunMode::UninstallService,
                PendingModeTag::SetupVdd => HostRunMode::SetupVdd { driver_dir },
                PendingModeTag::UninstallVdd => HostRunMode::UninstallVdd,
                PendingModeTag::SetupSteamAudio => HostRunMode::SetupSteamAudio,
                PendingModeTag::RunWorker | PendingModeTag::RunTerminalHelper => unreachable!(),
            }
        }
    };

    Ok(HostCliOptions {
        mode: resolved_mode,
        config_root,
        service_name,
        loopback_only,
        disable_hw_codec,
        terminal_pipe,
        relay_url,
    })
}

/// Builds the concise English usage text printed by `--help`.
pub fn format_usage() -> &'static str {
    "GhostDesk headless host and system service (ghostdesk-host)\n\
Usage:\n\
  ghostdesk-host --run-console [--config-root <DIR>] [--loopback-only] [--disable-hw-codec]\n\
  ghostdesk-host --run-service [--service-name <NAME>] [--config-root <DIR>] [--disable-hw-codec]\n\
  ghostdesk-host --worker [--session-id <ID>] [--desktop <NAME>] [--terminal-pipe <PIPE>] [--config-root <DIR>] [--disable-hw-codec]\n\
  ghostdesk-host --terminal-helper --session-id <ID> --terminal-pipe <PIPE> --user-sid <SID> [--config-root <DIR>]\n\
  ghostdesk-host --install-service [--service-name <NAME>] [--config-root <DIR>]\n\
  ghostdesk-host --uninstall-service [--service-name <NAME>]\n\
  sudo ghostdesk-host --install-service [--relay-url <URL>]    Linux: make the login screen reachable\n\
  ghostdesk-host --setup-vdd [--driver-dir <DIR>]\n\
  ghostdesk-host --uninstall-vdd\n\
  ghostdesk-host --setup-steam-audio\n\
\n\
Environment variables:\n\
  GHOSTDESK_DISABLE_HW_CODEC=1    Disable all hardware codec probing and creation and force OpenH264 software encoding\n"
}

fn set_exclusive_tag(
    slot: &mut Option<PendingModeTag>,
    next: PendingModeTag,
) -> Result<(), String> {
    if let Some(existing) = slot {
        return Err(format!(
            "Mutually exclusive run mode arguments detected: {existing:?} was already given, so {next:?} cannot be given too"
        ));
    }
    *slot = Some(next);
    Ok(())
}
