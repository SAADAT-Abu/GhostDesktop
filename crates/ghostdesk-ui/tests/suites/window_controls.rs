//! @author kongweiguang

use super::*;
#[cfg(target_os = "windows")]
use crate::session::input_bridge::current_local_os;
use ghostdesk_domain::DeviceOs;
use gpui_kit::WindowControls;

fn full_controls() -> WindowControls {
    WindowControls {
        fullscreen: true,
        maximize: true,
        minimize: true,
        window_menu: true,
    }
}

#[test]
fn linux_server_decorations_hide_controls_while_csd_floating_keep_them() {
    let csd = Decorations::Client {
        tiling: gpui_kit::Tiling::default(),
    };
    let ssd = Decorations::Server;

    assert!(!renders_native_window_controls(DeviceOs::Linux, ssd));
    assert!(renders_native_window_controls(DeviceOs::Linux, csd));
    assert!(renders_native_window_controls(DeviceOs::Windows, ssd));
    assert!(renders_native_window_controls(DeviceOs::Windows, csd));
    assert!(!renders_native_window_controls(DeviceOs::MacOs, csd));

    assert_eq!(
        visible_window_control_count_for(DeviceOs::Linux, ssd, full_controls()),
        0
    );
    assert_eq!(
        visible_window_control_count_for(DeviceOs::Linux, csd, full_controls()),
        3
    );
    assert_eq!(
        visible_window_control_count_for(DeviceOs::Windows, ssd, full_controls()),
        3
    );
    assert_eq!(
        visible_window_control_count_for(DeviceOs::MacOs, csd, full_controls()),
        0
    );

    let close_only = WindowControls {
        minimize: false,
        maximize: false,
        ..full_controls()
    };
    assert_eq!(
        visible_window_control_count_for(DeviceOs::Linux, csd, close_only),
        1
    );
    assert_eq!(
        visible_window_control_count_for(DeviceOs::Linux, ssd, close_only),
        0
    );
}

#[test]
fn explicit_window_controls_gate_matches_platform_and_fullscreen() {
    for fullscreen in [false, true] {
        assert!(uses_explicit_window_controls(DeviceOs::Linux, fullscreen));
        assert_eq!(
            uses_explicit_window_controls(DeviceOs::Windows, fullscreen),
            fullscreen
        );
        assert_eq!(
            uses_explicit_window_controls(DeviceOs::Unknown, fullscreen),
            fullscreen
        );
        assert!(!uses_explicit_window_controls(DeviceOs::MacOs, fullscreen));
    }
}

#[cfg(not(target_os = "macos"))]
struct WindowControlsHarness;

#[cfg(not(target_os = "macos"))]
impl gpui_kit::Render for WindowControlsHarness {
    fn render(
        &mut self,
        window: &mut gpui_kit::Window,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        let theme = ThemeTokens::from_dark(false, gpui_kit::px(16.0));
        div().size_full().child(native_window_controls(
            "wc-test",
            gpui_kit::px(44.0),
            window,
            theme,
        ))
    }
}

#[cfg(target_os = "linux")]
fn ensure_client_decorations(vcx: &gpui_kit::VisualTestContext) {
    let handle = vcx.windows()[0];
    vcx.cx.simulate_window_decorations_change(
        handle,
        Decorations::Client {
            tiling: gpui_kit::Tiling::default(),
        },
    );
}

#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn fullscreen_max_control_exits_fullscreen_via_explicit_click(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt;

    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| WindowControlsHarness);
    #[cfg(target_os = "linux")]
    ensure_client_decorations(vcx);
    vcx.update(|window, _| window.toggle_fullscreen());
    vcx.run_until_parked();
    assert!(vcx.update(|window, _| window.is_fullscreen()));

    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.click(("wc-test", 2u32), cx);
    });
    assert!(
        !vcx.update(|window, _| window.is_fullscreen()),
        "clicking maximize/restore while fullscreen must exit fullscreen"
    );
}

#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn fullscreen_close_control_respects_interception_chain(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt;
    use std::cell::Cell;
    use std::rc::Rc;

    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| WindowControlsHarness);
    #[cfg(target_os = "linux")]
    ensure_client_decorations(vcx);
    let attempts = Rc::new(Cell::new(0usize));
    let allow = Rc::new(Cell::new(false));
    let attempts_handler = Rc::clone(&attempts);
    let allow_handler = Rc::clone(&allow);
    vcx.update(|window, cx| {
        register_window_should_close(window, cx, move |_, _| {
            attempts_handler.set(attempts_handler.get() + 1);
            allow_handler.get()
        });
    });
    vcx.update(|window, _| window.toggle_fullscreen());
    vcx.run_until_parked();
    assert!(vcx.update(|window, _| window.is_fullscreen()));

    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.click(("wc-test", 3u32), cx);
    });
    assert_eq!(attempts.get(), 1);
    assert_eq!(
        vcx.windows().len(),
        1,
        "window must remain open when close interceptor rejects"
    );

    allow.set(true);
    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.click(("wc-test", 3u32), cx);
    });
    vcx.run_until_parked();
    assert_eq!(attempts.get(), 2);
    assert!(
        vcx.windows().is_empty(),
        "window must be removed after close interceptor allows"
    );
}

#[cfg(target_os = "windows")]
#[gpui_kit::test]
fn windows_non_fullscreen_controls_do_not_attach_explicit_click(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt;

    assert_eq!(current_local_os(), DeviceOs::Windows);
    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| WindowControlsHarness);
    assert!(!vcx.update(|window, _| window.is_fullscreen()));

    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.click(("wc-test", 2u32), cx);
    });
    assert!(!vcx.update(|window, _| window.is_fullscreen()));
}
