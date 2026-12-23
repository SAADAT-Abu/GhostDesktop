//! @author kongweiguang

use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplaySpec},
};
use ghostdesk_domain::PrivacyScreenMode;

use crate::{
    error::InfraError,
    paths::DataDirLayout,
    platform::{
        virtual_display::{
            DisplayTopologySnapshot, SystemVirtualDisplayPort, VirtualDisplayOwnerKind,
            device_name_from_token, virtual_display_state_path,
        },
        virtual_display_state::{
            VirtualDisplayRuntimeState, is_virtual_topology_entry, recovered_index_unconfirmed,
            recovery_error, unconfirmed_recovered_index_error, verify_idd_recovery,
        },
        win_idd_driver::{MAX_EXTENDED_VIRTUAL_DISPLAYS, VirtualDisplayMountMode},
    },
};

pub const PRIVACY_CURTAIN_NOTICE_TEXT: &str =
    "Privacy mode is on · the screen is under remote security protection";

pub const PRIVACY_EMERGENCY_EXIT_HINT_TEXT: &str = "Press Ctrl + Alt + P on this computer's physical keyboard to exit privacy mode and lock the screen immediately";

pub const LLKHF_INJECTED_FLAG: u32 = 0x0000_0010;

pub const MAX_TOPMOST_RAISES_PER_SECOND: u32 = 30;

pub const VK_P_CODE: u32 = 0x50;
pub const VK_CONTROL_CODE: u32 = 0x11;
pub const VK_LCONTROL_CODE: u32 = 0xA2;
pub const VK_RCONTROL_CODE: u32 = 0xA3;
pub const VK_MENU_CODE: u32 = 0x12;
pub const VK_LMENU_CODE: u32 = 0xA4;
pub const VK_RMENU_CODE: u32 = 0xA5;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhysicalEmergencyHotkeyTracker {
    ctrl_down: bool,
    alt_down: bool,
    armed_latch: bool,
}

impl PhysicalEmergencyHotkeyTracker {
    pub const fn new() -> Self {
        Self {
            ctrl_down: false,
            alt_down: false,
            armed_latch: false,
        }
    }

    pub fn on_key_event(&mut self, vk_code: u32, is_key_down: bool, flags: u32) -> bool {
        if (flags & LLKHF_INJECTED_FLAG) != 0 {
            return false;
        }
        match vk_code {
            VK_CONTROL_CODE | VK_LCONTROL_CODE | VK_RCONTROL_CODE => {
                self.ctrl_down = is_key_down;
                self.armed_latch &= is_key_down;
                false
            }
            VK_MENU_CODE | VK_LMENU_CODE | VK_RMENU_CODE => {
                self.alt_down = is_key_down;
                self.armed_latch &= is_key_down;
                false
            }
            VK_P_CODE if is_key_down && self.ctrl_down && self.alt_down && !self.armed_latch => {
                self.armed_latch = true;
                true
            }
            VK_P_CODE => {
                self.armed_latch &= is_key_down;
                false
            }
            _ => false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

#[derive(Clone, Debug, Default)]
pub struct TopmostRaiseLimiter {
    window_start: Option<Instant>,
    count_in_window: u32,
}

impl TopmostRaiseLimiter {
    pub const fn new() -> Self {
        Self {
            window_start: None,
            count_in_window: 0,
        }
    }

    pub fn allow_raise(&mut self, now: Instant) -> bool {
        let within_sec = self
            .window_start
            .is_some_and(|start| now.saturating_duration_since(start) < Duration::from_secs(1));
        if !within_sec {
            self.window_start = Some(now);
            self.count_in_window = 0;
        }
        if self.count_in_window < MAX_TOPMOST_RAISES_PER_SECOND {
            self.count_in_window += 1;
            true
        } else {
            false
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmergencyPrivacyExitOutcome {
    pub physical_display_confirmed_online: bool,
    pub workstation_locked: bool,
}

pub fn execute_emergency_privacy_exit_sequence(
    mut unblock_input: impl FnMut(),
    mut relight_and_confirm_physical: impl FnMut() -> Result<bool, InfraError>,
    mut restore_cursor: impl FnMut(),
    mut lock_workstation: impl FnMut() -> Result<(), InfraError>,
    mut teardown_curtain: impl FnMut(),
) -> Result<EmergencyPrivacyExitOutcome, InfraError> {
    unblock_input();
    let relight_res = relight_and_confirm_physical();
    restore_cursor();

    match relight_res {
        Ok(true) => {
            lock_workstation()?;
            teardown_curtain();
            Ok(EmergencyPrivacyExitOutcome {
                physical_display_confirmed_online: true,
                workstation_locked: true,
            })
        }
        Ok(false) => Err(InfraError::VirtualDisplay {
            reason: "The physical display was not confirmed as lit during the emergency exit; LockWorkStation was aborted and restore responsibility kept".to_owned(),
        }),
        Err(err) => Err(err),
    }
}

pub type EmergencyPrivacyExitCallback = Arc<dyn Fn() + Send + Sync + 'static>;

static EMERGENCY_CALLBACK: OnceLock<Mutex<Option<EmergencyPrivacyExitCallback>>> = OnceLock::new();
static PRIVACY_VDD_PORT: OnceLock<Mutex<Option<Arc<SystemVirtualDisplayPort>>>> = OnceLock::new();
#[cfg(windows)]
static PRIVACY_TAKEOVER_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static PHYSICAL_DISPLAY_RELEASE_PENDING: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
pub(crate) fn is_privacy_takeover_active() -> bool {
    PRIVACY_TAKEOVER_ACTIVE.load(Ordering::Acquire)
}

pub fn register_privacy_emergency_exit_callback(cb: Option<EmergencyPrivacyExitCallback>) {
    if let Ok(mut guard) = EMERGENCY_CALLBACK.get_or_init(|| Mutex::new(None)).lock() {
        *guard = cb;
    }
}

pub fn bind_privacy_virtual_display_port(port: Option<Arc<SystemVirtualDisplayPort>>) {
    if let Ok(mut guard) = PRIVACY_VDD_PORT.get_or_init(|| Mutex::new(None)).lock() {
        *guard = port;
    }
}

pub(crate) fn resolve_privacy_virtual_display_port() -> Arc<SystemVirtualDisplayPort> {
    let slot = PRIVACY_VDD_PORT.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        if let Some(ref existing) = *guard {
            return Arc::clone(existing);
        }
        let created = match DataDirLayout::resolve_default() {
            Ok(layout) => Arc::new(SystemVirtualDisplayPort::with_state_file(
                virtual_display_state_path(layout.root()),
            )),
            Err(_) => Arc::new(SystemVirtualDisplayPort::new()),
        };
        *guard = Some(Arc::clone(&created));
        return created;
    }
    Arc::new(SystemVirtualDisplayPort::new())
}

#[cfg(windows)]
pub(crate) fn current_emergency_callback() -> Option<EmergencyPrivacyExitCallback> {
    EMERGENCY_CALLBACK
        .get()
        .and_then(|s| s.lock().ok().and_then(|g| g.clone()))
}

pub fn release_takeover_with(
    takeover_active: &AtomicBool,
    release: impl FnOnce() -> Result<(), InfraError>,
) -> Result<(), InfraError> {
    if !takeover_active.load(Ordering::Acquire) {
        return Ok(());
    }
    release()?;
    takeover_active.store(false, Ordering::Release);
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PhysicalDisplayRecovery {
    ConfirmedOnline,
    PendingConfirmation(String),
    Failed(String),
}

impl PhysicalDisplayRecovery {
    pub const fn is_confirmed(&self) -> bool {
        matches!(self, Self::ConfirmedOnline)
    }
}

pub fn advance_physical_display_release_state(
    release_pending: &mut bool,
    snapshot: Result<&DisplayTopologySnapshot, &str>,
) -> PhysicalDisplayRecovery {
    let recovery = classify_physical_display_recovery(snapshot);
    if recovery.is_confirmed() {
        *release_pending = false;
    }
    recovery
}

pub const fn can_disarm_ccd_watchdog(
    release_pending: bool,
    recovery: &PhysicalDisplayRecovery,
) -> bool {
    !release_pending && recovery.is_confirmed()
}

pub fn classify_physical_display_recovery(
    snapshot: Result<&DisplayTopologySnapshot, &str>,
) -> PhysicalDisplayRecovery {
    match snapshot {
        Ok(topology) if topology.active_physical_count() > 0 => {
            PhysicalDisplayRecovery::ConfirmedOnline
        }
        Ok(_) => PhysicalDisplayRecovery::PendingConfirmation(
            "The live topology has no active physical display yet".to_owned(),
        ),
        Err(reason) => PhysicalDisplayRecovery::PendingConfirmation(format!(
            "Failed to read the live display topology: {reason}"
        )),
    }
}

#[cfg(windows)]
pub(crate) fn apply_true_power_off_or_cursor_fallback(
    target: PrivacyScreenMode,
) -> Result<PrivacyScreenMode, InfraError> {
    use crate::platform::{
        state_watchdog::{
            WatchdogGuardReason, arm_global_state_watchdog, disarm_global_state_watchdog,
        },
        virtual_display_win::{capture_host_topology_snapshot, has_usable_windows_virtual_display},
        win_privacy_curtain_wnd::set_windows_system_cursor_hidden,
    };

    if target == PrivacyScreenMode::Off {
        release_true_power_off_and_cursor()?;
        return Ok(PrivacyScreenMode::Off);
    }
    if target == PrivacyScreenMode::MonitorPowerOff && has_usable_windows_virtual_display() {
        if PRIVACY_TAKEOVER_ACTIVE.load(Ordering::Acquire) {
            return Ok(PrivacyScreenMode::MonitorPowerOff);
        }
        let (w, h, hz) = capture_host_topology_snapshot()
            .ok()
            .and_then(|s| {
                let valid = |e: &crate::platform::virtual_display::DisplayTopologyEntry| {
                    e.active && e.width >= 640 && e.height >= 480
                };
                s.entries
                    .iter()
                    .find(|e| e.primary && valid(e))
                    .or_else(|| s.entries.iter().find(|e| valid(e)))
                    .map(|p| (p.width, p.height, p.refresh_hz.clamp(30, 240)))
            })
            .unwrap_or((1920, 1080, 60));
        arm_global_state_watchdog(WatchdogGuardReason::WindowsCcdDisplayOff)?;
        let port = resolve_privacy_virtual_display_port();
        match port.acquire_privacy_takeover(w, h, hz) {
            Ok(_) => {
                PRIVACY_TAKEOVER_ACTIVE.store(true, Ordering::Release);
                if !set_windows_system_cursor_hidden(false) {
                    return Err(InfraError::SystemControl {
                        action: "privacy_screen",
                        reason: "Restoring the physical cursor after enabling true screen-off failed; restore responsibility is kept waiting to retry".to_owned(),
                    });
                }
                disarm_global_state_watchdog(WatchdogGuardReason::WindowsSystemCursorHidden)?;
                return Ok(PrivacyScreenMode::MonitorPowerOff);
            }
            Err(err) => {
                let residue = port.privacy_takeover_residue().unwrap_or(true);
                if residue {
                    PRIVACY_TAKEOVER_ACTIVE.store(true, Ordering::Release);
                    return Err(InfraError::SystemControl {
                        action: "privacy_screen",
                        reason: format!(
                            "The privacy true screen-off takeover partly failed; restore responsibility was kept: {err}"
                        ),
                    });
                }
                disarm_global_state_watchdog(WatchdogGuardReason::WindowsCcdDisplayOff)?;
            }
        }
    } else if PRIVACY_TAKEOVER_ACTIVE.load(Ordering::Acquire)
        || PHYSICAL_DISPLAY_RELEASE_PENDING.load(Ordering::Acquire)
    {
        release_true_power_off_and_cursor()?;
    }

    arm_global_state_watchdog(WatchdogGuardReason::WindowsSystemCursorHidden)?;
    if !set_windows_system_cursor_hidden(true) {
        let reason = match disarm_global_state_watchdog(
            WatchdogGuardReason::WindowsSystemCursorHidden,
        ) {
            Ok(()) => "Hiding the system physical cursor failed; fell back to watchdog protection"
                .to_owned(),
            Err(err) => format!(
                "Hiding the system physical cursor failed, and releasing the watchdog protection failed: {err}"
            ),
        };
        return Err(InfraError::SystemControl {
            action: "privacy_screen",
            reason,
        });
    }
    Ok(PrivacyScreenMode::BlackoutCurtain)
}

#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct PrivacyReleaseReport {
    pub takeover_released: Result<(), InfraError>,
    pub physical_display: PhysicalDisplayRecovery,
    pub cursor_restored: Result<(), InfraError>,
    pub ccd_watchdog_disarmed: bool,
    pub cursor_watchdog_disarmed: bool,
}

#[cfg(windows)]
impl PrivacyReleaseReport {
    pub(crate) fn combined(&self) -> Result<(), InfraError> {
        let mut failures = Vec::new();
        if let Err(err) = &self.takeover_released {
            failures.push(err.to_string());
        }
        if !self.physical_display.is_confirmed() {
            match &self.physical_display {
                PhysicalDisplayRecovery::PendingConfirmation(reason)
                | PhysicalDisplayRecovery::Failed(reason) => failures.push(reason.clone()),
                PhysicalDisplayRecovery::ConfirmedOnline => {}
            }
        }
        if let Err(err) = &self.cursor_restored {
            failures.push(err.to_string());
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(InfraError::SystemControl {
                action: "privacy_screen",
                reason: failures.join("; "),
            })
        }
    }
}

#[cfg(windows)]
pub(crate) fn release_true_power_off_and_cursor_detailed() -> PrivacyReleaseReport {
    use crate::platform::{
        state_watchdog::{WatchdogGuardReason, disarm_global_state_watchdog},
        win_privacy_curtain_wnd::set_windows_system_cursor_hidden,
    };
    let was_takeover_active = PRIVACY_TAKEOVER_ACTIVE.load(Ordering::Acquire);
    let was_release_pending = PHYSICAL_DISPLAY_RELEASE_PENDING.load(Ordering::Acquire);
    let takeover_failed = release_takeover_with(&PRIVACY_TAKEOVER_ACTIVE, || {
        resolve_privacy_virtual_display_port()
            .release_privacy_takeover()
            .map_err(|err| InfraError::SystemControl {
                action: "privacy_screen",
                reason: format!("Releasing the privacy true screen-off takeover failed: {err}"),
            })
    });
    let (takeover_released, physical_display, ccd_watchdog_disarmed) = match takeover_failed {
        Ok(()) if !was_takeover_active && !was_release_pending => {
            match disarm_global_state_watchdog(WatchdogGuardReason::WindowsCcdDisplayOff) {
                Ok(()) => (Ok(()), PhysicalDisplayRecovery::ConfirmedOnline, true),
                Err(err) => (Err(err), PhysicalDisplayRecovery::ConfirmedOnline, false),
            }
        }
        Ok(()) => {
            if was_takeover_active {
                PHYSICAL_DISPLAY_RELEASE_PENDING.store(true, Ordering::Release);
            }
            let recovery = confirm_physical_display_recovery_now();
            let pending = PHYSICAL_DISPLAY_RELEASE_PENDING.load(Ordering::Acquire);
            if can_disarm_ccd_watchdog(pending, &recovery) {
                match disarm_global_state_watchdog(WatchdogGuardReason::WindowsCcdDisplayOff) {
                    Ok(()) => (Ok(()), recovery, true),
                    Err(err) => (Err(err), recovery, false),
                }
            } else {
                (Ok(()), recovery, false)
            }
        }
        Err(err) => {
            let reason = format!(
                "Releasing the privacy true screen-off takeover failed, and the physical display could not be confirmed online: {err}"
            );
            (Err(err), PhysicalDisplayRecovery::Failed(reason), false)
        }
    };
    let cursor_restored = if set_windows_system_cursor_hidden(false) {
        match disarm_global_state_watchdog(WatchdogGuardReason::WindowsSystemCursorHidden) {
            Ok(()) => (Ok(()), true),
            Err(err) => (Err(err), false),
        }
    } else {
        (
            Err(InfraError::SystemControl {
                action: "privacy_screen",
                reason: "Restoring the system physical cursor failed (the Magnification session and watchdog are kept waiting to retry)"
                    .to_owned(),
            }),
            false,
        )
    };
    PrivacyReleaseReport {
        takeover_released,
        physical_display,
        cursor_restored: cursor_restored.0,
        ccd_watchdog_disarmed,
        cursor_watchdog_disarmed: cursor_restored.1,
    }
}

#[cfg(windows)]
pub(crate) fn release_true_power_off_and_cursor() -> Result<(), InfraError> {
    release_true_power_off_and_cursor_detailed().combined()
}

#[cfg(windows)]
fn confirm_physical_display_recovery_now() -> PhysicalDisplayRecovery {
    let mut pending = PHYSICAL_DISPLAY_RELEASE_PENDING.load(Ordering::Acquire);
    let recovery = match crate::platform::virtual_display_win::capture_host_topology_snapshot() {
        Ok(snapshot) => advance_physical_display_release_state(&mut pending, Ok(&snapshot)),
        Err(err) => {
            let reason = err.to_string();
            advance_physical_display_release_state(&mut pending, Err(reason.as_str()))
        }
    };
    if !pending {
        PHYSICAL_DISPLAY_RELEASE_PENDING.store(false, Ordering::Release);
    }
    recovery
}

#[cfg(windows)]
pub(crate) fn relight_and_confirm_physical_display_online() -> PhysicalDisplayRecovery {
    use crate::platform::{
        state_watchdog::{WatchdogGuardReason, disarm_global_state_watchdog},
        virtual_display_ccd_restore::restore_windows_ccd_with_three_tier_fallback,
    };

    let was_takeover = PRIVACY_TAKEOVER_ACTIVE.load(Ordering::Acquire);
    let mut release_failure = None;
    if was_takeover {
        PHYSICAL_DISPLAY_RELEASE_PENDING.store(true, Ordering::Release);
        if let Err(err) = release_takeover_with(&PRIVACY_TAKEOVER_ACTIVE, || {
            resolve_privacy_virtual_display_port()
                .release_privacy_takeover()
                .map_err(|err| InfraError::SystemControl {
                    action: "privacy_screen",
                    reason: format!("Releasing the privacy true screen-off takeover during the emergency exit failed: {err}"),
                })
        }) {
            release_failure = Some(err.to_string());
            let _ = restore_windows_ccd_with_three_tier_fallback(None, &[]);
        }
    } else if PHYSICAL_DISPLAY_RELEASE_PENDING.load(Ordering::Acquire) {
        PHYSICAL_DISPLAY_RELEASE_PENDING.store(true, Ordering::Release);
    }

    if let Some(reason) = release_failure {
        let _ = restore_windows_ccd_with_three_tier_fallback(None, &[]);
        return PhysicalDisplayRecovery::Failed(reason);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut retried_three_tier = !was_takeover;
    loop {
        let recovery = confirm_physical_display_recovery_now();
        let pending = PHYSICAL_DISPLAY_RELEASE_PENDING.load(Ordering::Acquire);
        if can_disarm_ccd_watchdog(pending, &recovery) {
            if let Err(err) =
                disarm_global_state_watchdog(WatchdogGuardReason::WindowsCcdDisplayOff)
            {
                return PhysicalDisplayRecovery::PendingConfirmation(format!(
                    "The physical display is online but releasing the CCD watchdog failed: {err}"
                ));
            }
            return PhysicalDisplayRecovery::ConfirmedOnline;
        }
        if !retried_three_tier {
            retried_three_tier = true;
            let _ = restore_windows_ccd_with_three_tier_fallback(None, &[]);
        }
        if Instant::now() >= deadline {
            return recovery;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn set_windows_privacy_mode(mode: PrivacyScreenMode) -> Result<(), InfraError> {
    #[cfg(windows)]
    return crate::platform::win_privacy_curtain_gui::set_mode(mode);
    #[cfg(not(windows))]
    {
        let _ = (mode, resolve_privacy_virtual_display_port);
        Err(InfraError::Unsupported {
            feature: "privacy_screen",
            reason: "This is not Windows".to_owned(),
        })
    }
}

pub fn set_windows_privacy_mode_with_ticket(
    mode: PrivacyScreenMode,
    ticket: &ghostdesk_application::SecurityCommandTicket,
) -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_privacy_curtain_gui::set_mode_with_ticket(mode, ticket.clone())
    }
    #[cfg(not(windows))]
    {
        let _ = (mode, ticket);
        Err(InfraError::Unsupported {
            feature: "privacy_screen",
            reason: "This is not Windows".to_owned(),
        })
    }
}

pub fn current_windows_privacy_mode() -> PrivacyScreenMode {
    #[cfg(windows)]
    return crate::platform::win_privacy_curtain_gui::active_mode();
    #[cfg(not(windows))]
    PrivacyScreenMode::Off
}

pub fn shutdown_windows_privacy_curtain() {
    #[cfg(windows)]
    crate::platform::win_privacy_curtain_gui::shutdown();
}

pub fn reconcile_windows_privacy_resources_for_exit() -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        let mut result =
            crate::platform::win_privacy_curtain_gui::reconcile_privacy_resources_for_exit();
        if let Err(err) = crate::platform::physical_input_lock::retry_global_physical_input_unlock()
            && result.is_ok()
        {
            result = Err(err);
        }
        result
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

pub fn windows_privacy_recovery_pending() -> bool {
    #[cfg(windows)]
    {
        crate::platform::win_privacy_curtain_gui::privacy_recovery_pending()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub(crate) fn acquire_privacy_takeover_on_port(
    port: &SystemVirtualDisplayPort,
    width: u32,
    height: u32,
    refresh_hz: u16,
) -> Result<VirtualDisplayHandle, AppError> {
    let mount = port.lock_mount()?;
    port.merge_persisted()?;
    let (free_slot, first_existing, preserved) = {
        let mut g = port.lock_state()?;
        if g.privacy_recovery_pending {
            return Err(AppError::Conflict(
                "The displays are not fully restored yet. Retry restoring the displays first, then enable privacy mode".to_owned(),
            ));
        }
        let existing = g
            .find_handle_by_owner(VirtualDisplayOwnerKind::PrivacyTakeover)
            .or_else(|| {
                let rs = g.privacy_reused_slot?;
                g.active_handles
                    .iter()
                    .find(|x| VirtualDisplayRuntimeState::effective_slot(x) == rs)
                    .cloned()
            });
        if let Some(h) = existing {
            if g.privacy_takeover_refs == 0 {
                return Err(AppError::Conflict(
                    "The previous privacy takeover has not been cleaned up yet. Exit privacy mode first and try again".to_owned(),
                ));
            }
            g.privacy_takeover_refs = g.privacy_takeover_refs.saturating_add(1);
            return Ok(h);
        }
        g.privacy_reused_slot = None;
        g.privacy_reused_devices.clear();
        let free = (0..(MAX_EXTENDED_VIRTUAL_DISPLAYS as u8))
            .rev()
            .find(|&c| !g.is_slot_occupied(c));
        (
            free,
            g.active_handles.first().cloned(),
            g.claimed_devices(None),
        )
    };
    let dev_of = |h: &VirtualDisplayHandle| {
        device_name_from_token(&h.token)
            .unwrap_or(&h.token)
            .to_owned()
    };
    let authoritative = port.privacy_topology_is_authoritative();
    if free_slot.is_some() && !preserved.is_empty() {
        let live = port.backend().capture_topology_snapshot()?;
        verify_privacy_preserved(&live, &preserved, authoritative)?;
    }
    let (handle, preserved) = if let Some(slot) = free_slot {
        let mut spec = VirtualDisplaySpec::extend(slot, width, height, refresh_hz);
        spec.make_primary = true;
        let attached = port.attach_slot_with_owner_locked(
            &mount,
            slot,
            spec,
            VirtualDisplayMountMode::Extended,
            VirtualDisplayOwnerKind::PrivacyTakeover,
        )?;
        let live = match port.backend().capture_topology_snapshot() {
            Ok(live) => live,
            Err(error) => {
                mark_privacy_recovery_pending(port);
                return Err(privacy_pending_error(error.into()));
            }
        };
        if let Err(error) = verify_privacy_target(&live, &dev_of(&attached), !authoritative) {
            mark_privacy_recovery_pending(port);
            return Err(privacy_pending_error(error));
        }
        match verify_privacy_preserved(&live, &preserved, authoritative) {
            Ok(filtered) => (attached, filtered),
            Err(error) => {
                let records = port.lock_state()?.active_idd_slots.clone();
                let ownership_confirmed = port
                    .backend()
                    .observe_idd_slots(&records, &live)
                    .unwrap_or(false);
                if !ownership_confirmed {
                    mark_privacy_recovery_pending(port);
                    return Err(privacy_pending_error(error));
                }
                if let Err(rollback) = rollback_privacy_attach(port, &attached) {
                    mark_privacy_recovery_pending(port);
                    return Err(privacy_pending_error(AppError::Internal(format!(
                        "{error}, the privacy rollback failed: {rollback}"
                    ))));
                }
                return Err(error);
            }
        }
    } else if let Some(reused) = first_existing {
        let live_snap = port.backend().capture_topology_snapshot()?;
        let live_ccd = port.backend().capture_ccd_topology_snapshot()?;
        let preserved = verify_privacy_preserved(&live_snap, &preserved, authoritative)?;
        verify_privacy_target(&live_snap, &dev_of(&reused), false)?;
        {
            let mut state = port.lock_state()?;
            state.baseline_snapshot.get_or_insert(live_snap);
            if state.baseline_ccd_snapshot.is_none() {
                state.baseline_ccd_snapshot = live_ccd;
            }
        }
        let vdev = dev_of(&reused);
        let others: Vec<String> = preserved
            .into_iter()
            .filter(|d| !d.eq_ignore_ascii_case(&vdev))
            .collect();
        port.sync_persisted()?;
        {
            let mut state = port.lock_state()?;
            state.privacy_reused_slot = Some(VirtualDisplayRuntimeState::effective_slot(&reused));
            state.privacy_reused_devices = vec![vdev];
        }
        (reused, others)
    } else {
        return Err(AppError::InvalidState(
            "No usable virtual display slot for the privacy takeover".to_owned(),
        ));
    };
    if let Err(error) =
        port.backend()
            .blank_physical_displays_for_privacy(&dev_of(&handle), width, &preserved)
    {
        if let Err(rollback) = release_privacy_locked(port, &mount) {
            mark_privacy_recovery_pending(port);
            return Err(AppError::Internal(format!(
                "{error}, the privacy rollback failed: {rollback}"
            )));
        }
        return Err(error.into());
    }
    port.lock_state()?.privacy_takeover_refs = 1;
    Ok(handle)
}

fn mark_privacy_recovery_pending(port: &SystemVirtualDisplayPort) {
    if let Ok(mut state) = port.lock_state() {
        state.privacy_recovery_pending = true;
    }
    let _ = port.sync_persisted();
}

fn privacy_pending_error(error: AppError) -> AppError {
    AppError::InvalidState(format!(
        "{error}; the privacy takeover did not finish and the pending virtual display was kept. Exit privacy mode or run “Restore physical displays” first, then retry"
    ))
}

fn verify_privacy_preserved(
    live: &DisplayTopologySnapshot,
    preserved: &[String],
    authoritative: bool,
) -> Result<Vec<String>, AppError> {
    let mut confirmed = Vec::new();
    for device in preserved {
        let mut entries = live
            .entries
            .iter()
            .filter(|entry| entry.device_name.eq_ignore_ascii_case(device));
        match (entries.next(), entries.next()) {
            (None, None) => {
                if !authoritative {
                    confirmed.push(device.clone());
                }
            }
            (Some(entry), None) if is_virtual_topology_entry(entry) => {
                if entry.active && entry.width > 0 && entry.height > 0 {
                    confirmed.push(device.clone());
                }
            }
            _ => {
                return Err(AppError::Conflict(format!(
                    "The restore record of display device {device} conflicts with the live topology (it may have been reused by a physical display); this privacy request was cancelled"
                )));
            }
        }
    }
    Ok(confirmed)
}

fn verify_privacy_target(
    live: &DisplayTopologySnapshot,
    target: &str,
    allow_unlisted: bool,
) -> Result<(), AppError> {
    let mut targets = live
        .entries
        .iter()
        .filter(|entry| entry.device_name.eq_ignore_ascii_case(target));
    match (targets.next(), targets.next()) {
        (Some(entry), None)
            if is_virtual_topology_entry(entry)
                && entry.active
                && entry.width > 0
                && entry.height > 0 =>
        {
            Ok(())
        }
        (None, None) if allow_unlisted => Ok(()),
        _ => Err(AppError::Conflict(format!(
            "Cannot confirm the privacy virtual display {target} in the live topology; this privacy request was cancelled and the original state kept"
        ))),
    }
}

fn rollback_privacy_attach(
    port: &SystemVirtualDisplayPort,
    handle: &VirtualDisplayHandle,
) -> Result<(), AppError> {
    let slot = VirtualDisplayRuntimeState::effective_slot(handle);
    port.backend()
        .destroy_virtual_display(handle)
        .map_err(|error| {
            AppError::Internal(format!("Removing the privacy display failed: {error}"))
        })?;
    let mut state = port.lock_state()?;
    state.remove_slot_records(handle, slot);
    state.privacy_takeover_refs = 0;
    state.privacy_reused_slot = None;
    state.privacy_reused_devices.clear();
    drop(state);
    port.sync_persisted()?;
    Ok(())
}

pub(crate) fn release_privacy_takeover_on_port(
    port: &SystemVirtualDisplayPort,
) -> Result<(), AppError> {
    let mount = port.lock_mount()?;
    port.merge_persisted()?;
    release_privacy_locked(port, &mount)
}

fn release_privacy_locked(
    port: &SystemVirtualDisplayPort,
    _mount: &std::sync::MutexGuard<'_, ()>,
) -> Result<(), AppError> {
    let (dedicated, was_reused, baseline, ccd_base, mut preserved, records, recovered, conflict) = {
        let mut g = port.lock_state()?;
        let ded = g.find_handle_by_owner(VirtualDisplayOwnerKind::PrivacyTakeover);
        if g.privacy_takeover_refs == 0 && ded.is_none() && g.privacy_reused_slot.is_none() {
            if g.privacy_recovery_pending {
                g.privacy_recovery_pending = false;
                drop(g);
                port.sync_persisted()?;
            }
            return Ok(());
        }
        if g.privacy_takeover_refs > 1 {
            g.privacy_takeover_refs -= 1;
            return Ok(());
        }
        let slot = ded.as_ref().map(VirtualDisplayRuntimeState::effective_slot);
        (
            ded.clone(),
            g.privacy_reused_slot.is_some(),
            g.baseline_snapshot.clone(),
            g.baseline_ccd_snapshot.clone(),
            g.claimed_devices(slot),
            g.active_idd_slots.clone(),
            ded.as_ref()
                .and_then(|handle| g.recovered_idd_record(handle)),
            g.conflicting_slot_device(),
        )
    };
    if let Some(slot) = conflict {
        let error = AppError::InvalidState(format!(
            "The device record of virtual display slot {slot} conflicts; the operation was stopped and the restore record kept. Refresh the display list and try again"
        ));
        return Err(recovery_error(port, error, None));
    }
    if let Some(record) = &recovered
        && recovered_index_unconfirmed(record)
    {
        return Err(recovery_error(
            port,
            unconfirmed_recovered_index_error(&record.device_name),
            None,
        ));
    }
    verify_idd_recovery(port, &records)?;
    if was_reused {
        let live = port
            .backend()
            .capture_topology_snapshot()
            .map_err(|error| {
                AppError::InvalidState(format!(
                    "Cannot read the live display topology; privacy mode did not exit and the pending restore state was kept. Try again: {error}"
                ))
            })?;
        for entry in &live.entries {
            if entry.active
                && !entry.device_name.is_empty()
                && is_virtual_topology_entry(entry)
                && !preserved
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&entry.device_name))
            {
                preserved.push(entry.device_name.clone());
            }
        }
    }
    {
        let mut state = port.lock_state()?;
        state.privacy_takeover_refs = 0;
        state.privacy_recovery_pending = true;
    }
    if (dedicated.is_some() || was_reused)
        && let Some(ref snap) = baseline
    {
        port.backend()
            .restore_topology_preserving_virtuals(snap, ccd_base.as_ref(), &preserved)?;
    }
    if let Some(ref handle) = dedicated {
        port.backend().destroy_virtual_display(handle)?;
        if let Some(record) = recovered {
            port.backend().release_protected_idd_slot(&record)?;
        }
        let slot = VirtualDisplayRuntimeState::effective_slot(handle);
        port.lock_state()?.remove_slot_records(handle, slot);
    }
    {
        let mut state = port.lock_state()?;
        state.privacy_reused_slot = None;
        state.privacy_reused_devices.clear();
        state.privacy_recovery_pending = false;
        state.clear_all_if_drained();
    }
    port.sync_persisted()?;
    Ok(())
}
