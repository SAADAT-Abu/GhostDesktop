//! @author kongweiguang

use super::*;

const MK_LBUTTON: WPARAM = 0x0001;

#[test]
fn hidden_configure_position_show_and_repeat_configure_are_idempotent() {
    let _guard = WIN32_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    clear_base_log();
    let window = TestWindow::create(false, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, 40, 50, 388, 44);
    let hwnd = window.hwnd();
    let raw = window.raw();

    // SAFETY: The test window is valid; SetWindowDisplayAffinity only changes a window of this
    // process.
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    assert!(configure_host_controlled_banner_native_window(raw));
    assert!(
        configure_host_controlled_banner_native_window(raw),
        "repeated configure must succeed idempotently"
    );
    assert!(is_host_controlled_banner_input_installed(raw));
    assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(
        ex_style & WS_EX_TOPMOST,
        0,
        "controlled banner must remain topmost"
    );
    assert_ne!(
        ex_style & WS_EX_NOACTIVATE,
        0,
        "configure must add WS_EX_NOACTIVATE for production PopUp window"
    );
    let mut affinity = WDA_EXCLUDEFROMCAPTURE;
    // SAFETY: Read-only query of the capture affinity.
    assert_ne!(unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }, 0);
    assert_eq!(
        affinity, WDA_NONE,
        "Windows controlled banner must disable capture exclusion so viewer can see it"
    );

    assert!(position_host_controlled_banner_initial(raw));
    let expected = expected_initial_rect(hwnd);
    let actual = window_rect(hwnd);
    assert_eq!(
        (actual.left, actual.top, actual.right, actual.bottom),
        (expected.left, expected.top, expected.right, expected.bottom),
        "initial placement must be bottom-centered in physical pixels within primary rcWork"
    );
    assert!(
        !position_host_controlled_banner_initial(raw),
        "second placement must not take effect again"
    );

    // SAFETY: Moves only this test's hidden window, without activating or resizing it.
    assert_ne!(
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                321,
                123,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        },
        0
    );
    assert!(configure_host_controlled_banner_native_window(raw));
    let after_refresh = window_rect(hwnd);
    assert_eq!(
        (after_refresh.left, after_refresh.top),
        (321, 123),
        "session refresh must not reset locally dragged position"
    );
    assert!(!position_host_controlled_banner_initial(raw));
    assert_eq!((window_rect(hwnd).left, window_rect(hwnd).top), (321, 123));

    assert!(show_host_controlled_banner_no_activate(raw));
    assert_ne!(
        unsafe { IsWindowVisible(hwnd) },
        0,
        "window must be visible after deferred show"
    );
    assert_ne!(
        unsafe { GetForegroundWindow() },
        hwnd,
        "no-activate show must not steal foreground window"
    );

    assert!(is_host_controlled_banner_input_installed(raw));
    drop(window);
    assert!(
        !is_host_controlled_banner_input_installed(raw),
        "WM_NCDESTROY must uninstall subclass and clean up state"
    );
}

#[test]
fn subclass_intercepts_injected_messages_and_guards_local_gestures_and_drag() {
    let _guard = WIN32_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    clear_base_log();
    let window = TestWindow::create(false, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, 120, 140, 388, 44);
    let hwnd = window.hwnd();
    let raw = window.raw();
    assert!(configure_host_controlled_banner_native_window(raw));

    let xbutton = |button: u16| (usize::from(button) << 16) as WPARAM;
    let tagged_cases = [
        (WM_LBUTTONDOWN, 0, 0, 0),
        (WM_LBUTTONDBLCLK, 0, 0, 0),
        (WM_RBUTTONDOWN, 0, 0, 0),
        (WM_RBUTTONUP, 0, 0, 0),
        (WM_MBUTTONDOWN, 0, 0, 0),
        (WM_MBUTTONUP, 0, 0, 0),
        (WM_XBUTTONDOWN, xbutton(1), 0, 1),
        (WM_XBUTTONUP, xbutton(2), 0, 1),
        (WM_MOUSEMOVE, 0, 0, 0),
        (WM_MOUSEWHEEL, 0, 0, 0),
        (WM_MOUSEHWHEEL, 0, 0, 0),
        (
            WM_NCLBUTTONDOWN,
            HTCAPTION as WPARAM,
            client_lparam(200, 200),
            0,
        ),
        (
            WM_NCLBUTTONDBLCLK,
            HTCAPTION as WPARAM,
            client_lparam(200, 200),
            0,
        ),
        (WM_NCRBUTTONDOWN, HTCAPTION as WPARAM, 0, 0),
        (WM_NCRBUTTONUP, HTCAPTION as WPARAM, 0, 0),
        (WM_NCMBUTTONDOWN, HTCAPTION as WPARAM, 0, 0),
        (WM_NCMBUTTONUP, HTCAPTION as WPARAM, 0, 0),
        (WM_NCXBUTTONDOWN, (1 << 16) | HTCAPTION as WPARAM, 0, 1),
        (WM_NCXBUTTONUP, (2 << 16) | HTCAPTION as WPARAM, 0, 1),
        (WM_NCMOUSEMOVE, 0, 0, 0),
        (WM_KEYDOWN, 0x0D, 0, 0),
        (WM_KEYUP, 0x0D, 0, 0),
        (WM_SYSKEYDOWN, 0x0D, 0, 0),
        (WM_SYSKEYUP, 0x0D, 0, 0),
        (WM_CHAR, 0x0D, 0, 0),
    ];
    for (msg, wparam, lparam, expected) in tagged_cases {
        clear_base_log();
        let result = send_tagged(hwnd, msg, wparam, lparam);
        assert_eq!(
            result, expected,
            "wrong return value for injected message msg=0x{msg:X}"
        );
        assert!(
            !base_log_contains(msg),
            "injected message must not pass through to base window proc msg=0x{msg:X}"
        );
        assert!(!take_host_controlled_banner_action_authorization(raw));
    }
    assert!(unsafe { GetCapture() }.is_null());
    assert!(
        host_controlled_banner_tagged_consumed_count(raw) > 0,
        "subclass must positively record consumed GhostDeskTagged messages"
    );
    let tagged_snapshot = host_controlled_banner_tagged_consumption_snapshot(raw);
    assert!(tagged_snapshot.mouse_button > 0);
    assert!(tagged_snapshot.keyboard > 0);

    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(
        ex_style & WS_EX_NOACTIVATE,
        0,
        "configure must add WS_EX_NOACTIVATE for production PopUp window"
    );
    let foreground_before = unsafe { GetForegroundWindow() };
    assert!(show_host_controlled_banner_no_activate(raw));
    assert_eq!(
        unsafe { GetForegroundWindow() },
        foreground_before,
        "no-activate show must not change foreground window"
    );
    let mouse_activate_before =
        host_controlled_banner_tagged_consumption_snapshot(raw).mouse_activate;
    assert_eq!(
        send_tagged(hwnd, WM_MOUSEACTIVATE, HTCLIENT as WPARAM, 0),
        MA_NOACTIVATEANDEAT as isize,
        "injected WM_MOUSEACTIVATE must return MA_NOACTIVATEANDEAT"
    );
    assert_eq!(
        host_controlled_banner_tagged_consumption_snapshot(raw).mouse_activate,
        mouse_activate_before + 1,
        "must positively distinguish and count injected MouseActivate"
    );
    assert_eq!(
        send_local(hwnd, WM_MOUSEACTIVATE, HTCLIENT as WPARAM, 0),
        MA_NOACTIVATE as isize,
        "local WM_MOUSEACTIVATE must return MA_NOACTIVATE"
    );
    assert_eq!(
        host_controlled_banner_tagged_consumption_snapshot(raw).mouse_activate,
        mouse_activate_before + 1,
        "local MouseActivate must not increment injected count"
    );
    assert!(!base_log_contains(WM_MOUSEACTIVATE));
    send_tagged(hwnd, WM_LBUTTONDOWN, 0, 0);
    send_tagged(hwnd, WM_LBUTTONUP, 0, 0);
    assert_eq!(
        unsafe { GetForegroundWindow() },
        foreground_before,
        "foreground window must remain unchanged before and after remote click"
    );

    clear_base_log();
    assert_eq!(send_local(hwnd, WM_LBUTTONDOWN, 0, 0), 0);
    assert!(base_log_contains(WM_LBUTTONDOWN));
    assert_eq!(send_tagged(hwnd, WM_LBUTTONUP, 0, 0), 0);
    assert!(!base_log_contains(WM_LBUTTONUP));
    assert!(!take_host_controlled_banner_action_authorization(raw));
    send_local(hwnd, WM_CANCELMODE, 0, 0);
    assert!(
        unsafe { GetCapture() }.is_null(),
        "cancel mode must release press-phase capture"
    );

    clear_base_log();
    assert_eq!(send_local(hwnd, WM_LBUTTONDOWN, 0, 0), 0);
    assert_eq!(send_local(hwnd, WM_LBUTTONUP, 0, 0), 0);
    assert!(base_log_contains(WM_LBUTTONUP));
    assert_eq!(
        take_up_auth_consumptions(),
        vec![(true, false)],
        "button callback must synchronously consume current authorization and second consume must return false"
    );
    assert!(!take_host_controlled_banner_action_authorization(raw));

    clear_base_log();
    set_click_consumes_authorization(false);
    assert_eq!(send_local(hwnd, WM_LBUTTONDOWN, 0, 0), 0);
    assert_eq!(send_local(hwnd, WM_LBUTTONUP, 0, 0), 0);
    assert!(
        take_up_auth_consumptions().is_empty(),
        "blank-area click must not simulate button consumption"
    );
    assert!(
        !take_host_controlled_banner_action_authorization(raw),
        "unconsumed authorization must be cleared immediately after forwarding blank-area click"
    );
    set_click_consumes_authorization(true);

    clear_base_log();
    assert_eq!(send_local(hwnd, WM_LBUTTONUP, 0, 0), 0);
    assert!(!take_host_controlled_banner_action_authorization(raw));

    send_local(hwnd, WM_LBUTTONDOWN, 0, 0);
    send_local(hwnd, WM_CANCELMODE, 0, 0);
    send_local(hwnd, WM_LBUTTONUP, 0, 0);
    assert!(!take_host_controlled_banner_action_authorization(raw));

    send_local(hwnd, WM_LBUTTONDOWN, 0, 0);
    send_local(hwnd, WM_LBUTTONUP, 0, 0);
    send_local(hwnd, WM_CAPTURECHANGED, 0, 0);
    assert!(
        !take_host_controlled_banner_action_authorization(raw),
        "real capture loss must clear leftover authorization"
    );
    send_local(hwnd, WM_LBUTTONDOWN, 0, 0);
    send_local(hwnd, WM_LBUTTONUP, 0, 0);
    send_local(hwnd, WM_ACTIVATE, WA_INACTIVE as WPARAM, 0);
    assert!(
        !take_host_controlled_banner_action_authorization(raw),
        "focus loss must clear leftover authorization"
    );

    clear_base_log();
    let before_drag = window_rect(hwnd);
    let grab_x = before_drag.left + 10;
    let grab_y = before_drag.top + 10;
    assert_eq!(
        send_local(
            hwnd,
            WM_NCLBUTTONDOWN,
            HTCAPTION as WPARAM,
            client_lparam(grab_x, grab_y)
        ),
        0
    );
    assert!(
        !base_log_contains(WM_NCLBUTTONDOWN),
        "local HTCAPTION press must not reach GPUI/DefWindowProc"
    );
    assert_eq!(unsafe { GetCapture() }, hwnd);

    assert_eq!(
        send_tagged(
            hwnd,
            WM_MOUSEMOVE,
            0,
            client_lparam(grab_x + 90, grab_y + 80)
        ),
        0
    );
    assert!(!base_log_contains(WM_MOUSEMOVE));
    assert_eq!(
        window_rect(hwnd).left,
        before_drag.left,
        "injected move must not move the controlled banner"
    );
    assert_eq!(window_rect(hwnd).top, before_drag.top);

    let mut local_point = POINT { x: 40, y: 30 };
    assert_ne!(unsafe { ClientToScreen(hwnd, &mut local_point) }, 0);
    let target_x = local_point.x - 10;
    let target_y = local_point.y - 10;
    assert_eq!(
        send_local(hwnd, WM_MOUSEMOVE, MK_LBUTTON, client_lparam(40, 30)),
        0
    );
    let moved = window_rect(hwnd);
    assert_eq!(
        (moved.left, moved.top),
        (target_x, target_y),
        "local move must reposition window according to grab offset"
    );
    assert_eq!(
        (moved.right - moved.left, moved.bottom - moved.top),
        (
            before_drag.right - before_drag.left,
            before_drag.bottom - before_drag.top
        )
    );

    send_tagged(hwnd, WM_LBUTTONUP, 0, 0);
    assert_eq!(unsafe { GetCapture() }, hwnd);
    assert_eq!(send_local(hwnd, WM_LBUTTONUP, 0, 0), 0);
    assert!(unsafe { GetCapture() }.is_null());
    assert!(!take_host_controlled_banner_action_authorization(raw));

    assert_eq!(
        send_local(
            hwnd,
            WM_NCLBUTTONDOWN,
            HTCAPTION as WPARAM,
            client_lparam(grab_x, grab_y),
        ),
        0
    );
    assert_eq!(
        unsafe { GetCapture() },
        hwnd,
        "precondition: must already be in drag capture state"
    );
    let before_lost_button = window_rect(hwnd);
    clear_base_log();
    assert_eq!(send_local(hwnd, WM_MOUSEMOVE, 0, client_lparam(90, 70)), 0);
    assert!(
        base_log_contains(WM_MOUSEMOVE),
        "mismatched move should pass through to base proc"
    );
    assert!(
        unsafe { GetCapture() }.is_null(),
        "only release capture belonging to the banner window"
    );
    let after_lost_button = window_rect(hwnd);
    assert_eq!(
        (
            after_lost_button.left,
            after_lost_button.top,
            after_lost_button.right,
            after_lost_button.bottom,
        ),
        (
            before_lost_button.left,
            before_lost_button.top,
            before_lost_button.right,
            before_lost_button.bottom,
        ),
        "must not move window again after left button state is lost"
    );
    clear_base_log();
    assert_eq!(
        send_local(hwnd, WM_MOUSEMOVE, MK_LBUTTON, client_lparam(120, 90)),
        0
    );
    assert!(base_log_contains(WM_MOUSEMOVE));
    let after_stale_move = window_rect(hwnd);
    assert_eq!(
        (
            after_stale_move.left,
            after_stale_move.top,
            after_stale_move.right,
            after_stale_move.bottom,
        ),
        (
            before_lost_button.left,
            before_lost_button.top,
            before_lost_button.right,
            before_lost_button.bottom,
        ),
        "drag state already ended"
    );

    assert_eq!(
        send_local(
            hwnd,
            WM_NCLBUTTONDOWN,
            HTCAPTION as WPARAM,
            client_lparam(grab_x, grab_y)
        ),
        0
    );
    assert_eq!(unsafe { GetCapture() }, hwnd);
    send_local(hwnd, WM_CANCELMODE, 0, 0);
    assert!(unsafe { GetCapture() }.is_null());

    assert!(is_host_controlled_banner_input_installed(raw));
    drop(window);
    assert!(!is_host_controlled_banner_input_installed(raw));
    clear_base_log();
    let rebuilt = TestWindow::create(false, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, 160, 180, 388, 44);
    let rebuilt_raw = rebuilt.raw();
    assert!(configure_host_controlled_banner_native_window(rebuilt_raw));
    assert!(is_host_controlled_banner_input_installed(rebuilt_raw));
    assert!(!take_host_controlled_banner_action_authorization(
        rebuilt_raw
    ));
    assert_eq!(
        send_tagged(rebuilt.hwnd(), WM_XBUTTONDOWN, xbutton(1), 0),
        1
    );
    drop(rebuilt);
    assert!(!is_host_controlled_banner_input_installed(rebuilt_raw));
}

#[test]
fn invalid_handle_and_reconfigure_recovery_fail_closed() {
    let _guard = WIN32_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    assert!(!configure_host_controlled_banner_native_window(0));
    assert!(!position_host_controlled_banner_initial(0));
    assert!(!show_host_controlled_banner_no_activate(0));
    assert!(!is_host_controlled_banner_input_installed(0));
    assert_eq!(host_controlled_banner_tagged_consumed_count(0), 0);

    let window = TestWindow::create(false, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, 220, 240, 388, 44);
    let raw = window.raw();
    assert!(configure_host_controlled_banner_native_window(raw));
    assert!(is_host_controlled_banner_input_installed(raw));
    drop(window);
    assert!(!is_host_controlled_banner_input_installed(raw));
    assert!(
        !configure_host_controlled_banner_native_window(raw),
        "configuring an invalid handle after destruction must fail"
    );

    let rebuilt = TestWindow::create(false, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, 260, 280, 388, 44);
    let rebuilt_raw = rebuilt.raw();
    assert!(configure_host_controlled_banner_native_window(rebuilt_raw));
    assert!(is_host_controlled_banner_input_installed(rebuilt_raw));
    drop(rebuilt);
    assert!(!is_host_controlled_banner_input_installed(rebuilt_raw));
}

#[test]
fn apply_layout_toggles_standard_and_compact_without_drift_and_reset_is_safe() {
    let _guard = WIN32_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let window = TestWindow::create(false, WS_EX_TOOLWINDOW | WS_EX_TOPMOST, 40, 50, 388, 44);
    let hwnd = window.hwnd();
    let raw = window.raw();
    assert!(configure_host_controlled_banner_native_window(raw));
    assert!(position_host_controlled_banner_initial(raw));
    let initial = window_rect(hwnd);

    assert!(apply_host_controlled_banner_layout(raw, true, None));
    let compact = window_rect(hwnd);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = f64::from(dpi) / 96.0;
    assert_eq!(compact.right - compact.left, (204.0 * scale).round() as i32);
    assert_eq!(compact.bottom - compact.top, (32.0 * scale).round() as i32);

    assert!(apply_host_controlled_banner_layout(raw, true, None));
    let compact_again = window_rect(hwnd);
    assert_eq!(
        (
            compact_again.left,
            compact_again.top,
            compact_again.right,
            compact_again.bottom
        ),
        (compact.left, compact.top, compact.right, compact.bottom)
    );

    assert!(apply_host_controlled_banner_layout(raw, false, None));
    let restored = window_rect(hwnd);
    assert_eq!(
        (restored.left, restored.top, restored.right, restored.bottom),
        (initial.left, initial.top, initial.right, initial.bottom),
        "expanding must return exactly to the original physical rectangle"
    );

    reset_host_controlled_banner_avoidance(raw);
    assert!(!apply_host_controlled_banner_layout(0, true, None));
    drop(window);
}
