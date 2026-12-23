//! @author kongweiguang

use super::*;
use std::time::Duration;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput,
};

fn try_send_mouse_button(flags: u32, extra: usize) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: extra,
            },
        },
    };
    // SAFETY: input is fully initialized and outlives the SendInput call.
    unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) == 1 }
}

struct CursorRestore {
    original: POINT,
}

impl Drop for CursorRestore {
    fn drop(&mut self) {
        // SAFETY: Only restores the cursor position from before the test; nothing is clicked.
        unsafe {
            let _ = SetCursorPos(self.original.x, self.original.y);
        }
    }
}

#[derive(Default)]
struct MouseButtonReleaseGuard {
    pressed: bool,
}

impl MouseButtonReleaseGuard {
    fn mark_pressed(&mut self) {
        self.pressed = true;
    }

    fn released(&mut self) {
        self.pressed = false;
    }
}

impl Drop for MouseButtonReleaseGuard {
    fn drop(&mut self) {
        if self.pressed {
            let _ = try_send_mouse_button(MOUSEEVENTF_LEFTUP, 0);
        }
    }
}

fn send_mouse_button(flags: u32, extra: usize, release_guard: &mut MouseButtonReleaseGuard) {
    let sent = try_send_mouse_button(flags, extra);
    if sent && flags == MOUSEEVENTF_LEFTDOWN {
        release_guard.mark_pressed();
    }
    assert!(
        sent,
        "SendInput should actually inject 1 mouse button input flags={flags} extra={extra}"
    );
    if sent && flags == MOUSEEVENTF_LEFTUP {
        release_guard.released();
    }
}

fn verify_sendinput_extra_info_distinction() {
    let mut original: POINT = unsafe { std::mem::zeroed() };
    assert_ne!(unsafe { GetCursorPos(&mut original) }, 0);
    let _cursor_restore = CursorRestore { original };
    let window = TestWindow::create(
        false,
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        original.x - 194,
        original.y - 22,
        388,
        44,
    );
    let hwnd = window.hwnd();
    assert_eq!(
        unsafe { IsWindowVisible(hwnd) },
        0,
        "real SendInput test window must be created hidden first"
    );
    assert!(configure_host_controlled_banner_native_window(window.raw()));
    assert!(show_host_controlled_banner_no_activate(window.raw()));
    assert_ne!(
        unsafe { IsWindowVisible(hwnd) },
        0,
        "configured test window must be shown via no-activate ShowWindow"
    );
    let rect = window_rect(hwnd);
    let center = POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    };
    let ensure_under_cursor = || -> bool {
        for _ in 0..20 {
            // SAFETY: Only moves the cursor to the centre of the test window so SendInput hits it.
            let _ = unsafe { SetCursorPos(center.x, center.y) };
            pump_for(Duration::from_millis(20));
            let mut cursor: POINT = unsafe { std::mem::zeroed() };
            let at_center = unsafe { GetCursorPos(&mut cursor) } != 0
                && cursor.x == center.x
                && cursor.y == center.y;
            let visible = unsafe { IsWindowVisible(hwnd) } != 0;
            if at_center && visible && unsafe { WindowFromPoint(center) } == hwnd {
                return true;
            }
        }
        false
    };
    let assert_under_cursor = |phase: &str| {
        let hit = ensure_under_cursor();
        let mut cursor: POINT = unsafe { std::mem::zeroed() };
        let _ = unsafe { GetCursorPos(&mut cursor) };
        assert!(
            hit,
            "cursor must hit test window before {phase}; cursor=({},{}) center=({},{}) (on locked/secure desktop, run explicitly on an unlocked interactive desktop)",
            cursor.x, cursor.y, center.x, center.y
        );
    };
    let mut release_guard = MouseButtonReleaseGuard::default();

    clear_base_log();
    let tagged_before = host_controlled_banner_tagged_consumption_snapshot(window.raw());
    let fg_before = unsafe { GetForegroundWindow() };
    assert_under_cursor("tagged LEFTDOWN");
    send_mouse_button(
        MOUSEEVENTF_LEFTDOWN,
        GHOSTDESK_INJECTED_EXTRA_INFO,
        &mut release_guard,
    );
    assert_under_cursor("tagged LEFTUP");
    send_mouse_button(
        MOUSEEVENTF_LEFTUP,
        GHOSTDESK_INJECTED_EXTRA_INFO,
        &mut release_guard,
    );
    let tagged_observed = pump_until(Duration::from_millis(500), || {
        let snapshot = host_controlled_banner_tagged_consumption_snapshot(window.raw());
        snapshot.mouse_activate > tagged_before.mouse_activate
            || snapshot.mouse_button > tagged_before.mouse_button
    });
    let tagged_after = host_controlled_banner_tagged_consumption_snapshot(window.raw());
    assert!(
        tagged_observed,
        "must positively observe MouseActivate or mouse button consumption before={tagged_before:?} after={tagged_after:?}"
    );
    assert!(
        tagged_after.total() > tagged_before.total(),
        "subclass must positively observe and consume events carrying GHOSTDESK_INJECTED_EXTRA_INFO before={tagged_before:?} after={tagged_after:?}"
    );
    assert_eq!(
        unsafe { GetForegroundWindow() },
        fg_before,
        "tagged SendInput click must not change foreground window"
    );
    let tagged_log = base_log();
    assert!(
        !base_log_contains(WM_LBUTTONDOWN) && !base_log_contains(WM_LBUTTONUP),
        "real SendInput click carrying GHOSTDESK_INJECTED_EXTRA_INFO must be consumed by subclass log={tagged_log:?}"
    );
    assert!(!take_host_controlled_banner_action_authorization(
        window.raw()
    ));

    clear_base_log();
    let untagged_tagged_before = host_controlled_banner_tagged_consumption_snapshot(window.raw());
    assert_under_cursor("untagged LEFTDOWN");
    send_mouse_button(MOUSEEVENTF_LEFTDOWN, 0, &mut release_guard);
    assert!(
        pump_until(Duration::from_millis(500), || base_log_contains(
            WM_LBUTTONDOWN
        )),
        "untagged real SendInput press must pass through to base window proc log={:?}",
        base_log()
    );
    assert_eq!(
        unsafe { GetForegroundWindow() },
        fg_before,
        "untagged SendInput press must not change foreground window"
    );
    assert_under_cursor("untagged LEFTUP");
    send_mouse_button(MOUSEEVENTF_LEFTUP, 0, &mut release_guard);
    assert!(
        pump_until(Duration::from_millis(500), || base_log_contains(
            WM_LBUTTONUP
        )),
        "untagged real SendInput release must pass through to base window proc log={:?}",
        base_log()
    );
    assert_eq!(
        unsafe { GetForegroundWindow() },
        fg_before,
        "untagged SendInput click must not change foreground window"
    );
    let clicks: Vec<usize> = base_log()
        .into_iter()
        .filter(|(msg, _)| matches!(*msg, WM_LBUTTONDOWN | WM_LBUTTONUP))
        .map(|(_, extra)| extra)
        .collect();
    assert!(
        clicks.iter().all(|extra| *extra == 0),
        "passed-through local click should have extra info 0, got={clicks:?}"
    );
    assert_eq!(
        take_up_auth_consumptions(),
        vec![(true, false)],
        "real local SendInput click must synchronously consume one-shot authorization in on_click"
    );
    assert_eq!(
        host_controlled_banner_tagged_consumption_snapshot(window.raw()),
        untagged_tagged_before,
        "local click must not increment injected consumption count"
    );
    assert!(!take_host_controlled_banner_action_authorization(
        window.raw()
    ));
    drop(window);
}

#[test]
#[ignore = "must be run explicitly on an unlocked dedicated Windows interactive desktop for real SendInput acceptance"]
fn real_sendinput_extra_info_is_observed_and_isolated_by_subclass() {
    let _guard = WIN32_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    verify_sendinput_extra_info_distinction();
}
