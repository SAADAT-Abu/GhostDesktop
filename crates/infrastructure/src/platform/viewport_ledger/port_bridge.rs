//! @author kongweiguang

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::system::{MobileViewportFitOutcome, MobileViewportFitParams},
};

pub use super::controller_loop::{
    VIEWPORT_LEDGER_FILENAME, VIEWPORT_POLL_INTERVAL, compute_mobile_target_rect,
    recover_host_display_and_viewport_on_startup, recover_viewport_ledger_on_startup,
    resolve_shared_viewport_ledger_path, resolve_shared_viewport_ledger_path_with_inputs,
    viewport_ledger_path,
};
use super::{
    DEFAULT_DISCONNECT_GRACE_MS, DEFAULT_HANDOFF_TTL_MS, DisconnectOutcome, FitOutcome, FitRequest,
    LedgerConfig, LedgerOwner, OwnerKind, RecoveryReport, RestoreOutcome, ViewportLedger,
    WindowFitBackend, ZOOM_STEP_MAX, ZOOM_STEP_MIN,
    controller_loop::{ControllerShared, PollerSlot, current_unix_ms, paths_equivalent},
    create_window_fit_backend, store,
};
use crate::{error::InfraError, storage::atomic::atomic_write_file};

#[path = "app_windows.rs"]
mod app_windows;

pub struct HostViewportFitController {
    owner_kind: OwnerKind,
    ledger_path: Option<PathBuf>,
    handoff_mirror_override: Option<PathBuf>,
    mirrored_handoff: Mutex<Option<PathBuf>>,
    shared: Arc<ControllerShared>,
    poller: PollerSlot,
}

impl Default for HostViewportFitController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HostViewportFitController {
    fn drop(&mut self) {
        self.poller.stop(&self.shared);
    }
}

impl HostViewportFitController {
    pub fn new() -> Self {
        Self::for_owner(OwnerKind::UserWorker, None)
    }

    pub fn for_owner(owner_kind: OwnerKind, ledger_path: Option<PathBuf>) -> Self {
        Self {
            owner_kind,
            ledger_path,
            handoff_mirror_override: None,
            mirrored_handoff: Mutex::new(None),
            shared: Arc::new(ControllerShared::new(
                create_window_fit_backend(),
                VIEWPORT_POLL_INTERVAL,
            )),
            poller: PollerSlot::default(),
        }
    }

    pub fn with_backend_and_path(backend: Arc<dyn WindowFitBackend>, ledger_path: PathBuf) -> Self {
        Self::with_backend_and_options(
            backend,
            OwnerKind::UserWorker,
            ledger_path,
            VIEWPORT_POLL_INTERVAL,
        )
    }

    pub fn with_backend_and_options(
        backend: Arc<dyn WindowFitBackend>,
        owner_kind: OwnerKind,
        ledger_path: PathBuf,
        poll_interval: Duration,
    ) -> Self {
        Self {
            owner_kind,
            ledger_path: Some(ledger_path),
            handoff_mirror_override: None,
            mirrored_handoff: Mutex::new(None),
            shared: Arc::new(ControllerShared::new(backend, poll_interval)),
            poller: PollerSlot::default(),
        }
    }

    pub fn with_handoff_mirror_path(mut self, mirror_path: PathBuf) -> Self {
        self.handoff_mirror_override = Some(mirror_path);
        self
    }

    pub fn startup_self_heal(&self) -> Result<RecoveryReport, InfraError> {
        let path = self.resolve_ledger_path()?;
        if !path.exists() {
            return Ok(RecoveryReport::default());
        }
        let now_ms = current_unix_ms();
        let owner = LedgerOwner::new(self.owner_kind, format!("host-{}", std::process::id()));
        let started = ViewportLedger::start(
            &path,
            owner,
            LedgerConfig::for_current_platform(),
            self.shared.backend.as_ref(),
            now_ms,
        )?;
        let need_poller = !started.ledger.is_empty();
        let report = started.report;
        let mut guard = self.lock_ledger("viewport_startup_self_heal")?;
        *guard = Some(started.ledger);
        drop(guard);
        if need_poller {
            self.poller.ensure_running(&self.shared);
        }
        Ok(report)
    }

    pub fn apply(
        &self,
        params: MobileViewportFitParams,
    ) -> Result<MobileViewportFitOutcome, AppError> {
        let now_ms = current_unix_ms();
        let mut guard = self
            .lock_ledger("mobile_viewport_fit")
            .map_err(AppError::from)?;
        self.ensure_started_locked(&mut guard, now_ms)
            .map_err(AppError::from)?;
        let ledger = guard.as_mut().ok_or_else(|| {
            AppError::from(InfraError::SystemControl {
                action: "mobile_viewport_fit",
                reason: "The viewport fitting ledger is not initialized".to_owned(),
            })
        })?;

        if params.force_restore_all || !params.enabled {
            if ledger.is_handing_off() {
                return Ok(MobileViewportFitOutcome {
                    active: false,
                    user_overridden: false,
                    detail: Some("The viewport ledger is being handed over to the elevated service; the flash-back restore was skipped".to_owned()),
                });
            }
            let report = ledger
                .restore_all(self.shared.backend.as_ref(), now_ms)
                .map_err(AppError::from)?;
            let restored = report.count(|outcome| matches!(outcome, RestoreOutcome::Restored));
            let failed = report.count(|outcome| matches!(outcome, RestoreOutcome::Failed(_)));
            let empty_after = ledger.is_empty();
            drop(guard);
            if empty_after {
                self.poller.stop(&self.shared);
            }
            let detail = if failed == 0 {
                Some(format!("Restored {restored} fitted windows"))
            } else {
                Some(format!("Some windows failed to restore ({failed})"))
            };
            return Ok(MobileViewportFitOutcome {
                active: false,
                user_overridden: false,
                detail,
            });
        }

        let Some(window_id) = self
            .shared
            .backend
            .foreground_window()
            .map_err(AppError::from)?
        else {
            return Ok(MobileViewportFitOutcome {
                active: false,
                user_overridden: false,
                detail: Some("There is no active foreground window to fit".to_owned()),
            });
        };
        let (origin_x, origin_y) = self
            .shared
            .backend
            .window_state(window_id)
            .map_err(AppError::from)?
            .map_or((0, 0), |s| (s.rect.x, s.rect.y));
        let target =
            compute_mobile_target_rect(origin_x, origin_y, &params, !cfg!(target_os = "macos"));
        let zoom_steps = if params.font_zoom_delta != 0 {
            let current = ledger
                .record(window_id)
                .map_or(0, |rec| rec.applied_zoom_steps);
            Some(
                current
                    .saturating_add(i32::from(params.font_zoom_delta))
                    .clamp(ZOOM_STEP_MIN, ZOOM_STEP_MAX),
            )
        } else {
            None
        };
        let outcome = ledger
            .fit_window(
                self.shared.backend.as_ref(),
                &FitRequest {
                    window_id,
                    target,
                    zoom_steps,
                },
                now_ms,
            )
            .map_err(AppError::from)?;
        let need_poller = !ledger.is_empty();
        drop(guard);
        if need_poller {
            self.poller.ensure_running(&self.shared);
        }

        Ok(match outcome {
            FitOutcome::Fitted { settled } => MobileViewportFitOutcome {
                active: true,
                user_overridden: false,
                detail: Some(format!(
                    "Fitted the foreground window in place to {}x{}",
                    settled.width, settled.height
                )),
            },
            FitOutcome::YieldedToUser => MobileViewportFitOutcome {
                active: false,
                user_overridden: true,
                detail: Some("The host manually resized the window; geometry control was released automatically".to_owned()),
            },
            FitOutcome::WindowGone => MobileViewportFitOutcome {
                active: false,
                user_overridden: false,
                detail: Some("The target foreground window is closed".to_owned()),
            },
        })
    }

    pub fn on_session_disconnected(
        &self,
        active_client_exit: bool,
        grace_ms: Option<u64>,
    ) -> Result<DisconnectOutcome, InfraError> {
        let now_ms = current_unix_ms();
        let mut guard = self.lock_ledger("viewport_on_disconnect")?;
        let Some(ledger) = guard.as_mut() else {
            return Ok(DisconnectOutcome::Nothing);
        };
        if ledger.is_handing_off() {
            return Ok(DisconnectOutcome::Nothing);
        }
        let effective_grace = if active_client_exit {
            0
        } else {
            grace_ms.unwrap_or(DEFAULT_DISCONNECT_GRACE_MS)
        };
        let outcome =
            ledger.on_disconnect(self.shared.backend.as_ref(), now_ms, Some(effective_grace))?;
        let keep_polling = matches!(outcome, DisconnectOutcome::Scheduled { .. });
        drop(guard);
        if keep_polling {
            self.poller.ensure_running(&self.shared);
        } else {
            self.poller.stop(&self.shared);
        }
        Ok(outcome)
    }

    pub fn on_session_reconnected(&self) -> Result<(), InfraError> {
        let mut guard = self.lock_ledger("viewport_on_reconnect")?;
        if let Some(ledger) = guard.as_mut()
            && !ledger.is_handing_off()
        {
            if ledger.app_owner.take().is_some() {
                ledger.restore_all(self.shared.backend.as_ref(), current_unix_ms())?;
            }
            ledger.on_reconnect();
        }
        Ok(())
    }

    pub fn begin_service_handoff(
        &self,
        to: OwnerKind,
        ttl_ms: Option<u64>,
    ) -> Result<Option<PathBuf>, InfraError> {
        self.poller.stop(&self.shared);
        let now_ms = current_unix_ms();
        let mut guard = self.lock_ledger("viewport_begin_handoff")?;
        let Some(ledger) = guard.as_mut() else {
            return Ok(None);
        };
        if ledger.is_empty() {
            return Ok(None);
        }
        ledger.begin_handoff(to, now_ms, ttl_ms.unwrap_or(DEFAULT_HANDOFF_TTL_MS))?;
        let primary_path = ledger.path().to_path_buf();
        if let Some(mirror_path) = self.resolve_handoff_mirror_path(&primary_path) {
            let bytes = std::fs::read(&primary_path).map_err(|err| {
                InfraError::storage_io("Reading the viewport ledger pending mirror handover", err)
            })?;
            atomic_write_file(&mirror_path, &bytes)?;
            if let Ok(mut slot) = self.mirrored_handoff.lock() {
                *slot = Some(mirror_path.clone());
            }
            return Ok(Some(mirror_path));
        }
        Ok(Some(primary_path))
    }

    pub fn cancel_service_handoff(&self) -> Result<(), InfraError> {
        let now_ms = current_unix_ms();
        let mut guard = self.lock_ledger("viewport_cancel_handoff")?;
        let Some(ledger) = guard.as_mut() else {
            return Ok(());
        };
        let local_epoch = ledger.epoch();
        let local_owner = ledger.owner();
        let mirror_path = self.mirrored_handoff.lock().ok().and_then(|mut g| g.take());
        if let Some(ref mp) = mirror_path {
            if let Some(disk) = store::peek(mp)
                && (disk.epoch > local_epoch || disk.owner != *local_owner)
            {
                return Ok(());
            }
            let _ = std::fs::remove_file(mp);
        }
        ledger.cancel_handoff(now_ms)?;
        let need_poller = !ledger.is_empty();
        drop(guard);
        if need_poller {
            self.poller.ensure_running(&self.shared);
        }
        Ok(())
    }

    pub fn is_handing_off(&self) -> bool {
        self.shared
            .ledger
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(ViewportLedger::is_handing_off))
            .unwrap_or(false)
    }

    pub fn active_record_count(&self) -> usize {
        self.shared
            .ledger
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|l| l.records().count()))
            .unwrap_or(0)
    }

    fn lock_ledger(
        &self,
        action: &'static str,
    ) -> Result<std::sync::MutexGuard<'_, Option<ViewportLedger>>, InfraError> {
        self.shared
            .ledger
            .lock()
            .map_err(|_| InfraError::SystemControl {
                action,
                reason: "The viewport fitting ledger lock is poisoned".to_owned(),
            })
    }

    fn ensure_started_locked(
        &self,
        guard: &mut Option<ViewportLedger>,
        now_ms: u64,
    ) -> Result<(), InfraError> {
        if guard.is_none() {
            let path = self.resolve_ledger_path()?;
            let owner = LedgerOwner::new(self.owner_kind, format!("host-{}", std::process::id()));
            let started = ViewportLedger::start(
                &path,
                owner,
                LedgerConfig::for_current_platform(),
                self.shared.backend.as_ref(),
                now_ms,
            )?;
            *guard = Some(started.ledger);
        }
        Ok(())
    }

    fn resolve_ledger_path(&self) -> Result<PathBuf, InfraError> {
        if let Some(path) = &self.ledger_path {
            return Ok(path.clone());
        }
        resolve_shared_viewport_ledger_path(None)
    }

    fn resolve_handoff_mirror_path(&self, primary_path: &Path) -> Option<PathBuf> {
        if let Some(override_path) = &self.handoff_mirror_override {
            return (!paths_equivalent(override_path, primary_path)).then(|| override_path.clone());
        }
        #[cfg(windows)]
        {
            let root = primary_path.parent()?;
            let shared = resolve_shared_viewport_ledger_path(Some(root)).ok()?;
            (!paths_equivalent(shared.parent()?, root)).then_some(shared)
        }
        #[cfg(not(windows))]
        {
            let _ = primary_path;
            None
        }
    }
}
