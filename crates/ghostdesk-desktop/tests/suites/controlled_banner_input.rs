//! @author kongweiguang

use ghostdesk_application::ports::media::GHOSTDESK_INJECTED_EXTRA_INFO;

use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerInputState, BannerMouseButton, HT_CAPTION,
    InputOrigin, MA_NOACTIVATE, MA_NOACTIVATEANDEAT, classify_pointer_origin,
    fallback_outcome_for_missing_state,
};

const HWND: isize = 0x100;

fn context() -> BannerInputContext {
    BannerInputContext::default()
}

fn drag_context(cursor: (i32, i32), origin: (i32, i32)) -> BannerInputContext {
    BannerInputContext {
        cursor_screen: cursor,
        window_origin: origin,
        window_rect: None,
        left_button_down: true,
        has_capture: true,
        now_ms: 0,
    }
}

fn assert_single_local_click_grants_once(button: BannerMouseButton, double_click: bool) {
    let mut state = BannerInputState::new(HWND);
    let down = if double_click {
        BannerInputEvent::ClientDoubleClick { button }
    } else {
        BannerInputEvent::ClientDown { button }
    };
    let down_outcome = state.process(InputOrigin::Untagged, down, context());
    assert!(!down_outcome.consume);
    let up_outcome = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp { button },
        context(),
    );
    assert!(!up_outcome.consume);
    assert!(
        !up_outcome.release_capture,
        "regular client-area KeyUp/ButtonUp must not release GPUI capture prematurely via subclass"
    );
    assert!(up_outcome.clear_up_dispatch_state_after_forward);
    assert!(state.take_action_authorization(HWND));
    assert!(!state.take_action_authorization(HWND));
    state.finish_forwarded_mouse_up();
}

#[test]
fn origin_classification_matches_injected_magic_only() {
    assert_eq!(
        classify_pointer_origin(GHOSTDESK_INJECTED_EXTRA_INFO),
        InputOrigin::GhostDeskTagged
    );
    for value in [0usize, 1, 0x1234_5678, usize::MAX, 0x4E4E_4452] {
        assert_eq!(
            classify_pointer_origin(value),
            InputOrigin::Untagged,
            "extra_info=0x{value:X} must not be misclassified as remote injection"
        );
    }
}

#[test]
fn tagged_mouse_and_keyboard_messages_are_consumed_without_authorization() {
    let mut state = BannerInputState::new(HWND);
    let cases = [
        (
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            0,
        ),
        (
            BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::Left,
            },
            0,
        ),
        (
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Right,
            },
            0,
        ),
        (
            BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::Right,
            },
            0,
        ),
        (
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Middle,
            },
            0,
        ),
        (
            BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::Middle,
            },
            0,
        ),
        (
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::X(1),
            },
            1,
        ),
        (
            BannerInputEvent::ClientDoubleClick {
                button: BannerMouseButton::X(2),
            },
            1,
        ),
        (
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            0,
        ),
        (
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Right,
            },
            0,
        ),
        (
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Middle,
            },
            0,
        ),
        (
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::X(1),
            },
            1,
        ),
        (BannerInputEvent::ClientMove, 0),
        (BannerInputEvent::ClientWheelVertical, 0),
        (BannerInputEvent::ClientWheelHorizontal, 0),
        (
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Left,
                hit_test: HT_CAPTION,
            },
            0,
        ),
        (
            BannerInputEvent::NonClientDoubleClick {
                button: BannerMouseButton::Left,
                hit_test: HT_CAPTION,
            },
            0,
        ),
        (
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Right,
                hit_test: HT_CAPTION,
            },
            0,
        ),
        (
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::Middle,
                hit_test: HT_CAPTION,
            },
            0,
        ),
        (
            BannerInputEvent::NonClientDown {
                button: BannerMouseButton::X(1),
                hit_test: HT_CAPTION,
            },
            1,
        ),
        (
            BannerInputEvent::NonClientUp {
                button: BannerMouseButton::Left,
            },
            0,
        ),
        (
            BannerInputEvent::NonClientUp {
                button: BannerMouseButton::Right,
            },
            0,
        ),
        (
            BannerInputEvent::NonClientUp {
                button: BannerMouseButton::X(2),
            },
            1,
        ),
        (BannerInputEvent::NonClientMove, 0),
        (BannerInputEvent::Keyboard, 0),
    ];
    for (event, expected_return) in cases {
        let outcome = state.process(
            InputOrigin::GhostDeskTagged,
            event,
            drag_context((500, 300), (100, 100)),
        );
        assert!(
            outcome.consume,
            "injected message must be consumed: {event:?}"
        );
        assert_eq!(
            outcome.return_value, expected_return,
            "return contract mismatch: {event:?}"
        );
        assert!(!outcome.set_capture && outcome.move_window_to.is_none());
        assert!(
            !state.take_action_authorization(HWND),
            "injected message must not grant authorization: {event:?}"
        );
    }
    let snapshot = state.tagged_consumption_snapshot();
    assert!(
        snapshot.mouse_button > 0,
        "must separately count injected mouse button consumption"
    );
    assert_eq!(
        snapshot.keyboard, 1,
        "must separately observe injected keyboard consumption"
    );
    assert_eq!(snapshot.mouse_activate, 0);
    assert_eq!(snapshot.total(), state.tagged_consumed_count());
}

#[test]
fn untagged_local_press_and_release_grants_one_shot_authorization() {
    assert_single_local_click_grants_once(BannerMouseButton::Left, false);
    assert_single_local_click_grants_once(BannerMouseButton::Left, true);

    let mut state = BannerInputState::new(HWND);
    let right_down = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Right,
        },
        context(),
    );
    assert!(!right_down.consume);
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Right,
        },
        context(),
    );
    assert!(!state.take_action_authorization(HWND));
}

#[test]
fn interleaved_tagged_and_orphan_local_releases_never_authorize() {
    let mut mixed = BannerInputState::new(HWND);
    mixed.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    let tagged_up = mixed.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(tagged_up.consume);
    assert!(!mixed.take_action_authorization(HWND));

    let mut remote_press = BannerInputState::new(HWND);
    remote_press.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    remote_press.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientDoubleClick {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    remote_press.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!remote_press.take_action_authorization(HWND));

    let mut orphan = BannerInputState::new(HWND);
    orphan.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!orphan.take_action_authorization(HWND));

    let mut cross_double = BannerInputState::new(HWND);
    cross_double.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDoubleClick {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    cross_double.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    cross_double.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::ClientDoubleClick {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    cross_double.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!cross_double.take_action_authorization(HWND));
}

#[test]
fn mouse_activate_codes_positive_counter_and_generation_isolation() {
    let mut state = BannerInputState::new(HWND);
    let tagged = state.process(
        InputOrigin::GhostDeskTagged,
        BannerInputEvent::MouseActivate,
        context(),
    );
    assert!(tagged.consume);
    assert_eq!(tagged.return_value, MA_NOACTIVATEANDEAT);
    assert_eq!(state.tagged_consumed_count(), 1);
    let tagged_snapshot = state.tagged_consumption_snapshot();
    assert_eq!(tagged_snapshot.mouse_activate, 1);
    assert_eq!(tagged_snapshot.mouse_button, 0);
    assert_eq!(tagged_snapshot.keyboard, 0);

    let local = state.process(
        InputOrigin::Untagged,
        BannerInputEvent::MouseActivate,
        context(),
    );
    assert!(local.consume);
    assert_eq!(local.return_value, MA_NOACTIVATE);
    assert_eq!(
        state.tagged_consumed_count(),
        1,
        "local message must not increment injected count"
    );
    assert_eq!(
        state.tagged_consumption_snapshot(),
        tagged_snapshot,
        "local MouseActivate must not alter injected category snapshot"
    );

    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(state.take_action_authorization(HWND));
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    state.advance_gesture_gen();
    assert!(
        !state.take_action_authorization(HWND),
        "stale authorization with mismatched gesture generation must be invalidated"
    );
}

#[test]
fn missing_state_fallback_preserves_mouse_activate_and_xbutton_contracts() {
    assert_eq!(
        fallback_outcome_for_missing_state(
            InputOrigin::GhostDeskTagged,
            BannerInputEvent::MouseActivate,
        ),
        Some(MA_NOACTIVATEANDEAT)
    );
    assert_eq!(
        fallback_outcome_for_missing_state(InputOrigin::Untagged, BannerInputEvent::MouseActivate,),
        Some(MA_NOACTIVATE)
    );

    let xbutton_down = BannerInputEvent::ClientDown {
        button: BannerMouseButton::X(1),
    };
    assert_eq!(
        fallback_outcome_for_missing_state(InputOrigin::GhostDeskTagged, xbutton_down),
        Some(1)
    );
    assert_eq!(
        fallback_outcome_for_missing_state(InputOrigin::Untagged, xbutton_down),
        None,
        "regular local non-MouseActivate message should still be forwarded"
    );
}

#[test]
fn local_action_authorization_is_bound_to_press_generation_and_window() {
    let mut state = BannerInputState::new(HWND);
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    let generation = state
        .active_local_press_generation(HWND)
        .expect("local down must expose its gesture generation");
    assert_eq!(generation, 1);
    assert_eq!(state.active_local_press_generation(HWND + 1), None);
    state.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert_eq!(state.active_local_press_generation(HWND), None);
    assert!(state.take_action_authorization_for_generation(HWND, generation));
    assert!(!state.take_action_authorization_for_generation(HWND, generation));

    let mut wrong_generation = BannerInputState::new(HWND);
    wrong_generation.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    wrong_generation.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!wrong_generation.take_action_authorization_for_generation(HWND, 2));
    assert!(
        !wrong_generation.take_action_authorization_for_generation(HWND, 1),
        "mismatched-generation request must also clear any existing authorization"
    );

    let mut wrong_window = BannerInputState::new(HWND);
    wrong_window.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientDown {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    wrong_window.process(
        InputOrigin::Untagged,
        BannerInputEvent::ClientUp {
            button: BannerMouseButton::Left,
        },
        context(),
    );
    assert!(!wrong_window.take_action_authorization_for_generation(HWND + 1, 1));
    assert!(
        !wrong_window.take_action_authorization_for_generation(HWND, 1),
        "cross-window request must not leave stale authorization to be misconsumed later"
    );
}
