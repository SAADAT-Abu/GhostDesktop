//! @author kongweiguang

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::{Deserialize, Serialize};

#[path = "win_idd_counts.rs"]
mod counts;

pub use crate::platform::win_idd_ioctl::{
    WindowsIddDriverTransport, encode_amyuni_plug_packet, encode_parsec_remove_buffer,
};
use crate::{
    error::InfraError,
    platform::win_idd_mtt::{HardwareEncodeGpuBinding, MttVddOpError},
};

pub const MAX_EXTENDED_VIRTUAL_DISPLAYS: usize = 3;
pub const MAX_TOTAL_ACTIVE_DISPLAYS: usize = 5;
pub const AMYUNI_USBMMIDD_GUID_U128: u128 = 0xb5ffd75f_da40_4353_8ff8_b6daf6f1d8ca;
pub const AMYUNI_IOCTL_PLUG: u32 = 0x0023_4004;
pub const SUDO_VDA_INTERFACE_GUID_U128: u128 = 0xe5bcc234_1e0c_418a_a0d4_ef8b7501414d;
pub const PARSEC_VDD_ADAPTER_GUID_U128: u128 = 0x00b41627_04c4_429e_a26e_0265cf50c8fa;
pub const PARSEC_VDD_IOCTL_ADD: u32 = 0x0022_e004;
pub const PARSEC_VDD_IOCTL_REMOVE: u32 = 0x0022_a008;
pub const PARSEC_VDD_IOCTL_UPDATE: u32 = 0x0022_a00c;
pub const PARSEC_VDD_IOCTL_VERSION: u32 = 0x0022_e010;
pub const PARSEC_KEEPALIVE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VirtualDisplayMountMode {
    #[default]
    Extended,
    HeadlessPrimary,
    SuperScreenExclusive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum IddDriverProtocol {
    MttVdd,
    ParsecVdd,
    AmyuniUsbmmiddV2,
    PreAttachedIdd,
}

impl IddDriverProtocol {
    pub const fn stable_id(self) -> &'static str {
        match self {
            Self::MttVdd => "mtt_vdd",
            Self::ParsecVdd => "parsec_vdd",
            Self::AmyuniUsbmmiddV2 => "amyuni_usbmmidd_v2",
            Self::PreAttachedIdd => "pre_attached_idd",
        }
    }

    pub fn from_selector(selector: &str) -> Option<Self> {
        let lower = selector.trim().to_ascii_lowercase();
        if lower.is_empty() || lower == "auto" {
            return None;
        }
        if lower == "mtt_vdd"
            || lower.contains("mttvdd")
            || lower.contains("iddsample")
            || lower.contains("mikethetech")
        {
            return Some(Self::MttVdd);
        }
        if lower == "parsec_vdd" || lower.contains("parsec") {
            return Some(Self::ParsecVdd);
        }
        if lower == "amyuni_usbmmidd_v2" || lower.contains("amyuni") || lower.contains("usbmmidd") {
            return Some(Self::AmyuniUsbmmiddV2);
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VirtualDisplayDiagKind {
    ElevationRequired,
    DriverNotInstalled,
    SlotLimitExceeded,
    DriverHandshakeTimeout,
    DisplayModeRejected,
    DriverBusy,
    WouldBlackout,
    DriverFailed,
}

pub const fn should_fallback_after_plug_diagnostic(kind: VirtualDisplayDiagKind) -> bool {
    matches!(kind, VirtualDisplayDiagKind::DriverNotInstalled)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VirtualDisplayDiagnostic {
    pub kind: VirtualDisplayDiagKind,
    pub message: String,
    pub user_action_hint: String,
}

impl VirtualDisplayDiagnostic {
    pub fn into_infra_error(self) -> InfraError {
        let full = format!(
            "{} (suggested action: {})",
            self.message, self.user_action_hint
        );
        match self.kind {
            VirtualDisplayDiagKind::ElevationRequired => InfraError::PermissionDenied {
                action: "virtual_display_idd",
                reason: full,
            },
            VirtualDisplayDiagKind::SlotLimitExceeded => {
                InfraError::invalid_input("virtual_display.slot", full)
            }
            VirtualDisplayDiagKind::DriverBusy => InfraError::Conflict { reason: full },
            VirtualDisplayDiagKind::WouldBlackout => InfraError::WouldBlackout { reason: full },
            VirtualDisplayDiagKind::DriverFailed => InfraError::VirtualDisplay { reason: full },
            _ => InfraError::VirtualDisplay { reason: full },
        }
    }
}

pub fn validate_virtual_slot_quota(
    slot: u8,
    current_virtual_count: usize,
    active_physical_count: usize,
    mode: VirtualDisplayMountMode,
) -> Result<(), VirtualDisplayDiagnostic> {
    if usize::from(slot) >= MAX_EXTENDED_VIRTUAL_DISPLAYS {
        return Err(VirtualDisplayDiagnostic {
            kind: VirtualDisplayDiagKind::SlotLimitExceeded,
            message: format!(
                "Virtual display slot number {slot} is out of the allowed range (at most {MAX_EXTENDED_VIRTUAL_DISPLAYS} virtual displays can be mounted)"
            ),
            user_action_hint:
                "Reuse an idle slot or unplug extended virtual displays you no longer use first"
                    .to_owned(),
        });
    }
    if mode == VirtualDisplayMountMode::Extended {
        if current_virtual_count >= MAX_EXTENDED_VIRTUAL_DISPLAYS {
            return Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::SlotLimitExceeded,
                message: format!(
                    "{current_virtual_count} extended virtual displays are mounted, reaching the limit of {MAX_EXTENDED_VIRTUAL_DISPLAYS}"
                ),
                user_action_hint:
                    "Close an existing extended virtual display before adding a new one".to_owned(),
            });
        }
        if active_physical_count.saturating_add(current_virtual_count) >= MAX_TOTAL_ACTIVE_DISPLAYS
        {
            return Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::SlotLimitExceeded,
                message: format!(
                    "Physical displays ({active_physical_count}) and virtual displays ({current_virtual_count}) have reached the total limit of {MAX_TOTAL_ACTIVE_DISPLAYS}"
                ),
                user_action_hint:
                    "Switch to dedicated super display mode or remove extra extended displays"
                        .to_owned(),
            });
        }
    }
    Ok(())
}

pub trait IddDriverTransport: Send + Sync {
    fn mtt_attach_display(
        &self,
        slot: u8,
        count: u8,
        gpu: Option<&HardwareEncodeGpuBinding>,
        requested_mode: Option<(u32, u32, u16)>,
        mode: VirtualDisplayMountMode,
        tracked_outputs: &[String],
    ) -> Result<crate::platform::mtt_vdd_pool::MttVddCountOutcome, MttVddOpError>;

    fn mtt_release_display(
        &self,
        remaining_count: u8,
        gpu: Option<&HardwareEncodeGpuBinding>,
        tracked_outputs: &[String],
        target_device: Option<&str>,
    ) -> Result<crate::platform::mtt_vdd_pool::MttVddCountOutcome, MttVddOpError>;

    fn take_mtt_rebindings(&self) -> Result<Vec<(String, String)>, MttVddOpError> {
        Ok(Vec::new())
    }

    fn mtt_reclaim_idle(
        &self,
    ) -> Result<crate::platform::mtt_vdd_pool::MttVddIdleOutcome, MttVddOpError> {
        Ok(crate::platform::mtt_vdd_pool::MttVddIdleOutcome::AlreadyIdle)
    }

    fn mtt_other_process_active(&self) -> Result<bool, MttVddOpError> {
        Ok(false)
    }

    fn mtt_recover_pending(&self) -> Result<bool, MttVddOpError> {
        Ok(false)
    }

    fn probe_encode_gpu(&self) -> Option<HardwareEncodeGpuBinding>;

    fn parsec_add_display(&self) -> Result<u16, VirtualDisplayDiagnostic>;

    fn parsec_remove_display(&self, driver_index: u16) -> Result<(), VirtualDisplayDiagnostic>;

    fn parsec_ping_keepalive(&self) -> Result<(), VirtualDisplayDiagnostic>;

    fn amyuni_set_slot(&self, slot: u8, plug_in: bool) -> Result<(), VirtualDisplayDiagnostic>;
}

struct ParsecKeepaliveHandle {
    stop_pair: Arc<(Mutex<bool>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl ParsecKeepaliveHandle {
    fn spawn(transport: Arc<dyn IddDriverTransport>) -> Result<Self, InfraError> {
        let stop_pair = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_pair = Arc::clone(&stop_pair);
        let join = thread::Builder::new()
            .name("ghostdesk-parsec-vdd-keepalive".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*worker_pair;
                let _ = transport.parsec_ping_keepalive();
                loop {
                    let Ok(guard) = lock.lock() else { break };
                    if *guard {
                        break;
                    }
                    match cvar.wait_timeout(guard, PARSEC_KEEPALIVE_INTERVAL) {
                        Ok((g, _)) if *g => break,
                        Ok((g, _)) => {
                            drop(g);
                            let _ = transport.parsec_ping_keepalive();
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|err| InfraError::VirtualDisplay {
                reason: format!(
                    "Failed to start the Parsec VDD 100ms keep-alive heartbeat thread: {err}"
                ),
            })?;
        Ok(Self {
            stop_pair,
            join: Some(join),
        })
    }

    fn stop(&mut self) {
        let (lock, cvar) = &*self.stop_pair;
        if let Ok(mut stop) = lock.lock() {
            *stop = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ParsecKeepaliveHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PluggedIddSlot {
    pub slot: u8,
    pub protocol: IddDriverProtocol,
    pub driver_index: u16,
    pub device_name: String,
    pub mode: VirtualDisplayMountMode,
}

fn merge_rebinding_pair(list: &mut Vec<(String, String)>, old: &str, new: &str) {
    if old.eq_ignore_ascii_case(new) {
        return;
    }
    for (_, target) in list.iter_mut() {
        if target.eq_ignore_ascii_case(old) {
            *target = new.to_owned();
        }
    }
    if let Some((_, target)) = list
        .iter_mut()
        .find(|(source, _)| source.eq_ignore_ascii_case(old))
    {
        *target = new.to_owned();
    } else {
        list.push((old.to_owned(), new.to_owned()));
    }
    list.retain(|(source, target)| !source.eq_ignore_ascii_case(target));
}

fn merge_rebinding_pairs(
    list: &mut Vec<(String, String)>,
    pairs: impl IntoIterator<Item = (String, String)>,
) {
    for (old, new) in pairs {
        merge_rebinding_pair(list, &old, &new);
    }
}

fn apply_device_rebindings(inner: &mut ControllerInner, rebindings: &[(String, String)]) {
    if rebindings.is_empty() {
        return;
    }
    for (old, new) in rebindings {
        if old.eq_ignore_ascii_case(new) {
            continue;
        }
        for entry in inner
            .active_slots
            .iter_mut()
            .chain(inner.protected_mtt.iter_mut())
        {
            if entry.protocol == IddDriverProtocol::MttVdd
                && !entry.device_name.is_empty()
                && entry.device_name.eq_ignore_ascii_case(old)
            {
                entry.device_name = new.clone();
            }
        }
        if let Some(covered) = inner.mtt_zero_covered.as_mut() {
            for entry in covered.iter_mut() {
                if entry.protocol == IddDriverProtocol::MttVdd
                    && entry.device_name.eq_ignore_ascii_case(old)
                {
                    entry.device_name = new.clone();
                }
            }
        }
        merge_rebinding_pair(&mut inner.device_rebindings, old, new);
    }
}

pub struct IddDriverController {
    transport: Arc<dyn IddDriverTransport>,
    state: Mutex<ControllerInner>,
    mutation_gate: Mutex<()>,
}

#[derive(Default)]
struct ControllerInner {
    active_slots: Vec<PluggedIddSlot>,
    protected_mtt: Vec<PluggedIddSlot>,
    mtt_inventory: counts::MttInventory,
    mtt_live_protected: Vec<u8>,
    mtt_zero_covered: Option<Vec<PluggedIddSlot>>,
    device_rebindings: Vec<(String, String)>,
    parsec_keepalive: Option<ParsecKeepaliveHandle>,
    preferred_driver: Option<String>,
}

impl Default for IddDriverController {
    fn default() -> Self {
        Self::system()
    }
}

impl IddDriverController {
    pub fn system() -> Self {
        Self::with_transport(Arc::new(WindowsIddDriverTransport::new()))
    }

    pub fn with_transport(transport: Arc<dyn IddDriverTransport>) -> Self {
        Self {
            transport,
            state: Mutex::new(ControllerInner::default()),
            mutation_gate: Mutex::new(()),
        }
    }

    pub fn set_preferred_driver(&self, preferred: Option<String>) {
        let normalized = preferred
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));
        if let Ok(mut guard) = self.state.lock() {
            guard.preferred_driver = normalized;
        }
    }

    pub fn preferred_driver(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.preferred_driver.clone())
    }

    fn lock_state_diag(&self) -> Result<MutexGuard<'_, ControllerInner>, VirtualDisplayDiagnostic> {
        self.state.lock().map_err(|_| VirtualDisplayDiagnostic {
            kind: VirtualDisplayDiagKind::DriverFailed,
            message: "The IddCx driver controller state lock is poisoned".to_owned(),
            user_action_hint: "Restart the host service and try again".to_owned(),
        })
    }

    fn lock_mutation_gate(&self) -> Result<MutexGuard<'_, ()>, VirtualDisplayDiagnostic> {
        self.mutation_gate
            .lock()
            .map_err(|_| VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverFailed,
                message: "The IddCx driver controller operation lock is poisoned".to_owned(),
                user_action_hint: "Restart the host service and try again".to_owned(),
            })
    }

    pub fn take_device_rebindings(&self) -> Result<Vec<(String, String)>, InfraError> {
        self.state
            .lock()
            .map(|mut guard| std::mem::take(&mut guard.device_rebindings))
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })
    }

    pub fn mtt_pool_owns_ccd_detach(
        &self,
        slot: Option<u8>,
        device_name: &str,
    ) -> Result<bool, InfraError> {
        let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
        })?;
        Ok(guard
            .active_slots
            .iter()
            .chain(guard.protected_mtt.iter())
            .any(|entry| {
                entry.protocol == IddDriverProtocol::MttVdd
                    && (entry.device_name.is_empty()
                        || entry.device_name.eq_ignore_ascii_case(device_name))
                    && slot.is_none_or(|slot| entry.slot == slot)
            }))
    }

    fn mtt_error_diag(err: MttVddOpError) -> VirtualDisplayDiagnostic {
        match err {
            MttVddOpError::ElevationRequired(reason) => VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::ElevationRequired,
                message: reason,
                user_action_hint: "Run elevated as administrator or start the GhostDesk Windows system service".to_owned(),
            },
            MttVddOpError::Busy(reason) => VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverBusy,
                message: reason,
                user_action_hint: "Another process is using the virtual display. Try again later".to_owned(),
            },
            MttVddOpError::WouldBlackout(reason) => VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::WouldBlackout,
                message: reason,
                user_action_hint: "This is the only active display; it was kept to prevent a black screen".to_owned(),
            },
            MttVddOpError::Timeout(reason) => VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverHandshakeTimeout,
                message: reason,
                user_action_hint: "Check the MttVDD device state and try again".to_owned(),
            },
            MttVddOpError::RollbackPending(reason) => VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverFailed,
                message: reason,
                user_action_hint: "Restart the GhostDesk service and try again".to_owned(),
            },
            MttVddOpError::PipeUnavailable(reason) => VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverNotInstalled,
                message: reason,
                user_action_hint: "Install the WHQL-signed open-source Virtual-Display-Driver (MttVDD) and try again"
                    .to_owned(),
            },
            MttVddOpError::PnpFailed(reason) | MttVddOpError::IoFailure(reason) => {
                VirtualDisplayDiagnostic {
                    kind: VirtualDisplayDiagKind::DriverFailed,
                    message: reason,
                    user_action_hint: "Check the WHQL-signed MttVDD driver and config directory permissions".to_owned(),
                }
            }
        }
    }

    pub fn plug_in_slot(
        &self,
        slot: u8,
        width: u32,
        height: u32,
        refresh_hz: u16,
        mode: VirtualDisplayMountMode,
    ) -> Result<(IddDriverProtocol, u16), VirtualDisplayDiagnostic> {
        self.plug_in_slot_with_outcome(slot, width, height, refresh_hz, mode)
            .map(|(protocol, index, _)| (protocol, index))
    }

    pub fn plug_in_slot_with_outcome(
        &self,
        slot: u8,
        width: u32,
        height: u32,
        refresh_hz: u16,
        mode: VirtualDisplayMountMode,
    ) -> Result<
        (
            IddDriverProtocol,
            u16,
            Option<crate::platform::mtt_vdd_pool::MttVddCountOutcome>,
        ),
        VirtualDisplayDiagnostic,
    > {
        let encode_gpu = self.transport.probe_encode_gpu();
        let _gate = self.lock_mutation_gate()?;
        let protocol_order = {
            let guard = self.lock_state_diag()?;
            if let Some(existing) = guard.active_slots.iter().find(|item| item.slot == slot) {
                return Ok((existing.protocol, existing.driver_index, None));
            }
            if guard.protected_mtt.iter().any(|entry| entry.slot == slot) {
                return Err(counts::unsafe_count());
            }
            let mut order = vec![
                IddDriverProtocol::MttVdd,
                IddDriverProtocol::ParsecVdd,
                IddDriverProtocol::AmyuniUsbmmiddV2,
            ];
            if let Some(preferred) = guard
                .preferred_driver
                .as_deref()
                .and_then(IddDriverProtocol::from_selector)
                && let Some(pos) = order.iter().position(|p| *p == preferred)
            {
                let chosen = order.remove(pos);
                order.insert(0, chosen);
            }
            order
        };
        let mut elevation_denied: Option<String> = None;
        let mut mtt_unavailable: Option<String> = None;

        for protocol in protocol_order {
            match protocol {
                IddDriverProtocol::MttVdd => {
                    let (target_mtt_count, tracked_outputs) = {
                        let guard = self.lock_state_diag()?;
                        (guard.mtt_count_after(None), guard.tracked_mtt_outputs(None))
                    };
                    let Some(target_mtt_count) = target_mtt_count else {
                        continue;
                    };
                    match self.transport.mtt_attach_display(
                        slot,
                        target_mtt_count,
                        encode_gpu.as_ref(),
                        Some((width, height, refresh_hz)),
                        mode,
                        &tracked_outputs,
                    ) {
                        Ok(outcome) => {
                            let mut rebindings = self
                                .transport
                                .take_mtt_rebindings()
                                .map_err(Self::mtt_error_diag)?;
                            merge_rebinding_pairs(&mut rebindings, outcome.rebound.clone());
                            let idx = u16::from(slot);
                            let mut guard = self.lock_state_diag()?;
                            apply_device_rebindings(&mut guard, &rebindings);
                            guard.mtt_zero_covered = None;
                            guard.active_slots.push(PluggedIddSlot {
                                slot,
                                protocol: IddDriverProtocol::MttVdd,
                                driver_index: idx,
                                device_name: String::new(),
                                mode,
                            });
                            return Ok((IddDriverProtocol::MttVdd, idx, Some(outcome)));
                        }
                        Err(MttVddOpError::PipeUnavailable(reason)) => {
                            mtt_unavailable.get_or_insert(reason);
                        }
                        Err(err) => {
                            return Err(Self::mtt_error_diag(err));
                        }
                    }
                }
                IddDriverProtocol::ParsecVdd => match self.transport.parsec_add_display() {
                    Ok(driver_index) => {
                        let need_heartbeat = self.lock_state_diag()?.parsec_keepalive.is_none();
                        let spawned = if need_heartbeat {
                            match ParsecKeepaliveHandle::spawn(Arc::clone(&self.transport)) {
                                Ok(hb) => Some(hb),
                                Err(err) => {
                                    let remove = self
                                        .transport
                                        .parsec_remove_display(driver_index)
                                        .err()
                                        .map(|remove_err| {
                                            format!(
                                                "; rollback removal failed: {}",
                                                remove_err.message
                                            )
                                        })
                                        .unwrap_or_default();
                                    return Err(VirtualDisplayDiagnostic {
                                        kind: VirtualDisplayDiagKind::DriverHandshakeTimeout,
                                        message: format!(
                                            "Failed to start the Parsec VDD 100ms keep-alive thread: {err}{remove}"
                                        ),
                                        user_action_hint:
                                            "Check the system thread resources or switch to the WHQL MttVDD driver".to_owned(),
                                    });
                                }
                            }
                        } else {
                            None
                        };
                        let mut guard = self.lock_state_diag()?;
                        if let Some(hb) = spawned {
                            guard.parsec_keepalive = Some(hb);
                        }
                        guard.active_slots.push(PluggedIddSlot {
                            slot,
                            protocol: IddDriverProtocol::ParsecVdd,
                            driver_index,
                            device_name: String::new(),
                            mode,
                        });
                        return Ok((IddDriverProtocol::ParsecVdd, driver_index, None));
                    }
                    Err(diag) if diag.kind == VirtualDisplayDiagKind::ElevationRequired => {
                        elevation_denied.get_or_insert(diag.message);
                    }
                    Err(_) => {}
                },
                IddDriverProtocol::AmyuniUsbmmiddV2 => {
                    match self.transport.amyuni_set_slot(slot, true) {
                        Ok(()) => {
                            let idx = u16::from(slot);
                            let mut guard = self.lock_state_diag()?;
                            guard.active_slots.push(PluggedIddSlot {
                                slot,
                                protocol: IddDriverProtocol::AmyuniUsbmmiddV2,
                                driver_index: idx,
                                device_name: String::new(),
                                mode,
                            });
                            return Ok((IddDriverProtocol::AmyuniUsbmmiddV2, idx, None));
                        }
                        Err(diag) if diag.kind == VirtualDisplayDiagKind::ElevationRequired => {
                            elevation_denied.get_or_insert(diag.message);
                        }
                        Err(_) => {}
                    }
                }
                IddDriverProtocol::PreAttachedIdd => {}
            }
        }

        if self.lock_state_diag()?.mtt_count_after(None).is_none() {
            return Err(counts::unsafe_count());
        }
        if let Some(reason) = elevation_denied {
            return Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::ElevationRequired,
                message: reason,
                user_action_hint:
                    "Run elevated as administrator or start the GhostDesk Windows system service"
                        .to_owned(),
            });
        }
        if let Some(reason) = mtt_unavailable {
            return Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverNotInstalled,
                message: reason,
                user_action_hint: "Install the WHQL-signed open-source Virtual-Display-Driver (MttVDD) and try again"
                    .to_owned(),
            });
        }
        Err(VirtualDisplayDiagnostic {
            kind: VirtualDisplayDiagKind::DriverNotInstalled,
            message: "No signed IddCx virtual display driver that can handshake was detected (MttVDD / Parsec VDD / Amyuni)"
                .to_owned(),
            user_action_hint: "Install the WHQL-signed open-source Virtual-Display-Driver (MttVDD) and try again"
                .to_owned(),
        })
    }

    pub fn finish_plug(
        &self,
        slot: u8,
        protocol: IddDriverProtocol,
        driver_index: u16,
        mode: VirtualDisplayMountMode,
        activated: Result<String, InfraError>,
    ) -> Result<PluggedIddSlot, InfraError> {
        let pending = |entry: &PluggedIddSlot| {
            entry.protocol == protocol
                && entry.driver_index == driver_index
                && entry.mode == mode
                && entry.device_name.is_empty()
        };
        let name = match activated {
            Ok(name) => name,
            Err(error) => {
                self.unplug_slot_if(slot, pending).map_err(|rollback| {
                    InfraError::VirtualDisplay {
                        reason: format!(
                            "{error}, rolling back the virtual display failed: {rollback}"
                        ),
                    }
                })?;
                return Err(error);
            }
        };
        let mut state = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
        })?;
        let entry = state
            .active_slots
            .iter_mut()
            .find(|entry| entry.slot == slot && pending(entry))
            .ok_or_else(|| InfraError::Conflict {
                reason: "The virtual display binding has changed. Refresh and try again".to_owned(),
            })?;
        entry.device_name = name;
        Ok(entry.clone())
    }

    pub fn unplug_slot(&self, slot: u8) -> Result<(), InfraError> {
        self.unplug_slot_if(slot, |_| true)
    }

    pub fn release_protected_mtt(&self, record: &PluggedIddSlot) -> Result<(), InfraError> {
        if record.protocol != IddDriverProtocol::MttVdd {
            return Ok(());
        }
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        let (remaining, tracked_outputs) = {
            let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })?;
            if guard
                .active_slots
                .iter()
                .any(|entry| entry.slot == record.slot)
            {
                return Ok(());
            }
            if !guard
                .protected_mtt
                .iter()
                .any(|entry| counts::same_mtt(entry, record))
            {
                return Ok(());
            }
            if guard.mtt_inventory == counts::MttInventory::Unidentified {
                return Err(counts::unsafe_count().into_infra_error());
            }
            let was_live = guard.mtt_live_protected.contains(&record.slot);
            let owned = guard
                .active_slots
                .iter()
                .filter(|entry| entry.protocol == IddDriverProtocol::MttVdd)
                .count();
            let live_after = guard
                .mtt_live_protected
                .len()
                .saturating_sub(usize::from(was_live));
            let remaining = live_after + owned;
            if remaining > MAX_EXTENDED_VIRTUAL_DISPLAYS {
                return Err(counts::unsafe_count().into_infra_error());
            }
            (
                remaining as u8,
                guard.tracked_mtt_outputs(Some(record.slot)),
            )
        };
        let rebindings = self.unplug_driver_entry(
            record,
            remaining,
            &tracked_outputs,
            Some(record.device_name.as_str()),
        )?;
        let mut guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
        })?;
        if let Some(pos) = guard
            .protected_mtt
            .iter()
            .position(|entry| counts::same_mtt(entry, record))
        {
            guard.protected_mtt.remove(pos);
        }
        apply_device_rebindings(&mut guard, &rebindings);
        guard.mtt_live_protected.retain(|slot| *slot != record.slot);
        guard.mtt_zero_covered = if remaining == 0 {
            Some(guard.protected_mtt.clone())
        } else {
            None
        };
        Ok(())
    }

    pub(super) fn unplug_slot_if(
        &self,
        slot: u8,
        still_bound: impl FnOnce(&PluggedIddSlot) -> bool,
    ) -> Result<(), InfraError> {
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        let (entry, remaining_mtt, tracked_outputs) = {
            let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })?;
            let Some(entry) = guard.active_slots.iter().find(|item| item.slot == slot) else {
                return Ok(());
            };
            if !still_bound(entry) {
                return Err(InfraError::VirtualDisplay {
                    reason: "The virtual display slot was rebound; the new device was kept. Refresh the display list".to_owned(),
                });
            }
            let is_mtt = entry.protocol == IddDriverProtocol::MttVdd;
            let remaining_mtt = if is_mtt {
                guard
                    .mtt_count_after(Some(slot))
                    .ok_or_else(|| counts::unsafe_count().into_infra_error())?
            } else {
                0
            };
            let tracked = if is_mtt {
                guard.tracked_mtt_outputs(Some(slot))
            } else {
                Vec::new()
            };
            (entry.clone(), remaining_mtt, tracked)
        };
        let target_device = (entry.protocol == IddDriverProtocol::MttVdd
            && !entry.device_name.trim().is_empty())
        .then_some(entry.device_name.as_str());
        let rebindings =
            self.unplug_driver_entry(&entry, remaining_mtt, &tracked_outputs, target_device)?;
        let heartbeat_to_stop = {
            let mut guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })?;
            let Some(pos) = guard.active_slots.iter().position(|item| item.slot == slot) else {
                return Err(InfraError::Conflict {
                    reason: "The virtual display slot was removed during the driver transaction. Refresh the display list".to_owned(),
                });
            };
            guard.active_slots.remove(pos);
            apply_device_rebindings(&mut guard, &rebindings);
            if entry.protocol == IddDriverProtocol::MttVdd && remaining_mtt == 0 {
                guard.mtt_zero_covered = Some(guard.protected_mtt.clone());
            }
            let has_remaining_parsec = guard
                .active_slots
                .iter()
                .any(|s| s.protocol == IddDriverProtocol::ParsecVdd);
            if !has_remaining_parsec {
                guard.parsec_keepalive.take()
            } else {
                None
            }
        };
        drop(heartbeat_to_stop);
        Ok(())
    }

    pub fn unplug_persisted_slots(&self, slots: &[PluggedIddSlot]) -> Result<(), InfraError> {
        if slots.is_empty() {
            return Ok(());
        }
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        {
            let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })?;
            if !guard.active_slots.is_empty() {
                return Err(InfraError::VirtualDisplay {
                    reason: "Managed virtual displays still exist; batch cleanup was paused. Try again after releasing them".to_owned(),
                });
            }
            if slots
                .iter()
                .any(|item| item.protocol == IddDriverProtocol::MttVdd)
                && (guard.mtt_inventory == counts::MttInventory::Unidentified
                    || !guard
                        .protected_mtt
                        .iter()
                        .all(|old| slots.iter().any(|item| counts::same_mtt(old, item))))
            {
                return Err(counts::unsafe_count().into_infra_error());
            }
        }
        let mut errors = Vec::new();
        let mut mtt_done = false;
        for item in slots {
            if item.protocol == IddDriverProtocol::MttVdd {
                if mtt_done {
                    continue;
                }
                mtt_done = true;
                let already_clear = {
                    let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                        reason: "The IddCx driver controller state lock is poisoned".to_owned(),
                    })?;
                    guard.mtt_zero_covered.as_ref().is_some_and(|covered| {
                        slots
                            .iter()
                            .filter(|item| item.protocol == IddDriverProtocol::MttVdd)
                            .all(|item| covered.iter().any(|done| counts::same_mtt(done, item)))
                    })
                };
                if already_clear {
                    let mut guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                        reason: "The IddCx driver controller state lock is poisoned".to_owned(),
                    })?;
                    guard.protected_mtt.clear();
                    guard.mtt_inventory = counts::MttInventory::Matched;
                    guard.mtt_live_protected.clear();
                    guard.mtt_zero_covered = Some(Vec::new());
                } else {
                    let tracked_outputs = self
                        .state
                        .lock()
                        .map_err(|_| InfraError::VirtualDisplay {
                            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
                        })?
                        .tracked_mtt_outputs(None);
                    match self.unplug_driver_entry(item, 0, &tracked_outputs, None) {
                        Ok(rebindings) => {
                            let mut guard =
                                self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                                    reason: "The IddCx driver controller state lock is poisoned"
                                        .to_owned(),
                                })?;
                            apply_device_rebindings(&mut guard, &rebindings);
                            guard.mtt_zero_covered = Some(
                                slots
                                    .iter()
                                    .filter(|item| item.protocol == IddDriverProtocol::MttVdd)
                                    .cloned()
                                    .collect(),
                            );
                            guard.protected_mtt.clear();
                            guard.mtt_inventory = counts::MttInventory::Matched;
                            guard.mtt_live_protected.clear();
                        }
                        Err(err) => errors.push(err.to_string()),
                    }
                }
            } else if let Err(err) = self.unplug_driver_entry(item, 0, &[], None) {
                errors.push(err.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(InfraError::VirtualDisplay {
                reason: format!(
                    "Cold-start reclaim of virtual display driver slots partly failed: {}",
                    errors.join("; ")
                ),
            })
        }
    }

    pub fn bind_slot_device_name(
        &self,
        slot: u8,
        device_name: impl Into<String>,
    ) -> Result<bool, InfraError> {
        let name = device_name.into();
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        let mut guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
        })?;
        if let Some(entry) = guard.active_slots.iter_mut().find(|item| item.slot == slot) {
            entry.device_name = name;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn active_slots_and_heartbeat(&self) -> Result<(Vec<PluggedIddSlot>, bool), InfraError> {
        self.state
            .lock()
            .map(|g| (g.active_slots.clone(), g.parsec_keepalive.is_some()))
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })
    }

    pub fn mtt_other_process_active(&self) -> Result<bool, InfraError> {
        self.transport
            .mtt_other_process_active()
            .map_err(MttVddOpError::into_infra_error)
    }

    pub fn recover_pending_mtt_transaction(&self) -> Result<bool, InfraError> {
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        self.transport
            .mtt_recover_pending()
            .map_err(MttVddOpError::into_infra_error)
    }

    pub fn reset_idle_managed_mtt(&self) -> Result<(), InfraError> {
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        {
            let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })?;
            if !guard.active_slots.is_empty() || !guard.protected_mtt.is_empty() {
                return Ok(());
            }
        }
        self.transport
            .mtt_reclaim_idle()
            .map(|_| ())
            .map_err(MttVddOpError::into_infra_error)
    }

    pub fn unplug_untracked_protocol(
        &self,
        protocol: IddDriverProtocol,
        other_same_protocol_adapters: usize,
    ) -> Result<(), InfraError> {
        self.unplug_untracked_protocol_with_device(protocol, other_same_protocol_adapters, None)
    }

    pub fn unplug_untracked_protocol_with_device(
        &self,
        protocol: IddDriverProtocol,
        other_same_protocol_adapters: usize,
        target_device: Option<&str>,
    ) -> Result<(), InfraError> {
        if protocol != IddDriverProtocol::MttVdd || other_same_protocol_adapters > 0 {
            return Ok(());
        }
        let gpu = self.transport.probe_encode_gpu();
        let _gate = self
            .mutation_gate
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller operation lock is poisoned".to_owned(),
            })?;
        {
            let guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
                reason: "The IddCx driver controller state lock is poisoned".to_owned(),
            })?;
            if guard.mtt_inventory != counts::MttInventory::Matched
                || !guard.protected_mtt.is_empty()
                || guard
                    .active_slots
                    .iter()
                    .any(|entry| entry.protocol == protocol)
            {
                return Ok(());
            }
        }
        let rebindings = self.transport_release_mtt(0, gpu.as_ref(), &[], target_device)?;
        let mut guard = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
        })?;
        apply_device_rebindings(&mut guard, &rebindings);
        guard.mtt_zero_covered = Some(guard.protected_mtt.clone());
        Ok(())
    }

    fn transport_release_mtt(
        &self,
        remaining_count: u8,
        gpu: Option<&HardwareEncodeGpuBinding>,
        tracked_outputs: &[String],
        target_device: Option<&str>,
    ) -> Result<Vec<(String, String)>, InfraError> {
        let outcome = self
            .transport
            .mtt_release_display(remaining_count, gpu, tracked_outputs, target_device)
            .map_err(MttVddOpError::into_infra_error)?;
        let mut rebindings = outcome.rebound;
        merge_rebinding_pairs(
            &mut rebindings,
            self.transport
                .take_mtt_rebindings()
                .map_err(MttVddOpError::into_infra_error)?,
        );
        Ok(rebindings)
    }

    fn unplug_driver_entry(
        &self,
        entry: &PluggedIddSlot,
        remaining_mtt: u8,
        tracked_outputs: &[String],
        target_device: Option<&str>,
    ) -> Result<Vec<(String, String)>, InfraError> {
        match entry.protocol {
            IddDriverProtocol::MttVdd => {
                let gpu = self.transport.probe_encode_gpu();
                self.transport_release_mtt(
                    remaining_mtt,
                    gpu.as_ref(),
                    tracked_outputs,
                    target_device,
                )
            }
            IddDriverProtocol::ParsecVdd => {
                self.transport
                    .parsec_remove_display(entry.driver_index)
                    .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
                Ok(Vec::new())
            }
            IddDriverProtocol::AmyuniUsbmmiddV2 => {
                self.transport
                    .amyuni_set_slot(entry.slot, false)
                    .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
                Ok(Vec::new())
            }
            IddDriverProtocol::PreAttachedIdd => Ok(Vec::new()),
        }
    }
}
impl Drop for IddDriverController {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(mut hb) = guard.parsec_keepalive.take()
        {
            hb.stop();
        }
    }
}
