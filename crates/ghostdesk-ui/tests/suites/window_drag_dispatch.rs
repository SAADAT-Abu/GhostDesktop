//! @author kongweiguang

use super::*;
use crate::theme::{ThemeTokens, ui_surface::native_window_controls};
use gpui_kit::{
    MouseButton, TestSupportExt,
    component::{Sizable as _, button::Button},
    point, px,
};

#[derive(Default)]
struct DragDispatchHarness {
    drag_presses: usize,
    plain_clicks: usize,
    button_clicks: usize,
    app_menu_clicks: usize,
    display_tab_right_clicks: usize,
    split_clicks: usize,
}

impl gpui_kit::Render for DragDispatchHarness {
    fn render(
        &mut self,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        let theme = ThemeTokens::from_dark(false, px(16.0));
        div().size_full().flex().flex_col().child(
            WindowDragRegion::new("test-titlebar")
                .overlay_blocked(false)
                .w_full()
                .h(px(44.0))
                .flex()
                .items_center()
                .px(px(8.0))
                .on_press(cx.listener(|view, _, _, cx| {
                    view.drag_presses += 1;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("test-left-margin")
                        .w(px(24.0))
                        .h(px(44.0))
                        .flex_shrink_0()
                        .test_support(),
                )
                .child(
                    div()
                        .id("test-plain-control")
                        .w(px(48.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .titlebar_interactive()
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.plain_clicks += 1;
                            cx.notify();
                        }))
                        .test_support(),
                )
                .child(
                    div()
                        .id("test-gap-1")
                        .w(px(16.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .test_support(),
                )
                .child(
                    div()
                        .id("test-button-host")
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .test_support()
                        .child(
                            Button::new("test-button")
                                .xsmall()
                                .label("Details")
                                .titlebar_interactive()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.button_clicks += 1;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("test-gap-2")
                        .w(px(16.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .test_support(),
                )
                .child(
                    div()
                        .id("test-app-menu")
                        .w(px(28.0))
                        .h(px(28.0))
                        .flex_shrink_0()
                        .titlebar_interactive()
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.app_menu_clicks += 1;
                            cx.notify();
                        }))
                        .test_support(),
                )
                .child(
                    div()
                        .id("test-gap-3")
                        .w(px(16.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .test_support(),
                )
                .child(
                    div()
                        .id("test-display-tab")
                        .w(px(92.0))
                        .h(px(26.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .titlebar_occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|view, _, _, cx| {
                                view.display_tab_right_clicks += 1;
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .id("test-split-icon")
                                .w(px(18.0))
                                .h(px(18.0))
                                .flex_shrink_0()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.split_clicks += 1;
                                    cx.notify();
                                }))
                                .test_support(),
                        ),
                )
                .child(native_window_controls(
                    "test-win-ctrl",
                    px(44.0),
                    window,
                    theme,
                )),
        )
    }
}

#[gpui_kit::test]
fn real_gpui_dispatch_occludes_controls_and_keeps_margins_and_gaps_draggable(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestEventExt, TestWindowExt};

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(|_, _| DragDispatchHarness::default());
    #[cfg(target_os = "linux")]
    ensure_client_decorations(cx);

    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("test-left-margin", cx);
    });
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.drag_presses,
            view.plain_clicks,
            view.button_clicks,
            view.app_menu_clicks,
            view.display_tab_right_clicks,
            view.split_clicks,
        )),
        (1, 0, 0, 0, 0, 0)
    );

    cx.update(|window, cx| {
        window.render_frame(cx);
        let bounds = window.find("test-plain-control").bounds();
        let start = bounds.center();
        let end = point(start.x + px(160.0), start.y);
        window.pointer_down(start, MouseButton::Left, cx);
        window.pointer_move(end, Some(MouseButton::Left), cx);
        window.pointer_up(end, MouseButton::Left, cx);
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.drag_presses),
        1,
        "dragging started on a control must not trigger outer drag press or stale StartMove"
    );

    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("test-plain-control", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("test-button-host", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("test-app-menu", cx);
    });
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.drag_presses,
            view.plain_clicks,
            view.button_clicks,
            view.app_menu_clicks,
        )),
        (1, 1, 1, 1),
        "occluded controls must preserve full click handling without triggering drag"
    );

    cx.update(|window, cx| {
        for gap in ["test-gap-1", "test-gap-2", "test-gap-3"] {
            window.render_frame(cx);
            window.click(gap, cx);
        }
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.drag_presses),
        4,
        "gaps between buttons and tabs must not become drag dead zones"
    );

    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("test-split-icon", cx);
        window.render_frame(cx);
        window.right_click("test-split-icon", cx);
    });
    assert_eq!(
        view.read_with(cx, |view, _| (
            view.drag_presses,
            view.split_clicks,
            view.display_tab_right_clicks,
        )),
        (4, 1, 1),
        "right-clicking a tab icon must preserve parent tab right-click listener without triggering outer drag"
    );

    #[cfg(not(target_os = "macos"))]
    {
        cx.update(|window, cx| {
            for id in [
                ("test-win-ctrl", 1u32),
                ("test-win-ctrl", 2u32),
                ("test-win-ctrl", 3u32),
            ] {
                window.render_frame(cx);
                assert!(
                    window.try_find(id).is_some(),
                    "native window control {id:?} should be observable"
                );
                let start = window.find(id).bounds().center();
                let away = point(start.x, start.y + px(160.0));
                window.pointer_down(start, MouseButton::Left, cx);
                window.pointer_up(away, MouseButton::Left, cx);
            }
        });
        assert_eq!(
            view.read_with(cx, |view, _| view.drag_presses),
            4,
            "Min/Max/Close must occlude the outer drag region and not trigger drag"
        );
    }

    #[cfg(target_os = "linux")]
    {
        use crate::theme::ui_surface::{session_topbar_budget, visible_window_control_count};
        use ghostdesk_domain::DeviceOs;

        let handle = cx.windows()[0];
        cx.cx
            .simulate_window_decorations_change(handle, gpui_kit::Decorations::Server);
        cx.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(
                visible_window_control_count(window),
                0,
                "app-drawn window control count must be zero under Linux SSD"
            );
            for id in [
                ("test-win-ctrl", 1u32),
                ("test-win-ctrl", 2u32),
                ("test-win-ctrl", 3u32),
            ] {
                assert!(
                    window.try_find(id).is_none(),
                    "duplicate window control {id:?} must not be rendered under Linux SSD"
                );
            }
        });
        let budget = session_topbar_budget(DeviceOs::Linux, 42.0, 0);
        assert!(!budget.show_right_window_controls);
        assert_eq!(budget.right_controls_width_px, 0.0);
        assert_eq!(budget.right_edge_padding_px, 10.0);
    }
}

#[cfg(target_os = "linux")]
fn ensure_client_decorations(vcx: &gpui_kit::VisualTestContext) {
    let handle = vcx.windows()[0];
    vcx.cx.simulate_window_decorations_change(
        handle,
        gpui_kit::Decorations::Client {
            tiling: gpui_kit::Tiling::default(),
        },
    );
}

#[gpui_kit::test]
fn fullscreen_titlebar_press_still_runs_on_press(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt;

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(|_, _| DragDispatchHarness::default());
    cx.update(|window, _| window.toggle_fullscreen());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_fullscreen()));

    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("test-left-margin", cx);
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.drag_presses),
        1,
        "on_press should still run when clicking a non-control titlebar area in fullscreen"
    );
}

struct CloseRegistryHarness;

impl gpui_kit::Render for CloseRegistryHarness {
    fn render(
        &mut self,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        div().size_full()
    }
}

#[gpui_kit::test]
fn close_registry_rejects_then_accepts_requested_close(cx: &mut gpui_kit::TestAppContext) {
    use crate::theme::window_controls::{
        WindowCloseRegistry, register_window_should_close, request_window_close,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| CloseRegistryHarness);
    let handle = vcx.windows()[0];
    let attempts = Rc::new(Cell::new(0usize));
    let allow = Rc::new(Cell::new(false));
    let attempts_handler = Rc::clone(&attempts);
    let allow_handler = Rc::clone(&allow);
    vcx.update(|window, cx| {
        assert_eq!(window.window_handle(), handle);
        register_window_should_close(window, cx, move |_, _| {
            attempts_handler.set(attempts_handler.get() + 1);
            allow_handler.get()
        });
    });

    vcx.update(request_window_close);
    assert_eq!(attempts.get(), 1);
    assert_eq!(vcx.windows().len(), 1);
    assert!(vcx.cx.read_global::<WindowCloseRegistry, _>(|registry, _| {
        registry.contains_window(handle.window_id())
    }));

    allow.set(true);
    vcx.update(request_window_close);
    assert_eq!(attempts.get(), 2);
    assert!(vcx.windows().is_empty());
    assert!(
        !vcx.cx.read_global::<WindowCloseRegistry, _>(
            |registry, _| registry.contains_window(handle.window_id())
        )
    );
}

#[gpui_kit::test]
fn os_close_callback_cleans_registry_only_when_allowed(cx: &mut gpui_kit::TestAppContext) {
    use crate::theme::window_controls::{WindowCloseRegistry, register_window_should_close};
    use std::cell::Cell;
    use std::rc::Rc;

    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| CloseRegistryHarness);
    let handle = vcx.windows()[0];
    let allow = Rc::new(Cell::new(false));
    let attempts = Rc::new(Cell::new(0usize));
    let allow_handler = Rc::clone(&allow);
    let attempts_handler = Rc::clone(&attempts);
    vcx.update(|window, cx| {
        register_window_should_close(window, cx, move |_, _| {
            attempts_handler.set(attempts_handler.get() + 1);
            allow_handler.get()
        });
    });

    assert!(!vcx.simulate_close());
    assert_eq!(attempts.get(), 1);
    assert!(vcx.cx.read_global::<WindowCloseRegistry, _>(|registry, _| {
        registry.contains_window(handle.window_id())
    }));

    allow.set(true);
    assert!(vcx.simulate_close());
    assert_eq!(attempts.get(), 2);
    assert!(
        !vcx.cx.read_global::<WindowCloseRegistry, _>(
            |registry, _| registry.contains_window(handle.window_id())
        )
    );
}

#[gpui_kit::test]
fn direct_remove_window_cleans_registry_entry(cx: &mut gpui_kit::TestAppContext) {
    use crate::theme::window_controls::{WindowCloseRegistry, register_window_should_close};

    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| CloseRegistryHarness);
    let handle = vcx.windows()[0];
    vcx.update(|window, cx| {
        register_window_should_close(window, cx, |_, _| true);
    });
    assert!(vcx.cx.read_global::<WindowCloseRegistry, _>(|registry, _| {
        registry.contains_window(handle.window_id())
    }));

    vcx.update(|window, _| window.remove_window());
    vcx.run_until_parked();
    assert!(vcx.windows().is_empty());
    assert!(
        !vcx.cx.read_global::<WindowCloseRegistry, _>(
            |registry, _| registry.contains_window(handle.window_id())
        )
    );
}

#[gpui_kit::test]
fn on_press_prevent_default_cancels_explicit_drag_press(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let (_, vcx) = cx.add_window_view(|_, _| CloseRegistryHarness);
    let origin = point(px(10.0), px(10.0));
    let far = point(px(60.0), px(10.0));
    vcx.update(|window, cx| {
        let event = gpui_kit::MouseDownEvent {
            button: MouseButton::Left,
            position: origin,
            modifiers: gpui_kit::Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        let handler: super::DragPressHandler = Box::new(|_, window, _| {
            window.prevent_default();
        });
        let mut state = WindowDragState::default();
        super::handle_explicit_drag_press(
            &mut state,
            origin,
            &event,
            false,
            window,
            cx,
            Some(&handler),
        );
        assert_eq!(state.phase, DragPhase::Idle);
        assert_eq!(
            state.capture_move(far, Some(MouseButton::Left), true, false),
            (DragAction::None, false)
        );
    });
}
