//! Login screen access: one unattended password for the app and the Linux system service.
//!
//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::{
    AppError,
    ports::{storage::SecretVault, transport::RelayPolicy},
};
use ghostdesk_infrastructure::{LoginAccessControl, MIN_LOGIN_PASSWORD_CHARS};
use ghostdesk_ui::bridge::LoginScreenAccess;
use zeroize::Zeroizing;

use super::DesktopUiBridge;
use crate::{
    runtime::{DesktopRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY},
    session_bridge::is_real_gui_thread,
};

fn control(runtime: &DesktopRuntime) -> LoginAccessControl {
    LoginAccessControl::for_data_dir(runtime.layout.root())
}

fn relay_url(runtime: &DesktopRuntime) -> Option<String> {
    match runtime.cached_settings().relay_policy {
        RelayPolicy::Custom(urls) => urls.into_iter().next(),
        RelayPolicy::DefaultN0 | RelayPolicy::Disabled => None,
    }
}

/// Whether the service was set up by this app and therefore shares its password.
pub(super) fn shares_password(runtime: &DesktopRuntime) -> bool {
    control(runtime).state().ticket.is_some()
}

pub(super) fn check_password_length(password: &str) -> Result<(), String> {
    if password.chars().count() < MIN_LOGIN_PASSWORD_CHARS {
        return Err(format!(
            "Login screen access needs an unattended password of at least {MIN_LOGIN_PASSWORD_CHARS} characters"
        ));
    }
    Ok(())
}

/// Gives the service a password. Has no time limit: somebody may be typing the administrator
/// password, and stopping an installation halfway would be worse than waiting.
pub(super) async fn apply_password(
    runtime: &Arc<DesktopRuntime>,
    password: Zeroizing<String>,
    update_program: bool,
) -> Result<(), String> {
    let control = control(runtime);
    let relay = relay_url(runtime);
    tokio::task::spawn_blocking(move || control.apply(&password, relay.as_deref(), update_program))
        .await
        .map_err(|err| format!("Setting up login screen access stopped unexpectedly: {err}"))?
}

impl DesktopUiBridge {
    pub(super) fn login_screen_access_impl(&self) -> LoginScreenAccess {
        let state = control(&self.runtime).state();
        LoginScreenAccess {
            supported: state.available,
            enabled: state.installed,
            ticket: state.ticket,
            min_password_chars: MIN_LOGIN_PASSWORD_CHARS,
        }
    }

    pub(super) fn set_login_screen_access_impl(&self, enabled: bool) -> Result<String, String> {
        if is_real_gui_thread() {
            return Err("Login screen access must be changed in the background".to_owned());
        }
        let runtime = Arc::clone(&self.runtime);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        self.runtime.runtime_handle.spawn(async move {
            // The receiver only disappears when the app closes.
            let _ = sender.send(change_access(&runtime, enabled).await);
        });
        receiver
            .recv()
            .map_err(|_| "The background runtime is closed".to_owned())?
    }
}

async fn change_access(runtime: &Arc<DesktopRuntime>, enabled: bool) -> Result<String, String> {
    let _guard = runtime.unattended_password_lock.lock().await;
    if !enabled {
        let control = control(runtime);
        tokio::task::spawn_blocking(move || control.remove())
            .await
            .map_err(|err| format!("Turning off login screen access stopped: {err}"))??;
        return Ok("Login screen access is off".to_owned());
    }
    let secret = runtime
        .vault
        .load_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY)
        .await
        .map_err(|err: AppError| format!("Failed to read the unattended password: {err}"))?
        .map(Zeroizing::new)
        .filter(|secret| !secret.is_empty())
        .ok_or("Save an unattended password first")?;
    let password = Zeroizing::new(
        std::str::from_utf8(&secret)
            .map_err(|_| "The saved unattended password can't be read. Save it again".to_owned())?
            .to_owned(),
    );
    check_password_length(&password)?;
    apply_password(runtime, password, true).await?;
    Ok("Login screen access is on and uses your unattended password".to_owned())
}
