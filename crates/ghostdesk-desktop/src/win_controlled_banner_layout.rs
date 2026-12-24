//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
        MonitorFromPoint, MonitorFromWindow,
    },
    UI::{
        HiDpi::{GetDpiForSystem, GetDpiForWindow},
        Input::KeyboardAndMouse::GetCapture,
        WindowsAndMessaging::{
            GWL_EXSTYLE, GetCursorPos, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
            IsWindowVisible, SPI_GETWORKAREA, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOSIZE, SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
            ShowWindow, SystemParametersInfoW, WDA_NONE, WS_EX_NOACTIVATE,
        },
    },
};

use crate::controlled_banner_prefs::ControlledBannerAnchor;

pub(crate) use super::controlled_banner_geometry::{
    BannerScreenRect, STANDARD_DPI, WorkAreaRect, compute_anchor_from_rect, compute_avoidance_rect,
    compute_banner_rect_for_anchor, compute_banner_rect_for_observed_dpi, point_in_rect,
};
pub use super::controlled_banner_input::TaggedConsumptionSnapshot;
use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerInputState, BannerOutcome, InputOrigin,
};

pub(crate) type BannerAnchorCallback = Arc<dyn Fn(ControlledBannerAnchor) + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConfigurePlan {
    pub generation: usize,
    pub install_subclass: bool,
}

pub(crate) struct BannerWindowEntry {
    pub generation: usize,
    pub subclass_installed: bool,
    pub positioned: bool,
    pub input: BannerInputState,
    pub on_anchor_committed: Option<BannerAnchorCallback>,
}

#[derive(Default)]
pub(crate) struct BannerLifecycleTable {
    entries: HashMap<isize, BannerWindowEntry>,
    next_generation: usize,
}

impl BannerLifecycleTable {
    pub(crate) fn configure(&mut self, hwnd: isize) -> ConfigurePlan {
        if let Some(entry) = self.entries.get(&hwnd) {
            return ConfigurePlan {
                generation: entry.generation,
                install_subclass: !entry.subclass_installed,
            };
        }
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let generation = self.next_generation;
        self.entries.insert(
            hwnd,
            BannerWindowEntry {
                generation,
                subclass_installed: false,
                positioned: false,
                input: BannerInputState::new(hwnd),
                on_anchor_committed: None,
            },
        );
        ConfigurePlan {
            generation,
            install_subclass: true,
        }
    }

    pub(crate) fn mark_subclass_installed(&mut self, hwnd: isize, generation: usize) -> bool {
        if let Some(entry) = self.entries.get_mut(&hwnd)
            && entry.generation == generation
        {
            entry.subclass_installed = true;
            return true;
        }
        false
    }

    pub(crate) fn remove_window(&mut self, hwnd: isize, generation: usize) -> bool {
        if self
            .entries
            .get(&hwnd)
            .is_some_and(|entry| entry.generation == generation)
        {
            self.entries.remove(&hwnd);
            true
        } else {
            false
        }
    }

    pub(crate) fn remove_window_any(&mut self, hwnd: isize) -> bool {
        self.entries.remove(&hwnd).is_some()
    }

    pub(crate) fn set_anchor_callback(
        &mut self,
        hwnd: isize,
        callback: Option<BannerAnchorCallback>,
    ) {
        if let Some(entry) = self.entries.get_mut(&hwnd) {
            entry.on_anchor_committed = callback;
        }
    }

    pub(crate) fn clone_anchor_callback(
        &self,
        hwnd: isize,
        generation: usize,
    ) -> Option<BannerAnchorCallback> {
        let entry = self.entries.get(&hwnd)?;
        if entry.generation != generation {
            return None;
        }
        entry.on_anchor_committed.clone()
    }

    pub(crate) fn tagged_consumed_count(&self, hwnd: isize) -> u64 {
        self.entries
            .get(&hwnd)
            .map(|entry| entry.input.tagged_consumed_count())
            .unwrap_or(0)
    }

    pub(crate) fn tagged_consumption_snapshot(&self, hwnd: isize) -> TaggedConsumptionSnapshot {
        self.entries
            .get(&hwnd)
            .map(|entry| entry.input.tagged_consumption_snapshot())
            .unwrap_or_default()
    }

    pub(crate) fn process_message(
        &mut self,
        hwnd: isize,
        generation: usize,
        origin: InputOrigin,
        event: BannerInputEvent,
        ctx: BannerInputContext,
    ) -> Option<BannerOutcome> {
        let entry = self.entries.get_mut(&hwnd)?;
        if entry.generation != generation {
            return None;
        }
        Some(entry.input.process(origin, event, ctx))
    }

    pub(crate) fn finish_forwarded_mouse_up(&mut self, hwnd: isize, generation: usize) {
        if let Some(entry) = self.entries.get_mut(&hwnd)
            && entry.generation == generation
        {
            entry.input.finish_forwarded_mouse_up();
        }
    }

    pub(crate) fn clear_drag(&mut self, hwnd: isize, generation: usize) {
        if let Some(entry) = self.entries.get_mut(&hwnd)
            && entry.generation == generation
        {
            entry.input.clear_drag();
        }
    }

    pub(crate) fn can_execute_pending_avoidance(&mut self, hwnd: isize, generation: usize) -> bool {
        let Some(entry) = self.entries.get_mut(&hwnd) else {
            return false;
        };
        if entry.generation != generation || !entry.input.has_pending_avoidance() {
            return false;
        }
        if !entry.input.is_idle_for_avoidance() {
            entry.input.cancel_pending_avoidance();
            return false;
        }
        true
    }

    pub(crate) fn finish_avoidance_attempt(
        &mut self,
        hwnd: isize,
        generation: usize,
        now_ms: u64,
        from_rect: BannerScreenRect,
    ) {
        if let Some(entry) = self.entries.get_mut(&hwnd)
            && entry.generation == generation
        {
            entry.input.finish_avoidance_attempt(now_ms, from_rect);
        }
    }

    pub(crate) fn cancel_pending_avoidance(&mut self, hwnd: isize, generation: usize) {
        if let Some(entry) = self.entries.get_mut(&hwnd)
            && entry.generation == generation
        {
            entry.input.cancel_pending_avoidance();
        }
    }

    pub(crate) fn reset_avoidance(&mut self, hwnd: isize) {
        if let Some(entry) = self.entries.get_mut(&hwnd) {
            entry.input.reset_avoidance();
        }
    }

    pub(crate) fn active_local_press_generation(&self, hwnd: isize) -> Option<u64> {
        self.entries
            .get(&hwnd)
            .and_then(|entry| entry.input.active_local_press_generation(hwnd))
    }

    pub(crate) fn take_action_authorization_for_generation(
        &mut self,
        hwnd: isize,
        expected_generation: u64,
    ) -> bool {
        self.entries.get_mut(&hwnd).is_some_and(|entry| {
            entry
                .input
                .take_action_authorization_for_generation(hwnd, expected_generation)
        })
    }

    pub(crate) fn take_action_authorization(&mut self, hwnd: isize) -> bool {
        self.entries
            .get_mut(&hwnd)
            .is_some_and(|entry| entry.input.take_action_authorization(hwnd))
    }

    pub(crate) fn should_position_initial(&self, hwnd: isize) -> bool {
        self.entries
            .get(&hwnd)
            .is_some_and(|entry| !entry.positioned)
    }

    pub(crate) fn mark_positioned(&mut self, hwnd: isize) {
        if let Some(entry) = self.entries.get_mut(&hwnd) {
            entry.positioned = true;
        }
    }

    pub(crate) fn is_subclass_installed(&self, hwnd: isize) -> bool {
        self.entries
            .get(&hwnd)
            .is_some_and(|entry| entry.subclass_installed)
    }
}

fn banner_states() -> &'static Mutex<BannerLifecycleTable> {
    static STATES: OnceLock<Mutex<BannerLifecycleTable>> = OnceLock::new();
    STATES.get_or_init(|| Mutex::new(BannerLifecycleTable::default()))
}

pub(super) fn lock_states() -> MutexGuard<'static, BannerLifecycleTable> {
    banner_states()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn query_primary_work_area() -> Option<WorkAreaRect> {
    // SAFETY: Read-only system queries; MONITORINFO.cbSize is initialized as required.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if !monitor.is_null() {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                return Some(WorkAreaRect {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                });
            }
        }
        let mut rect: RECT = std::mem::zeroed();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rect as *mut RECT).cast(), 0) != 0 {
            return Some(WorkAreaRect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            });
        }
    }
    None
}

fn query_window_work_area(hwnd: HWND) -> Option<WorkAreaRect> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !monitor.is_null() {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                return Some(WorkAreaRect {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                });
            }
        }
    }
    query_primary_work_area()
}

pub(super) fn query_window_rect(hwnd: HWND) -> Option<BannerScreenRect> {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    Some(BannerScreenRect {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    })
}

fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: Read-only DPI query.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi != 0 {
            return dpi;
        }
        let system_dpi = GetDpiForSystem();
        if system_dpi != 0 {
            system_dpi
        } else {
            STANDARD_DPI as u32
        }
    }
}

fn set_banner_window_rect(hwnd: HWND, rect: BannerScreenRect) -> bool {
    // SAFETY: hwnd is live; only position and size change, not Z-order or activation.
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

pub(super) fn notify_drag_committed(hwnd: HWND, generation: usize, fallback_origin: (i32, i32)) {
    let callback = lock_states().clone_anchor_callback(hwnd as isize, generation);
    let Some(callback) = callback else {
        return;
    };
    let Some(work) = query_window_work_area(hwnd) else {
        return;
    };
    let rect = query_window_rect(hwnd).unwrap_or(BannerScreenRect {
        x: fallback_origin.0,
        y: fallback_origin.1,
        width: 0,
        height: 0,
    });
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    let anchor = compute_anchor_from_rect(work, rect);
    callback(anchor);
}

pub(super) fn execute_pending_avoidance(hwnd: HWND, generation: usize, now_ms: u64) {
    let raw_hwnd = hwnd as isize;
    if !lock_states().can_execute_pending_avoidance(raw_hwnd, generation) {
        return;
    }
    if !unsafe { GetCapture() }.is_null() {
        lock_states().cancel_pending_avoidance(raw_hwnd, generation);
        return;
    }
    let Some(current_rect) = query_window_rect(hwnd) else {
        lock_states().cancel_pending_avoidance(raw_hwnd, generation);
        return;
    };
    let mut cursor: POINT = unsafe { std::mem::zeroed() };
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        lock_states().cancel_pending_avoidance(raw_hwnd, generation);
        return;
    }
    let cursor_pt = (cursor.x, cursor.y);
    if !point_in_rect(cursor_pt, current_rect) {
        lock_states().cancel_pending_avoidance(raw_hwnd, generation);
        return;
    }
    let Some(work) = query_window_work_area(hwnd) else {
        lock_states().finish_avoidance_attempt(raw_hwnd, generation, now_ms, current_rect);
        return;
    };
    let dpi = window_dpi(hwnd);
    if let Some(target_rect) = compute_avoidance_rect(work, current_rect, cursor_pt, dpi) {
        let _ = set_banner_window_rect(hwnd, target_rect);
    }
    lock_states().finish_avoidance_attempt(raw_hwnd, generation, now_ms, current_rect);
}

fn rollback_banner_window(raw_hwnd: isize, hwnd: HWND) {
    // SAFETY: hwnd was verified; removing our subclass is harmless even if it is not installed.
    let _ = super::controlled_banner_subclass::uninstall_subclass(hwnd);
    lock_states().remove_window_any(raw_hwnd);
}

pub fn configure_host_controlled_banner_native_window(raw_hwnd: isize) -> bool {
    let Some(hwnd) = super::resolve_verified_own_raw_hwnd(raw_hwnd) else {
        return false;
    };
    // SAFETY: hwnd is a live window of this process; only style, topmost level and capture affinity
    // change.
    let attributes_ok = unsafe {
        let topmost_ok = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        ) != 0;
        let affinity_ok = SetWindowDisplayAffinity(hwnd, WDA_NONE) != 0;
        let current_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, current_ex | WS_EX_NOACTIVATE as isize);
        let verified_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let noactivate_ok = (verified_ex & WS_EX_NOACTIVATE as isize) != 0;
        topmost_ok && affinity_ok && noactivate_ok
    };
    if !attributes_ok {
        tracing::warn!("Failed to configure the being-controlled banner window; rolling back");
        rollback_banner_window(raw_hwnd, hwnd);
        return false;
    }
    let plan = lock_states().configure(raw_hwnd);
    if !plan.install_subclass {
        return true;
    }
    if super::controlled_banner_subclass::install_subclass(hwnd, plan.generation)
        && lock_states().mark_subclass_installed(raw_hwnd, plan.generation)
    {
        return true;
    }
    tracing::warn!(
        "Failed to install the input protection subclass on the being-controlled banner; rolling back"
    );
    rollback_banner_window(raw_hwnd, hwnd);
    false
}

pub fn position_host_controlled_banner_initial(raw_hwnd: isize) -> bool {
    position_host_controlled_banner_initial_with_prefs(raw_hwnd, false, None)
}

pub fn position_host_controlled_banner_initial_with_prefs(
    raw_hwnd: isize,
    collapsed: bool,
    anchor: Option<ControlledBannerAnchor>,
) -> bool {
    let Some(hwnd) = super::resolve_verified_own_raw_hwnd(raw_hwnd) else {
        return false;
    };
    if !lock_states().should_position_initial(raw_hwnd) {
        return false;
    }
    let Some(work) = query_primary_work_area() else {
        tracing::warn!(
            "Failed to read the main work area; cannot place the being-controlled banner"
        );
        return false;
    };
    let initial_dpi = window_dpi(hwnd);
    let first = compute_banner_rect_for_anchor(work, initial_dpi, collapsed, anchor);
    if query_window_rect(hwnd) != Some(first) && !set_banner_window_rect(hwnd, first) {
        tracing::warn!(
            "Could not place the capsule window the first time (SetWindowPos returned 0)"
        );
        return false;
    }
    let observed_dpi = window_dpi(hwnd);
    let final_rect =
        compute_banner_rect_for_observed_dpi(work, initial_dpi, observed_dpi, collapsed, anchor);
    if final_rect != first && !set_banner_window_rect(hwnd, final_rect) {
        tracing::warn!("The second placement for mixed DPI failed (SetWindowPos returned 0)");
        return false;
    }
    lock_states().mark_positioned(raw_hwnd);
    true
}

pub fn apply_host_controlled_banner_layout(
    raw_hwnd: isize,
    collapsed: bool,
    anchor: Option<ControlledBannerAnchor>,
) -> bool {
    let Some(hwnd) = super::resolve_verified_own_raw_hwnd(raw_hwnd) else {
        return false;
    };
    let Some(work) = query_window_work_area(hwnd) else {
        tracing::warn!(
            "Could not read the monitor's work area, so the capsule size was not updated"
        );
        return false;
    };
    let initial_dpi = window_dpi(hwnd);
    let first = compute_banner_rect_for_anchor(work, initial_dpi, collapsed, anchor);
    if query_window_rect(hwnd) == Some(first) {
        return true;
    }
    if !set_banner_window_rect(hwnd, first) {
        tracing::warn!(
            "Could not switch the capsule between compact and full layout (SetWindowPos returned 0)"
        );
        return false;
    }
    let observed_dpi = window_dpi(hwnd);
    let final_rect =
        compute_banner_rect_for_observed_dpi(work, initial_dpi, observed_dpi, collapsed, anchor);
    if final_rect != first && !set_banner_window_rect(hwnd, final_rect) {
        tracing::warn!(
            "Could not adjust the capsule for mixed DPI after switching the layout (SetWindowPos returned 0)"
        );
        return false;
    }
    true
}

pub fn show_host_controlled_banner_no_activate(raw_hwnd: isize) -> bool {
    let Some(hwnd) = super::resolve_verified_own_raw_hwnd(raw_hwnd) else {
        return false;
    };
    // SAFETY: hwnd was verified; shows the window without focus, then confirms with the read-only
    // IsWindowVisible.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        IsWindowVisible(hwnd) != 0
    }
}

pub(crate) fn set_host_controlled_banner_anchor_callback(
    raw_hwnd: isize,
    callback: Option<BannerAnchorCallback>,
) {
    lock_states().set_anchor_callback(raw_hwnd, callback);
}

pub fn reset_host_controlled_banner_avoidance(raw_hwnd: isize) {
    lock_states().reset_avoidance(raw_hwnd);
}

pub fn active_host_controlled_banner_local_press_generation(raw_hwnd: isize) -> Option<u64> {
    lock_states().active_local_press_generation(raw_hwnd)
}

pub fn take_host_controlled_banner_action_authorization_for_generation(
    raw_hwnd: isize,
    expected_generation: u64,
) -> bool {
    lock_states().take_action_authorization_for_generation(raw_hwnd, expected_generation)
}

pub fn take_host_controlled_banner_action_authorization(raw_hwnd: isize) -> bool {
    lock_states().take_action_authorization(raw_hwnd)
}

pub fn is_host_controlled_banner_input_installed(raw_hwnd: isize) -> bool {
    lock_states().is_subclass_installed(raw_hwnd)
}

pub fn host_controlled_banner_tagged_consumed_count(raw_hwnd: isize) -> u64 {
    lock_states().tagged_consumed_count(raw_hwnd)
}

pub fn host_controlled_banner_tagged_consumption_snapshot(
    raw_hwnd: isize,
) -> TaggedConsumptionSnapshot {
    lock_states().tagged_consumption_snapshot(raw_hwnd)
}
