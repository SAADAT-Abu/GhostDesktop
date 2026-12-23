//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, OnceLock},
};

use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint},
    UI::{
        HiDpi::{GetDpiForSystem, GetDpiForWindow},
        WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, IsWindowVisible, SPI_GETWORKAREA,
            SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
            SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
            SystemParametersInfoW, WDA_NONE, WS_EX_NOACTIVATE,
        },
    },
};

pub use super::controlled_banner_input::TaggedConsumptionSnapshot;
use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerInputState, BannerOutcome, InputOrigin,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BannerScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WorkAreaRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub(crate) const BANNER_WIDTH_DIP: i32 = 388;
pub(crate) const BANNER_HEIGHT_DIP: i32 = 44;
pub(crate) const BANNER_BOTTOM_MARGIN_DIP: i32 = 16;
const STANDARD_DPI: f64 = 96.0;

pub(crate) fn compute_banner_rect_in_work_area(
    work: WorkAreaRect,
    dpi: u32,
    width_dip: i32,
    height_dip: i32,
    margin_dip: i32,
) -> BannerScreenRect {
    let effective_dpi = if dpi == 0 { STANDARD_DPI as u32 } else { dpi };
    let scale = f64::from(effective_dpi) / STANDARD_DPI;
    let scale_dip = |dip: i32| ((f64::from(dip) * scale).round() as i64).max(0);
    let desired_width = scale_dip(width_dip).max(1);
    let desired_height = scale_dip(height_dip).max(1);
    let margin = scale_dip(margin_dip);
    let work_width = (i64::from(work.right) - i64::from(work.left)).max(1);
    let work_height = (i64::from(work.bottom) - i64::from(work.top)).max(1);
    let width = desired_width.min(work_width);
    let height = desired_height.min(work_height);
    let x = i64::from(work.left) + ((work_width - width) / 2).max(0);
    let y = (i64::from(work.bottom) - margin - height).max(i64::from(work.top));
    BannerScreenRect {
        x: x as i32,
        y: y as i32,
        width: width as i32,
        height: height as i32,
    }
}

pub(crate) fn compute_banner_rect_for_observed_dpi(
    work: WorkAreaRect,
    initial_dpi: u32,
    observed_dpi: u32,
) -> BannerScreenRect {
    let effective_dpi = if observed_dpi == 0 {
        initial_dpi
    } else {
        observed_dpi
    };
    compute_banner_rect_in_work_area(
        work,
        effective_dpi,
        BANNER_WIDTH_DIP,
        BANNER_HEIGHT_DIP,
        BANNER_BOTTOM_MARGIN_DIP,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConfigurePlan {
    pub generation: usize,
    pub install_subclass: bool,
}

#[derive(Debug)]
pub(crate) struct BannerWindowEntry {
    pub generation: usize,
    pub subclass_installed: bool,
    pub positioned: bool,
    pub input: BannerInputState,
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
    let first = compute_banner_rect_in_work_area(
        work,
        initial_dpi,
        BANNER_WIDTH_DIP,
        BANNER_HEIGHT_DIP,
        BANNER_BOTTOM_MARGIN_DIP,
    );
    if !set_banner_window_rect(hwnd, first) {
        tracing::warn!("Failed to place the being-controlled banner (SetWindowPos returned 0)");
        return false;
    }
    let observed_dpi = window_dpi(hwnd);
    let final_rect = compute_banner_rect_for_observed_dpi(work, initial_dpi, observed_dpi);
    if final_rect != first && !set_banner_window_rect(hwnd, final_rect) {
        tracing::warn!("The second placement for mixed DPI failed (SetWindowPos returned 0)");
        return false;
    }
    lock_states().mark_positioned(raw_hwnd);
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
