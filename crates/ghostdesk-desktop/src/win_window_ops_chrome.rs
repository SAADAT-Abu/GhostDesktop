//! @author kongweiguang

#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(windows)]
#[path = "win_controlled_banner_input.rs"]
mod controlled_banner_input;
#[cfg(windows)]
#[path = "win_controlled_banner_subclass.rs"]
mod controlled_banner_subclass;
#[cfg(windows)]
#[path = "win_controlled_banner_layout.rs"]
mod layout;

#[cfg(windows)]
pub use layout::{
    TaggedConsumptionSnapshot, active_host_controlled_banner_local_press_generation,
    configure_host_controlled_banner_native_window, host_controlled_banner_tagged_consumed_count,
    host_controlled_banner_tagged_consumption_snapshot, is_host_controlled_banner_input_installed,
    position_host_controlled_banner_initial, show_host_controlled_banner_no_activate,
    take_host_controlled_banner_action_authorization,
    take_host_controlled_banner_action_authorization_for_generation,
};

pub(crate) fn focus_session(window: &mut gpui_kit::Window) {
    #[cfg(windows)]
    if let Some(hwnd) = resolve_verified_gpui_hwnd(window) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, ShowWindow};
        focus_in_order(
            unsafe { IsIconic(hwnd) != 0 },
            || unsafe {
                ShowWindow(hwnd, SW_RESTORE);
            },
            || window.activate_window(),
        );
        return;
    }
    window.activate_window();
}

#[cfg(windows)]
fn focus_in_order(iconic: bool, restore: impl FnOnce(), activate: impl FnOnce()) {
    if iconic {
        restore();
    }
    activate();
}

#[cfg(all(test, windows))]
#[path = "../tests/suites/focus_session.rs"]
mod focus_tests;

#[cfg(all(test, windows))]
#[path = "../tests/suites/controlled_banner_input_gesture.rs"]
mod controlled_banner_input_gesture_tests;
#[cfg(all(test, windows))]
#[path = "../tests/suites/controlled_banner_input_layout.rs"]
mod controlled_banner_input_layout_tests;
#[cfg(all(test, windows))]
#[path = "../tests/suites/controlled_banner_input.rs"]
mod controlled_banner_input_tests;

#[cfg(windows)]
fn resolve_verified_gpui_hwnd(
    window: &gpui_kit::Window,
) -> Option<windows_sys::Win32::Foundation::HWND> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    resolve_verified_own_raw_hwnd(win32.hwnd.get())
}

#[cfg(windows)]
fn resolve_verified_own_raw_hwnd(raw_hwnd: isize) -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

    if raw_hwnd == 0 {
        return None;
    }
    let hwnd = raw_hwnd as windows_sys::Win32::Foundation::HWND;
    // SAFETY: Read-only check that the handle is live and ours.
    unsafe {
        if IsWindow(hwnd) == 0 {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid != std::process::id() {
            return None;
        }
    }
    Some(hwnd)
}

pub fn hide_console_window_to_tray(window: &gpui_kit::Window) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindowAsync};

        let Some(hwnd) = resolve_verified_gpui_hwnd(window) else {
            return false;
        };
        // SAFETY: hwnd was verified; ShowWindowAsync avoids re-entering WndProc inside WM_CLOSE.
        unsafe {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
        true
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_window_ops::hide_console_window(window)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = window;
        false
    }
}

pub fn restore_console_window_from_tray(window: &gpui_kit::Window) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, ShowWindowAsync,
        };

        let Some(hwnd) = resolve_verified_gpui_hwnd(window) else {
            return false;
        };
        // SAFETY: hwnd was verified; shows it asynchronously only when minimized or hidden, so a
        // maximized window is not shrunk.
        unsafe {
            if IsIconic(hwnd) != 0 {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                return true;
            }
            if IsWindowVisible(hwnd) == 0 {
                let _ = ShowWindowAsync(hwnd, SW_SHOW);
                return true;
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_window_ops::restore_console_window(window)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = window;
        false
    }
}

#[cfg(windows)]
pub(crate) fn controlled_banner_window_hwnd(window: &gpui_kit::Window) -> Option<isize> {
    resolve_verified_gpui_hwnd(window).map(|hwnd| hwnd as isize)
}

#[cfg(windows)]
pub(crate) fn position_host_controlled_banner_window_initial(window: &gpui_kit::Window) -> bool {
    resolve_verified_gpui_hwnd(window)
        .is_some_and(|hwnd| position_host_controlled_banner_initial(hwnd as isize))
}

#[cfg(windows)]
pub(crate) fn show_host_controlled_banner_window_no_activate(window: &gpui_kit::Window) -> bool {
    resolve_verified_gpui_hwnd(window)
        .is_some_and(|hwnd| show_host_controlled_banner_no_activate(hwnd as isize))
}

pub fn configure_host_controlled_banner_window(window: &gpui_kit::Window) -> bool {
    #[cfg(windows)]
    {
        match resolve_verified_gpui_hwnd(window) {
            Some(hwnd) => configure_host_controlled_banner_native_window(hwnd as isize),
            None => false,
        }
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_window_ops::configure_controlled_banner(window);
        true
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = window;
        true
    }
}
