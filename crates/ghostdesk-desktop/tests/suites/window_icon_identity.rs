//! @author kongweiguang

use crate::win_taskbar_identity::{
    CONSOLE_TASKBAR_APP_ID, build_session_taskbar_app_id, is_valid_taskbar_app_id,
    standalone_app_taskbar_app_id,
};
use ghostdesk_domain::SessionId;

#[test]
fn independent_ids() {
    let session = SessionId::new();
    let id = standalone_app_taskbar_app_id(session, u64::MAX);
    assert_eq!(
        id,
        format!(
            "GhostDesk.StandaloneApp.S{}.W{}",
            session.0.simple(),
            u64::MAX
        )
    );
    assert!(is_valid_taskbar_app_id(&id));
    assert_ne!(id, CONSOLE_TASKBAR_APP_ID);
    assert_eq!(
        build_session_taskbar_app_id(session, None),
        CONSOLE_TASKBAR_APP_ID
    );
    assert_ne!(id, build_session_taskbar_app_id(session, None));
    assert_ne!(id, standalone_app_taskbar_app_id(session, 1));
    assert_ne!(
        id,
        standalone_app_taskbar_app_id(SessionId::new(), u64::MAX)
    );
}

#[cfg(windows)]
mod windows {
    use std::ptr::{null, null_mut};

    use image::ImageEncoder;
    use windows_sys::Win32::{
        Foundation::HWND,
        System::Threading::{GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, ICON_BIG, ICON_SMALL, SendMessageW,
            WM_GETICON,
        },
    };

    use super::SessionId;
    use crate::{
        win_taskbar_identity::{
            assign_standalone_app_taskbar_identity, clear_session_window_taskbar_identity,
            read_session_window_taskbar_identity,
        },
        win_window_icon::WindowIconGuard,
        win_window_ops::SessionWindowTarget,
    };

    struct Hidden(HWND);

    impl Hidden {
        fn new() -> Self {
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    windows_sys::w!("STATIC"),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!hwnd.is_null());
            Self(hwnd)
        }

        fn target(&self) -> SessionWindowTarget {
            SessionWindowTarget {
                win32_hwnd: Some(self.0 as isize),
                ..SessionWindowTarget::headless(SessionId::new())
            }
        }

        fn icons(&self) -> [isize; 2] {
            [ICON_SMALL, ICON_BIG]
                .map(|kind| unsafe { SendMessageW(self.0, WM_GETICON, kind as usize, 0) })
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            assert_ne!(unsafe { DestroyWindow(self.0) }, 0);
        }
    }

    #[test]
    fn property_round_trip() {
        let window = Hidden::new();
        let target = window.target();
        let id = assign_standalone_app_taskbar_identity(&target, target.session_id, 42).unwrap();
        assert_eq!(
            read_session_window_taskbar_identity(&target).unwrap(),
            Some(id)
        );
        clear_session_window_taskbar_identity(&target);
        assert_eq!(read_session_window_taskbar_identity(&target).unwrap(), None);
    }

    fn counts() -> [u32; 2] {
        [GR_USEROBJECTS, GR_GDIOBJECTS]
            .map(|kind| unsafe { GetGuiResources(GetCurrentProcess(), kind) })
    }

    fn cycle(png: &[u8]) {
        let window = Hidden::new();
        let target = window.target();
        let before = window.icons();
        assert!(WindowIconGuard::apply(&target, &png[..12]).is_err());
        assert_eq!(window.icons(), before);
        let guard = WindowIconGuard::apply(&target, png).unwrap();
        let [small, big] = window.icons();
        assert_ne!(small, 0);
        assert_ne!(big, 0);
        assert_ne!(small, big);
        assert!(WindowIconGuard::apply(&target, png).is_err());
        drop(guard);
        assert_eq!(window.icons(), before);
    }

    #[test]
    fn no_icon_leaks() {
        const CHILD: &str = "GHOSTDESK_ICON_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .args(["--exact", "win_window_icon::tests::windows::no_icon_leaks"])
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[128; 32 * 32 * 4], 32, 32, image::ExtendedColorType::Rgba8)
            .unwrap();
        cycle(&png);
        let baseline = counts();
        for _ in 0..128 {
            cycle(&png);
        }
        assert_eq!(counts(), baseline);
    }
}
