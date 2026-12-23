//! @author kongweiguang

use ghostdesk_desktop::{
    win_taskbar_identity::{
        CONSOLE_TASKBAR_APP_ID, MAX_APP_USER_MODEL_ID_CHARS,
        assign_session_window_taskbar_identity, build_session_taskbar_app_id,
        is_valid_taskbar_app_id,
    },
    win_window_ops::SessionWindowTarget,
};
use ghostdesk_domain::SessionId;

#[test]
fn console_and_session_taskbar_app_ids_satisfy_windows_shell_constraints() {
    assert!(is_valid_taskbar_app_id(CONSOLE_TASKBAR_APP_ID));

    let s1 = SessionId::new();
    let s2 = SessionId::new();
    let main_1 = build_session_taskbar_app_id(s1, None);
    let sec_1_d0 = build_session_taskbar_app_id(s1, Some(0));
    let sec_1_d1 = build_session_taskbar_app_id(s1, Some(1));
    let main_2 = build_session_taskbar_app_id(s2, None);

    for candidate in [&main_1, &sec_1_d0, &sec_1_d1, &main_2] {
        assert!(
            is_valid_taskbar_app_id(candidate),
            "generated AppUserModelID does not conform to Windows Shell specification: {candidate}"
        );
        assert!(candidate.len() <= MAX_APP_USER_MODEL_ID_CHARS);
    }

    assert_eq!(main_1, CONSOLE_TASKBAR_APP_ID);
    assert_eq!(sec_1_d0, CONSOLE_TASKBAR_APP_ID);
    assert_eq!(sec_1_d1, CONSOLE_TASKBAR_APP_ID);
    assert_eq!(main_2, CONSOLE_TASKBAR_APP_ID);
    assert_eq!(main_1, build_session_taskbar_app_id(s1, None));
}

#[test]
fn validator_rejects_malformed_or_oversized_app_user_model_ids() {
    assert!(!is_valid_taskbar_app_id(""));
    assert!(!is_valid_taskbar_app_id("SingleSegmentOnly"));
    assert!(!is_valid_taskbar_app_id("GhostDesk..EmptySegment"));
    assert!(!is_valid_taskbar_app_id("GhostDesk.Has Space.Session"));
    assert!(!is_valid_taskbar_app_id("A.B.C.D.FiveSegments"));
    let oversized = format!("GhostDesk.{}", "A".repeat(MAX_APP_USER_MODEL_ID_CHARS));
    assert!(!is_valid_taskbar_app_id(&oversized));
}

#[test]
fn headless_window_target_is_safely_rejected() {
    let target = SessionWindowTarget::headless(SessionId::new());
    assert!(assign_session_window_taskbar_identity(&target).is_err());
}

#[cfg(windows)]
#[test]
fn win32_property_store_round_trips_primary_and_secondary_app_user_model_id() {
    use ghostdesk_desktop::win_taskbar_identity::{
        clear_session_window_taskbar_identity, read_session_window_taskbar_identity,
    };
    use windows_sys::Win32::{
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    };

    struct MessageWindowGuard(windows_sys::Win32::Foundation::HWND);
    impl Drop for MessageWindowGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: The hidden `HWND_MESSAGE` window belongs to this test and is destroyed at
                // the end.
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let title: Vec<u16> = "ghostdesk-taskbar-id-test\0".encode_utf16().collect();
    // SAFETY: Creates a message-only window under `HWND_MESSAGE`: invisible, not in the taskbar,
    // never focused.
    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(core::ptr::null());
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            core::ptr::null_mut(),
            hinstance,
            core::ptr::null(),
        )
    };
    assert!(
        !hwnd.is_null(),
        "failed to create HWND_MESSAGE test message window"
    );
    let _guard = MessageWindowGuard(hwnd);

    let session_id = SessionId::new();
    let primary_target = SessionWindowTarget {
        session_id,
        secondary_display_id: None,
        win32_hwnd: Some(hwnd as isize),
        x11_window: None,
        appkit_ns_view: None,
    };
    let assigned_primary = assign_session_window_taskbar_identity(&primary_target)
        .expect("writing primary session AppID should succeed");
    assert_eq!(assigned_primary, CONSOLE_TASKBAR_APP_ID);
    let read_primary = read_session_window_taskbar_identity(&primary_target)
        .expect("reading back primary session AppID should succeed");
    assert_eq!(read_primary.as_deref(), Some(assigned_primary.as_str()));

    let secondary_target = SessionWindowTarget {
        secondary_display_id: Some(2),
        ..primary_target
    };
    let assigned_secondary = assign_session_window_taskbar_identity(&secondary_target)
        .expect("writing secondary display AppID should succeed");
    assert_eq!(assigned_secondary, assigned_primary);
    let read_secondary = read_session_window_taskbar_identity(&secondary_target)
        .expect("reading back secondary display AppID should succeed");
    assert_eq!(read_secondary.as_deref(), Some(assigned_secondary.as_str()));

    clear_session_window_taskbar_identity(&secondary_target);
    let after_clear = read_session_window_taskbar_identity(&secondary_target)
        .expect("reading back after clearing should succeed");
    assert_eq!(
        after_clear, None,
        "clearing property before closing window should revert to VT_EMPTY"
    );
}
