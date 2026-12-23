//! @author kongweiguang

use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

use ghostdesk_application::UpdatePhase;
use ghostdesk_infrastructure::updater::{
    VerifiedUpdateRelease, apply_prepared_update_and_relaunch, build_updater_http_client,
    download_and_verify_archive, prepare_update_payload,
};
use tracing::{info, warn};
use uuid::Uuid;

use super::{DownloadCancelHandle, UpdateManager, UpdateManagerState, helpers::phase_available};
use crate::runtime::WindowCommand;

const PROGRESS_NOTIFY_INTERVAL: Duration = Duration::from_millis(150);

impl UpdateManager {
    pub fn download_update(self: &Arc<Self>) -> Result<(), String> {
        if let Some(reason) = self.install_kind.manual_update_reason() {
            return Err(reason.to_owned());
        }

        let (release, cancel_handle) = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            match state.snapshot.phase {
                UpdatePhase::Downloading { .. } | UpdatePhase::ReadyToInstall { .. } => {
                    return Ok(());
                }
                UpdatePhase::Checking => {
                    return Err("Checking for updates. Please download later".to_owned());
                }
                UpdatePhase::Installing { .. } => {
                    return Err(
                        "Installing the update and preparing to restart, please wait".to_owned(),
                    );
                }
                _ => {}
            }

            let Some(release) = state.available_release.clone() else {
                return Err(
                    "No new version to download yet. Please check for updates first".to_owned(),
                );
            };
            let cancel_handle = DownloadCancelHandle::new();
            state.download_cancel = Some(Arc::clone(&cancel_handle));
            state.prepared_payload = None;
            state.snapshot.phase = UpdatePhase::Downloading {
                version: release.version.clone(),
                received_bytes: 0,
                total_bytes: release.size_bytes,
            };
            (release, cancel_handle)
        };

        let manager = Arc::clone(self);
        let run_staging_root = self
            .updates_root
            .join("staging")
            .join(format!("run-{}", Uuid::new_v4()));
        self.runtime_handle.spawn(async move {
            if cancel_handle.is_cancelled() {
                return;
            }
            let client = match build_updater_http_client(true) {
                Ok(client) => client,
                Err(err) => {
                    manager.finish_download_error(&cancel_handle, &release, err.to_string());
                    return;
                }
            };

            let progress_manager = Arc::clone(&manager);
            let progress_handle = Arc::clone(&cancel_handle);
            let progress_version = release.version.clone();
            let mut last_notify = Instant::now()
                .checked_sub(PROGRESS_NOTIFY_INTERVAL)
                .unwrap_or_else(Instant::now);
            let download_fut = download_and_verify_archive(
                &client,
                &release,
                &run_staging_root,
                Arc::clone(&cancel_handle.flag),
                move |received_bytes, total_bytes| {
                    let updated = {
                        let mut state = progress_manager
                            .state
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        if is_active_download(&state, &progress_handle)
                            && matches!(state.snapshot.phase, UpdatePhase::Downloading { .. })
                        {
                            state.snapshot.phase = UpdatePhase::Downloading {
                                version: progress_version.clone(),
                                received_bytes,
                                total_bytes,
                            };
                            true
                        } else {
                            false
                        }
                    };
                    if updated
                        && (received_bytes >= total_bytes
                            || last_notify.elapsed() >= PROGRESS_NOTIFY_INTERVAL)
                    {
                        last_notify = Instant::now();
                        progress_manager.notify_console_refresh();
                    }
                },
            );

            let download_res = tokio::select! {
                biased;
                () = cancel_handle.cancelled() => {
                    let _ = fs::remove_dir_all(&run_staging_root);
                    manager.restore_available_after_cancel(&cancel_handle, &release);
                    return;
                }
                res = download_fut => res,
            };

            let (_staging_dir, archive_path) = match download_res {
                Ok(paths) => paths,
                Err(err) => {
                    let _ = fs::remove_dir_all(&run_staging_root);
                    manager.finish_download_error(&cancel_handle, &release, err.to_string());
                    return;
                }
            };

            if cancel_handle.is_cancelled() {
                let _ = fs::remove_dir_all(&run_staging_root);
                manager.restore_available_after_cancel(&cancel_handle, &release);
                return;
            }

            let release_for_prepare = release.clone();
            let staging_dir_for_prepare = run_staging_root.clone();
            let prepare_res = tokio::task::spawn_blocking(move || {
                prepare_update_payload(
                    &archive_path,
                    &release_for_prepare,
                    &staging_dir_for_prepare,
                )
            })
            .await;

            match prepare_res {
                Ok(Ok(payload)) => {
                    if cancel_handle.is_cancelled() {
                        let _ = fs::remove_dir_all(&run_staging_root);
                        manager.restore_available_after_cancel(&cancel_handle, &release);
                        return;
                    }
                    let committed = {
                        let mut state = manager.state.lock().unwrap_or_else(|p| p.into_inner());
                        if is_active_download(&state, &cancel_handle) {
                            info!(
                                version = %payload.version(),
                                release_tag = %payload.release_tag(),
                                "Update package download, verification and install precheck finished; waiting for the user to confirm restart and install"
                            );
                            state.download_cancel = None;
                            state.snapshot.phase = UpdatePhase::ReadyToInstall {
                                version: payload.version().to_owned(),
                                release_tag: payload.release_tag().to_owned(),
                                notes: release.notes.clone(),
                            };
                            state.prepared_payload = Some(payload);
                            true
                        } else {
                            false
                        }
                    };
                    if committed {
                        manager.notify_console_refresh();
                    } else {
                        let _ = fs::remove_dir_all(&run_staging_root);
                    }
                }
                Ok(Err(err)) => {
                    let _ = fs::remove_dir_all(&run_staging_root);
                    manager.finish_download_error(&cancel_handle, &release, err.to_string());
                }
                Err(join_err) => {
                    let _ = fs::remove_dir_all(&run_staging_root);
                    manager.finish_download_error(
                        &cancel_handle,
                        &release,
                        format!("The background task verifying the update package terminated abnormally: {join_err}"),
                    );
                }
            }
        });
        Ok(())
    }

    pub fn cancel_download(&self) -> Result<(), String> {
        let notify_refresh = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(cancel_handle) = state.download_cancel.take() {
                cancel_handle.trigger();
                if let Some(release) = state.available_release.clone()
                    && matches!(state.snapshot.phase, UpdatePhase::Downloading { .. })
                {
                    info!(version = %release.version, "The user cancelled the update package download; restored to the downloadable state immediately");
                    state.prepared_payload = None;
                    state.snapshot.phase = phase_available(&release);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if notify_refresh {
            self.notify_console_refresh();
        }
        Ok(())
    }

    pub fn install_and_restart(self: &Arc<Self>) -> Result<(), String> {
        if let Some(reason) = self.install_kind.manual_update_reason() {
            return Err(reason.to_owned());
        }

        let current_exe = std::env::current_exe().map_err(|err| {
            format!("Cannot get the current program executable path. Please update manually from the releases page: {err}")
        })?;

        let payload = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            match state.snapshot.phase {
                UpdatePhase::Installing { .. } => return Ok(()),
                UpdatePhase::ReadyToInstall { .. } => {}
                _ => {
                    return Err("No ready update package yet. Please finish downloading and verifying first".to_owned());
                }
            }
            let Some(payload) = state.prepared_payload.clone() else {
                return Err(
                    "No ready update package yet. Please finish downloading and verifying first"
                        .to_owned(),
                );
            };
            state.snapshot.phase = UpdatePhase::Installing {
                version: payload.version().to_owned(),
            };
            payload
        };

        let manager = Arc::clone(self);
        let install_kind = self.install_kind.clone();
        let updates_root = self.updates_root.clone();
        let version = payload.version().to_owned();
        let payload_staging_dir = payload.staging_dir().to_path_buf();
        self.runtime_handle.spawn(async move {
            let apply_res = tokio::task::spawn_blocking(move || {
                apply_prepared_update_and_relaunch(
                    &payload,
                    &current_exe,
                    &install_kind,
                    &updates_root,
                )
            })
            .await;

            let (err_message, should_cleanup_staging) = match apply_res {
                Ok(Ok(())) => {
                    info!(
                        version = %version,
                        "Update replacement and new version restart scheduling succeeded; requesting the app main loop to exit gracefully"
                    );
                    match manager.window_cmd_tx.send(WindowCommand::QuitApplication) {
                        Ok(()) => return,
                        Err(err) => {
                            warn!("Failed to tell the app main loop to exit gracefully: {err}");
                            (
                                format!("The update is prepared but telling the app to exit failed. Please restart GhostDesk manually: {err}"),
                                false,
                            )
                        }
                    }
                }
                Ok(Err(err)) => {
                    warn!("Failed to apply the update package and launch the new version: {err}");
                    (err.to_string(), true)
                }
                Err(join_err) => {
                    warn!("The background task installing the update terminated abnormally: {join_err}");
                    (format!("The update install task terminated abnormally: {join_err}"), true)
                }
            };

            if should_cleanup_staging {
                let _ = fs::remove_dir_all(&payload_staging_dir);
            }
            {
                let mut state = manager.state.lock().unwrap_or_else(|p| p.into_inner());
                state.prepared_payload = None;
                state.snapshot.phase = UpdatePhase::Error {
                    message: err_message,
                };
            }
            manager.notify_console_refresh();
        });
        Ok(())
    }

    fn finish_download_error(
        &self,
        cancel_handle: &Arc<DownloadCancelHandle>,
        release: &VerifiedUpdateRelease,
        message: String,
    ) {
        if cancel_handle.is_cancelled() {
            self.restore_available_after_cancel(cancel_handle, release);
            return;
        }
        let updated = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if !is_active_download(&state, cancel_handle) {
                return;
            }
            warn!(version = %release.version, "Update package download or verification failed: {message}");
            state.download_cancel = None;
            state.prepared_payload = None;
            state.available_release = Some(release.clone());
            state.snapshot.phase = UpdatePhase::Error { message };
            true
        };
        if updated {
            self.notify_console_refresh();
        }
    }

    fn restore_available_after_cancel(
        &self,
        cancel_handle: &Arc<DownloadCancelHandle>,
        release: &VerifiedUpdateRelease,
    ) {
        let updated = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if !is_active_download(&state, cancel_handle) {
                return;
            }
            info!(version = %release.version, "The user cancelled the update package download; restored to the downloadable state");
            state.download_cancel = None;
            state.prepared_payload = None;
            state.available_release = Some(release.clone());
            state.snapshot.phase = phase_available(release);
            true
        };
        if updated {
            self.notify_console_refresh();
        }
    }
}

fn is_active_download(state: &UpdateManagerState, handle: &Arc<DownloadCancelHandle>) -> bool {
    state
        .download_cancel
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, handle))
}
