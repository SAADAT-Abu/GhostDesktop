//! @author kongweiguang

#![cfg(windows)]

#[path = "win_privacy_curtain_mag.rs"]
mod mag;

use std::mem::size_of;

use tracing::warn;

pub(crate) use mag::{force_show_windows_system_cursor, set_windows_system_cursor_hidden};

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, InvalidateRect,
            MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, UpdateWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GetSystemMetrics,
            GetTopWindow, GetWindow, HWND_TOPMOST, LWA_ALPHA, MA_NOACTIVATE, PostMessageW,
            RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
            WINDOW_DISPLAY_AFFINITY, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND,
            WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
    core::PCWSTR,
};

use crate::{
    error::InfraError,
    platform::win_privacy_curtain_render::{
        invalidate_curtain_for_dpi_change, paint_curtain_window,
    },
};

pub(crate) const WM_APP_CURTAIN_DISPLAY_CHANGE: u32 = WM_APP + 0x42;
const WDA_EXCLUDE_FROM_CAPTURE: WINDOW_DISPLAY_AFFINITY = WINDOW_DISPLAY_AFFINITY(0x0000_0011);
const HTTRANSPARENT_RESULT: isize = -1;

pub(crate) fn init_window_classes_and_cmd_hwnd() -> Result<(HINSTANCE, HWND), InfraError> {
    // SAFETY: Gets the module handle of this process.
    let module = unsafe { GetModuleHandleW(None) }.map_err(|err| InfraError::SystemControl {
        action: "privacy_screen",
        reason: format!("Failed to get the current module handle: {err}"),
    })?;
    let hinstance = HINSTANCE::from(module);
    let curtain_class = to_wide_null("GhostDeskPrivacyCurtainWnd");
    let cmd_class = to_wide_null("GhostDeskPrivacyCmdWnd");

    let curtain_wc = WNDCLASSW {
        lpfnWndProc: Some(curtain_wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(curtain_class.as_ptr()),
        ..Default::default()
    };
    let cmd_wc = WNDCLASSW {
        lpfnWndProc: Some(cmd_wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(cmd_class.as_ptr()),
        ..Default::default()
    };
    // SAFETY: Registers a private window class; an already-registered error is ignored.
    unsafe {
        let _ = RegisterClassW(&curtain_wc);
        let _ = RegisterClassW(&cmd_wc);
    }

    let title = to_wide_null("GhostDesk Privacy Command");
    // SAFETY: Creates a hidden control window for cross-thread commands and `WM_DISPLAYCHANGE`.
    let cmd_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR(cmd_class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|err| InfraError::SystemControl {
        action: "privacy_screen",
        reason: format!("Failed to create the hidden privacy command window: {err}"),
    })?;
    Ok((hinstance, cmd_hwnd))
}

pub(crate) fn spawn_curtain_windows_for_all_monitors(
    hinstance: HINSTANCE,
    pending_reclaim: &mut Vec<HWND>,
) -> Result<Vec<HWND>, InfraError> {
    let rects = enumerate_active_monitor_rects()?;
    let class_name = to_wide_null("GhostDeskPrivacyCurtainWnd");
    let title = to_wide_null("GhostDesk Privacy Curtain");
    let mut created = Vec::with_capacity(rects.len());
    let ex_style =
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;

    let cleanup = |created: &mut Vec<HWND>, pending: &mut Vec<HWND>, reason: &str| {
        if destroy_curtain_windows(created).is_err() {
            pending.append(created);
        }
        InfraError::SystemControl {
            action: "privacy_screen",
            reason: reason.to_owned(),
        }
    };

    for rect in rects {
        let width = rect.right.saturating_sub(rect.left).max(1);
        let height = rect.bottom.saturating_sub(rect.top).max(1);
        // SAFETY: Creates the window hidden and shows it only after `WDA_EXCLUDEFROMCAPTURE` is
        // verified.
        let hwnd = match unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                rect.left,
                rect.top,
                width,
                height,
                None,
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(h) => h,
            Err(err) => {
                return Err(cleanup(
                    &mut created,
                    pending_reclaim,
                    &format!("Failed to create the full-screen privacy window: {err}"),
                ));
            }
        };
        created.push(hwnd);

        // SAFETY: Sets an opaque layered attribute and strictly verifies `WDA_EXCLUDEFROMCAPTURE`.
        if let Err(err) = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) } {
            return Err(cleanup(
                &mut created,
                pending_reclaim,
                &format!("Failed to set the privacy window opacity: {err}"),
            ));
        }
        if let Err(err) = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDE_FROM_CAPTURE) } {
            return Err(cleanup(
                &mut created,
                pending_reclaim,
                &format!("Enabling WDA_EXCLUDEFROMCAPTURE failed (requires Win10 2004+): {err}"),
            ));
        }
        // SAFETY: Shows the window topmost without focus and paints it synchronously.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                width,
                height,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = UpdateWindow(hwnd);
        }
    }
    Ok(created)
}

pub(crate) fn are_all_curtains_above(curtains: &[HWND], intruder: HWND) -> bool {
    if curtains.is_empty() {
        return true;
    }
    let mut remaining = curtains.len();
    // SAFETY: Scans at most 256 Z-order levels down from the desktop's top window.
    let mut current = unsafe { GetTopWindow(None).unwrap_or_default() };
    for _ in 0..256 {
        if current.is_invalid() || current == intruder {
            return false;
        }
        if curtains.contains(&current) {
            remaining -= 1;
            if remaining == 0 {
                return true;
            }
        }
        current = unsafe { GetWindow(current, GW_HWNDNEXT).unwrap_or_default() };
    }
    false
}

pub(crate) fn raise_curtain_windows_topmost(curtains: &[HWND]) {
    for &hwnd in curtains {
        if !hwnd.is_invalid() {
            // SAFETY: Keeps keyboard focus unchanged and only refreshes the `HWND_TOPMOST` order.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
    }
}

pub(crate) fn destroy_curtain_windows(curtain_hwnds: &mut Vec<HWND>) -> Result<(), InfraError> {
    let mut failed = Vec::new();
    for hwnd in curtain_hwnds.drain(..) {
        if hwnd.is_invalid() {
            continue;
        }
        // SAFETY: Destroys only curtain windows created by this thread.
        if unsafe { DestroyWindow(hwnd) }.is_err() {
            failed.push(hwnd);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        let remaining = failed.len();
        *curtain_hwnds = failed;
        Err(InfraError::SystemControl {
            action: "privacy_screen",
            reason: format!(
                "Destroying the privacy curtain windows failed ({remaining} window handles kept for retry)"
            ),
        })
    }
}

struct MonitorEnumState {
    rects: Vec<RECT>,
    incomplete: bool,
}

fn enumerate_active_monitor_rects() -> Result<Vec<RECT>, InfraError> {
    let mut state = MonitorEnumState {
        rects: Vec::new(),
        incomplete: false,
    };
    let ptr = (&mut state as *mut MonitorEnumState) as isize;
    // SAFETY: Enumerates monitor rectangles synchronously; the state object outlives the call.
    let enumerated =
        unsafe { EnumDisplayMonitors(None, None, Some(monitor_enum_proc), LPARAM(ptr)).as_bool() };
    if !enumerated || state.incomplete {
        return Err(InfraError::SystemControl {
            action: "privacy_screen",
            reason: "The display monitor enumeration is incomplete; refused to cover only some of the screens".to_owned(),
        });
    }
    if state.rects.is_empty() {
        // SAFETY: Falls back to the full virtual desktop when no monitor is enumerated.
        unsafe {
            let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let width = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let height = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            state.rects.push(RECT {
                left,
                top,
                right: left.saturating_add(width),
                bottom: top.saturating_add(height),
            });
        }
    }
    Ok(state.rects)
}

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> windows::core::BOOL {
    let state_ptr = lparam.0 as *mut MonitorEnumState;
    if state_ptr.is_null() {
        return windows::core::BOOL(0);
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmonitor, &mut info).as_bool() } {
        unsafe { (*state_ptr).rects.push(info.rcMonitor) };
    } else {
        unsafe { (*state_ptr).incomplete = true };
    }
    windows::core::BOOL(1)
}

unsafe extern "system" fn cmd_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DISPLAYCHANGE {
        let _ = unsafe {
            PostMessageW(
                Some(hwnd),
                WM_APP_CURTAIN_DISPLAY_CHANGE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn curtain_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT_RESULT),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => {
            paint_curtain_window(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Err(err) = sync_curtain_rect_to_monitor(hwnd) {
                warn!(
                    "The privacy cover failed to follow a DPI change; requested a rebuild: {err}"
                );
                crate::platform::win_privacy_curtain_gui::request_curtain_rebuild_from_window();
            }
            invalidate_curtain_for_dpi_change(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn sync_curtain_rect_to_monitor(hwnd: HWND) -> Result<(), InfraError> {
    // SAFETY: Queries the nearest monitor.
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmonitor, &mut info).as_bool() } {
        return Err(InfraError::SystemControl {
            action: "privacy_screen",
            reason: "Failed to read the monitor info after the DPI change".to_owned(),
        });
    }
    let rect = info.rcMonitor;
    let width = rect.right.saturating_sub(rect.left).max(1);
    let height = rect.bottom.saturating_sub(rect.top).max(1);
    // SAFETY: Moves the curtain from its creating thread to the new physical rectangle without
    // taking focus.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            rect.left,
            rect.top,
            width,
            height,
            SWP_NOACTIVATE,
        )
    }
    .map_err(|err| InfraError::SystemControl {
        action: "privacy_screen",
        reason: format!("Failed to sync the curtain window geometry after the DPI change: {err}"),
    })
}

fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
