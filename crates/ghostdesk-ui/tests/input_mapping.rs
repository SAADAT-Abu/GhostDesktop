//! @author kongweiguang

use ghostdesk_application::{
    KeyState, ModifierFlags, MouseButton as ProtocolMouseButton, NormalizedCoord,
    ReliableInputEvent,
};
use ghostdesk_domain::AccessMode;
use ghostdesk_ui::{
    InputBridge, KeyDispatchOutcome, LOCAL_CAPTURE_KEY_CONTEXT, LocalShortcutAction,
    gpui_kit::{Keystroke, Modifiers, MouseButton as GpuiMouseButton, NavigationDirection},
    key_name_to_scancode, map_mouse_button, to_modifier_flags,
};

#[path = "input_mapping/remote_passthrough.rs"]
mod remote_passthrough;

fn ctrl_alt_key(key: &str) -> Keystroke {
    Keystroke {
        modifiers: Modifiers {
            control: true,
            alt: true,
            ..Modifiers::none()
        },
        key: key.to_owned(),
        key_char: None,
    }
}

#[test]
fn local_reserved_shortcuts_match_strictly_and_never_leak_to_remote() {
    assert_eq!(LOCAL_CAPTURE_KEY_CONTEXT, "GhostDeskRemoteCaptured");

    let cases = [
        ("f", LocalShortcutAction::ToggleFullscreen),
        ("F", LocalShortcutAction::ToggleFullscreen),
        ("F11", LocalShortcutAction::ToggleFullscreen),
        ("left", LocalShortcutAction::PrevDisplay),
        ("ArrowLeft", LocalShortcutAction::PrevDisplay),
        ("right", LocalShortcutAction::NextDisplay),
        ("ArrowRight", LocalShortcutAction::NextDisplay),
        ("m", LocalShortcutAction::ToggleControlCenter),
        ("enter", LocalShortcutAction::ToggleCursorMode),
        ("g", LocalShortcutAction::ToggleHideFullscreenStrip),
        ("h", LocalShortcutAction::ToggleTelemetryHud),
        ("u", LocalShortcutAction::ToggleMiniWindow),
        ("t", LocalShortcutAction::OpenRemoteTerminal),
        ("end", LocalShortcutAction::SendCtrlAltDel),
        ("break", LocalShortcutAction::SendCtrlAltDel),
    ];

    for (key, expected) in cases {
        let mut bridge = InputBridge::new();
        let normal = Keystroke {
            modifiers: Modifiers::none(),
            key: "a".to_owned(),
            key_char: Some("a".to_owned()),
        };
        assert!(matches!(
            bridge.on_key_down(&normal, AccessMode::FullControl, true, false),
            KeyDispatchOutcome::RemoteEvents(_)
        ));

        let outcome = bridge.on_key_down(&ctrl_alt_key(key), AccessMode::FullControl, true, false);
        match outcome {
            KeyDispatchOutcome::LocalShortcut { action, pre_events } => {
                assert_eq!(action, expected);
                assert!(
                    pre_events.contains(&ReliableInputEvent::ReleaseAllModifiers),
                    "must release all remote modifiers before triggering a local reserved shortcut"
                );
            }
            other => {
                panic!("expected local reserved shortcut {key} to be intercepted, got {other:?}")
            }
        }
    }

    let ctrl_alt_shift_f = Keystroke {
        modifiers: Modifiers {
            control: true,
            alt: true,
            shift: true,
            ..Modifiers::none()
        },
        key: "f".to_owned(),
        key_char: None,
    };
    assert_eq!(InputBridge::match_local_shortcut(&ctrl_alt_shift_f), None);

    let alt_shift_v = Keystroke {
        modifiers: Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::none()
        },
        key: "v".to_owned(),
        key_char: None,
    };
    assert_eq!(
        InputBridge::match_local_shortcut(&alt_shift_v),
        Some(LocalShortcutAction::ToggleViewOnly)
    );
    let ctrl_alt_shift_v = Keystroke {
        modifiers: Modifiers {
            control: true,
            alt: true,
            shift: true,
            ..Modifiers::none()
        },
        key: "v".to_owned(),
        key_char: None,
    };
    assert_eq!(InputBridge::match_local_shortcut(&ctrl_alt_shift_v), None);
}

#[test]
fn bare_f11_forwards_both_remote_key_edges() {
    let mut bridge = InputBridge::new();
    let key = Keystroke {
        modifiers: Modifiers::none(),
        ..ctrl_alt_key("F11")
    };
    let KeyDispatchOutcome::RemoteEvents(events) =
        bridge.on_key_down(&key, AccessMode::FullControl, true, false)
    else {
        panic!("bare F11 should be forwarded to remote");
    };
    assert!(matches!(
        events.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(0x44),
            state: KeyState::Pressed,
            ..
        }]
    ));
    assert!(matches!(
        bridge.on_key_up(&key, AccessMode::FullControl),
        Some(ReliableInputEvent::Key {
            hid_usage: Some(0x44),
            state: KeyState::Released,
            ..
        })
    ));
}

#[test]
fn view_only_mode_blocks_all_remote_inputs_but_allows_local_shortcuts() {
    let mut bridge = InputBridge::new();
    let key_a = Keystroke {
        modifiers: Modifiers::none(),
        key: "a".to_owned(),
        key_char: Some("a".to_owned()),
    };

    assert_eq!(
        bridge.on_key_down(&key_a, AccessMode::ViewOnly, true, false),
        KeyDispatchOutcome::Ignored
    );
    assert_eq!(bridge.on_key_up(&key_a, AccessMode::ViewOnly), None);
    assert!(
        bridge
            .on_modifiers_changed(
                Modifiers {
                    control: true,
                    ..Modifiers::none()
                },
                AccessMode::ViewOnly
            )
            .is_empty()
    );
    assert_eq!(
        bridge.on_mouse_move(
            NormalizedCoord::from_unit_f32(0.5, 0.5),
            AccessMode::ViewOnly
        ),
        None
    );
    assert_eq!(
        bridge.on_mouse_button(
            GpuiMouseButton::Left,
            KeyState::Pressed,
            0,
            Some(NormalizedCoord::from_unit_f32(0.5, 0.5)),
            AccessMode::ViewOnly
        ),
        None
    );

    assert_eq!(
        bridge.on_key_down(&ctrl_alt_key("h"), AccessMode::ViewOnly, true, false),
        KeyDispatchOutcome::LocalShortcut {
            action: LocalShortcutAction::ToggleTelemetryHud,
            pre_events: Vec::new(),
        }
    );
}

#[test]
fn non_streaming_keys_never_pollute_tracked_keys_and_keep_local_shortcuts() {
    let mut bridge = InputBridge::new();
    let key_a = Keystroke {
        modifiers: Modifiers::none(),
        key: "a".to_owned(),
        key_char: Some("a".to_owned()),
    };

    assert_eq!(
        bridge.on_key_down(&key_a, AccessMode::FullControl, false, false),
        KeyDispatchOutcome::Ignored
    );
    assert_eq!(bridge.tracked_key_count(), 0);
    assert_eq!(bridge.on_key_up(&key_a, AccessMode::FullControl), None);

    assert_eq!(
        bridge.on_key_down(&ctrl_alt_key("f"), AccessMode::FullControl, false, false),
        KeyDispatchOutcome::LocalShortcut {
            action: LocalShortcutAction::ToggleFullscreen,
            pre_events: Vec::new(),
        }
    );
    assert_eq!(bridge.tracked_key_count(), 0);
}

#[test]
fn remote_app_forwards_desktop_only_reserved_shortcut_and_keeps_local_controls() {
    let ctrl_alt_t = Keystroke {
        modifiers: Modifiers {
            control: true,
            alt: true,
            ..Modifiers::none()
        },
        key: "t".to_owned(),
        key_char: None,
    };
    let mut desktop = InputBridge::new();
    match desktop.on_key_down(&ctrl_alt_t, AccessMode::FullControl, true, false) {
        KeyDispatchOutcome::LocalShortcut { action, pre_events } => {
            assert_eq!(action, LocalShortcutAction::OpenRemoteTerminal);
            assert!(pre_events.contains(&ReliableInputEvent::ReleaseAllModifiers));
        }
        other => panic!("desktop Ctrl+Alt+T should be a local reserved action, got {other:?}"),
    }
    let mut app = InputBridge::new();
    let outcome = app.on_key_down_remote_app(&ctrl_alt_t, AccessMode::FullControl, true, false);
    match outcome {
        KeyDispatchOutcome::RemoteEvents(events) => {
            assert!(events.iter().any(|event| matches!(
                event,
                ReliableInputEvent::Key {
                    hid_usage: Some(0x17),
                    state: KeyState::Pressed,
                    modifiers,
                    ..
                } if modifiers.contains(ModifierFlags::CTRL) && modifiers.contains(ModifierFlags::ALT)
            )));
        }
        other => panic!("RemoteApp Ctrl+Alt+T should be forwarded to remote, got {other:?}"),
    }

    let ctrl_alt_m = Keystroke {
        key: "m".to_owned(),
        ..ctrl_alt_t.clone()
    };
    assert_eq!(
        InputBridge::match_remote_app_local_shortcut(&ctrl_alt_m),
        Some(LocalShortcutAction::ToggleControlCenter)
    );
    assert_eq!(
        InputBridge::match_remote_app_local_shortcut(&ctrl_alt_t),
        None
    );
    let ctrl_alt_f11 = Keystroke {
        key: "F11".to_owned(),
        ..ctrl_alt_t
    };
    assert_eq!(
        InputBridge::match_remote_app_local_shortcut(&ctrl_alt_f11),
        Some(LocalShortcutAction::ToggleFullscreen)
    );
}

#[test]
fn focus_loss_releases_tracked_keys_and_emits_release_all_modifiers() {
    let mut bridge = InputBridge::new();
    bridge.set_capturing(true);

    let key_w = Keystroke {
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::none()
        },
        key: "w".to_owned(),
        key_char: Some("W".to_owned()),
    };
    assert!(matches!(
        bridge.on_key_down(&key_w, AccessMode::FullControl, true, false),
        KeyDispatchOutcome::RemoteEvents(_)
    ));
    assert_eq!(bridge.tracked_key_count(), 1);

    let released = bridge.on_focus_lost(AccessMode::FullControl);
    assert!(!bridge.is_capturing());
    assert_eq!(bridge.tracked_key_count(), 0);
    assert!(released.iter().any(|ev| matches!(
        ev,
        ReliableInputEvent::Key {
            scancode: 0x0011,
            state: KeyState::Released,
            ..
        }
    )));
    let release_all_count = released
        .iter()
        .filter(|ev| matches!(ev, ReliableInputEvent::ReleaseAllModifiers))
        .count();
    assert_eq!(release_all_count, 1);
    assert_eq!(
        released.last(),
        Some(&ReliableInputEvent::ReleaseAllModifiers)
    );
}

#[test]
fn scancode_modifier_flags_and_mouse_button_mappings_are_accurate() {
    assert_eq!(key_name_to_scancode("escape"), Some(0x0001));
    assert_eq!(key_name_to_scancode("enter"), Some(0x001C));
    assert_eq!(key_name_to_scancode("delete"), Some(0xE053));
    assert_eq!(key_name_to_scancode("ArrowRight"), Some(0xE04D));

    let flags = to_modifier_flags(Modifiers {
        control: true,
        shift: true,
        alt: false,
        platform: true,
        function: false,
    });
    assert!(flags.contains(ModifierFlags::CTRL));
    assert!(flags.contains(ModifierFlags::SHIFT));
    assert!(!flags.contains(ModifierFlags::ALT));
    assert!(flags.contains(ModifierFlags::META));

    assert_eq!(
        map_mouse_button(GpuiMouseButton::Navigate(NavigationDirection::Back)),
        ProtocolMouseButton::Back
    );
    assert_eq!(
        map_mouse_button(GpuiMouseButton::Navigate(NavigationDirection::Forward)),
        ProtocolMouseButton::Forward
    );
}

#[test]
fn input_elevation_required_ack_is_silent_in_tracker() {
    use ghostdesk_ui::{SystemControlAck, SystemControlAckTracker, SystemControlKind};

    let mut tracker = SystemControlAckTracker::default();
    let blocked = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::InputElevationRequired,
        accepted: false,
        detail: Some("SendInput was blocked by system UIPI".to_owned()),
    });
    assert!(blocked.message.is_empty());
    let recovered = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::InputElevationRequired,
        accepted: true,
        detail: None,
    });
    assert!(recovered.message.is_empty());
}

#[test]
fn settings_shortcut_labels_cover_control_center_ctrl_alt_del_and_top_strip_copy() {
    use ghostdesk_domain::DeviceOs;
    use ghostdesk_ui::settings_shortcut_labels_for_os;

    let win = settings_shortcut_labels_for_os(DeviceOs::Windows);
    assert_eq!(win.len(), 10);
    assert!(win.contains(&("Open / close control center", "Ctrl + Alt + M")));
    assert!(
        win.iter()
            .any(|(l, k)| l.contains("Ctrl+Alt+Del") && *k == "Ctrl + Alt + End")
    );
    assert!(
        win.iter()
            .any(|(l, _)| *l == "Hide the full-screen top bar")
    );
    assert!(win.iter().all(|(l, _)| !l.contains("floating ball")));

    let mac = settings_shortcut_labels_for_os(DeviceOs::MacOs);
    assert!(mac.contains(&("Open / close control center", "⌃⌥M")));
    assert!(
        mac.iter()
            .any(|(l, k)| l.contains("Ctrl+Alt+Del") && *k == "⌃⌥⌫")
    );
    assert!(
        mac.iter()
            .any(|(l, _)| *l == "Hide the full-screen top bar")
    );

    let linux = settings_shortcut_labels_for_os(DeviceOs::Linux);
    for (rows, label) in [
        (win, "Ctrl + Alt + F / F11"),
        (linux, "Ctrl + Alt + F / F11"),
        (mac, "⌃⌥F / F11"),
    ] {
        assert!(rows.contains(&("Toggle exclusive full screen", label)));
    }
    assert!(linux.contains(&("Open / close control center", "Ctrl + Alt + M")));
    assert!(
        linux
            .iter()
            .any(|(l, k)| l.contains("Ctrl+Alt+Del") && *k == "Ctrl + Alt + End")
    );
}

#[test]
fn macos_cjk_ime_punctuation_and_shifted_release_work_without_stuck_keys() {
    use ghostdesk_domain::DeviceOs;

    let mut bridge = InputBridge::with_local_os(DeviceOs::MacOs);
    bridge.set_remote_os(Some(DeviceOs::Windows));

    for (ime_key, ascii_key, expected_hid, expected_sc) in [
        ("\u{FF0C}", ",", 0x36u16, 0x33u32),
        ("\u{3002}", ".", 0x37u16, 0x34u32),
    ] {
        let down = Keystroke {
            modifiers: Modifiers::none(),
            key: ime_key.to_owned(),
            key_char: Some(ime_key.to_owned()),
        };
        let outcome = bridge.on_key_down(&down, AccessMode::FullControl, true, false);
        assert_eq!(
            outcome,
            KeyDispatchOutcome::RemoteEvents(vec![ReliableInputEvent::Key {
                scancode: expected_sc,
                hid_usage: Some(expected_hid),
                state: KeyState::Pressed,
                modifiers: ModifierFlags::default(),
            }])
        );
        assert_eq!(bridge.tracked_key_count(), 1);

        let up = Keystroke {
            modifiers: Modifiers::none(),
            key: ascii_key.to_owned(),
            key_char: Some(ascii_key.to_owned()),
        };
        assert_eq!(
            bridge.on_key_up(&up, AccessMode::FullControl),
            Some(ReliableInputEvent::Key {
                scancode: expected_sc,
                hid_usage: Some(expected_hid),
                state: KeyState::Released,
                modifiers: ModifierFlags::default(),
            })
        );
        assert_eq!(bridge.tracked_key_count(), 0);
    }

    let shifted_down = Keystroke {
        modifiers: Modifiers::none(),
        key: ">".to_owned(),
        key_char: Some(">".to_owned()),
    };
    assert!(matches!(
        bridge.on_key_down(&shifted_down, AccessMode::FullControl, true, false),
        KeyDispatchOutcome::RemoteEvents(_)
    ));
    let unshifted_up = Keystroke {
        modifiers: Modifiers::none(),
        key: ".".to_owned(),
        key_char: Some(".".to_owned()),
    };
    assert_eq!(
        bridge.on_key_up(&unshifted_up, AccessMode::FullControl),
        Some(ReliableInputEvent::Key {
            scancode: 0x34,
            hid_usage: Some(0x37),
            state: KeyState::Released,
            modifiers: ModifierFlags::default(),
        })
    );
    assert_eq!(bridge.tracked_key_count(), 0);

    let accented = Keystroke {
        modifiers: Modifiers::none(),
        key: "é".to_owned(),
        key_char: Some("é".to_owned()),
    };
    assert_eq!(
        bridge.on_key_down(&accented, AccessMode::FullControl, true, false),
        KeyDispatchOutcome::RemoteEvents(vec![ReliableInputEvent::UnicodeText {
            text: "é".to_owned(),
        }])
    );
    let unknown_ident = Keystroke {
        modifiers: Modifiers::none(),
        key: "UnknownKey".to_owned(),
        key_char: None,
    };
    assert_eq!(
        bridge.on_key_down(&unknown_ident, AccessMode::FullControl, true, false),
        KeyDispatchOutcome::Ignored
    );
    let unknown_with_ascii_char = Keystroke {
        modifiers: Modifiers::none(),
        key: "UnknownSpecialKey".to_owned(),
        key_char: Some("x".to_owned()),
    };
    assert_eq!(
        bridge.on_key_down(
            &unknown_with_ascii_char,
            AccessMode::FullControl,
            true,
            false
        ),
        KeyDispatchOutcome::Ignored
    );

    for prev_key in ["\u{3010}", "\u{300C}", "\u{300E}", "\u{3014}", "\u{FF3B}"] {
        assert_eq!(
            InputBridge::match_local_shortcut(&ctrl_alt_key(prev_key)),
            Some(LocalShortcutAction::PrevDisplay),
            "key {prev_key:?} should match PrevDisplay"
        );
    }
    for next_key in ["\u{3011}", "\u{300D}", "\u{300F}", "\u{3015}", "\u{FF3D}"] {
        assert_eq!(
            InputBridge::match_local_shortcut(&ctrl_alt_key(next_key)),
            Some(LocalShortcutAction::NextDisplay),
            "key {next_key:?} should match NextDisplay"
        );
    }
    assert_eq!(
        InputBridge::match_local_shortcut(&ctrl_alt_key("\u{FF26}")),
        Some(LocalShortcutAction::ToggleFullscreen)
    );
}
