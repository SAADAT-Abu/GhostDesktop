//! App side of the Linux login screen service: finds it, asks for administrator approval and
//! remembers its ticket.
//!
//! The service itself runs as root and lives in `ghostdesk-host`. The app never changes it
//! directly: it starts that program through `pkexec`, which shows the system's own password
//! window, and hands the unattended password over through a pipe so it never appears in a process
//! list.
//!
//! @author kongweiguang

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::storage::atomic::atomic_write_secret_file;

pub const LOGIN_SERVICE_UNIT: &str = "ghostdesk-login.service";
pub const LOGIN_SERVICE_UNIT_DIR: &str = "/etc/systemd/system";
/// The program must live where only root can write: anybody able to replace it would be root.
pub const LOGIN_SERVICE_PROGRAM: &str = "/usr/local/bin/ghostdesk-host";
/// Longer than for a desktop session, because this password alone protects the computer remotely.
pub const MIN_LOGIN_PASSWORD_CHARS: usize = 10;

const PKEXEC: &str = "/usr/bin/pkexec";
const HOST_PROGRAM_NAME: &str = "ghostdesk-host";
const TICKET_FILE_NAME: &str = "login_screen_ticket";
const TICKET_PREFIX: &str = "gd1:";
/// `pkexec` reports a closed password window with this code.
const PKEXEC_DISMISSED: i32 = 126;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LoginAccessState {
    pub available: bool,
    pub installed: bool,
    /// Only known when this app set the service up; then both share one password.
    pub ticket: Option<String>,
}

/// Places used to find the service; tests point them at a temporary folder.
#[derive(Clone, Debug)]
pub struct LoginAccessControl {
    pub ticket_file: PathBuf,
    pub unit_file: PathBuf,
    pub installed_program: PathBuf,
    pub bundled_program: Option<PathBuf>,
    pub pkexec: PathBuf,
}

impl LoginAccessControl {
    pub fn for_data_dir(data_dir: &Path) -> Self {
        Self {
            ticket_file: data_dir.join(TICKET_FILE_NAME),
            unit_file: Path::new(LOGIN_SERVICE_UNIT_DIR).join(LOGIN_SERVICE_UNIT),
            installed_program: LOGIN_SERVICE_PROGRAM.into(),
            bundled_program: std::env::current_exe()
                .ok()
                .map(|exe| exe.with_file_name(HOST_PROGRAM_NAME)),
            pkexec: PKEXEC.into(),
        }
    }

    pub fn state(&self) -> LoginAccessState {
        if !cfg!(target_os = "linux") {
            return LoginAccessState::default();
        }
        let installed = self.unit_file.exists();
        LoginAccessState {
            available: self.pkexec.exists() && self.program(true).is_some(),
            installed,
            ticket: installed
                .then(|| std::fs::read_to_string(&self.ticket_file).ok())
                .flatten()
                .map(|ticket| ticket.trim().to_owned())
                .filter(|ticket| ticket.starts_with(TICKET_PREFIX)),
        }
    }

    /// The copy next to the app is the newest one and therefore used for setting up. For a changed
    /// password the installed copy is enough, and only root can have modified that one.
    fn program(&self, prefer_bundled: bool) -> Option<&Path> {
        let installed = Some(self.installed_program.as_path());
        let bundled = self.bundled_program.as_deref();
        let order = if prefer_bundled {
            [bundled, installed]
        } else {
            [installed, bundled]
        };
        order.into_iter().flatten().find(|path| path.exists())
    }

    /// Installs or updates the service with this password. Blocks until the user answered the
    /// administrator window.
    pub fn apply(
        &self,
        password: &str,
        relay_url: Option<&str>,
        update_program: bool,
    ) -> Result<(), String> {
        let mut args = vec!["--install-service"];
        if let Some(url) = relay_url {
            args.extend(["--relay-url", url]);
        }
        let output = self.run_as_admin(update_program, &args, password)?;
        let ticket = output
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with(TICKET_PREFIX))
            .ok_or("The service started but did not report its ticket")?;
        atomic_write_secret_file(&self.ticket_file, ticket.as_bytes())
            .map_err(|err| format!("The service is on, but its ticket could not be saved: {err}"))
    }

    /// Removes the service together with its password and ticket.
    pub fn remove(&self) -> Result<(), String> {
        self.run_as_admin(true, &["--uninstall-service"], "")?;
        match std::fs::remove_file(&self.ticket_file) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(format!(
                "The service was removed, but not its saved ticket: {err}"
            )),
            _ => Ok(()),
        }
    }

    fn run_as_admin(
        &self,
        prefer_bundled: bool,
        args: &[&str],
        input: &str,
    ) -> Result<String, String> {
        let program = self.program(prefer_bundled).ok_or(
            "The ghostdesk-host program is missing. Build it with `cargo build --release -p ghostdesk-host`",
        )?;
        let mut child = Command::new(&self.pkexec)
            .arg("--disable-internal-agent")
            .arg(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("Could not ask for administrator approval: {err}"))?;
        // A closed pipe means that the window was cancelled; the exit code below reports that.
        let written = match child.stdin.take() {
            Some(mut stdin) => writeln!(stdin, "{input}"),
            None => Ok(()),
        };
        let output = child
            .wait_with_output()
            .map_err(|err| format!("The administrator command did not finish: {err}"))?;
        let text = admin_result(&output)?;
        written.map_err(|err| format!("The password could not be handed over: {err}"))?;
        Ok(text)
    }
}

fn admin_result(output: &Output) -> Result<String, String> {
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    if output.status.code() == Some(PKEXEC_DISMISSED) {
        return Err("Cancelled: administrator approval was not given".to_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("no reason was given");
    Err(reason
        .strip_prefix("ghostdesk-host failed to start or run: ")
        .unwrap_or(reason)
        .to_owned())
}
