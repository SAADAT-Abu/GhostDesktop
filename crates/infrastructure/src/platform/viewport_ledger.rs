//! @author kongweiguang

mod backend;
mod controller_loop;
mod fit;
mod lifecycle;
mod model;
mod port_bridge;
mod restore;
mod schedule;
mod store;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub use backend::{UnsupportedWindowFitBackend, WindowFitBackend, create_window_fit_backend};
pub use fit::{FitOutcome, FitRequest};
pub use lifecycle::{RecoveryReport, StartOutcome};
pub use model::{
    DEFAULT_DISCONNECT_GRACE_MS, DEFAULT_HANDOFF_TTL_MS, HandoffMark, IMMEDIATE_RESTORE_GRACE_MS,
    LEDGER_SCHEMA_VERSION, LedgerConfig, LedgerFile, LedgerOwner, MACOS_DRIFT_THRESHOLD,
    MAX_DISCONNECT_GRACE_MS, OwnerKind, PlacedWindowRecord, SWITCH_RESTORE_DEBOUNCE_MS,
    WINDOWS_DRIFT_THRESHOLD, WindowRect, WindowState, ZOOM_STEP_MAX, ZOOM_STEP_MIN, exceeds_drift,
};
pub use port_bridge::{
    HostViewportFitController, VIEWPORT_LEDGER_FILENAME, VIEWPORT_POLL_INTERVAL,
    compute_mobile_target_rect, recover_host_display_and_viewport_on_startup,
    recover_viewport_ledger_on_startup, resolve_shared_viewport_ledger_path,
    resolve_shared_viewport_ledger_path_with_inputs, viewport_ledger_path,
};
pub use restore::RestoreOutcome;
pub use schedule::{DisconnectOutcome, RestoreReport};

use crate::error::InfraError;

#[derive(Debug)]
pub struct ViewportLedger {
    path: PathBuf,
    config: LedgerConfig,
    owner: LedgerOwner,
    epoch: u64,
    handoff: Option<HandoffMark>,
    records: BTreeMap<u64, PlacedWindowRecord>,
    active_target: Option<u64>,
    pending_switch: BTreeMap<u64, u64>,
    grace_deadline_ms: Option<u64>,
    app_owner: Option<(String, u64)>,
    pending_identity: Option<(u64, String)>,
    app_restore: Option<(u64, u64)>,
    app_restore_exhausted: bool,
}

impl ViewportLedger {
    fn new_empty(path: &Path, owner: LedgerOwner, config: LedgerConfig, epoch: u64) -> Self {
        Self {
            path: path.to_path_buf(),
            config,
            owner,
            epoch,
            handoff: None,
            records: BTreeMap::new(),
            active_target: None,
            pending_switch: BTreeMap::new(),
            grace_deadline_ms: None,
            app_owner: None,
            pending_identity: None,
            app_restore: None,
            app_restore_exhausted: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn owner(&self) -> &LedgerOwner {
        &self.owner
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn is_handing_off(&self) -> bool {
        self.handoff.is_some()
    }

    pub fn active_target(&self) -> Option<u64> {
        self.active_target
    }

    pub fn record(&self, window_id: u64) -> Option<&PlacedWindowRecord> {
        self.records.get(&window_id)
    }

    pub fn records(&self) -> impl Iterator<Item = &PlacedWindowRecord> {
        self.records.values()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn is_in_disconnect_grace(&self) -> bool {
        self.grace_deadline_ms.is_some()
    }

    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.pending_switch
            .values()
            .copied()
            .chain(self.grace_deadline_ms)
            .chain(self.app_restore.map(|(next, _)| next))
            .min()
    }

    fn guard_mutation(&self) -> Result<(), InfraError> {
        if self.handoff.is_some() {
            return Err(InfraError::Conflict {
                reason: "The viewport ledger is frozen during handover; refusing to modify windows"
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn ensure_current_owner(&self) -> Result<(), InfraError> {
        if let Some(disk) = store::peek(&self.path)
            && (disk.epoch > self.epoch || (disk.epoch == self.epoch && disk.owner != self.owner))
        {
            return Err(InfraError::Conflict {
                reason: format!(
                    "The viewport ledger was taken over by the holder of epoch {} (current epoch {}); this instance no longer has control",
                    disk.epoch, self.epoch
                ),
            });
        }
        Ok(())
    }

    fn persist(&self, now_ms: u64) -> Result<(), InfraError> {
        self.ensure_current_owner()?;
        store::save(&self.path, &self.snapshot(now_ms))
    }

    fn snapshot(&self, now_ms: u64) -> LedgerFile {
        LedgerFile {
            schema_version: LEDGER_SCHEMA_VERSION,
            owner: self.owner.clone(),
            epoch: self.epoch,
            handoff: self.handoff.clone(),
            updated_at_ms: now_ms,
            records: self.records.values().cloned().collect(),
        }
    }
}
