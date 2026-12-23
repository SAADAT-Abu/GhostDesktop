//! @author kongweiguang

#[path = "virtual_display_restore_tracker.rs"]
mod virtual_display_restore_tracker;

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use ghostdesk_application::{AppError, ports::media::VirtualDisplayHandle};
pub use ghostdesk_domain::{VirtualDisplayDriverKind, classify_virtual_driver};
use serde::{Deserialize, Serialize};
pub use virtual_display_restore_tracker::{
    DeviceSettingEntry, DisplayRestoreSnapshot, DisplayRestoreTracker, device_name_from_token,
    slot_from_token,
};

pub use crate::platform::virtual_display_topology::{
    TopologyRestoreOp, TopologyRestorePlan, compute_primary_switch_shifts,
    is_device_currently_attached, is_virtual_topology_entry, plan_primary_detach_promotion,
    plan_topology_restore, plan_topology_restore_preserving_virtuals,
};
use crate::{
    error::InfraError,
    platform::{
        virtual_display::{
            DisplayAdapterInfo, DisplayModeCandidate, DisplayTopologySnapshot,
            SystemVirtualDisplayPort, VirtualDisplayProbeReport, idd_slot_handle,
        },
        virtual_display_ccd_restore::CcdActiveTopologySnapshot,
        win_idd_driver::{IddDriverProtocol, MAX_EXTENDED_VIRTUAL_DISPLAYS, PluggedIddSlot},
    },
    storage::atomic::{atomic_write_file, ensure_regular_or_missing},
};

pub const VIRTUAL_DISPLAY_STATE_FILENAME: &str = "virtual_display_state.json";

pub const VIRTUAL_DISPLAY_STATE_SCHEMA_VERSION: u32 = 1;

const MAX_PERSISTED_STATE_BYTES: u64 = 2 * 1024 * 1024;

fn state_err(reason: impl Into<String>) -> InfraError {
    InfraError::VirtualDisplay {
        reason: reason.into(),
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VirtualDisplayOwnerKind {
    #[default]
    UserManual,
    HeadlessPrimary,
    PrivacyTakeover,
}

#[derive(Default)]
pub(crate) struct VirtualDisplayRuntimeState {
    pub(crate) active_handles: Vec<VirtualDisplayHandle>,
    pub(crate) active_idd_slots: Vec<PluggedIddSlot>,
    pub(crate) in_process_slots: Vec<u8>,
    pub(crate) slot_owners: HashMap<u8, VirtualDisplayOwnerKind>,
    pub(crate) baseline_snapshot: Option<DisplayTopologySnapshot>,
    pub(crate) baseline_ccd_snapshot: Option<CcdActiveTopologySnapshot>,
    pub(crate) headless_session_refs: usize,
    pub(crate) headless_generation: u64,
    pub(crate) privacy_takeover_refs: usize,
    pub(crate) privacy_reused_slot: Option<u8>,
    pub(crate) privacy_reused_devices: Vec<String>,
    pub(crate) privacy_recovery_pending: bool,
}

impl VirtualDisplayRuntimeState {
    pub(crate) fn effective_slot(handle: &VirtualDisplayHandle) -> u8 {
        slot_from_token(&handle.token).unwrap_or(handle.slot)
    }

    pub(crate) fn find_handle_by_owner(
        &self,
        owner: VirtualDisplayOwnerKind,
    ) -> Option<VirtualDisplayHandle> {
        self.active_handles
            .iter()
            .find(|h| self.slot_owners.get(&Self::effective_slot(h)) == Some(&owner))
            .cloned()
    }

    pub(crate) fn is_slot_occupied(&self, slot: u8) -> bool {
        self.active_handles
            .iter()
            .any(|h| Self::effective_slot(h) == slot)
            || self.active_idd_slots.iter().any(|entry| entry.slot == slot)
    }

    pub(crate) fn claimed_devices(&self, detaching: Option<u8>) -> Vec<String> {
        let handles = self.active_handles.iter().filter_map(|handle| {
            Some((
                Self::effective_slot(handle),
                device_name_from_token(&handle.token)?,
            ))
        });
        let records = self
            .active_idd_slots
            .iter()
            .map(|record| (record.slot, record.device_name.trim()));
        let mut claimed = Vec::<String>::new();
        for (slot, name) in handles.chain(records) {
            if Some(slot) != detaching
                && !name.is_empty()
                && !claimed.iter().any(|item| item.eq_ignore_ascii_case(name))
            {
                claimed.push(name.to_owned());
            }
        }
        for name in &self.privacy_reused_devices {
            let name = name.trim();
            if !name.is_empty() && !claimed.iter().any(|item| item.eq_ignore_ascii_case(name)) {
                claimed.push(name.to_owned());
            }
        }
        claimed
    }

    pub(crate) fn active_slot_count(&self, live: &DisplayTopologySnapshot) -> usize {
        let mut slots: BTreeSet<_> = self
            .active_handles
            .iter()
            .map(Self::effective_slot)
            .collect();
        for record in &self.active_idd_slots {
            let name = record.device_name.trim();
            if name.is_empty() {
                continue;
            }
            if live.entries.iter().any(|entry| {
                entry.active
                    && entry.width > 0
                    && entry.device_name.eq_ignore_ascii_case(name)
                    && is_virtual_topology_entry(entry)
            }) {
                slots.insert(record.slot);
            }
        }
        slots.len()
    }

    pub(crate) fn next_free_slot(&self) -> Result<u8, InfraError> {
        (0..MAX_EXTENDED_VIRTUAL_DISPLAYS as u8)
            .find(|&slot| !self.is_slot_occupied(slot))
            .ok_or_else(|| InfraError::Conflict {
                reason: "The virtual display slots are full. Close a virtual display you no longer use and try again".to_owned(),
            })
    }

    pub(crate) fn clear_all_if_drained(&mut self) {
        if self.active_handles.is_empty() && self.active_idd_slots.is_empty() {
            self.in_process_slots.clear();
            self.slot_owners.clear();
            self.privacy_recovery_pending = false;
            (self.baseline_snapshot, self.baseline_ccd_snapshot) = (None, None);
            (
                self.headless_session_refs,
                self.privacy_takeover_refs,
                self.privacy_reused_slot,
            ) = (0, 0, None);
            self.privacy_reused_devices.clear();
        }
    }

    pub(crate) fn recovered_idd_record(
        &self,
        handle: &VirtualDisplayHandle,
    ) -> Option<PluggedIddSlot> {
        let slot = Self::effective_slot(handle);
        if self.in_process_slots.contains(&slot) {
            return None;
        }
        let device = handle.device_name()?.trim();
        self.active_idd_slots
            .iter()
            .find(|record| {
                record.slot == slot && record.device_name.trim().eq_ignore_ascii_case(device)
            })
            .cloned()
    }

    pub(crate) fn conflicting_slot_device(&self) -> Option<u8> {
        for entry in &self.active_idd_slots {
            for handle in &self.active_handles {
                let same_slot = Self::effective_slot(handle) == entry.slot;
                let same_device = handle
                    .device_name()
                    .is_some_and(|device| device.eq_ignore_ascii_case(entry.device_name.trim()));
                if same_slot != same_device {
                    return Some(entry.slot);
                }
            }
        }
        None
    }

    pub(crate) fn drop_recovered_entries(&mut self) {
        let in_process = self.in_process_slots.clone();
        self.active_handles
            .retain(|handle| in_process.contains(&Self::effective_slot(handle)));
        self.active_idd_slots
            .retain(|record| in_process.contains(&record.slot));
        self.slot_owners.retain(|slot, _| in_process.contains(slot));
    }

    pub(crate) fn merge_disk(&mut self, disk: PersistedVirtualDisplayState) {
        if self.baseline_snapshot.is_none() {
            self.baseline_snapshot = disk.baseline_snapshot;
        }
        if self.baseline_ccd_snapshot.is_none() {
            self.baseline_ccd_snapshot = disk.baseline_ccd_snapshot;
        }
        for (slot, owner) in disk.slot_owners {
            self.slot_owners.entry(slot).or_insert(owner);
        }
        for h in disk.active_handles {
            if !self.active_handles.contains(&h) {
                self.active_handles.push(h);
            }
        }
        for s in disk.active_idd_slots {
            if !self.active_idd_slots.iter().any(|x| x.slot == s.slot) {
                self.active_idd_slots.push(s);
            }
        }
    }

    pub(crate) fn remove_slot_records(&mut self, handle: &VirtualDisplayHandle, slot: u8) {
        self.active_handles.retain(|item| item != handle);
        self.active_idd_slots.retain(|item| item.slot != slot);
        self.in_process_slots.retain(|&s| s != slot);
        if self.slot_owners.remove(&slot) == Some(VirtualDisplayOwnerKind::HeadlessPrimary) {
            self.headless_session_refs = 0;
        }
        self.clear_all_if_drained();
    }
}

fn relight_from_live_takeover(
    port: &SystemVirtualDisplayPort,
    live: Option<&DisplayTopologySnapshot>,
) -> Result<(), InfraError> {
    let (baseline, ccd, mut preserved) = {
        let mut state = port.lock_state()?;
        let Some(base) = &state.baseline_snapshot else {
            return Ok(());
        };
        if state.privacy_takeover_refs == 0 || base.active_physical_count() == 0 {
            return Ok(());
        }
        let baseline = base.clone();
        state.privacy_recovery_pending = true;
        (
            baseline,
            state.baseline_ccd_snapshot.clone(),
            state.claimed_devices(None),
        )
    };
    if let Some(snapshot) = live {
        for entry in &snapshot.entries {
            if entry.active
                && is_virtual_topology_entry(entry)
                && !entry.device_name.is_empty()
                && !preserved
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&entry.device_name))
            {
                preserved.push(entry.device_name.clone());
            }
        }
    }
    port.backend()
        .restore_topology_preserving_virtuals(&baseline, ccd.as_ref(), &preserved)
}

pub(super) fn recovery_error(
    port: &SystemVirtualDisplayPort,
    error: AppError,
    live: Option<&DisplayTopologySnapshot>,
) -> AppError {
    match relight_from_live_takeover(port, live) {
        Ok(()) => error,
        Err(restore) => state_err(format!(
            "{error}, restoring the physical display failed, {restore}"
        ))
        .into(),
    }
}

pub(super) fn recovered_index_unconfirmed(record: &PluggedIddSlot) -> bool {
    matches!(
        record.protocol,
        IddDriverProtocol::ParsecVdd | IddDriverProtocol::AmyuniUsbmmiddV2
    )
}

pub(super) fn unconfirmed_recovered_index_error(device: &str) -> AppError {
    AppError::InvalidState(format!(
        "Virtual display {device} comes from a previous session's restore record and its driver index ownership cannot be confirmed. Run “Restore physical displays” (full restore) to clean up the old session's virtual displays first, then retry"
    ))
}

pub(super) fn verify_idd_recovery(
    port: &SystemVirtualDisplayPort,
    records: &[PluggedIddSlot],
) -> Result<(), AppError> {
    verify_idd_recovery_impl(port, records, true)
}

pub(super) fn verify_idd_recovery_without_relight(
    port: &SystemVirtualDisplayPort,
    records: &[PluggedIddSlot],
) -> Result<(), AppError> {
    verify_idd_recovery_impl(port, records, false)
}

fn verify_idd_recovery_impl(
    port: &SystemVirtualDisplayPort,
    records: &[PluggedIddSlot],
    relight: bool,
) -> Result<(), AppError> {
    if !records
        .iter()
        .any(|record| record.protocol == IddDriverProtocol::MttVdd)
    {
        return Ok(());
    }
    let fail = |error: AppError, live: Option<&DisplayTopologySnapshot>| {
        if relight {
            recovery_error(port, error, live)
        } else {
            error
        }
    };
    let live = port
        .backend()
        .capture_topology_snapshot()
        .map_err(|error| fail(error.into(), None))?;
    if !port
        .backend()
        .observe_idd_slots(records, &live)
        .map_err(|error| fail(error.into(), Some(&live)))?
    {
        let error = AppError::Conflict(
            "Cannot confirm the ownership of all virtual displays; the existing displays were kept and the operation paused. Check the display list and try again".to_owned(),
        );
        return Err(fail(error, Some(&live)));
    }
    Ok(())
}

pub(crate) fn drain_all_virtual_displays_on_port(
    port: &SystemVirtualDisplayPort,
) -> Result<(), AppError> {
    let has_live = {
        let state = port.lock_state()?;
        !state.active_handles.is_empty() || !state.active_idd_slots.is_empty()
    };
    if !has_live && port.backend().mtt_reclamation_busy()? {
        return Err(AppError::from(state_err(
            "MttVDD is in use by another process; the existing displays and restore records were kept",
        )));
    }
    port.merge_persisted()
        .map_err(|error| recovery_error(port, error.into(), None))?;
    let (mut handles, idd_slots, in_proc_slots, baseline, ccd_base, conflict) = {
        let g = port.lock_state()?;
        (
            g.active_handles.clone(),
            g.active_idd_slots.clone(),
            g.in_process_slots.clone(),
            g.baseline_snapshot.clone(),
            g.baseline_ccd_snapshot.clone(),
            g.conflicting_slot_device(),
        )
    };
    if let Some(slot) = conflict {
        let error = AppError::InvalidState(format!(
            "The device record of virtual display slot {slot} conflicts; cleanup was stopped and the restore record kept"
        ));
        return Err(recovery_error(port, error, None));
    }
    let mut failures = Vec::new();
    for entry in &idd_slots {
        let matched = handles
            .iter()
            .any(|handle| VirtualDisplayRuntimeState::effective_slot(handle) == entry.slot);
        if !matched {
            handles.push(idd_slot_handle(entry));
        }
    }
    verify_idd_recovery(port, &idd_slots)?;
    if !handles.is_empty()
        && let Some(ref snap) = baseline
        && let Err(e) =
            port.backend()
                .restore_topology_preserving_virtuals(snap, ccd_base.as_ref(), &[])
    {
        failures.push(format!("topology_restore: {e}"));
    }
    let handle_count = handles.len();
    let (mut restored, mut destroyed_in_proc) = (Vec::new(), Vec::new());
    for handle in handles {
        let slot_id = VirtualDisplayRuntimeState::effective_slot(&handle);
        match port.backend().destroy_virtual_display(&handle) {
            Ok(()) => {
                if in_proc_slots.contains(&slot_id) {
                    destroyed_in_proc.push(slot_id);
                }
                restored.push(handle);
            }
            Err(err) => failures.push(format!("display_id={}: {err}", handle.display_id)),
        }
    }
    let rem_idd: Vec<PluggedIddSlot> = idd_slots
        .into_iter()
        .filter(|s| !destroyed_in_proc.contains(&s.slot))
        .collect();
    let batch_completed = restored.len() == handle_count
        && !rem_idd.is_empty()
        && port
            .backend()
            .unplug_persisted_idd_slots(&rem_idd)
            .map_err(|e| failures.push(format!("unplug_idd_slots: {e}")))
            .is_ok();
    {
        let mut g = port.lock_state()?;
        for h in &restored {
            g.slot_owners
                .remove(&VirtualDisplayRuntimeState::effective_slot(h));
        }
        g.active_handles.retain(|x| !restored.contains(x));
        g.in_process_slots
            .retain(|s| !destroyed_in_proc.contains(s));
        g.active_idd_slots.retain(|entry| {
            !destroyed_in_proc.contains(&entry.slot)
                && !(batch_completed && rem_idd.contains(entry))
        });
        g.clear_all_if_drained();
    }
    if let Err(err) = port.sync_persisted() {
        failures.push(format!("sync_persisted_state: {err}"));
    }
    failures.is_empty().then_some(()).ok_or_else(|| {
        AppError::from(state_err(format!(
            "Some virtual displays were not fully restored: {}",
            failures.join("; ")
        )))
    })
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PersistedVirtualDisplayState {
    pub(crate) schema_version: u32,
    pub(crate) active_handles: Vec<VirtualDisplayHandle>,
    pub(crate) active_idd_slots: Vec<PluggedIddSlot>,
    pub(crate) slot_owners: HashMap<u8, VirtualDisplayOwnerKind>,
    pub(crate) baseline_snapshot: Option<DisplayTopologySnapshot>,
    pub(crate) baseline_ccd_snapshot: Option<CcdActiveTopologySnapshot>,
}

pub fn virtual_display_state_path(config_root: &Path) -> PathBuf {
    config_root.join(VIRTUAL_DISPLAY_STATE_FILENAME)
}

pub(crate) fn load_persisted_state(
    path: &Path,
) -> Result<Option<PersistedVirtualDisplayState>, InfraError> {
    ensure_regular_or_missing(path)?;
    let len = match fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(InfraError::storage_io("Reading the state metadata", e)),
    };
    if len > MAX_PERSISTED_STATE_BYTES {
        return Err(state_err(format!(
            "The state file is too large ({len} bytes)"
        )));
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(InfraError::storage_io(
                "Reading the virtual display state file",
                e,
            ));
        }
    };
    let parsed: PersistedVirtualDisplayState = serde_json::from_str(&raw)
        .map_err(|e| state_err(format!("Failed to parse the state file: {e}")))?;
    if parsed.schema_version != VIRTUAL_DISPLAY_STATE_SCHEMA_VERSION {
        return Err(state_err("Unsupported state version"));
    }
    Ok(Some(parsed))
}

pub(crate) fn save_persisted_state(
    path: &Path,
    g: &VirtualDisplayRuntimeState,
) -> Result<(), InfraError> {
    if g.active_handles.is_empty() && g.active_idd_slots.is_empty() && g.baseline_snapshot.is_none()
    {
        return remove_persisted_state(path);
    }
    let payload = PersistedVirtualDisplayState {
        schema_version: VIRTUAL_DISPLAY_STATE_SCHEMA_VERSION,
        active_handles: g.active_handles.clone(),
        active_idd_slots: g.active_idd_slots.clone(),
        slot_owners: g.slot_owners.clone(),
        baseline_snapshot: g.baseline_snapshot.clone(),
        baseline_ccd_snapshot: g.baseline_ccd_snapshot.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|e| state_err(format!("Failed to serialize the state: {e}")))?;
    atomic_write_file(path, &bytes)
}

pub(crate) fn remove_persisted_state(path: &Path) -> Result<(), InfraError> {
    ensure_regular_or_missing(path)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(InfraError::storage_io(
            "Cleaning up the virtual display restore state file",
            err,
        )),
    }
}

pub fn select_best_display_mode(
    candidates: &[DisplayModeCandidate],
    target_width: u32,
    target_height: u32,
    target_hz: u16,
) -> Option<DisplayModeCandidate> {
    candidates.iter().copied().min_by_key(|m| {
        (
            u8::from(m.width != target_width || m.height != target_height),
            u64::from(m.width.abs_diff(target_width)) + u64::from(m.height.abs_diff(target_height)),
            u32::from(m.refresh_hz.abs_diff(target_hz)),
            u8::from(m.bits_per_pel < 32),
        )
    })
}

pub fn probe_from_adapters(adapters: &[DisplayAdapterInfo]) -> VirtualDisplayProbeReport {
    let mut virtual_drivers = Vec::new();
    for a in adapters {
        if let Some(k) = a
            .detected_virtual_driver
            .or_else(|| classify_virtual_driver(&a.device_string, &a.device_id))
            && !virtual_drivers.contains(&k)
        {
            virtual_drivers.push(k);
        }
    }
    VirtualDisplayProbeReport {
        adapters: adapters.to_vec(),
        virtual_drivers,
    }
}

fn normalize_preferred_selector(sel: Option<&str>) -> Option<&str> {
    sel.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
}

pub fn rank_usable_virtual_adapters(
    adapters: &[DisplayAdapterInfo],
    is_usable: impl FnMut(&DisplayAdapterInfo) -> bool,
) -> Vec<(usize, DisplayAdapterInfo)> {
    rank_usable_virtual_adapters_with_preference(adapters, is_usable, None)
}

pub fn rank_usable_virtual_adapters_with_preference(
    adapters: &[DisplayAdapterInfo],
    mut is_usable: impl FnMut(&DisplayAdapterInfo) -> bool,
    preferred_selector: Option<&str>,
) -> Vec<(usize, DisplayAdapterInfo)> {
    let pref = normalize_preferred_selector(preferred_selector);
    let mut candidates: Vec<(usize, VirtualDisplayDriverKind, DisplayAdapterInfo)> = adapters
        .iter()
        .enumerate()
        .filter_map(|(idx, a)| {
            if a.mirroring_driver || !is_usable(a) {
                return None;
            }
            let kind = a
                .detected_virtual_driver
                .or_else(|| classify_virtual_driver(&a.device_string, &a.device_id))?;
            Some((
                idx,
                kind,
                DisplayAdapterInfo {
                    detected_virtual_driver: Some(kind),
                    ..a.clone()
                },
            ))
        })
        .collect();
    candidates.sort_by_key(|(_, kind, a)| {
        (
            u8::from(pref.is_some_and(|s| !kind.matches_selector(s))),
            kind.priority_rank(),
            !a.active,
            a.device_name.to_ascii_lowercase(),
        )
    });
    candidates.into_iter().map(|(i, _, a)| (i, a)).collect()
}

pub fn pick_plugged_virtual_adapter(
    adapters: &[DisplayAdapterInfo],
    is_usable: impl FnMut(&DisplayAdapterInfo) -> bool,
    previously_claimed: &[String],
    preferred_selector: Option<&str>,
    allow_fallback: bool,
) -> Option<DisplayAdapterInfo> {
    let pref = normalize_preferred_selector(preferred_selector);
    let mut unclaimed = rank_usable_virtual_adapters_with_preference(adapters, is_usable, pref)
        .into_iter()
        .map(|(_, item)| item)
        .filter(|item| {
            !previously_claimed
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&item.device_name))
        });
    if let Some(sel) = pref
        && !allow_fallback
    {
        return unclaimed.find(|i| {
            i.detected_virtual_driver
                .is_some_and(|k| k.matches_selector(sel))
        });
    }
    unclaimed.next()
}

pub fn format_disp_change_error(code: i32) -> String {
    let desc = match code {
        0 => "Display config change succeeded (DISP_CHANGE_SUCCESSFUL, code=0)",
        1 => {
            "The driver requires a restart or the virtual monitor is not plugged in yet (DISP_CHANGE_RESTART, code=1)"
        }
        -1 => "The display driver rejected the display config change (DISP_CHANGE_FAILED, code=-1)",
        -2 => "The resolution or refresh rate is not supported (DISP_CHANGE_BADMODE, code=-2)",
        -3 => {
            "Cannot write the display config to the system registry (DISP_CHANGE_NOTUPDATED, code=-3)"
        }
        -4 => "Invalid display config flag combination (DISP_CHANGE_BADFLAGS, code=-4)",
        -5 => "Invalid display config parameter (DISP_CHANGE_BADPARAM, code=-5)",
        -6 => {
            "The system DualView state blocked this display config change (DISP_CHANGE_BADDUALVIEW, code=-6)"
        }
        other => return format!("Unknown Windows display config error (DISP_CHANGE code={other})"),
    };
    desc.to_owned()
}
