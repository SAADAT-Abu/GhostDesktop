//! @author kongweiguang

use super::controlled_banner_avoidance::AVOIDANCE_COOLDOWN_MS;
use super::controlled_banner_geometry::BannerScreenRect;
use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerInputState, BannerMouseButton, HT_CAPTION,
    InputOrigin,
};
use super::layout::BannerLifecycleTable;

const HWND: isize = 0x100;

fn context() -> BannerInputContext {
    BannerInputContext::default()
}

fn drag_context(cursor: (i32, i32), origin: (i32, i32)) -> BannerInputContext {
    BannerInputContext {
        cursor_screen: cursor,
        window_origin: origin,
        window_rect: Some(BannerScreenRect {
            x: origin.0,
            y: origin.1,
            width: 388,
            height: 44,
        }),
        left_button_down: true,
        has_capture: true,
        now_ms: 0,
    }
}

fn tagged_move_context(
    cursor: (i32, i32),
    rect: BannerScreenRect,
    now_ms: u64,
    has_capture: bool,
) -> BannerInputContext {
    BannerInputContext {
        cursor_screen: cursor,
        window_origin: (rect.x, rect.y),
        window_rect: Some(rect),
        left_button_down: false,
        has_capture,
        now_ms,
    }
}

#[test]
fn capture_cancel_focus_loss_and_destroy_clear_gesture_state() {
    let mut release_sync = BannerInputState::new(HWND);
    release_sync.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    release_sync.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    release_sync.process(
        InputOrigin::Untagged,
        BannerInputEvent::CaptureChanged,
        context(),
    );
    assert!(release_sync.take_action_authorization(HWND));
    release_sync.finish_forwarded_mouse_up();
    assert!(!release_sync.take_action_authorization(HWND));

    let mut blank_click = BannerInputState::new(HWND);
    blank_click.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    let blank_up = blank_click.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!blank_up.release_capture);
    assert!(blank_up.clear_up_dispatch_state_after_forward);
    blank_click.process(
        InputOrigin::Untagged,
        BannerInputEvent::CaptureChanged,
        context(),
    );
    blank_click.finish_forwarded_mouse_up();
    assert!(!blank_click.take_action_authorization(HWND));
    blank_click.process(
        InputOrigin::Untagged,
        BannerInputEvent::CaptureChanged,
        context(),
    );
    assert!(!blank_click.take_action_authorization(HWND));

    for cancel in [
        BannerInputEvent::CaptureChanged,
        BannerInputEvent::CancelMode,
        BannerInputEvent::KillFocus,
        BannerInputEvent::Activate { active: false },
    ] {
        let mut canceled = BannerInputState::new(HWND);
        canceled.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            context(),
        );
        let outcome = canceled.process(InputOrigin::Untagged, cancel, context());
        if matches!(
            cancel,
            BannerInputEvent::CancelMode
                | BannerInputEvent::KillFocus
                | BannerInputEvent::Activate { active: false }
        ) {
            assert!(
                !outcome.release_capture,
                "non-drag cancel/blur must not interfere with GPUI capture: {cancel:?}"
            );
        }
        canceled.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            context(),
        );
        assert!(
            !canceled.take_action_authorization(HWND),
            "must not grant authorization after cancellation: {cancel:?}"
        );
    }

    for cancel in [
        BannerInputEvent::CancelMode,
        BannerInputEvent::KillFocus,
        BannerInputEvent::Activate { active: false },
    ] {
        let mut granted = BannerInputState::new(HWND);
        granted.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            context(),
        );
        granted.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            context(),
        );
        granted.process(
            InputOrigin::Untagged,
            BannerInputEvent::CaptureChanged,
            context(),
        );
        granted.process(InputOrigin::Untagged, cancel, context());
        assert!(
            !granted.take_action_authorization(HWND),
            "cancellation should clear authorization: {cancel:?}"
        );
    }

    let mut destroyed = BannerInputState::new(HWND);
    destroyed.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    destroyed.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    destroyed.clear_all();
    assert!(!destroyed.take_action_authorization(HWND));
    assert!(
        !destroyed
            .process(
                InputOrigin::Untagged,
                BannerInputEvent::ClientMove,
                drag_context((900, 900), (0, 0))
            )
            .consume
    );
}

#[test]
fn local_caption_drag_only_responds_to_untagged_moves_and_ends_cleanly() {
    let mut state = BannerInputState::new(HWND);
    let start = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((500, 300), (100, 100)),
    );
    assert!(start.consume && start.set_capture && !start.release_capture);
    assert_eq!(start.return_value, 0);

    let tagged_move = state.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientMove,
        drag_context((900, 800), (100, 100)),
    );
    assert!(tagged_move.consume && tagged_move.move_window_to.is_none());
    let local_move = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientMove,
        drag_context((530, 350), (100, 100)),
    );
    assert!(local_move.consume);
    assert_eq!(local_move.move_window_to, Some((130, 150)));

    let tagged_up = state.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(tagged_up.consume);
    let still_moving = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientMove,
        drag_context((540, 360), (100, 100)),
    );
    assert_eq!(still_moving.move_window_to, Some((140, 160)));
    let local_up = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(local_up.consume && local_up.release_capture);
    assert_eq!(local_up.drag_committed, Some((140, 160)));
    assert!(!state.take_action_authorization(HWND));
    let after_drag = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientMove,
        drag_context((600, 400), (100, 100)),
    );
    assert!(!after_drag.consume && after_drag.move_window_to.is_none());

    let mut tagged_caption = BannerInputState::new(HWND);
    let tagged_start = tagged_caption.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::NonClientDoubleClick {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((500, 300), (100, 100)),
    );
    assert!(tagged_start.consume && !tagged_start.set_capture);
    let after_tagged = tagged_caption.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientMove,
        drag_context((530, 350), (100, 100)),
    );
    assert!(!after_tagged.consume && after_tagged.move_window_to.is_none());

    let mut non_caption = BannerInputState::new(HWND);
    let passthrough = non_caption.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: 1,
        },
        drag_context((500, 300), (100, 100)),
    );
    assert!(!passthrough.consume && !passthrough.set_capture);

    let mut auth_then_drag = BannerInputState::new(HWND);
    auth_then_drag.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    auth_then_drag.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    auth_then_drag.finish_forwarded_mouse_up();
    auth_then_drag.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((500, 300), (100, 100)),
    );
    assert!(!auth_then_drag.take_action_authorization(HWND));

    for (cancel, expect_release) in [
        (
            BannerInputEvent::NonClientUp {
                button: BannerMouseButton::Left,
            },
            true,
        ),
        (BannerInputEvent::CancelMode, true),
        (BannerInputEvent::KillFocus, true),
        (BannerInputEvent::Activate { active: false }, true),
        (BannerInputEvent::CaptureChanged, false),
    ] {
        let mut drag = BannerInputState::new(HWND);
        drag.process(
            InputOrigin::Untagged,
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Left,
                hit_test: HT_CAPTION,
            },
            drag_context((500, 300), (100, 100)),
        );
        let end = drag.process(InputOrigin::Untagged, cancel, context());
        assert_eq!(
            end.release_capture, expect_release,
            "drag-end release flag mismatch: {cancel:?}"
        );
        assert_eq!(
            end.drag_committed, None,
            "a drag that did not move or was cancelled must not save an anchor: {cancel:?}"
        );
        let moved = drag.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientMove,
            drag_context((530, 350), (100, 100)),
        );
        assert!(
            !moved.consume && moved.move_window_to.is_none(),
            "must not move again after drag ended: {cancel:?}"
        );
    }
}

#[test]
fn lost_button_or_capture_ends_background_caption_drag_without_consuming_move() {
    for (left_button_down, has_capture, expect_release) in
        [(false, true, true), (true, false, false)]
    {
        let mut state = BannerInputState::new(HWND);
        state.process(
            InputOrigin::Untagged,
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Left,
                hit_test: HT_CAPTION,
            },
            drag_context((500, 300), (100, 100)),
        );
        let move_outcome = state.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientMove,
            BannerInputContext {
                cursor_screen: (540, 360),
                window_origin: (100, 100),
                window_rect: None,
                left_button_down,
                has_capture,
                now_ms: 0,
            },
        );
        assert!(!move_outcome.consume);
        assert!(move_outcome.move_window_to.is_none());
        assert_eq!(move_outcome.release_capture, expect_release);

        state.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            context(),
        );
        let up = state.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            context(),
        );
        assert!(up.clear_up_dispatch_state_after_forward);
        assert!(state.take_action_authorization(HWND));
        state.finish_forwarded_mouse_up();
    }
}

#[test]
fn new_local_down_clears_stale_drag_before_normal_press() {
    let mut state = BannerInputState::new(HWND);
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((500, 300), (100, 100)),
    );

    let down = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!down.consume);
    let up = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!up.consume && up.clear_up_dispatch_state_after_forward);
    assert!(state.take_action_authorization(HWND));
}

#[test]
fn drag_committed_requires_effective_displacement_and_normal_release() {
    let mut no_move = BannerInputState::new(HWND);
    no_move.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((500, 300), (100, 100)),
    );
    no_move.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientMove,
        drag_context((500, 300), (100, 100)),
    );
    let end_no_move = no_move.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(end_no_move.consume && end_no_move.release_capture);
    assert_eq!(end_no_move.drag_committed, None);

    for cancel in [
        BannerInputEvent::CancelMode,
        BannerInputEvent::KillFocus,
        BannerInputEvent::CaptureChanged,
        BannerInputEvent::Activate { active: false },
    ] {
        let mut state = BannerInputState::new(HWND);
        state.process(
            InputOrigin::Untagged,
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Left,
                hit_test: HT_CAPTION,
            },
            drag_context((500, 300), (100, 100)),
        );
        state.process(
            InputOrigin::Untagged,
            BannerInputEvent::ClientMove,
            drag_context((560, 330), (100, 100)),
        );
        let outcome = state.process(InputOrigin::Untagged, cancel, context());
        assert_eq!(
            outcome.drag_committed, None,
            "a cancel event must not save an anchor: {cancel:?}"
        );
    }

    let mut committed = BannerInputState::new(HWND);
    committed.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((500, 300), (100, 100)),
    );
    committed.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientMove,
        drag_context((560, 340), (100, 100)),
    );
    let end = committed.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert_eq!(end.drag_committed, Some((160, 140)));
}

#[test]
fn tagged_move_auto_avoidance_gates_cooldown_oscillation_and_generation() {
    let bottom_rect = BannerScreenRect {
        x: 766,
        y: 980,
        width: 388,
        height: 44,
    };
    let top_rect = BannerScreenRect {
        x: 766,
        y: 16,
        width: 388,
        height: 44,
    };

    let mut state = BannerInputState::new(HWND);
    for (origin, event, ctx) in [
        (
            InputOrigin::Untagged,
            BannerInputEvent::ClientMove,
            tagged_move_context((900, 1000), bottom_rect, 100, false),
        ),
        (
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::ClientMove,
            tagged_move_context((100, 100), bottom_rect, 100, false),
        ),
        (
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::MouseActivate,
            tagged_move_context((900, 1000), bottom_rect, 100, false),
        ),
        (
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            tagged_move_context((900, 1000), bottom_rect, 100, false),
        ),
        (
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            tagged_move_context((900, 1000), bottom_rect, 100, false),
        ),
        (
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::Keyboard,
            tagged_move_context((900, 1000), bottom_rect, 100, false),
        ),
        (
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::ClientMove,
            tagged_move_context((900, 1000), bottom_rect, 100, true),
        ),
    ] {
        assert!(
            !state.process(origin, event, ctx).request_avoidance,
            "must not trigger avoidance: {origin:?} {event:?}"
        );
    }

    let first = state.process(
        InputOrigin::GhostdeskTagged,
        BannerInputEvent::ClientMove,
        tagged_move_context((900, 1000), bottom_rect, 100, false),
    );
    assert!(first.consume && first.request_avoidance);
    let burst = state.process(
        InputOrigin::GhostdeskTagged,
        BannerInputEvent::NonClientMove,
        tagged_move_context((902, 1001), bottom_rect, 120, false),
    );
    assert!(burst.consume && !burst.request_avoidance);

    state.finish_avoidance_attempt(100, bottom_rect);
    let stayed_after_cooldown = state.process(
        InputOrigin::GhostdeskTagged,
        BannerInputEvent::ClientMove,
        tagged_move_context(
            (900, 1000),
            bottom_rect,
            100 + AVOIDANCE_COOLDOWN_MS + 500,
            false,
        ),
    );
    assert!(!stayed_after_cooldown.request_avoidance);

    let chased_too_soon = state.process(
        InputOrigin::GhostdeskTagged,
        BannerInputEvent::NonClientMove,
        tagged_move_context((900, 30), top_rect, 100 + AVOIDANCE_COOLDOWN_MS - 1, false),
    );
    assert!(!chased_too_soon.request_avoidance);

    let chased_after_cooldown = state.process(
        InputOrigin::GhostdeskTagged,
        BannerInputEvent::NonClientMove,
        tagged_move_context((900, 30), top_rect, 100 + AVOIDANCE_COOLDOWN_MS, false),
    );
    assert!(chased_after_cooldown.request_avoidance);

    state.finish_avoidance_attempt(1_500, top_rect);
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientDown {
            button: BannerMouseButton::Left,
            hit_test: HT_CAPTION,
        },
        drag_context((900, 30), (766, 16)),
    );
    let click_after_avoid = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::NonClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert_eq!(click_after_avoid.drag_committed, None);

    state.reset_avoidance();
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(
        !state
            .process(
                InputOrigin::GhostdeskTagged,
                BannerInputEvent::ClientMove,
                tagged_move_context((900, 1000), bottom_rect, 2_000, false),
            )
            .request_avoidance
    );
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(
        !state
            .process(
                InputOrigin::GhostdeskTagged,
                BannerInputEvent::ClientMove,
                tagged_move_context((900, 1000), bottom_rect, 2_000, false),
            )
            .request_avoidance,
        "must not trigger avoidance while a one-time permission is waiting to be used"
    );
    state.finish_forwarded_mouse_up();

    let mut table = BannerLifecycleTable::default();
    let gen1 = table.configure(HWND).generation;
    let outcome = table
        .process_message(
            HWND,
            gen1,
            InputOrigin::GhostdeskTagged,
            BannerInputEvent::ClientMove,
            tagged_move_context((900, 1000), bottom_rect, 100, false),
        )
        .unwrap();
    assert!(outcome.request_avoidance);
    assert!(table.remove_window(HWND, gen1));
    let gen2 = table.configure(HWND).generation;
    assert_ne!(gen1, gen2);
    assert!(!table.can_execute_pending_avoidance(HWND, gen1));
    assert!(!table.can_execute_pending_avoidance(HWND, gen2));
}
