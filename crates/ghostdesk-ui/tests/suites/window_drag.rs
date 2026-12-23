//! @author kongweiguang

use super::*;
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
fn rapid_move_out_of_narrow_drag_region_starts_move_once() {
    let mut state = pressed_state();

    let (action, consume) =
        state.capture_move(at(220.0, 40.0), Some(MouseButton::Left), false, false);
    assert_eq!(action, DragAction::StartMove);
    assert!(
        consume,
        "move event that initiates window drag must be intercepted and never leak to remote canvas"
    );
    assert_eq!(state.phase, DragPhase::Moving);

    let (repeat, repeat_consume) =
        state.capture_move(at(420.0, 220.0), Some(MouseButton::Left), false, false);
    assert_eq!(repeat, DragAction::None);
    assert!(!repeat_consume);
    assert_eq!(state.phase, DragPhase::Moving);

    state.capture_release(MouseButton::Left, false, false);
    assert_eq!(state.phase, DragPhase::Idle);
}

#[test]
fn sub_threshold_jitter_preserves_double_click() {
    let mut state = pressed_state();

    let (action, consume) =
        state.capture_move(at(11.5, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(action, DragAction::None);
    assert!(!consume);
    assert_eq!(state.phase, DragPhase::Pressed { origin: origin() });

    let (action, consume) =
        state.capture_move(at(11.0, 11.0), Some(MouseButton::Left), false, false);
    assert_eq!(action, DragAction::None);
    assert!(consume);
    assert_eq!(state.phase, DragPhase::Pressed { origin: origin() });

    state.capture_release(MouseButton::Left, true, false);
    assert_eq!(state.phase, DragPhase::ReleasedForClick);
    assert_eq!(state.double_click(false), DragAction::TitlebarDoubleClick);
    assert_eq!(state.phase, DragPhase::Idle);
}

#[test]
fn drag_over_threshold_starts_move_and_cancels_double_click() {
    let mut boundary = pressed_state();
    let (action, consume) =
        boundary.capture_move(at(12.0, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(action, DragAction::None);
    assert!(!consume);
    assert_eq!(boundary.phase, DragPhase::Pressed { origin: origin() });

    let mut state = pressed_state();
    let (action, consume) =
        state.capture_move(at(12.5, 10.0), Some(MouseButton::Left), true, false);
    assert_eq!(action, DragAction::StartMove);
    assert!(consume);
    assert_eq!(state.phase, DragPhase::Moving);

    assert_eq!(state.double_click(false), DragAction::None);
    assert_eq!(state.phase, DragPhase::Moving);

    state.capture_release(MouseButton::Left, true, false);
    assert_eq!(state.phase, DragPhase::Idle);
    assert_eq!(state.double_click(false), DragAction::None);
}

#[test]
fn idle_default_prevented_outside_release_and_repeat_never_double_click() {
    let mut idle = WindowDragState::default();
    assert_eq!(idle.double_click(false), DragAction::None);

    let mut prevented = WindowDragState::default();
    assert!(!prevented.press(origin(), true, false));
    assert_eq!(prevented.phase, DragPhase::Idle);
    prevented.capture_release(MouseButton::Left, true, false);
    assert_eq!(prevented.phase, DragPhase::Idle);
    assert_eq!(prevented.double_click(false), DragAction::None);

    let mut outside = pressed_state();
    outside.capture_release(MouseButton::Left, false, false);
    assert_eq!(outside.phase, DragPhase::Idle);
    assert_eq!(outside.double_click(false), DragAction::None);

    let mut right_up = pressed_state();
    right_up.capture_release(MouseButton::Right, true, false);
    assert_eq!(right_up.phase, DragPhase::Idle);
    assert_eq!(right_up.double_click(false), DragAction::None);

    let mut single = pressed_state();
    single.capture_release(MouseButton::Left, true, false);
    assert_eq!(single.double_click(false), DragAction::TitlebarDoubleClick);
    assert_eq!(single.double_click(false), DragAction::None);
}

#[test]
fn lost_mouse_up_recovers_on_unpressed_move_or_new_press() {
    let mut pressed = pressed_state();
    let (action, consume) = pressed.capture_move(at(13.0, 10.0), None, true, false);
    assert_eq!(action, DragAction::None);
    assert!(!consume);
    assert_eq!(pressed.phase, DragPhase::Idle);

    let mut right_move = pressed_state();
    let (action, _) =
        right_move.capture_move(at(18.0, 10.0), Some(MouseButton::Right), true, false);
    assert_eq!(action, DragAction::None);
    assert_eq!(right_move.phase, DragPhase::Idle);

    let mut moving = pressed_state();
    assert_eq!(
        moving
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), false, false)
            .0,
        DragAction::StartMove
    );
    assert_eq!(
        moving.capture_move(at(31.0, 10.0), None, false, false).0,
        DragAction::None
    );
    assert_eq!(moving.phase, DragPhase::Idle);

    let mut stale = pressed_state();
    stale.capture_release(MouseButton::Left, true, false);
    assert!(stale.press(origin(), false, false));
    assert_eq!(stale.phase, DragPhase::Pressed { origin: origin() });
    assert_eq!(
        stale
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, false)
            .0,
        DragAction::StartMove
    );

    let mut reset_button = pressed_state();
    reset_button.capture_press(MouseButton::Right, true);
    assert_eq!(reset_button.phase, DragPhase::Idle);
    let mut reset_outside = pressed_state();
    reset_outside.capture_press(MouseButton::Left, false);
    assert_eq!(reset_outside.phase, DragPhase::Idle);
}

#[test]
fn fullscreen_or_modal_block_suppresses_drag_and_double_click() {
    let mut blocked = WindowDragState::default();
    assert!(!blocked.press(origin(), false, true));
    assert_eq!(blocked.phase, DragPhase::Idle);
    assert_eq!(
        blocked.capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, true),
        (DragAction::None, false)
    );
    blocked.capture_release(MouseButton::Left, true, true);
    assert_eq!(blocked.phase, DragPhase::Idle);
    assert_eq!(blocked.double_click(true), DragAction::None);

    let mut cancels = pressed_state();
    let (action, consume) =
        cancels.capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, true);
    assert_eq!(action, DragAction::None);
    assert!(!consume);
    assert_eq!(cancels.phase, DragPhase::Idle);

    let mut blocked_release = pressed_state();
    blocked_release.capture_release(MouseButton::Left, true, true);
    assert_eq!(blocked_release.phase, DragPhase::Idle);
    assert_eq!(blocked_release.double_click(false), DragAction::None);

    let mut blocked_double = pressed_state();
    blocked_double.capture_release(MouseButton::Left, true, false);
    assert_eq!(blocked_double.phase, DragPhase::ReleasedForClick);
    assert_eq!(blocked_double.double_click(true), DragAction::None);
    assert_eq!(blocked_double.phase, DragPhase::Idle);
    assert_eq!(blocked_double.double_click(false), DragAction::None);
    assert_eq!(blocked_double.phase, DragPhase::Idle);
}

#[test]
fn multiple_windows_keep_drag_state_isolated() {
    let mut window_a = pressed_state();
    let mut window_b = pressed_state();

    assert_eq!(
        window_a
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, false)
            .0,
        DragAction::StartMove
    );
    assert_eq!(window_a.phase, DragPhase::Moving);
    assert_eq!(window_b.phase, DragPhase::Pressed { origin: origin() });

    window_a.capture_release(MouseButton::Left, true, false);
    assert_eq!(window_a.phase, DragPhase::Idle);
    assert_eq!(window_b.phase, DragPhase::Pressed { origin: origin() });

    assert_eq!(
        window_b
            .capture_move(at(10.5, 10.0), Some(MouseButton::Left), true, false)
            .0,
        DragAction::None
    );
    window_b.capture_release(MouseButton::Left, true, false);
    assert_eq!(window_b.phase, DragPhase::ReleasedForClick);
    assert_eq!(
        window_b.double_click(false),
        DragAction::TitlebarDoubleClick
    );
    assert_eq!(window_b.phase, DragPhase::Idle);
}

#[test]
fn controlled_banner_disables_double_click_but_keeps_drag() {
    let banner = WindowDragRegion::new("host-controlled-banner-drag").allow_double_click(false);
    assert!(!banner.allow_double_click);

    let normal = WindowDragRegion::new("session-topbar-drag-space");
    assert!(normal.allow_double_click);

    let region = WindowDragRegion::new("ghostdesk-terminal-topbar-drag").on_press(|_, _, _| {});
    assert!(region.on_press.is_some());

    let mut state = pressed_state();
    assert_eq!(
        state
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), true, false)
            .0,
        DragAction::StartMove
    );
    assert_eq!(state.phase, DragPhase::Moving);
}

#[test]
fn cancel_resets_any_phase_to_idle_idempotently() {
    let mut pressed = pressed_state();
    pressed.cancel();
    assert_eq!(pressed.phase, DragPhase::Idle);
    assert_eq!(pressed.double_click(false), DragAction::None);

    let mut moving = pressed_state();
    assert_eq!(
        moving
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), false, false)
            .0,
        DragAction::StartMove
    );
    assert_eq!(moving.phase, DragPhase::Moving);
    moving.cancel();
    assert_eq!(moving.phase, DragPhase::Idle);
    moving.capture_release(MouseButton::Left, true, false);
    assert_eq!(moving.phase, DragPhase::Idle);
    assert_eq!(moving.double_click(false), DragAction::None);

    let mut released = pressed_state();
    released.capture_release(MouseButton::Left, true, false);
    assert_eq!(released.phase, DragPhase::ReleasedForClick);
    released.cancel();
    assert_eq!(released.phase, DragPhase::Idle);
    assert_eq!(released.double_click(false), DragAction::None);

    let mut idle = WindowDragState::default();
    idle.cancel();
    idle.cancel();
    assert_eq!(idle.phase, DragPhase::Idle);

    let mut reused = pressed_state();
    reused.cancel();
    assert!(reused.press(origin(), false, false));
    assert_eq!(reused.phase, DragPhase::Pressed { origin: origin() });
}

#[test]
fn native_move_takeover_resets_before_the_next_mouse_event() {
    let mut state = pressed_state();
    assert_eq!(
        state
            .capture_move(at(30.0, 10.0), Some(MouseButton::Left), false, false)
            .0,
        DragAction::StartMove
    );
    assert_eq!(state.phase, DragPhase::Moving);
    state.native_move_taken_over();
    assert_eq!(state.phase, DragPhase::Idle);
    assert_eq!(
        state.capture_move(at(40.0, 10.0), Some(MouseButton::Left), false, false),
        (DragAction::None, false)
    );
    state.capture_release(MouseButton::Left, true, false);
    assert_eq!(state.phase, DragPhase::Idle);
    assert_eq!(state.double_click(false), DragAction::None);
}
