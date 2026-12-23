//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::ports::media::{VirtualDisplayHandle, VirtualDisplaySpec};
use ghostdesk_domain::VirtualDisplayMode;
pub use ghostdesk_domain::{VirtualDisplayDriverKind, classify_virtual_driver};
use serde::{Deserialize, Serialize};

pub use crate::platform::{
    virtual_display_ccd_restore::*,
    virtual_display_manager::{HEADLESS_RECLAIM_GRACE, SystemVirtualDisplayPort},
    virtual_display_state::*,
    virtual_display_win::{
        OnlineIddInterfaces, evaluate_virtual_display_capability, probe_online_idd_interfaces,
    },
};
use crate::{
    error::InfraError,
    platform::{
        virtual_display_ccd::*,
        virtual_display_win::{
            capture_host_topology_snapshot, enumerate_host_display_adapters,
            is_windows_virtual_adapter_usable, wait_for_plugged_virtual_adapter,
        },
        win_idd_driver::*,
    },
};

const IDD_ARRIVAL_TIMEOUT: Duration = Duration::from_millis(1200);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayAdapterInfo {
    pub device_name: String,
    pub device_string: String,
    pub device_id: String,
    pub active: bool,
    pub primary: bool,
    pub mirroring_driver: bool,
    pub detected_virtual_driver: Option<VirtualDisplayDriverKind>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DisplayTopologyEntry {
    pub device_name: String,
    pub device_string: String,
    pub device_id: String,
    pub active: bool,
    pub primary: bool,
    pub position_x: i32,
    pub position_y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u16,
    pub bits_per_pel: u32,
    pub detected_virtual_driver: Option<VirtualDisplayDriverKind>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DisplayTopologySnapshot {
    pub entries: Vec<DisplayTopologyEntry>,
}

impl DisplayTopologySnapshot {
    pub fn right_most_active_edge(&self) -> i32 {
        self.entries
            .iter()
            .filter(|entry| entry.active && entry.width > 0)
            .map(|entry| entry.position_x.saturating_add(entry.width as i32))
            .max()
            .unwrap_or(1920)
    }

    pub fn right_most_active_edge_excluding(&self, excluded_device: &str) -> (i32, i32) {
        let right_x = |e: &DisplayTopologyEntry| {
            e.position_x
                .saturating_add(i32::try_from(e.width).unwrap_or(i32::MAX))
        };
        self.entries
            .iter()
            .filter(|e| {
                e.active && e.width > 0 && !e.device_name.eq_ignore_ascii_case(excluded_device)
            })
            .max_by(|a, b| {
                right_x(a)
                    .cmp(&right_x(b))
                    .then_with(|| b.position_y.cmp(&a.position_y))
            })
            .map(|e| (right_x(e), e.position_y))
            .unwrap_or((0, 0))
    }

    pub fn primary_physical_device(&self) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.active && entry.primary && !is_virtual_topology_entry(entry))
            .map(|entry| entry.device_name.as_str())
    }

    pub fn active_physical_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.active && entry.width > 0 && !is_virtual_topology_entry(entry))
            .count()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayModeCandidate {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u16,
    pub bits_per_pel: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VirtualDisplayProbeReport {
    pub adapters: Vec<DisplayAdapterInfo>,
    pub virtual_drivers: Vec<VirtualDisplayDriverKind>,
}

impl VirtualDisplayProbeReport {
    pub fn has_virtual_driver(&self) -> bool {
        !self.virtual_drivers.is_empty()
    }
}

pub trait VirtualDisplayDriverBackend: Send + Sync {
    fn observe_idd_slots(
        &self,
        _records: &[PluggedIddSlot],
        _live: &DisplayTopologySnapshot,
    ) -> Result<bool, InfraError> {
        Ok(true)
    }

    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError>;

    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        let entries = self
            .enumerate_adapters()?
            .into_iter()
            .map(|a| DisplayTopologyEntry {
                device_name: a.device_name,
                device_string: a.device_string,
                device_id: a.device_id,
                active: a.active,
                primary: a.primary,
                detected_virtual_driver: a.detected_virtual_driver,
                ..DisplayTopologyEntry::default()
            })
            .collect();
        Ok(DisplayTopologySnapshot { entries })
    }

    fn capture_ccd_topology_snapshot(
        &self,
    ) -> Result<Option<CcdActiveTopologySnapshot>, InfraError> {
        Ok(None)
    }

    fn restore_topology_snapshot(
        &self,
        _snapshot: &DisplayTopologySnapshot,
    ) -> Result<(), InfraError> {
        Ok(())
    }

    fn restore_topology_preserving_virtuals(
        &self,
        snapshot: &DisplayTopologySnapshot,
        _ccd_snapshot: Option<&CcdActiveTopologySnapshot>,
        _preserved_virtual_devices: &[String],
    ) -> Result<(), InfraError> {
        self.restore_topology_snapshot(snapshot)
    }

    fn blank_physical_displays_for_privacy(
        &self,
        _primary_virtual_device: &str,
        _virtual_width: u32,
        _preserved_virtual_devices: &[String],
    ) -> Result<(), InfraError> {
        Ok(())
    }

    fn create_virtual_display(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError>;

    fn create_virtual_display_in_slot(
        &self,
        _slot: u8,
        spec: VirtualDisplaySpec,
        _mode: VirtualDisplayMountMode,
        _claimed_devices: &[String],
    ) -> Result<(VirtualDisplayHandle, Option<PluggedIddSlot>), InfraError> {
        let handle = self.create_virtual_display(spec)?;
        Ok((handle, None))
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError>;

    fn unplug_persisted_idd_slots(&self, _slots: &[PluggedIddSlot]) -> Result<(), InfraError> {
        Ok(())
    }

    fn release_protected_idd_slot(&self, _record: &PluggedIddSlot) -> Result<(), InfraError> {
        Ok(())
    }

    fn topology_reports_virtual_displays(&self) -> bool {
        false
    }

    fn set_preferred_driver(&self, _preferred: Option<String>) {}

    fn preferred_driver(&self) -> Option<String> {
        None
    }

    fn mtt_reclamation_busy(&self) -> Result<bool, InfraError> {
        Ok(false)
    }

    fn recover_pending_mtt_transaction(&self) -> Result<bool, InfraError> {
        Ok(false)
    }

    fn reset_idle_managed_mtt(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn take_device_rebindings(&self) -> Result<Vec<(String, String)>, InfraError> {
        Ok(Vec::new())
    }
}

pub fn is_mtt_vdd_adapter_device_id(device_id: &str) -> bool {
    let lower = device_id.trim().to_ascii_lowercase();
    lower == r"root\mttvdd" || lower.starts_with(r"root\mttvdd\")
}

fn make_slot_handle(
    id: u16,
    slot: u8,
    mode: VirtualDisplayMode,
    dev: &str,
) -> VirtualDisplayHandle {
    VirtualDisplayHandle::with_slot_mode(id, slot, mode, format!("slot={slot};device={dev}"))
}

pub(super) fn idd_slot_handle(entry: &PluggedIddSlot) -> VirtualDisplayHandle {
    let mode = if entry.mode == VirtualDisplayMountMode::SuperScreenExclusive {
        VirtualDisplayMode::SuperScreenExclusive
    } else {
        VirtualDisplayMode::Extend
    };
    make_slot_handle(
        u16::from(entry.slot) + 1,
        entry.slot,
        mode,
        &entry.device_name,
    )
}

#[derive(Clone)]
pub struct WindowsDisplayBackend {
    idd_controller: Arc<IddDriverController>,
}

impl std::fmt::Debug for WindowsDisplayBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowsDisplayBackend").finish()
    }
}

impl Default for WindowsDisplayBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsDisplayBackend {
    pub fn new() -> Self {
        Self::with_idd_controller(Arc::new(IddDriverController::system()))
    }

    pub fn with_idd_controller(idd_controller: Arc<IddDriverController>) -> Self {
        Self { idd_controller }
    }

    fn resolve_untracked_driver_protocol(
        &self,
        device_name: &str,
    ) -> Option<(IddDriverProtocol, usize)> {
        let adapters = self.enumerate_adapters().ok()?;
        let protocol_of = |adapter: &DisplayAdapterInfo| -> Option<IddDriverProtocol> {
            match adapter.detected_virtual_driver {
                Some(VirtualDisplayDriverKind::IddSampleOrMttVdd) => {
                    Some(IddDriverProtocol::MttVdd)
                }
                _ => None,
            }
        };
        let target = adapters
            .iter()
            .find(|item| item.device_name.eq_ignore_ascii_case(device_name))?;
        let protocol = protocol_of(target)?;
        let other_same_protocol_adapters = adapters
            .iter()
            .filter(|item| {
                !item.device_name.eq_ignore_ascii_case(device_name)
                    && protocol_of(item) == Some(protocol)
            })
            .count();
        Some((protocol, other_same_protocol_adapters))
    }
}

impl VirtualDisplayDriverBackend for WindowsDisplayBackend {
    fn observe_idd_slots(
        &self,
        records: &[PluggedIddSlot],
        live: &DisplayTopologySnapshot,
    ) -> Result<bool, InfraError> {
        self.idd_controller.observe_idd_slots(records, live)
    }

    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        enumerate_host_display_adapters()
    }
    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        capture_host_topology_snapshot()
    }
    fn capture_ccd_topology_snapshot(
        &self,
    ) -> Result<Option<CcdActiveTopologySnapshot>, InfraError> {
        #[cfg(windows)]
        return capture_active_ccd_topology_snapshot().map(Some);
        #[cfg(not(windows))]
        Ok(None)
    }
    fn restore_topology_snapshot(
        &self,
        snapshot: &DisplayTopologySnapshot,
    ) -> Result<(), InfraError> {
        restore_host_topology_snapshot(snapshot)
    }
    fn restore_topology_preserving_virtuals(
        &self,
        snap: &DisplayTopologySnapshot,
        ccd: Option<&CcdActiveTopologySnapshot>,
        keep: &[String],
    ) -> Result<(), InfraError> {
        restore_host_topology_with_ccd(snap, ccd, keep)
    }
    fn blank_physical_displays_for_privacy(
        &self,
        vdev: &str,
        vw: u32,
        keep: &[String],
    ) -> Result<(), InfraError> {
        blank_physical_displays_keep_virtual_ccd(vdev, vw, keep)
    }
    fn create_virtual_display(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        let mode = if spec.make_primary || spec.mode == VirtualDisplayMode::SuperScreenExclusive {
            VirtualDisplayMountMode::SuperScreenExclusive
        } else {
            VirtualDisplayMountMode::Extended
        };
        self.create_virtual_display_in_slot(spec.slot, spec, mode, &[])
            .map(|(h, _)| h)
    }
    fn create_virtual_display_in_slot(
        &self,
        slot: u8,
        spec: VirtualDisplaySpec,
        mode: VirtualDisplayMountMode,
        claimed_devices: &[String],
    ) -> Result<(VirtualDisplayHandle, Option<PluggedIddSlot>), InfraError> {
        let (w, h, hz) = (spec.width, spec.height, spec.refresh_hz);
        let domain_mode = if mode == VirtualDisplayMountMode::SuperScreenExclusive {
            VirtualDisplayMode::SuperScreenExclusive
        } else {
            VirtualDisplayMode::Extend
        };
        let is_unclaimed = |dev: &str| !claimed_devices.iter().any(|c| c.eq_ignore_ascii_case(dev));
        let try_activate = |a: &DisplayAdapterInfo, snap: &DisplayTopologySnapshot| {
            activate_windows_virtual_adapter(a, snap, w, h, hz, mode)
        };
        let preferred_driver = self.idd_controller.preferred_driver();
        if should_try_preattached_preferred_first(preferred_driver.as_deref())
            && let Some(pref) = preferred_driver.as_deref()
            && let Ok(adapters) = self.enumerate_adapters()
        {
            let matching: Vec<_> = rank_usable_virtual_adapters_with_preference(
                &adapters,
                is_windows_virtual_adapter_usable,
                Some(pref),
            )
            .into_iter()
            .filter(|(_, item)| {
                item.detected_virtual_driver
                    .is_some_and(|k| k.matches_selector(pref))
                    && is_unclaimed(&item.device_name)
            })
            .collect();
            if !matching.is_empty()
                && let Ok(snapshot) = self.capture_topology_snapshot()
            {
                for (idx, adapter) in matching {
                    if try_activate(&adapter, &snapshot).is_ok() {
                        let id = u16::try_from(idx.saturating_add(1)).unwrap_or(1);
                        return Ok((
                            make_slot_handle(id, slot, domain_mode, &adapter.device_name),
                            None,
                        ));
                    }
                }
            }
        }

        let (protocol, driver_index, plugged_outcome) = match self
            .idd_controller
            .plug_in_slot_with_outcome(slot, w, h, hz, mode)
        {
            Ok(done) => done,
            Err(diag) => {
                if should_fallback_after_plug_diagnostic(diag.kind) {
                    return plug_in_fallback_or_error(
                        self,
                        slot,
                        spec,
                        mode,
                        claimed_devices,
                        preferred_driver,
                        Some(diag),
                    );
                }
                return Err(diag.into_infra_error());
            }
        };
        if let Some(outcome) = plugged_outcome
            && let Some(activated_device) = outcome.activated_device
        {
            let record = self.idd_controller.finish_plug(
                slot,
                protocol,
                driver_index,
                mode,
                Ok(activated_device),
            )?;
            return Ok((idd_slot_handle(&record), Some(record)));
        }
        let activated = wait_for_plugged_virtual_adapter(
            claimed_devices,
            Some(protocol.stable_id()),
            IDD_ARRIVAL_TIMEOUT,
        )
        .and_then(|adapter| {
            try_activate(&adapter, &self.capture_topology_snapshot()?)?;
            Ok(adapter.device_name)
        });
        let record =
            self.idd_controller
                .finish_plug(slot, protocol, driver_index, mode, activated)?;
        Ok((idd_slot_handle(&record), Some(record)))
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        let device_name = device_name_from_token(&handle.token);
        let untracked_protocol = if slot_from_token(&handle.token).is_none() {
            device_name.and_then(|dev| self.resolve_untracked_driver_protocol(dev))
        } else {
            None
        };
        execute_windows_virtual_display_destroy(
            handle,
            untracked_protocol,
            &self.idd_controller,
            detach_windows_virtual_adapter,
        )
    }
    fn unplug_persisted_idd_slots(&self, slots: &[PluggedIddSlot]) -> Result<(), InfraError> {
        self.idd_controller.unplug_persisted_slots(slots)
    }
    fn release_protected_idd_slot(&self, record: &PluggedIddSlot) -> Result<(), InfraError> {
        self.idd_controller.release_protected_mtt(record)
    }
    fn topology_reports_virtual_displays(&self) -> bool {
        true
    }
    fn set_preferred_driver(&self, preferred: Option<String>) {
        self.idd_controller.set_preferred_driver(preferred);
    }
    fn preferred_driver(&self) -> Option<String> {
        self.idd_controller.preferred_driver()
    }
    fn mtt_reclamation_busy(&self) -> Result<bool, InfraError> {
        self.idd_controller.mtt_other_process_active()
    }
    fn recover_pending_mtt_transaction(&self) -> Result<bool, InfraError> {
        self.idd_controller.recover_pending_mtt_transaction()
    }
    fn reset_idle_managed_mtt(&self) -> Result<(), InfraError> {
        self.idd_controller.reset_idle_managed_mtt()
    }
    fn take_device_rebindings(&self) -> Result<Vec<(String, String)>, InfraError> {
        self.idd_controller.take_device_rebindings()
    }
}

pub fn execute_windows_virtual_display_destroy<F>(
    handle: &VirtualDisplayHandle,
    untracked_protocol: Option<(IddDriverProtocol, usize)>,
    idd_controller: &IddDriverController,
    detach_adapter: F,
) -> Result<(), InfraError>
where
    F: FnOnce(&str) -> Result<(), InfraError>,
{
    let device_name =
        device_name_from_token(&handle.token).ok_or_else(|| InfraError::VirtualDisplay {
            reason:
                "Cannot determine which display to remove. Refresh the display list and try again"
                    .to_owned(),
        })?;
    let slot = slot_from_token(&handle.token);
    let (bindings, _) = idd_controller.active_slots_and_heartbeat()?;
    if bindings.iter().any(|entry| {
        !entry.device_name.is_empty()
            && (Some(entry.slot) == slot) != entry.device_name.eq_ignore_ascii_case(device_name)
    }) {
        return Err(InfraError::VirtualDisplay {
            reason: "The virtual display has changed. Refresh the display list and try again"
                .to_owned(),
        });
    }
    let pool_owns_ccd_detach = idd_controller.mtt_pool_owns_ccd_detach(slot, device_name)?;
    let untracked_mtt_pool_owns = slot.is_none()
        && untracked_protocol.is_some_and(|(protocol, other_same_protocol_adapters)| {
            protocol == IddDriverProtocol::MttVdd && other_same_protocol_adapters == 0
        });
    let pool_handles_ccd = pool_owns_ccd_detach || untracked_mtt_pool_owns;
    if !pool_handles_ccd {
        detach_adapter(device_name)?;
    }
    let result = if let Some(slot) = slot {
        idd_controller.unplug_slot_if(slot, |entry| bindings.contains(entry))
    } else if let Some((protocol, other_same_protocol_adapters)) = untracked_protocol {
        if untracked_mtt_pool_owns {
            idd_controller.unplug_untracked_protocol_with_device(
                protocol,
                other_same_protocol_adapters,
                Some(device_name),
            )
        } else {
            idd_controller.unplug_untracked_protocol(protocol, other_same_protocol_adapters)
        }
    } else {
        Ok(())
    };
    match result {
        Ok(()) => Ok(()),
        Err(InfraError::WouldBlackout { reason }) => Err(InfraError::WouldBlackout { reason }),
        Err(err @ (InfraError::Conflict { .. } | InfraError::PermissionDenied { .. }))
            if pool_handles_ccd =>
        {
            Err(err)
        }
        Err(driver_err) => {
            let reason = if pool_handles_ccd {
                format!(
                    "Cannot remove the virtual display safely. Try again later or restart the system service (details: {driver_err})"
                )
            } else {
                format!(
                    "The display path was detached, but updating the virtual display driver failed. Restart the system service and try again (details: {driver_err})"
                )
            };
            Err(InfraError::VirtualDisplay { reason })
        }
    }
}

fn plug_in_fallback_or_error(
    backend: &WindowsDisplayBackend,
    slot: u8,
    spec: VirtualDisplaySpec,
    mode: VirtualDisplayMountMode,
    claimed_devices: &[String],
    preferred_driver: Option<String>,
    plugged_diag: Option<VirtualDisplayDiagnostic>,
) -> Result<(VirtualDisplayHandle, Option<PluggedIddSlot>), InfraError> {
    let domain_mode = if mode == VirtualDisplayMountMode::SuperScreenExclusive {
        VirtualDisplayMode::SuperScreenExclusive
    } else {
        VirtualDisplayMode::Extend
    };
    let is_unclaimed = |dev: &str| !claimed_devices.iter().any(|c| c.eq_ignore_ascii_case(dev));
    let try_activate = |a: &DisplayAdapterInfo, snap: &DisplayTopologySnapshot| {
        activate_windows_virtual_adapter(a, snap, spec.width, spec.height, spec.refresh_hz, mode)
    };
    let adapters = backend.enumerate_adapters()?;
    let usable: Vec<_> = rank_usable_virtual_adapters_with_preference(
        &adapters,
        is_windows_virtual_adapter_usable,
        preferred_driver.as_deref(),
    )
    .into_iter()
    .filter(|(_, item)| is_unclaimed(&item.device_name))
    .collect();
    if usable.is_empty() {
        if let Some(diag) = plugged_diag {
            return Err(diag.into_infra_error());
        }
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "No usable signed IddCx driver found ({}x{}@{}Hz)",
                spec.width, spec.height, spec.refresh_hz
            ),
        });
    }

    let snapshot = backend.capture_topology_snapshot()?;
    let mut errors = Vec::new();
    for (idx, adapter) in usable {
        match try_activate(&adapter, &snapshot) {
            Ok(()) => {
                let id = u16::try_from(idx.saturating_add(1)).unwrap_or(1);
                return Ok((
                    make_slot_handle(id, slot, domain_mode, &adapter.device_name),
                    None,
                ));
            }
            Err(err) => errors.push(format!("{}: {err}", adapter.device_name)),
        }
    }
    Err(InfraError::VirtualDisplay {
        reason: format!(
            "Cannot enable the virtual display. Check the virtual display driver state and try again (details: {})",
            errors.join("; ")
        ),
    })
}

pub fn should_try_preattached_preferred_first(preferred: Option<&str>) -> bool {
    let Some(sel) = preferred
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
    else {
        return false;
    };
    IddDriverProtocol::from_selector(sel).is_none()
}

pub type OsProbeOnlyDisplayBackend = WindowsDisplayBackend;
