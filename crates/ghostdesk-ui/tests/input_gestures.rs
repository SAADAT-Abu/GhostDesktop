//! @author kongweiguang

use ghostdesk_application::{KeyState, NormalizedCoord, ReliableInputEvent};
use ghostdesk_domain::AccessMode;
use ghostdesk_ui::{
    InputBridge, KeyDispatchOutcome,
    gpui_kit::{Keystroke, Modifiers, MouseButton as GpuiMouseButton},
};

#[test]
fn game_relative_mouse_computes_deltas_blocks_view_only_and_resets_on_focus_loss() {
    let mut bridge = InputBridge::new();

    assert_eq!(
        bridge.on_relative_mouse_move(100.0, 200.0, AccessMode::FullControl),
        None
    );
    assert_eq!(
        bridge.on_relative_mouse_move(118.4, 187.2, AccessMode::FullControl),
        Some((18, -13))
    );
    assert_eq!(
        bridge.on_relative_mouse_move(118.4, 187.2, AccessMode::FullControl),
        None
    );
    assert_eq!(
        bridge.on_relative_mouse_move(160.0, 240.0, AccessMode::ViewOnly),
        None
    );
    let _ = bridge.on_focus_lost(AccessMode::FullControl);
    assert_eq!(
        bridge.on_relative_mouse_move(500.0, 400.0, AccessMode::FullControl),
        None
    );
    assert_eq!(
        bridge.on_relative_mouse_move(505.0, 392.0, AccessMode::FullControl),
        Some((5, -8))
    );
    assert_eq!(
        bridge.on_relative_mouse_move(f32::NAN, 10.0, AccessMode::FullControl),
        None
    );
    assert_eq!(
        bridge.on_relative_mouse_move(100_000.0, -100_000.0, AccessMode::FullControl),
        Some((i16::MAX, i16::MIN))
    );

    let coord = ghostdesk_application::NormalizedCoord::from_unit_f32(0.25, 0.5);
    assert_eq!(
        bridge.on_mouse_move(coord, AccessMode::FullControl),
        Some(coord)
    );
    assert_eq!(
        bridge.on_mouse_button(
            GpuiMouseButton::Left,
            KeyState::Released,
            0,
            None,
            AccessMode::FullControl,
        ),
        None
    );
    assert!(
        bridge
            .on_mouse_button(
                GpuiMouseButton::Left,
                KeyState::Pressed,
                0,
                Some(coord),
                AccessMode::FullControl,
            )
            .is_some()
    );
    assert!(
        bridge
            .on_mouse_button(
                GpuiMouseButton::Left,
                KeyState::Released,
                0,
                None,
                AccessMode::FullControl,
            )
            .is_some()
    );
    assert_eq!(
        bridge.on_mouse_button(
            GpuiMouseButton::Left,
            KeyState::Released,
            0,
            None,
            AccessMode::FullControl,
        ),
        None
    );
}

#[test]
fn touchpad_pinch_zoom_accumulates_synthesizes_ctrl_and_releases_cleanly() {
    use ghostdesk_application::hid;
    use ghostdesk_ui::gpui_kit::TouchPhase;

    let mut bridge = InputBridge::new();

    assert!(
        bridge
            .on_pinch(0.25, TouchPhase::Moved, AccessMode::ViewOnly, true)
            .is_empty()
    );
    assert!(
        bridge
            .on_pinch(0.25, TouchPhase::Moved, AccessMode::FullControl, false)
            .is_empty()
    );
    assert!(!bridge.is_pinch_zoom_modifier_active());

    assert!(
        bridge
            .on_pinch(0.0, TouchPhase::Started, AccessMode::FullControl, true)
            .is_empty()
    );
    assert!(
        bridge
            .on_pinch(0.001, TouchPhase::Moved, AccessMode::FullControl, true)
            .is_empty()
    );
    assert!(!bridge.is_pinch_zoom_modifier_active());

    let first_move = bridge.on_pinch(0.001, TouchPhase::Moved, AccessMode::FullControl, true);
    assert_eq!(first_move.len(), 2);
    assert!(matches!(
        first_move[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            ..
        }
    ));
    assert_eq!(
        first_move[1],
        ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: true,
        }
    );
    assert!(bridge.is_pinch_zoom_modifier_active());

    let second_move = bridge.on_pinch(-0.20, TouchPhase::Moved, AccessMode::FullControl, true);
    assert_eq!(second_move.len(), 1);
    assert_eq!(
        second_move[0],
        ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: -119,
            high_resolution: true,
        }
    );

    let ended = bridge.on_pinch(0.0, TouchPhase::Ended, AccessMode::FullControl, true);
    assert_eq!(ended.len(), 1);
    assert!(matches!(
        ended[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Released,
            ..
        }
    ));
    assert!(!bridge.is_pinch_zoom_modifier_active());
}

#[test]
fn touchpad_pinch_coexists_with_physical_ctrl_and_clears_on_focus_loss() {
    use ghostdesk_application::hid;
    use ghostdesk_ui::gpui_kit::TouchPhase;

    let mut bridge = InputBridge::new();
    let _ = bridge.on_modifiers_changed(
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    let moved = bridge.on_pinch(0.20, TouchPhase::Moved, AccessMode::FullControl, true);
    assert_eq!(
        moved,
        vec![ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 120,
            high_resolution: true,
        }]
    );
    assert!(!bridge.is_pinch_zoom_modifier_active());
    assert!(
        bridge
            .on_pinch(0.0, TouchPhase::Ended, AccessMode::FullControl, true)
            .is_empty()
    );

    let mut bridge2 = InputBridge::new();
    let _ = bridge2.on_pinch(0.10, TouchPhase::Moved, AccessMode::FullControl, true);
    assert!(bridge2.is_pinch_zoom_modifier_active());
    let guard_events = bridge2.on_focus_lost(AccessMode::FullControl);
    assert!(guard_events.contains(&ReliableInputEvent::ReleaseAllModifiers));
    assert!(!bridge2.is_pinch_zoom_modifier_active());

    let mut bridge3 = InputBridge::new();
    let scroll_events = bridge3.on_scroll(
        ghostdesk_ui::gpui_kit::ScrollDelta::Lines(ghostdesk_ui::gpui_kit::point(0.0, 1.0)),
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
        true,
    );
    assert_eq!(scroll_events.len(), 3);
    assert!(matches!(
        scroll_events[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            ..
        }
    ));
    assert_eq!(
        scroll_events[1],
        ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: false,
        }
    );
    assert!(matches!(
        scroll_events[2],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Released,
            ..
        }
    ));

    let mut bridge4 = InputBridge::new();
    let _ = bridge4.on_pinch(0.10, TouchPhase::Moved, AccessMode::FullControl, true);
    assert!(bridge4.is_pinch_zoom_modifier_active());
    let key_w = Keystroke {
        modifiers: Modifiers::none(),
        key: "w".to_owned(),
        key_char: Some("w".to_owned()),
    };
    match bridge4.on_key_down(&key_w, AccessMode::FullControl, true, false) {
        KeyDispatchOutcome::RemoteEvents(events) => {
            assert_eq!(events.len(), 2);
            assert!(matches!(
                events[0],
                ReliableInputEvent::Key {
                    hid_usage: Some(hid::usage::CONTROL_LEFT),
                    state: KeyState::Released,
                    ..
                }
            ));
            assert!(matches!(
                events[1],
                ReliableInputEvent::Key {
                    hid_usage: Some(0x1A), // HID 'W'
                    state: KeyState::Pressed,
                    ..
                }
            ));
        }
        other => panic!("expected synthetic Ctrl release before key W, got {other:?}"),
    }
    assert!(!bridge4.is_pinch_zoom_modifier_active());

    let mut bridge5 = InputBridge::new();
    let _ = bridge5.on_pinch(0.10, TouchPhase::Moved, AccessMode::FullControl, true);
    let cancelled = bridge5.on_pinch(0.0, TouchPhase::Cancelled, AccessMode::FullControl, true);
    assert_eq!(cancelled.len(), 1);
    assert!(!bridge5.is_pinch_zoom_modifier_active());
}

#[test]
fn focus_lost_releases_held_mouse_buttons_symmetrically_before_release_all_modifiers() {
    let mut bridge = InputBridge::new();
    let coord = NormalizedCoord::from_unit_f32(0.4, 0.5);
    assert!(
        bridge
            .on_mouse_button(
                GpuiMouseButton::Left,
                KeyState::Pressed,
                2,
                Some(coord),
                AccessMode::FullControl,
            )
            .is_some()
    );
    let released = bridge.on_focus_lost(AccessMode::FullControl);
    assert!(
        released.iter().any(|ev| matches!(
            ev,
            ReliableInputEvent::MouseButton {
                button: ghostdesk_application::MouseButton::Left,
                state: KeyState::Released,
                display_id: 2,
                ..
            }
        )),
        "expected MouseButton::Left Released on focus loss, got: {released:?}"
    );
    assert_eq!(
        released.last(),
        Some(&ReliableInputEvent::ReleaseAllModifiers)
    );
    assert_eq!(
        bridge.on_mouse_button(
            GpuiMouseButton::Left,
            KeyState::Released,
            2,
            Some(coord),
            AccessMode::FullControl,
        ),
        None
    );
}
