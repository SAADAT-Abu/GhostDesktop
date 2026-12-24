//! @author kongweiguang

#[path = "win_window_ops_chrome.rs"]
mod chrome;

use ghostdesk_domain::SessionId;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(crate) use chrome::focus_session;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use chrome::position_host_controlled_banner_window_initial;
#[cfg(any(target_os = "macos", test))]
pub(crate) use chrome::{MAC_BANNER_BOTTOM_MARGIN_PT, compute_mac_banner_bottom_center_origin};
#[cfg(windows)]
pub use chrome::{
    TaggedConsumptionSnapshot, active_host_controlled_banner_local_press_generation,
    apply_host_controlled_banner_layout, configure_host_controlled_banner_native_window,
    host_controlled_banner_tagged_consumed_count,
    host_controlled_banner_tagged_consumption_snapshot, is_host_controlled_banner_input_installed,
    position_host_controlled_banner_initial, position_host_controlled_banner_initial_with_prefs,
    reset_host_controlled_banner_avoidance, show_host_controlled_banner_no_activate,
    take_host_controlled_banner_action_authorization,
    take_host_controlled_banner_action_authorization_for_generation,
};
#[cfg(windows)]
pub(crate) use chrome::{
    apply_host_controlled_banner_window_layout, controlled_banner_window_hwnd,
    reset_host_controlled_banner_window_avoidance,
    set_host_controlled_banner_window_anchor_callback,
    show_host_controlled_banner_window_no_activate,
};
pub use chrome::{
    configure_host_controlled_banner_window, hide_console_window_to_tray,
    restore_console_window_from_tray,
};

#[cfg(windows)]
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

const MINI_WINDOW_WIDTH: i32 = 520;
const MINI_WINDOW_HEIGHT: i32 = 340;
const STANDARD_DPI: f32 = 96.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SessionWindowTarget {
    pub session_id: SessionId,
    pub secondary_display_id: Option<u16>,
    pub win32_hwnd: Option<isize>,
    pub x11_window: Option<u64>,
    pub appkit_ns_view: Option<usize>,
}

impl SessionWindowTarget {
    pub fn headless(session_id: SessionId) -> Self {
        Self {
            session_id,
            secondary_display_id: None,
            win32_hwnd: None,
            x11_window: None,
            appkit_ns_view: None,
        }
    }

    pub fn from_gpui_window(
        session_id: SessionId,
        secondary_display_id: Option<u16>,
        window: &gpui_kit::Window,
    ) -> Self {
        let mut win32_hwnd = None;
        let mut x11_window = None;
        let mut appkit_ns_view = None;
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            match handle.as_raw() {
                RawWindowHandle::Win32(h) => {
                    win32_hwnd = Some(h.hwnd.get());
                }
                RawWindowHandle::AppKit(h) => {
                    appkit_ns_view = Some(h.ns_view.as_ptr() as usize);
                }
                RawWindowHandle::Xlib(h) => {
                    #[cfg(all(target_pointer_width = "64", not(windows)))]
                    let win_id = h.window;
                    #[cfg(any(windows, not(target_pointer_width = "64")))]
                    let win_id = u64::from(h.window);
                    x11_window = Some(win_id);
                }
                RawWindowHandle::Xcb(h) => {
                    x11_window = Some(u64::from(h.window.get()));
                }
                _ => {}
            }
        }
        Self {
            session_id,
            secondary_display_id,
            win32_hwnd,
            x11_window,
            appkit_ns_view,
        }
    }
}

pub fn scale_mini_window_size_for_dpi(dpi: u32) -> (i32, i32) {
    let scale = if dpi > 0 {
        dpi as f32 / STANDARD_DPI
    } else {
        1.0
    };
    let width = ((MINI_WINDOW_WIDTH as f32) * scale).round() as i32;
    let height = ((MINI_WINDOW_HEIGHT as f32) * scale).round() as i32;
    (width.max(1), height.max(1))
}

#[cfg(windows)]
fn mini_window_physical_size(hwnd: windows_sys::Win32::Foundation::HWND) -> (i32, i32) {
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    // SAFETY: `hwnd` is valid and ours; `GetDpiForWindow` is a read-only query.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    scale_mini_window_size_for_dpi(dpi)
}

#[cfg(windows)]
type SavedWindowRect = (i32, i32, i32, i32);

#[cfg(windows)]
type WindowRectKey = (SessionId, Option<u16>);

#[cfg(windows)]
static SAVED_MINI_RECTS: OnceLock<Mutex<HashMap<WindowRectKey, SavedWindowRect>>> = OnceLock::new();

#[cfg(windows)]
fn saved_mini_rects() -> &'static Mutex<HashMap<WindowRectKey, SavedWindowRect>> {
    SAVED_MINI_RECTS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(windows)]
pub fn set_session_window_always_on_top(
    target: &SessionWindowTarget,
    enabled: bool,
) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };

    let hwnd = resolve_verified_own_hwnd(target)?;
    let insert_after = if enabled {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    // SAFETY: `hwnd` is this session's verified window; only its Z-order changes.
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            insert_after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    if ok == 0 {
        return Err(
            "Failed to set the session window always on top state (SetWindowPos returned 0)"
                .to_owned(),
        );
    }
    Ok(())
}

#[cfg(windows)]
pub fn set_session_window_opacity(
    target: &SessionWindowTarget,
    opacity: f32,
) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongW,
        WS_EX_LAYERED,
    };

    let hwnd = resolve_verified_own_hwnd(target)?;
    let clamped = if opacity.is_finite() {
        opacity.clamp(0.4, 1.0)
    } else {
        1.0
    };
    let alpha = (clamped * 255.0).round().clamp(0.0, 255.0) as u8;

    // SAFETY: `hwnd` is valid and ours; switches `WS_EX_LAYERED` and alpha as layered windows
    // require.
    unsafe {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let layered_bit = WS_EX_LAYERED as i32;
        if alpha < 255 {
            if (ex_style & layered_bit) == 0 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style | layered_bit);
            }
            if SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) == 0 {
                return Err(
                    "Failed to apply the session window opacity (SetLayeredWindowAttributes returned 0)".to_owned(),
                );
            }
        } else if (ex_style & layered_bit) != 0 {
            let _ = SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style & !layered_bit);
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn set_session_window_mini_mode(
    target: &SessionWindowTarget,
    enabled: bool,
) -> Result<(), String> {
    use windows_sys::Win32::{
        Foundation::RECT,
        UI::WindowsAndMessaging::{
            GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST, IsWindow, IsZoomed, SW_RESTORE,
            SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
            ShowWindowAsync,
        },
    };

    let hwnd = resolve_verified_own_hwnd(target)?;
    let (mini_width, mini_height) = mini_window_physical_size(hwnd);
    let key = (target.session_id, target.secondary_display_id);

    let (insert_after, x, y, width, height, flags) = if enabled {
        // SAFETY: `hwnd` is valid and ours; reads the frame so it can be restored when leaving mini
        // mode.
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return Err(
                "Failed to read the session window position (GetWindowRect returned 0)".to_owned(),
            );
        }
        if let Ok(mut guard) = saved_mini_rects().lock() {
            guard
                .entry(key)
                .or_insert((rect.left, rect.top, rect.right, rect.bottom));
        }
        (
            HWND_TOPMOST,
            rect.left,
            rect.top,
            mini_width,
            mini_height,
            SWP_NOACTIVATE,
        )
    } else {
        let saved = saved_mini_rects()
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(&key));
        if let Some((left, top, right, bottom)) = saved {
            (
                HWND_NOTOPMOST,
                left,
                top,
                (right - left).max(mini_width),
                (bottom - top).max(mini_height),
                SWP_NOACTIVATE,
            )
        } else {
            (
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        }
    };

    if crate::session_bridge::is_real_gui_thread() {
        let raw_hwnd = hwnd as isize;
        let raw_after = insert_after as isize;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(8));
            let h = raw_hwnd as windows_sys::Win32::Foundation::HWND;
            let after = raw_after as windows_sys::Win32::Foundation::HWND;
            // SAFETY: The window is checked first; `SWP_ASYNCWINDOWPOS` posts the resize so
            // `WM_SIZE` runs after the GPUI input callback returns.
            unsafe {
                if IsWindow(h) == 0 {
                    return;
                }
                if enabled && IsZoomed(h) != 0 {
                    let _ = ShowWindowAsync(h, SW_RESTORE);
                }
                let _ = SetWindowPos(h, after, x, y, width, height, flags | SWP_ASYNCWINDOWPOS);
            }
        });
        return Ok(());
    }

    // SAFETY: Off the GUI thread, size and topmost level are changed synchronously.
    let ok = unsafe {
        if enabled && IsZoomed(hwnd) != 0 {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        SetWindowPos(hwnd, insert_after, x, y, width, height, flags)
    };
    if ok == 0 {
        return Err(if enabled {
            "Failed to switch the session mini window mode (SetWindowPos returned 0)".to_owned()
        } else {
            "Failed to exit the session mini window mode (SetWindowPos returned 0)".to_owned()
        });
    }
    Ok(())
}

pub fn clear_saved_mini_window_rect(target: &SessionWindowTarget) {
    #[cfg(windows)]
    if let Ok(mut guard) = saved_mini_rects().lock() {
        guard.remove(&(target.session_id, target.secondary_display_id));
    }
    #[cfg(not(windows))]
    let _ = target;
}

#[cfg(windows)]
pub(crate) fn resolve_verified_own_hwnd(
    target: &SessionWindowTarget,
) -> Result<windows_sys::Win32::Foundation::HWND, String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

    let raw = target.win32_hwnd.filter(|val| *val != 0).ok_or_else(|| {
        "The current session is not bound to a valid native window handle yet".to_owned()
    })?;
    let hwnd = raw as windows_sys::Win32::Foundation::HWND;

    // SAFETY: `IsWindow` and `GetWindowThreadProcessId` are read-only checks that the handle is
    // live and ours.
    unsafe {
        if IsWindow(hwnd) == 0 {
            return Err(
                "The target remote session window is closed or its handle is invalid".to_owned(),
            );
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid != std::process::id() {
            return Err("The target window handle does not belong to the current GhostDesk process; refused to modify window properties".to_owned());
        }
    }
    Ok(hwnd)
}

pub fn set_foreground_window_always_on_top(enabled: bool) -> Result<(), String> {
    let _ = enabled;
    Err("Change the always on top state through set_session_window_always_on_top bound to the exact session window handle".to_owned())
}

pub fn set_foreground_window_opacity(opacity: f32) -> Result<(), String> {
    let _ = opacity;
    Err("Change the window opacity through set_session_window_opacity bound to the exact session window handle".to_owned())
}

pub fn set_foreground_window_mini_mode(enabled: bool, session_id: SessionId) -> Result<(), String> {
    set_session_window_mini_mode(&SessionWindowTarget::headless(session_id), enabled)
}

#[cfg(target_os = "macos")]
pub fn set_session_window_always_on_top(
    target: &SessionWindowTarget,
    enabled: bool,
) -> Result<(), String> {
    crate::mac_window_ops::set_always_on_top(target.appkit_ns_view, enabled)
}

#[cfg(target_os = "macos")]
pub fn set_session_window_opacity(
    target: &SessionWindowTarget,
    opacity: f32,
) -> Result<(), String> {
    crate::mac_window_ops::set_opacity(target.appkit_ns_view, opacity)
}

#[cfg(target_os = "macos")]
pub fn set_session_window_mini_mode(
    target: &SessionWindowTarget,
    enabled: bool,
) -> Result<(), String> {
    crate::mac_window_ops::set_mini_mode(
        target.session_id,
        target.secondary_display_id,
        target.appkit_ns_view,
        enabled,
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_session_window_always_on_top(
    _target: &SessionWindowTarget,
    _enabled: bool,
) -> Result<(), String> {
    Err("This platform does not support native always on top yet".to_owned())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_session_window_opacity(
    _target: &SessionWindowTarget,
    _opacity: f32,
) -> Result<(), String> {
    Err("This platform does not support native window opacity adjustment yet".to_owned())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_session_window_mini_mode(
    _target: &SessionWindowTarget,
    _enabled: bool,
) -> Result<(), String> {
    Err("This platform does not support the native compact mini window mode yet".to_owned())
}
