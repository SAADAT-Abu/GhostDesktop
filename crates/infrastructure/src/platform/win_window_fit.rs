//! @author kongweiguang

#[cfg(windows)]
use std::{ffi::c_void, mem::size_of};

#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
            MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_OEM_MINUS, VK_OEM_PLUS,
        },
        WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
            IsIconic, IsWindow, IsZoomed, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
            SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER,
            SendMessageTimeoutW, SetForegroundWindow, SetWindowPos, ShowWindow, WM_NULL,
        },
    },
};

use crate::{
    error::InfraError,
    platform::viewport_ledger::{WindowFitBackend, WindowRect, WindowState},
};

#[cfg(windows)]
const MAX_ZOOM_KEY_REPEAT: u32 = 12;

#[cfg(windows)]
const WINDOW_RESPONSE_TIMEOUT_MS: u32 = 300;

#[cfg(windows)]
fn guarded_window_operation(
    action: &'static str,
    current_thread: u32,
    mut identity: impl FnMut() -> (u32, u32),
    probe: impl FnOnce() -> bool,
    operation: impl FnOnce() -> Result<(), InfraError>,
) -> Result<(), InfraError> {
    let before = identity();
    if before.0 == 0 || before.1 == 0 || before.0 == current_thread {
        return Err(InfraError::SystemControl {
            action,
            reason: "The target window does not exist or is on the current thread, so it cannot be probed safely with a time limit".into(),
        });
    }
    if !probe() {
        return Err(InfraError::SystemControl {
            action,
            reason: format!(
                "The target window did not respond within {WINDOW_RESPONSE_TIMEOUT_MS} ms or has exited"
            ),
        });
    }
    if identity() != before {
        return Err(InfraError::SystemControl {
            action,
            reason: "The target window's thread or process changed during the probe".into(),
        });
    }
    operation()
}

pub const fn rect_from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> WindowRect {
    WindowRect::new(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    )
}

pub fn validate_hwnd_id(window_id: u64) -> Result<usize, InfraError> {
    if window_id == 0 {
        return Err(InfraError::invalid_input(
            "window_id",
            "The Windows window handle cannot be 0",
        ));
    }
    usize::try_from(window_id).map_err(|_| {
        InfraError::invalid_input(
            "window_id",
            "The Windows window handle exceeds this platform's pointer width",
        )
    })
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsWindowFitBackend;

impl WindowsWindowFitBackend {
    pub const fn new() -> Self {
        Self
    }

    #[cfg(windows)]
    fn resolve_live_hwnd(window_id: u64, action: &'static str) -> Result<HWND, InfraError> {
        let raw = validate_hwnd_id(window_id)?;
        let hwnd = HWND(raw as *mut c_void);
        // SAFETY: `IsWindow` safely tests any handle value and returns FALSE for destroyed or
        // invalid windows.
        let alive = unsafe { IsWindow(Some(hwnd)).as_bool() };
        if !alive {
            return Err(InfraError::SystemControl {
                action,
                reason: format!(
                    "Target window handle 0x{window_id:x} no longer exists or is closed"
                ),
            });
        }
        Ok(hwnd)
    }

    #[cfg(windows)]
    fn with_responsive_hwnd(
        window_id: u64,
        action: &'static str,
        operation: impl FnOnce(HWND) -> Result<(), InfraError>,
    ) -> Result<(), InfraError> {
        let hwnd = Self::resolve_live_hwnd(window_id, action)?;
        let identity = || {
            let mut pid = 0;
            let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            (thread, pid)
        };
        guarded_window_operation(
            action,
            unsafe { GetCurrentThreadId() },
            identity,
            || unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                    WINDOW_RESPONSE_TIMEOUT_MS,
                    None,
                )
                .0 != 0
            },
            || operation(hwnd),
        )
    }

    #[cfg(windows)]
    fn make_key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
        // SAFETY: `MapVirtualKeyW` is a table lookup with no pointers or external resources.
        let scan = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) } as u16;
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: if key_up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                    time: 0,
                    dwExtraInfo: ghostdesk_application::ports::media::GHOSTDESK_INJECTED_EXTRA_INFO,
                },
            },
        }
    }

    #[cfg(not(windows))]
    fn unsupported() -> InfraError {
        InfraError::Unsupported {
            feature: "win_window_fit",
            reason: "WindowsWindowFitBackend is only available on Windows".to_owned(),
        }
    }
}

#[cfg(windows)]
impl WindowFitBackend for WindowsWindowFitBackend {
    fn foreground_window(&self) -> Result<Option<u64>, InfraError> {
        // SAFETY: `GetForegroundWindow` takes no arguments and returns null when there is no
        // foreground window.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return Ok(None);
        }
        // SAFETY: `IsWindow` confirms the foreground window was not destroyed in the meantime.
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return Ok(None);
        }
        Ok(Some(hwnd.0 as usize as u64))
    }

    fn window_state(&self, window_id: u64) -> Result<Option<WindowState>, InfraError> {
        if window_id == 0 {
            return Ok(None);
        }
        let Ok(raw) = usize::try_from(window_id) else {
            return Ok(None);
        };
        let hwnd = HWND(raw as *mut c_void);
        // SAFETY: `IsWindow` validates the handle before its properties are read.
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return Ok(None);
        }

        let mut pid = 0u32;
        // SAFETY: `pid` is a valid stack reference and `hwnd` passed the liveness check.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid stack `RECT`; `GetWindowRect` writes only its four `i32`
        // fields.
        if let Err(err) = unsafe { GetWindowRect(hwnd, &mut rect) } {
            // SAFETY: The window may close between calls; checking again avoids reporting a normal
            // close as an error.
            if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
                return Ok(None);
            }
            return Err(InfraError::SystemControl {
                action: "win_window_state",
                reason: format!("Failed to read the window rectangle: {err}"),
            });
        }
        // SAFETY: `IsZoomed`/`IsIconic` only read style bits of a checked handle.
        let maximized = unsafe { IsZoomed(hwnd).as_bool() };
        // SAFETY: Same as above.
        let minimized = unsafe { IsIconic(hwnd).as_bool() };
        let bounds = if maximized || minimized {
            normal_bounds(hwnd)?
        } else {
            rect_from_ltrb(rect.left, rect.top, rect.right, rect.bottom)
        };

        Ok(Some(WindowState {
            pid,
            rect: bounds,
            maximized,
            minimized,
        }))
    }

    fn set_rect(&self, window_id: u64, rect: WindowRect) -> Result<(), InfraError> {
        let width = rect.width.max(1);
        let height = rect.height.max(1);
        // SAFETY: `hwnd` is live; `SWP_NOZORDER | SWP_NOACTIVATE` keeps the Z-order and focus
        // unchanged.
        Self::with_responsive_hwnd(window_id, "win_set_rect", |hwnd| {
            unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    rect.x,
                    rect.y,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            }
            .map_err(|err| InfraError::SystemControl {
                action: "win_set_rect",
                reason: format!("SetWindowPos failed: {err}"),
            })
        })
    }

    fn restore_normal(&self, window_id: u64) -> Result<(), InfraError> {
        Self::with_responsive_hwnd(window_id, "win_restore_normal", |hwnd| {
            let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
            Ok(())
        })
    }

    fn set_maximized(&self, window_id: u64) -> Result<(), InfraError> {
        Self::with_responsive_hwnd(window_id, "win_set_maximized", |hwnd| {
            let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            Ok(())
        })
    }

    fn set_minimized(&self, window_id: u64) -> Result<(), InfraError> {
        Self::with_responsive_hwnd(window_id, "win_set_minimized", |hwnd| {
            let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
            Ok(())
        })
    }

    fn send_zoom_steps(&self, window_id: u64, steps: i32) -> Result<(), InfraError> {
        if steps == 0 {
            return Ok(());
        }
        let hwnd = Self::resolve_live_hwnd(window_id, "win_send_zoom_steps")?;
        let vk = if steps > 0 { VK_OEM_PLUS } else { VK_OEM_MINUS };
        let count = steps.unsigned_abs().min(MAX_ZOOM_KEY_REPEAT);

        // SAFETY: `hwnd` is live; raising it only directs keyboard focus there, and failure is
        // harmless.
        unsafe {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }

        let inputs = [
            Self::make_key_input(VK_CONTROL, false),
            Self::make_key_input(vk, false),
            Self::make_key_input(vk, true),
            Self::make_key_input(VK_CONTROL, true),
        ];
        let stride = i32::try_from(size_of::<INPUT>()).map_err(|_| {
            InfraError::invalid_input("INPUT", "The INPUT struct size exceeds the Win32 i32 range")
        })?;

        for _ in 0..count {
            // SAFETY: `inputs` is a fully initialized `INPUT` array and `stride ==
            // size_of::<INPUT>()`.
            dispatch_zoom(&inputs, |batch| unsafe { SendInput(batch, stride) })?;
        }
        Ok(())
    }
}

#[cfg(windows)]
fn normal_bounds(hwnd: HWND) -> Result<WindowRect, InfraError> {
    use windows::Win32::{
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect},
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongW, GetWindowPlacement, WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
        },
    };
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.map_err(|err| {
        InfraError::SystemControl {
            action: "win_window_state",
            reason: format!("Failed to read the normal window placement: {err}"),
        }
    })?;
    let rect = placement.rcNormalPosition;
    let mut bounds = rect_from_ltrb(rect.left, rect.top, rect.right, rect.bottom);
    if unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 == 0 {
        let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            return Err(InfraError::SystemControl {
                action: "win_window_state",
                reason: "Cannot read the target screen work area".into(),
            });
        }
        bounds.x += info.rcWork.left - info.rcMonitor.left;
        bounds.y += info.rcWork.top - info.rcMonitor.top;
    }
    Ok(bounds)
}

#[cfg(windows)]
fn dispatch_zoom(
    inputs: &[INPUT; 4],
    mut send: impl FnMut(&[INPUT]) -> u32,
) -> Result<(), InfraError> {
    let sent = send(inputs);
    if sent == 4 {
        return Ok(());
    }
    let key_up = sent != 2 || send(&inputs[2..3]) == 1;
    let ctrl_up = sent == 0 || send(&inputs[3..]) == 1;
    Err(InfraError::SystemControl {
        action: "win_send_zoom_steps",
        reason: format!(
            "SendInput only injected {sent}/4 events, zoom key released={key_up}, Ctrl released={ctrl_up}"
        ),
    })
}

#[cfg(all(test, windows))]
#[path = "../../tests/unit/zoom_dispatch.rs"]
mod zoom_tests;

#[cfg(all(test, windows))]
#[path = "../../tests/unit/window_response.rs"]
mod response_tests;

#[cfg(not(windows))]
impl WindowFitBackend for WindowsWindowFitBackend {
    fn foreground_window(&self) -> Result<Option<u64>, InfraError> {
        Ok(None)
    }

    fn window_state(&self, _window_id: u64) -> Result<Option<WindowState>, InfraError> {
        Ok(None)
    }

    fn set_rect(&self, _window_id: u64, _rect: WindowRect) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn restore_normal(&self, _window_id: u64) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn set_maximized(&self, _window_id: u64) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn set_minimized(&self, _window_id: u64) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn send_zoom_steps(&self, _window_id: u64, _steps: i32) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }
}
