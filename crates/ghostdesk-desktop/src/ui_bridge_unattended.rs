//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::ports::storage::SecretVault;
use ghostdesk_infrastructure::UNATTENDED_PASSWORD_HASH_KEY;
use tracing::warn;
use zeroize::Zeroizing;

use super::{DesktopUiBridge, await_off_gui, login_screen};
use crate::{
    desktop_prefs::PreferencesFence,
    runtime::{DesktopRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY, WindowCommand},
    session_bridge::is_real_gui_thread,
};

struct LocalCredentialCheckpoint {
    password_hash: Option<Zeroizing<Vec<u8>>>,
    challenge_secret: Option<Zeroizing<Vec<u8>>>,
}

fn checkpoint_secret_patch(
    checkpoint: &LocalCredentialCheckpoint,
) -> ghostdesk_infrastructure::PatchValue<String> {
    match checkpoint
        .challenge_secret
        .as_ref()
        .filter(|sec| !sec.is_empty())
    {
        Some(sec) => ghostdesk_infrastructure::PatchValue::Set(
            ghostdesk_infrastructure::encode_host_secret_b64(sec.as_slice()),
        ),
        None => ghostdesk_infrastructure::PatchValue::Clear,
    }
}

async fn capture_local_checkpoint(
    runtime: &DesktopRuntime,
) -> Result<LocalCredentialCheckpoint, String> {
    let password_hash = runtime
        .vault
        .load_secret(UNATTENDED_PASSWORD_HASH_KEY)
        .await
        .map_err(|err| format!("Failed to read the old unattended password hash: {err}"))?
        .map(Zeroizing::new);
    let challenge_secret = runtime
        .vault
        .load_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY)
        .await
        .map_err(|err| format!("Failed to read the old unattended challenge key: {err}"))?
        .map(Zeroizing::new);
    Ok(LocalCredentialCheckpoint {
        password_hash,
        challenge_secret,
    })
}

async fn restore_vault_value(
    runtime: &DesktopRuntime,
    key: &str,
    value: Option<&[u8]>,
) -> Result<(), String> {
    match value {
        Some(value) => runtime.vault.store_secret(key, value).await,
        None => runtime.vault.delete_secret(key).await,
    }
    .map_err(|err| err.to_string())
}

async fn restore_local_checkpoint(
    runtime: &DesktopRuntime,
    checkpoint: &LocalCredentialCheckpoint,
) -> Result<(), String> {
    let hash_result = restore_vault_value(
        runtime,
        UNATTENDED_PASSWORD_HASH_KEY,
        checkpoint
            .password_hash
            .as_ref()
            .map(|value| value.as_slice()),
    )
    .await;
    let challenge_result = restore_vault_value(
        runtime,
        UNATTENDED_CHALLENGE_SECRET_VAULT_KEY,
        checkpoint
            .challenge_secret
            .as_ref()
            .map(|value| value.as_slice()),
    )
    .await;
    match (hash_result, challenge_result) {
        (Ok(()), Ok(())) => Ok(()),
        (hash, challenge) => {
            let mut errors = Vec::new();
            if let Err(err) = hash {
                errors.push(format!("Password hash: {err}"));
            }
            if let Err(err) = challenge {
                errors.push(format!("Challenge key: {err}"));
            }
            Err(errors.join("; "))
        }
    }
}

fn with_restore_result(operation: &str, error: String, restore: Result<(), String>) -> String {
    match restore {
        Ok(()) => format!("{operation}: {error}"),
        Err(restore_error) => format!(
            "{operation}: {error}; restoring the old credentials failed ({restore_error}). Please retry this first and do not change other settings for now"
        ),
    }
}

fn append_pref_cleanup_error(operation: String, cleanup: Result<(), String>) -> String {
    match cleanup {
        Ok(()) => operation,
        Err(err) => format!(
            "{operation}; the preference transaction cancel or rollback did not finish: {err}"
        ),
    }
}

async fn cancel_preferences_fence_off_thread(
    runtime: &DesktopRuntime,
    fence: Arc<PreferencesFence>,
) -> Result<(), String> {
    let prefs = Arc::clone(&runtime.prefs);
    match tokio::task::spawn_blocking(move || prefs.cancel_preferences_fence(&fence)).await {
        Ok(result) => result,
        Err(err) => Err(format!(
            "The background task cancelling the preference transaction failed: {err}"
        )),
    }
}

async fn persist_auth_mode_fenced(
    runtime: &DesktopRuntime,
    forward_deadline: tokio::time::Instant,
    mode: ghostdesk_ui::AssistAuthMode,
) -> Result<(), String> {
    if tokio::time::Instant::now() >= forward_deadline {
        return Err("Persisting the authentication mode timed out".to_owned());
    }
    let fence = runtime.prefs.begin_preferences_fence();
    let prefs_mgr = Arc::clone(&runtime.prefs);
    let fence_for_task = Arc::clone(&fence);
    let task = tokio::task::spawn_blocking(move || {
        prefs_mgr.update_ui_preferences_with_fence(&fence_for_task, |prefs| {
            prefs.assist_auth_mode = mode;
        })
    });
    match tokio::time::timeout_at(forward_deadline, task).await {
        Ok(Ok(Ok(_))) => {
            runtime.prefs.finish_preferences_fence(&fence);
            Ok(())
        }
        Ok(Ok(Err(err))) => {
            let cleanup = cancel_preferences_fence_off_thread(runtime, Arc::clone(&fence)).await;
            Err(append_pref_cleanup_error(err, cleanup))
        }
        Ok(Err(join_err)) => {
            let cleanup = cancel_preferences_fence_off_thread(runtime, Arc::clone(&fence)).await;
            Err(append_pref_cleanup_error(
                format!(
                    "The background task persisting the authentication mode failed: {join_err}"
                ),
                cleanup,
            ))
        }
        Err(_) => {
            let cleanup = cancel_preferences_fence_off_thread(runtime, Arc::clone(&fence)).await;
            Err(append_pref_cleanup_error(
                "Persisting the authentication mode timed out".to_owned(),
                cleanup,
            ))
        }
    }
}

async fn rollback_committed_unattended_state(
    runtime: &DesktopRuntime,
    checkpoint: &LocalCredentialCheckpoint,
    rollback_secret: ghostdesk_infrastructure::PatchValue<String>,
    previous_auth_mode: ghostdesk_ui::AssistAuthMode,
) -> Result<(), String> {
    let local_result = restore_local_checkpoint(runtime, checkpoint).await;
    let service_result = if let Some(ref svc) = runtime.service_host {
        let rollback_patch = ghostdesk_infrastructure::HostServiceConfigPatch {
            unattended_secret_b64: rollback_secret,
            assist_auth_mode: Some(crate::service_host_client::map_ui_auth_mode_to_dto(
                previous_auth_mode,
            )),
            ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
        };
        match tokio::time::timeout(Duration::from_secs(3), svc.update_config(rollback_patch)).await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(format!("Service config rollback failed: {err}")),
            Err(_) => Err("Service config rollback timed out".to_owned()),
        }
    } else {
        Ok(())
    };
    match (local_result, service_result) {
        (Ok(()), Ok(())) => Ok(()),
        (local, service) => {
            let mut errors = Vec::new();
            if let Err(err) = local {
                errors.push(err);
            }
            if let Err(err) = service {
                errors.push(err);
            }
            Err(errors.join("; "))
        }
    }
}

impl DesktopUiBridge {
    pub(super) fn set_unattended_password_impl(&self, password: &str) -> Result<(), String> {
        self.set_unattended_password_tracked_impl(0, password)
            .map(|_| ())
    }

    pub(super) fn set_unattended_password_tracked_impl(
        &self,
        operation_id: u64,
        password: &str,
    ) -> Result<bool, String> {
        self.execute_unattended_password_op(operation_id, password, false)
    }

    pub(super) fn clear_unattended_password_tracked_impl(
        &self,
        operation_id: u64,
        fallback_to_pin_only: bool,
    ) -> Result<bool, String> {
        self.execute_unattended_password_op(operation_id, "", fallback_to_pin_only)
    }

    fn execute_unattended_password_op(
        &self,
        operation_id: u64,
        password: &str,
        fallback_to_pin_only: bool,
    ) -> Result<bool, String> {
        const OPERATION_TIMEOUT: Duration = Duration::from_secs(20);
        self.execute_unattended_password_op_with_budget(
            operation_id,
            password,
            fallback_to_pin_only,
            OPERATION_TIMEOUT,
        )
    }

    pub fn execute_unattended_password_op_with_budget(
        &self,
        operation_id: u64,
        password: &str,
        fallback_to_pin_only: bool,
        operation_timeout: Duration,
    ) -> Result<bool, String> {
        let trimmed = password.trim().to_owned();
        if !trimmed.is_empty() && trimmed.chars().count() < 6 {
            return Err("The unattended password must be at least 6 characters".to_owned());
        }
        let cleared = trimmed.is_empty();
        let fallback_to_pin = cleared && fallback_to_pin_only;
        let rt = Arc::clone(&self.runtime);
        let login_screen = login_screen::shares_password(&rt);
        if login_screen {
            if cleared {
                return Err(
                    "Turn off login screen access first, because it uses this password".to_owned(),
                );
            }
            login_screen::check_password_length(&trimmed)?;
        }
        let fut = async move {
            let forward_deadline = tokio::time::Instant::now() + operation_timeout;
            let _op_guard =
                tokio::time::timeout_at(forward_deadline, rt.unattended_password_lock.lock())
                    .await
                    .map_err(|_| {
                        "The unattended password operation timed out. Please retry later".to_owned()
                    })?;
            // First, because only this step can be cancelled; then neither password has changed.
            if login_screen {
                login_screen::apply_password(&rt, Zeroizing::new(trimmed.clone()), false).await?;
            }
            let forward_deadline = tokio::time::Instant::now() + operation_timeout;
            let auto_both = !cleared && !rt.prefs.has_explicit_assist_auth_mode();
            let prev_auth_mode = rt.prefs.ui_preferences().assist_auth_mode;
            let checkpoint =
                tokio::time::timeout_at(forward_deadline, capture_local_checkpoint(&rt))
                    .await
                    .map_err(|_| {
                        "Reading the old unattended credentials timed out. Please retry later"
                            .to_owned()
                    })??;

            let local_rt = Arc::clone(&rt);
            let local_password = trimmed.clone();
            let mut local_handle = tokio::spawn(async move {
                if cleared {
                    local_rt
                        .password_store
                        .clear_password()
                        .await
                        .map_err(|err| err.to_string())?;
                    local_rt
                        .vault
                        .delete_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY)
                        .await
                        .map_err(|err| err.to_string())?;
                } else {
                    let secret = Zeroizing::new(local_password.as_bytes().to_vec());
                    local_rt
                        .password_store
                        .set_password(&local_password)
                        .await
                        .map_err(|err| err.to_string())?;
                    local_rt
                        .vault
                        .store_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY, secret.as_slice())
                        .await
                        .map_err(|err| err.to_string())?;
                }
                Ok::<(), String>(())
            });
            let local_outcome = match tokio::time::timeout_at(forward_deadline, &mut local_handle)
                .await
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    let settled = local_handle.await;
                    let restore = restore_local_checkpoint(&rt, &checkpoint).await;
                    let error = match settled {
                        Ok(Ok(())) => "The local secure storage did not respond in time".to_owned(),
                        Ok(Err(err)) => {
                            format!(
                                "The local secure storage did not respond in time; the deferred task returned at the end: {err}"
                            )
                        }
                        Err(err) => format!(
                            "The local secure storage did not respond in time; the deferred task ended abnormally: {err}"
                        ),
                    };
                    return Err(with_restore_result(
                        "Writing local credentials timed out",
                        error,
                        restore,
                    ));
                }
            };
            match local_outcome {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let restore = restore_local_checkpoint(&rt, &checkpoint).await;
                    return Err(with_restore_result(
                        "Failed to write local credentials",
                        error,
                        restore,
                    ));
                }
                Err(join_err) => {
                    let restore = restore_local_checkpoint(&rt, &checkpoint).await;
                    return Err(with_restore_result(
                        "The local credential write task failed",
                        format!(
                            "The local secure storage task panicked or was cancelled: {join_err}"
                        ),
                        restore,
                    ));
                }
            }

            let rollback_secret = checkpoint_secret_patch(&checkpoint);
            if let Some(ref svc) = rt.service_host {
                let patch = if cleared {
                    ghostdesk_infrastructure::HostServiceConfigPatch {
                        unattended_secret_b64: ghostdesk_infrastructure::PatchValue::Clear,
                        assist_auth_mode: fallback_to_pin
                            .then_some(ghostdesk_infrastructure::HostAssistAuthModeDto::PinOnly),
                        ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
                    }
                } else {
                    ghostdesk_infrastructure::HostServiceConfigPatch {
                        unattended_secret_b64: ghostdesk_infrastructure::PatchValue::Set(
                            ghostdesk_infrastructure::encode_host_secret_b64(trimmed.as_bytes()),
                        ),
                        assist_auth_mode: auto_both
                            .then_some(ghostdesk_infrastructure::HostAssistAuthModeDto::Both),
                        ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
                    }
                };
                let service_result = tokio::time::timeout_at(
                    forward_deadline,
                    svc.update_unattended_config_strong_with_rollback(
                        patch,
                        Some(rollback_secret.clone()),
                    ),
                )
                .await;
                match service_result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        let restore = restore_local_checkpoint(&rt, &checkpoint).await;
                        return Err(with_restore_result(
                            "Service confirmation failed",
                            error,
                            restore,
                        ));
                    }
                    Err(_) => {
                        let restore = restore_local_checkpoint(&rt, &checkpoint).await;
                        return Err(with_restore_result(
                            "Service confirmation timed out",
                            "The background system service did not respond in time".to_owned(),
                            restore,
                        ));
                    }
                }
            }

            if cleared {
                if fallback_to_pin {
                    if let Err(pref_err) = persist_auth_mode_fenced(
                        &rt,
                        forward_deadline,
                        ghostdesk_ui::AssistAuthMode::PinOnly,
                    )
                    .await
                    {
                        let rollback = rollback_committed_unattended_state(
                            &rt,
                            &checkpoint,
                            rollback_secret.clone(),
                            prev_auth_mode,
                        )
                        .await;
                        return Err(with_restore_result(
                            "Failed to fall back to temporary PIN only mode",
                            pref_err,
                            rollback,
                        ));
                    }
                    rt.host_orchestrator
                        .set_assist_auth_mode(ghostdesk_application::AssistAuthMode::TempPinOnly);
                }
                rt.host_orchestrator.set_unattended_secret(None);
            } else {
                if auto_both
                    && let Err(pref_err) = persist_auth_mode_fenced(
                        &rt,
                        forward_deadline,
                        ghostdesk_ui::AssistAuthMode::Both,
                    )
                    .await
                {
                    let rollback = rollback_committed_unattended_state(
                        &rt,
                        &checkpoint,
                        rollback_secret.clone(),
                        prev_auth_mode,
                    )
                    .await;
                    return Err(with_restore_result(
                        "Failed to persist the Both authentication mode after setting the unattended password for the first time",
                        pref_err,
                        rollback,
                    ));
                }
                rt.host_orchestrator
                    .set_unattended_secret(Some(trimmed.as_bytes().to_vec()));
                if auto_both {
                    rt.host_orchestrator
                        .set_assist_auth_mode(ghostdesk_application::AssistAuthMode::Both);
                }
            }
            Ok(())
        };
        let fut = async move {
            fut.await.map_err(|err: String| {
                if login_screen && !err.starts_with("Cancelled") {
                    format!(
                        "{err}. Save the password again so that the login screen uses the same one"
                    )
                } else {
                    err
                }
            })
        };
        if is_real_gui_thread() {
            let rt_notify = Arc::clone(&self.runtime);
            self.runtime.runtime_handle.spawn(async move {
                let result = fut.await;
                if let Err(err) = &result {
                    warn!("Failed to save the unattended password in the background: {err}");
                }
                let _ = rt_notify
                    .window_cmd_tx
                    .send(WindowCommand::UnattendedPasswordResult {
                        operation_id,
                        cleared,
                        result,
                    });
                let _ = rt_notify
                    .window_cmd_tx
                    .send(WindowCommand::RefreshConsoleSnapshots);
            });
            Ok(false)
        } else {
            let result = await_off_gui(
                &self.runtime.runtime_handle,
                operation_timeout + Duration::from_secs(5),
                fut,
            );
            if operation_id != 0 {
                let _ = self
                    .runtime
                    .window_cmd_tx
                    .send(WindowCommand::UnattendedPasswordResult {
                        operation_id,
                        cleared,
                        result: result.clone(),
                    });
            }
            result.map(|_| true)
        }
    }

    pub(super) fn unattended_password_configured_impl(&self) -> bool {
        if let Some(ref svc) = self.runtime.service_host
            && let Some(configured) = svc.snapshot().unattended_password_configured
        {
            return configured;
        }
        self.runtime.host_orchestrator.has_unattended_secret()
    }
}
