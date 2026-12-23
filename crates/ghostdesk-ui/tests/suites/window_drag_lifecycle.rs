//! @author kongweiguang
use super::*;
use ghostdesk_domain::DeviceOs;
use gpui_kit::{MouseButton, Point, point, px};

fn origin() -> Point<Pixels> {
    point(px(10.0), px(10.0))
}

fn at(x: f32, y: f32) -> Point<Pixels> {
    point(px(x), px(y))
}

fn pressed_state() -> WindowDragState {
    let mut state = WindowDragState::default();
    assert!(state.press(origin(), false, false));
    assert_eq!(state.phase, DragPhase::Pressed { origin: origin() });
    state
}
#[test]
fn platform_gates_enable_explicit_drag_for_macos_and_linux_only() {
    assert!(uses_explicit_drag(DeviceOs::MacOs));
    assert!(uses_explicit_drag(DeviceOs::Linux));
    assert!(!uses_explicit_drag(DeviceOs::Windows));
    assert!(!uses_explicit_drag(DeviceOs::Unknown));

    assert_eq!(
        titlebar_double_click_action(DeviceOs::MacOs),
        TitlebarDoubleClickAction::PlatformTitlebarDoubleClick
    );
    assert_eq!(
        titlebar_double_click_action(DeviceOs::Linux),
        TitlebarDoubleClickAction::ZoomWindow
    );
    assert_eq!(
        titlebar_double_click_action(DeviceOs::Windows),
        TitlebarDoubleClickAction::None
    );
    assert_eq!(
        titlebar_double_click_action(DeviceOs::Unknown),
        TitlebarDoubleClickAction::None
    );
}

#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn linux_native_window_control_actions_map_min_max_close(cx: &mut gpui_kit::TestAppContext) {
    use crate::theme::window_controls::{
        WindowControlAction, WindowControlTarget, dispatch_window_control_action,
        window_control_action,
    };
    use gpui_kit::WindowControlArea;
    use std::cell::RefCell;

    #[derive(Default)]
    struct RecordingTarget {
        calls: RefCell<Vec<&'static str>>,
    }
    impl WindowControlTarget for RecordingTarget {
        fn minimize_window(&self) {
            self.calls.borrow_mut().push("minimize");
        }

        fn zoom_window(&self) {
            self.calls.borrow_mut().push("zoom");
        }

        fn close_window(&mut self, _cx: &mut gpui_kit::App) {
            self.calls.borrow_mut().push("close");
        }
    }

    cx.update(|app| {
        assert_eq!(
            window_control_action(WindowControlArea::Min),
            Some(WindowControlAction::Minimize)
        );
        assert_eq!(
            window_control_action(WindowControlArea::Max),
            Some(WindowControlAction::Zoom)
        );
        assert_eq!(
            window_control_action(WindowControlArea::Close),
            Some(WindowControlAction::Close)
        );
        assert_eq!(window_control_action(WindowControlArea::Drag), None);

        let mut target = RecordingTarget::default();
        for area in [
            WindowControlArea::Min,
            WindowControlArea::Max,
            WindowControlArea::Close,
            WindowControlArea::Drag,
        ] {
            dispatch_window_control_action(area, &mut target, app);
        }
        assert_eq!(*target.calls.borrow(), ["minimize", "zoom", "close"]);
    });
}

fn state_with_activation(last_active: bool) -> WindowDragState {
    WindowDragState {
        phase: DragPhase::Idle,
        last_active,
        _lifecycle: Vec::new(),
    }
}

#[test]
fn inactive_press_survives_120_unblocked_renders_and_moves_once() {
    let mut state = state_with_activation(false);
    assert!(state.press(origin(), false, false));

    for _ in 0..120 {
        state.cancel_if_blocked(false);
    }
    assert_eq!(state.phase, DragPhase::Pressed { origin: origin() });

    let (action, consume) =
        state.capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(action, DragAction::StartMove);
    assert!(consume);
    assert_eq!(state.phase, DragPhase::Moving);

    let (repeat, repeat_consume) =
        state.capture_move(at(60.0, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(repeat, DragAction::None);
    assert!(!repeat_consume);
}

#[test]
fn nonactivating_banner_press_refresh_keeps_drag_gesture() {
    let mut state = state_with_activation(false);
    assert!(state.press(origin(), false, false));

    state.observe_window_activation(false);
    state.cancel_if_blocked(false);
    assert_eq!(state.phase, DragPhase::Pressed { origin: origin() });

    let (action, consume) =
        state.capture_move(at(40.0, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(action, DragAction::StartMove);
    assert!(consume);
}

#[test]
fn activation_edges_preserve_press_and_cancel_only_on_falling_edge() {
    let mut rising = state_with_activation(false);
    assert!(rising.press(origin(), false, false));

    rising.observe_window_activation(false);
    assert_eq!(rising.phase, DragPhase::Pressed { origin: origin() });
    rising.observe_window_activation(true);
    assert_eq!(rising.phase, DragPhase::Pressed { origin: origin() });
    assert_eq!(
        rising
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, false)
            .0,
        DragAction::StartMove
    );
    assert_eq!(rising.phase, DragPhase::Moving);

    rising.observe_window_activation(false);
    assert_eq!(rising.phase, DragPhase::Idle);
    assert_eq!(
        rising.capture_move(at(40.0, 10.0), Some(MouseButton::Left), true, false),
        (DragAction::None, false)
    );

    let mut released = state_with_activation(true);
    assert!(released.press(origin(), false, false));
    released.capture_release(MouseButton::Left, true, false);
    assert_eq!(released.phase, DragPhase::ReleasedForClick);
    released.observe_window_activation(false);
    assert_eq!(released.phase, DragPhase::Idle);
    assert_eq!(released.double_click(false), DragAction::None);
}

#[test]
fn render_time_block_check_is_idempotent_and_never_reads_activation() {
    for active in [false, true] {
        let mut state = state_with_activation(active);
        assert!(state.press(origin(), false, false));
        state.cancel_if_blocked(false);
        assert_eq!(state.phase, DragPhase::Pressed { origin: origin() });

        state.cancel_if_blocked(true);
        assert_eq!(state.phase, DragPhase::Idle);
        state.cancel_if_blocked(true);
        assert_eq!(state.phase, DragPhase::Idle);
    }
}

#[test]
fn lost_mouse_up_then_control_press_cannot_trigger_stale_drag() {
    let mut state = pressed_state();

    state.capture_press(MouseButton::Left, true);
    assert_eq!(state.phase, DragPhase::Idle);

    let (action, consume) =
        state.capture_move(at(60.0, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(action, DragAction::None);
    assert!(!consume);
    assert_eq!(state.phase, DragPhase::Idle);

    let mut stale = pressed_state();
    assert!(!stale.press(origin(), true, false));
    assert_eq!(stale.phase, DragPhase::Idle);
    assert_eq!(
        stale.capture_move(at(60.0, 10.0), Some(MouseButton::Left), true, false),
        (DragAction::None, false)
    );
}

#[gpui_kit::test]
fn real_window_deactivation_resets_drag_state(cx: &mut gpui_kit::TestAppContext) {
    struct Harness {
        state: gpui_kit::Entity<WindowDragState>,
    }
    impl gpui_kit::Render for Harness {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            gpui_kit::div()
        }
    }

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(|window, cx| Harness {
        state: cx.new(|cx| WindowDragState::new(window, cx)),
    });
    let state = view.read_with(cx, |harness, _| harness.state.clone());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    cx.update(|_, app| {
        state.update(app, |state, _| {
            assert!(state.press(origin(), false, false));
        });
    });
    assert_eq!(
        state.read_with(cx, |state, _| state.phase),
        DragPhase::Pressed { origin: origin() }
    );

    cx.deactivate_window();
    assert_eq!(
        state.read_with(cx, |state, _| state.phase),
        DragPhase::Idle,
        "phase must already be Idle upon deactivation without waiting for the next frame"
    );
}

#[gpui_kit::test]
fn window_destruction_releases_drag_state_and_observers(cx: &mut gpui_kit::TestAppContext) {
    struct Harness {
        state: gpui_kit::Entity<WindowDragState>,
    }
    impl gpui_kit::Render for Harness {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            gpui_kit::div()
        }
    }

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(|window, cx| Harness {
        state: cx.new(|cx| WindowDragState::new(window, cx)),
    });
    let state = view.read_with(cx, |harness, _| harness.state.clone());
    let weak = state.downgrade();
    drop(state);
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(weak.upgrade().is_none());
}

#[gpui_kit::test]
fn inactive_press_survives_120_real_render_frames_then_moves_once(
    cx: &mut gpui_kit::TestAppContext,
) {
    struct Harness {
        state: gpui_kit::Entity<WindowDragState>,
    }
    impl gpui_kit::Render for Harness {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            cx: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            self.state
                .update(cx, |state, _| state.cancel_if_blocked(false));
            gpui_kit::div().size_full()
        }
    }

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(|window, cx| Harness {
        state: cx.new(|cx| WindowDragState::new(window, cx)),
    });
    let state = view.read_with(cx, |harness, _| harness.state.clone());
    cx.deactivate_window();
    assert!(!cx.update(|window, _| window.is_window_active()));

    cx.update(|_, app| {
        state.update(app, |state, _| {
            assert!(state.press(origin(), false, false));
        });
    });
    for _ in 0..120 {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }
    assert_eq!(
        state.read_with(cx, |state, _| state.phase),
        DragPhase::Pressed { origin: origin() }
    );
    cx.update(|_, app| {
        state.update(app, |state, _| {
            let (action, consume) =
                state.capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, false);
            assert_eq!(action, DragAction::StartMove);
            assert!(consume);
            assert_eq!(state.phase, DragPhase::Moving);

            let (repeat, repeat_consume) =
                state.capture_move(at(60.0, 10.0), Some(MouseButton::Left), true, false);
            assert_eq!(repeat, DragAction::None);
            assert!(!repeat_consume);
            state.native_move_taken_over();
            state.capture_release(MouseButton::Left, true, false);
        });
    });
}

#[gpui_kit::test]
fn real_window_activation_edges_preserve_then_cancel_drag(cx: &mut gpui_kit::TestAppContext) {
    struct Harness {
        state: gpui_kit::Entity<WindowDragState>,
    }
    impl gpui_kit::Render for Harness {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            cx: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            self.state
                .update(cx, |state, _| state.cancel_if_blocked(false));
            gpui_kit::div().size_full()
        }
    }

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(|window, cx| Harness {
        state: cx.new(|cx| WindowDragState::new(window, cx)),
    });
    let state = view.read_with(cx, |harness, _| harness.state.clone());

    cx.deactivate_window();
    assert!(!cx.update(|window, _| window.is_window_active()));
    cx.update(|_, app| {
        state.update(app, |state, _| {
            assert!(state.press(origin(), false, false));
        });
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    assert_eq!(
        state.read_with(cx, |state, _| state.phase),
        DragPhase::Pressed { origin: origin() }
    );

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    assert_eq!(
        state.read_with(cx, |state, _| state.phase),
        DragPhase::Pressed { origin: origin() },
        "rising activation edge must not cancel an in-progress drag press"
    );

    cx.deactivate_window();
    assert_eq!(
        state.read_with(cx, |state, _| state.phase),
        DragPhase::Idle,
        "real deactivation falling edge must immediately cancel drag state"
    );
}
