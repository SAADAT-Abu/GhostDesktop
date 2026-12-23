//! @author kongweiguang

#[path = "update_manager_helpers.rs"]
mod helpers;
#[path = "update_manager_ops.rs"]
mod ops;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use chrono::Local;
use crossbeam_channel::Sender;
use ghostdesk_application::{UpdatePhase, UpdateStatusSnapshot};
use ghostdesk_infrastructure::{
    take_last_update_failure_notice,
    updater::{
        CurrentInstallKind, OFFICIAL_RELEASES_PAGE_URL, PreparedUpdatePayload,
        VerifiedUpdateRelease, cleanup_stale_update_files, current_platform_key,
        detect_current_install_kind, open_url_in_browser,
    },
};
pub use helpers::{DownloadCancelHandle, apply_silent_check_release, is_silent_check_eligible};
use helpers::{
    MISSING_KEY_UNAVAILABLE_REASON, UpdateTrustConfig, build_initial_state, fetch_latest_release,
    phase_available,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::runtime::WindowCommand;

pub const UPDATE_PUBLIC_KEY_ENV: &str = "GHOSTDESK_UPDATE_PUBLIC_KEY_BASE64";

pub const STARTUP_SILENT_CHECK_DELAY: Duration = Duration::from_secs(5);
pub const PERIODIC_SILENT_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

pub(super) struct UpdateManagerState {
    pub(super) snapshot: UpdateStatusSnapshot,
    pub(super) available_release: Option<VerifiedUpdateRelease>,
    pub(super) prepared_payload: Option<PreparedUpdatePayload>,
    pub(super) download_cancel: Option<Arc<DownloadCancelHandle>>,
    pub(super) preserve_startup_error: bool,
}

pub struct UpdateManager {
    pub(super) updates_root: PathBuf,
    pub(super) runtime_handle: tokio::runtime::Handle,
    pub(super) window_cmd_tx: Sender<WindowCommand>,
    current_version: String,
    pub(super) install_kind: CurrentInstallKind,
    trust_config: Option<UpdateTrustConfig>,
    background_cancel: CancellationToken,
    silent_loop_started: AtomicBool,
    pub(super) state: Mutex<UpdateManagerState>,
}

impl UpdateManager {
    pub fn new(
        updates_root: PathBuf,
        runtime_handle: tokio::runtime::Handle,
        window_cmd_tx: Sender<WindowCommand>,
    ) -> Arc<Self> {
        Self::new_with_public_key(
            updates_root,
            runtime_handle,
            window_cmd_tx,
            option_env!("GHOSTDESK_UPDATE_PUBLIC_KEY_BASE64"),
        )
    }

    pub fn new_with_public_key(
        updates_root: PathBuf,
        runtime_handle: tokio::runtime::Handle,
        window_cmd_tx: Sender<WindowCommand>,
        raw_public_key: Option<&str>,
    ) -> Arc<Self> {
        let current_version = env!("CARGO_PKG_VERSION").to_owned();
        let install_kind = detect_current_install_kind();
        let (snapshot, trust_config) = build_initial_state(
            &current_version,
            raw_public_key,
            current_platform_key(),
            &install_kind,
        );
        Arc::new(Self {
            updates_root,
            runtime_handle,
            window_cmd_tx,
            current_version,
            install_kind,
            trust_config,
            background_cancel: CancellationToken::new(),
            silent_loop_started: AtomicBool::new(false),
            state: Mutex::new(UpdateManagerState {
                snapshot,
                available_release: None,
                prepared_payload: None,
                download_cancel: None,
                preserve_startup_error: false,
            }),
        })
    }

    pub fn shutdown(&self) {
        self.background_cancel.cancel();
        let _ = self.cancel_download();
    }

    pub fn run_startup_maintenance(self: &Arc<Self>, enable_silent_check: bool) {
        if let Some(notice) = take_last_update_failure_notice(&self.updates_root) {
            warn!("The last self-update did not finish; showing the error again: {notice}");
            {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.prepared_payload = None;
                state.preserve_startup_error = true;
                state.snapshot.phase = UpdatePhase::Error { message: notice };
            }
            self.notify_console_refresh();
        }

        cleanup_stale_update_files(&self.updates_root, std::env::current_exe().ok().as_deref());

        if !enable_silent_check {
            return;
        }
        let Some(trust) = self.trust_config.clone() else {
            return;
        };
        if self.silent_loop_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let current_version = self.current_version.clone();
        self.spawn_silent_check_loop_with(
            STARTUP_SILENT_CHECK_DELAY,
            PERIODIC_SILENT_CHECK_INTERVAL,
            move || {
                let trust = trust.clone();
                let current_version = current_version.clone();
                async move { fetch_latest_release(&trust, &current_version).await }
            },
        );
    }

    pub fn spawn_silent_check_loop_with<F, Fut>(
        self: &Arc<Self>,
        initial_delay: Duration,
        periodic_interval: Duration,
        mut fetcher: F,
    ) where
        F: FnMut() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Option<VerifiedUpdateRelease>, String>> + Send,
    {
        let manager = Arc::clone(self);
        let cancel = self.background_cancel.clone();
        self.runtime_handle.spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(initial_delay) => {}
            }
            manager.run_silent_check_iteration(&mut fetcher).await;

            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(periodic_interval) => {}
                }
                manager.run_silent_check_iteration(&mut fetcher).await;
            }
        });
    }

    async fn run_silent_check_iteration<F, Fut>(&self, fetcher: &mut F)
    where
        F: FnMut() -> Fut + Send,
        Fut: std::future::Future<Output = Result<Option<VerifiedUpdateRelease>, String>> + Send,
    {
        if self.background_cancel.is_cancelled() {
            return;
        }
        {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if !state.snapshot.configured
                || state.preserve_startup_error
                || !is_silent_check_eligible(&state.snapshot.phase)
            {
                return;
            }
        }

        let fetched = tokio::select! {
            biased;
            () = self.background_cancel.cancelled() => return,
            res = fetcher() => res,
        };
        match fetched {
            Ok(Some(release)) => {
                if self.background_cancel.is_cancelled() {
                    return;
                }
                let release_ver = release.version.clone();
                let release_tag = release.release_tag.clone();
                let updated = {
                    let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    let state = &mut *guard;
                    if state.preserve_startup_error {
                        false
                    } else {
                        apply_silent_check_release(
                            &mut state.snapshot.phase,
                            &mut state.available_release,
                            release,
                        )
                    }
                };
                if updated {
                    info!(
                        version = %release_ver,
                        release_tag = %release_tag,
                        "Background silent check found a new version"
                    );
                    self.notify_console_refresh();
                }
            }
            Ok(None) => {}
            Err(err) => {
                warn!(
                    "Background silent update check failed (keeping the state without disturbing the user): {err}"
                );
            }
        }
    }

    pub fn status_snapshot(&self) -> UpdateStatusSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot
            .clone()
    }

    pub fn check_for_updates(self: &Arc<Self>) -> Result<(), String> {
        let Some(trust) = self.trust_config.clone() else {
            return Err(self.unavailable_reason_or_default());
        };

        {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            match state.snapshot.phase {
                UpdatePhase::Checking => return Ok(()),
                UpdatePhase::Downloading { .. } => {
                    return Err("Downloading the update package. Please wait for the download to finish or cancel it first".to_owned());
                }
                UpdatePhase::Installing { .. } => {
                    return Err(
                        "Installing the update and preparing to restart, please wait".to_owned(),
                    );
                }
                _ => {
                    state.preserve_startup_error = false;
                    state.snapshot.phase = UpdatePhase::Checking;
                    state.available_release = None;
                    state.prepared_payload = None;
                }
            }
        }

        let manager = Arc::clone(self);
        let cancel = self.background_cancel.clone();
        self.runtime_handle.spawn(async move {
            let outcome = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                res = fetch_latest_release(&trust, &manager.current_version) => res,
            };
            {
                let mut state = manager.state.lock().unwrap_or_else(|p| p.into_inner());
                if !matches!(state.snapshot.phase, UpdatePhase::Checking) {
                    return;
                }
                match outcome {
                    Ok(Some(release)) => {
                        info!(
                            version = %release.version,
                            release_tag = %release.release_tag,
                            "The update check found a new version"
                        );
                        state.snapshot.phase = phase_available(&release);
                        state.available_release = Some(release);
                        state.prepared_payload = None;
                    }
                    Ok(None) => {
                        let checked_at = Local::now().format("%H:%M:%S").to_string();
                        state.available_release = None;
                        state.prepared_payload = None;
                        state.snapshot.phase = UpdatePhase::UpToDate { checked_at };
                    }
                    Err(message) => {
                        warn!("Failed to check for app updates: {message}");
                        state.snapshot.phase = UpdatePhase::Error { message };
                    }
                }
            }
            manager.notify_console_refresh();
        });
        Ok(())
    }

    pub fn open_releases_page(&self) -> Result<(), String> {
        open_url_in_browser(OFFICIAL_RELEASES_PAGE_URL).map_err(|err| err.to_string())
    }

    pub(super) fn notify_console_refresh(&self) {
        let _ = self
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
    }

    fn unavailable_reason_or_default(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| MISSING_KEY_UNAVAILABLE_REASON.to_owned())
    }
}
