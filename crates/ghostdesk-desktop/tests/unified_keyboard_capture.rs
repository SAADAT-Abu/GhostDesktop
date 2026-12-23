//! @author kongweiguang

use ghostdesk_desktop::{
    session_bridge::{HookModifierPolicySnapshot, ReliableInputSequenceGate},
    win_key_hook::{
        HookCaptureDecision, HookCaptureState, HookLocalAction, HookPhysicalModifiers,
        KeyboardCaptureMode, KeyboardCaptureTarget, classify_captured_key,
        hook_processing_required, is_paste_forward_event, is_paste_forward_event_for_policy,
        normalize_hook_scancode, prepare_hook_event_for_policy, register_keyboard_capture_hook,
        remap_hook_event_for_policy, route_physical_key,
    },
};
use ghostdesk_protocol::{
    KeyState, ModifierFlags, ReliableInputEvent,
    hid::{MacKeyMapping, MacModifierTarget, ModifierMappingPolicy, usage},
};
use ghostdesk_ui::LocalShortcutAction;
use std::sync::{Arc, Mutex};

fn desktop_target() -> KeyboardCaptureTarget {
    KeyboardCaptureTarget {
        registration_id: 11,
        foreground_hwnd: 0x100,
        generation: 1,
        mode: KeyboardCaptureMode::Desktop,
        enabled: true,
        capture_system_combos: true,
    }
}

fn remote_app_target() -> KeyboardCaptureTarget {
    KeyboardCaptureTarget {
        registration_id: 22,
        foreground_hwnd: 0x200,
        generation: 2,
        mode: KeyboardCaptureMode::RemoteApp,
        enabled: true,
        capture_system_combos: false,
    }
}

fn phys_ctrl() -> HookPhysicalModifiers {
    HookPhysicalModifiers {
        ctrl: true,
        lctrl: true,
        ..Default::default()
    }
}

fn phys_ctrl_alt() -> HookPhysicalModifiers {
    HookPhysicalModifiers {
        ctrl: true,
        alt: true,
        lctrl: true,
        lalt: true,
        ..Default::default()
    }
}

fn key_events(route: &ghostdesk_desktop::win_key_hook::HookKeyRoute) -> Vec<(u16, KeyState)> {
    route
        .deliveries
        .iter()
        .filter_map(|delivery| match &delivery.event {
            ReliableInputEvent::Key {
                hid_usage: Some(hid),
                state,
                ..
            } => Some((*hid, *state)),
            _ => None,
        })
        .collect()
}

fn first_key(
    route: &ghostdesk_desktop::win_key_hook::HookKeyRoute,
) -> (u16, KeyState, ModifierFlags) {
    route
        .deliveries
        .iter()
        .find_map(|delivery| match &delivery.event {
            ReliableInputEvent::Key {
                hid_usage: Some(hid),
                state,
                modifiers,
                ..
            } => Some((*hid, *state, *modifiers)),
            _ => None,
        })
        .expect("expected at least one key event")
}

#[test]
fn ctrl_digit_forwards_exact_physical_order_and_suppresses_local() {
    let target = desktop_target();
    let mut state = HookCaptureState::default();

    let ctrl_down = state.route(Some(&target), 0xA2, 0x1D, false, true, phys_ctrl());
    assert!(ctrl_down.suppress_local);
    assert!(ctrl_down.local_action.is_none());
    assert_eq!(ctrl_down.deliveries.len(), 1);
    assert_eq!(ctrl_down.deliveries[0].owner, target.registration_id);

    let digit_down = state.route(Some(&target), 0x31, 0x02, false, true, phys_ctrl());
    assert!(digit_down.suppress_local);
    match &digit_down.deliveries[0].event {
        ReliableInputEvent::Key {
            hid_usage: Some(hid),
            state: KeyState::Pressed,
            modifiers,
            ..
        } => {
            assert_eq!(*hid, 0x1E, "digit 1 must map to HID 0x1E");
            assert!(modifiers.contains(ModifierFlags::CTRL));
        }
        other => panic!("expected 1 Pressed, got {other:?}"),
    }

    let digit_up = state.route(Some(&target), 0x31, 0x02, false, false, phys_ctrl());
    assert!(digit_up.suppress_local);
    let ctrl_up = state.route(
        Some(&target),
        0xA2,
        0x1D,
        false,
        false,
        HookPhysicalModifiers::default(),
    );
    assert!(ctrl_up.suppress_local);

    let mut all = Vec::new();
    for route in [ctrl_down, digit_down, digit_up, ctrl_up] {
        all.extend(key_events(&route));
        assert!(route.local_action.is_none());
    }
    assert_eq!(
        all,
        vec![
            (usage::CONTROL_LEFT, KeyState::Pressed),
            (0x1E, KeyState::Pressed),
            (0x1E, KeyState::Released),
            (usage::CONTROL_LEFT, KeyState::Released),
        ]
    );
    assert_eq!(state.owned_count(), 0);
}

#[test]
fn common_ctrl_shortcuts_forward_once_without_local_leak() {
    let target = desktop_target();
    for (vk, _scan, expected_hid) in [(0x57u32, 0x11u32, 0x1Au16), (0x54, 0x14, 0x17)] {
        assert_eq!(
            classify_captured_key(&target, vk, expected_hid, &phys_ctrl()),
            HookCaptureDecision::Remote
        );
    }
    assert_eq!(
        classify_captured_key(&target, 0x09, 0x2B, &phys_ctrl()),
        HookCaptureDecision::Remote,
        "Ctrl+Tab must be captured for remote instead of local focus traversal"
    );

    let mut state = HookCaptureState::default();
    let mut phys = phys_ctrl();
    let ctrl_down = state.route(Some(&target), 0xA2, 0x1D, false, true, phys);
    phys.shift = true;
    phys.lshift = true;
    let shift_down = state.route(Some(&target), 0xA0, 0x2A, false, true, phys);
    let t_down = state.route(Some(&target), 0x54, 0x14, false, true, phys);
    let t_up = state.route(Some(&target), 0x54, 0x14, false, false, phys);
    phys.shift = false;
    phys.lshift = false;
    let shift_up = state.route(Some(&target), 0xA0, 0x2A, false, false, phys);
    let ctrl_up = state.route(
        Some(&target),
        0xA2,
        0x1D,
        false,
        false,
        HookPhysicalModifiers::default(),
    );

    let mut all = Vec::new();
    for route in [ctrl_down, shift_down, t_down, t_up, shift_up, ctrl_up] {
        assert!(
            route.suppress_local,
            "every stage of key combo must suppress local delivery"
        );
        assert!(route.local_action.is_none());
        all.extend(key_events(&route));
    }
    assert_eq!(
        all,
        vec![
            (usage::CONTROL_LEFT, KeyState::Pressed),
            (usage::SHIFT_LEFT, KeyState::Pressed),
            (0x17, KeyState::Pressed),
            (0x17, KeyState::Released),
            (usage::SHIFT_LEFT, KeyState::Released),
            (usage::CONTROL_LEFT, KeyState::Released),
        ]
    );
}

#[test]
fn local_reserved_shortcuts_release_remote_modifiers_and_dispatch_once() {
    let target = desktop_target();

    // Ctrl+Alt+M -> ToggleControlCenter
    let mut state = HookCaptureState::default();
    let phys = phys_ctrl_alt();
    let ctrl = state.route(Some(&target), 0xA2, 0x1D, false, true, phys_ctrl());
    assert!(ctrl.deliveries.iter().any(|d| matches!(
        d.event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            ..
        }
    )));
    let alt = state.route(Some(&target), 0xA4, 0x38, false, true, phys);
    assert!(alt.deliveries.iter().any(|d| matches!(
        d.event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::ALT_LEFT),
            state: KeyState::Pressed,
            ..
        }
    )));
    let m_down = state.route(Some(&target), 0x4D, 0x32, false, true, phys);
    assert!(m_down.suppress_local);
    assert_eq!(
        m_down.local_action,
        Some(HookLocalAction::LocalShortcut(
            LocalShortcutAction::ToggleControlCenter
        ))
    );
    assert_eq!(m_down.local_action_owner, Some(target.registration_id));
    let has_ctrl_release = m_down.deliveries.iter().any(|d| {
        matches!(
            d.event,
            ReliableInputEvent::Key {
                hid_usage: Some(usage::CONTROL_LEFT),
                state: KeyState::Released,
                ..
            }
        )
    });
    let has_alt_release = m_down.deliveries.iter().any(|d| {
        matches!(
            d.event,
            ReliableInputEvent::Key {
                hid_usage: Some(usage::ALT_LEFT),
                state: KeyState::Released,
                ..
            }
        )
    });
    assert!(
        has_ctrl_release && has_alt_release,
        "must release remote Ctrl/Alt before local action"
    );
    assert!(
        m_down
            .deliveries
            .iter()
            .any(|d| matches!(d.event, ReliableInputEvent::ReleaseAllModifiers))
    );
    assert!(
        !m_down.deliveries.iter().any(|d| matches!(
            d.event,
            ReliableInputEvent::Key {
                hid_usage: Some(0x10),
                state: KeyState::Pressed,
                ..
            }
        )),
        "locally reserved key M must never leak to remote"
    );
    assert_eq!(state.owned_count(), 0);

    let repeat = state.route(Some(&target), 0x4D, 0x32, false, true, phys);
    assert!(repeat.suppress_local);
    assert!(repeat.local_action.is_none());
    assert!(repeat.deliveries.is_empty());

    for (vk, scan, extended) in [
        (0x4D, 0x32, false),
        (0xA4, 0x38, false),
        (0xA2, 0x1D, false),
    ] {
        let up = state.route(
            Some(&target),
            vk,
            scan,
            extended,
            false,
            HookPhysicalModifiers::default(),
        );
        assert!(up.suppress_local);
        assert!(up.deliveries.is_empty());
        assert!(up.local_action.is_none());
    }

    assert_eq!(
        classify_captured_key(&target, 0x46, 0x09, &phys_ctrl_alt()),
        HookCaptureDecision::LocalAction(HookLocalAction::LocalShortcut(
            LocalShortcutAction::ToggleFullscreen
        ))
    );
    assert_eq!(
        classify_captured_key(&target, 0x7A, 0x44, &phys_ctrl_alt()),
        HookCaptureDecision::LocalAction(HookLocalAction::LocalShortcut(
            LocalShortcutAction::ToggleFullscreen
        ))
    );
    let alt_shift_v = HookPhysicalModifiers {
        alt: true,
        lalt: true,
        shift: true,
        lshift: true,
        ..Default::default()
    };
    assert_eq!(
        classify_captured_key(&target, 0x56, 0x19, &alt_shift_v),
        HookCaptureDecision::LocalAction(HookLocalAction::LocalShortcut(
            LocalShortcutAction::ToggleViewOnly
        ))
    );
}

#[test]
fn remote_app_policy_keeps_local_controls_and_forwards_desktop_only_shortcuts() {
    let target = remote_app_target();
    let phys = phys_ctrl_alt();

    assert_eq!(
        classify_captured_key(&target, 0x54, 0x17, &phys),
        HookCaptureDecision::Remote,
        "RemoteApp Ctrl+Alt+T must be forwarded to remote app"
    );
    assert_eq!(
        classify_captured_key(&target, 0x4D, 0x10, &phys),
        HookCaptureDecision::LocalAction(HookLocalAction::ToggleAppMenu)
    );
    assert_eq!(
        classify_captured_key(&target, 0x46, 0x09, &phys),
        HookCaptureDecision::LocalAction(HookLocalAction::ToggleAppFullscreen)
    );
    assert_eq!(
        classify_captured_key(&target, 0x7A, 0x44, &phys),
        HookCaptureDecision::LocalAction(HookLocalAction::ToggleAppFullscreen)
    );
    let alt_only = HookPhysicalModifiers {
        alt: true,
        lalt: true,
        ..Default::default()
    };
    assert_eq!(
        classify_captured_key(&target, 0x73, 0x3D, &alt_only),
        HookCaptureDecision::LocalAction(HookLocalAction::DetachWindow),
        "RemoteApp Alt+F4 must unbind local window instead of forwarding close to remote app"
    );
    let win_phys = HookPhysicalModifiers {
        lwin: true,
        ..Default::default()
    };
    assert_eq!(
        classify_captured_key(&target, 0x5B, usage::META_LEFT, &win_phys),
        HookCaptureDecision::PassThrough,
        "Win key in RemoteApp yields back to local window switching"
    );
    assert_eq!(
        classify_captured_key(&target, 0x09, usage::TAB, &alt_only),
        HookCaptureDecision::PassThrough,
        "Alt+Tab in RemoteApp yields back to local window switching"
    );

    let mut state = HookCaptureState::default();
    let mut all = Vec::new();
    for (vk, scan, extended, is_down) in [
        (0xA2u32, 0x1Du32, false, true),
        (0xA4, 0x38, false, true),
        (0x54, 0x14, false, true),
        (0x54, 0x14, false, false),
        (0xA4, 0x38, false, false),
        (0xA2, 0x1D, false, false),
    ] {
        let phys_now = match (vk, is_down) {
            (0xA2, true) => phys_ctrl(),
            (0xA2, false) => HookPhysicalModifiers::default(),
            (0xA4, true) => phys,
            (0xA4, false) => phys_ctrl(),
            _ => phys,
        };
        let route = state.route(Some(&target), vk, scan, extended, is_down, phys_now);
        assert!(route.suppress_local);
        assert!(route.local_action.is_none());
        for delivery in route.deliveries {
            assert_eq!(delivery.owner, target.registration_id);
            all.push(delivery.event);
        }
    }
    assert!(all.iter().any(|event| matches!(
        event,
        ReliableInputEvent::Key {
            hid_usage: Some(0x17),
            state: KeyState::Pressed,
            modifiers,
            ..
        } if modifiers.contains(ModifierFlags::CTRL) && modifiers.contains(ModifierFlags::ALT)
    )));
}

#[test]
fn exact_hwnd_mismatch_ignores_non_viewer_foreground_window() {
    let target = desktop_target();
    assert!(target.matches_foreground(0x100));
    assert!(!target.matches_foreground(0x101));
    assert!(!target.matches_foreground(0));
    let mut disabled = target;
    disabled.enabled = false;
    assert!(!disabled.matches_foreground(0x100));
    let mut unbound = target;
    unbound.foreground_hwnd = 0;
    assert!(!unbound.matches_foreground(0));

    let mut state = HookCaptureState::default();
    let route = state.route(None, 0xA2, 0x1D, false, true, phys_ctrl());
    assert!(!route.suppress_local);
    assert!(route.deliveries.is_empty());
    assert_eq!(state.owned_count(), 0);

    let wrong_target = KeyboardCaptureTarget {
        foreground_hwnd: 0x999,
        ..target
    };
    let mut state2 = HookCaptureState::default();
    let matched = state2.route(
        Some(&wrong_target).filter(|t| t.matches_foreground(0x100)),
        0x31,
        0x02,
        false,
        true,
        phys_ctrl(),
    );
    assert!(!matched.suppress_local);
    assert!(matched.deliveries.is_empty());
    let _ = route;
}

#[test]
fn focus_change_key_up_never_leaks_to_new_viewer() {
    let target_a = desktop_target();
    let target_b = remote_app_target();
    let mut state = HookCaptureState::default();
    let _ = state.route(Some(&target_a), 0xA2, 0x1D, false, true, phys_ctrl());
    let _ = state.route(Some(&target_a), 0x31, 0x02, false, true, phys_ctrl());

    let up_one = state.route(Some(&target_b), 0x31, 0x02, false, false, phys_ctrl());
    assert!(up_one.suppress_local);
    assert_eq!(up_one.deliveries.len(), 1);
    assert_eq!(up_one.deliveries[0].owner, target_a.registration_id);
    assert!(matches!(
        up_one.deliveries[0].event,
        ReliableInputEvent::Key {
            hid_usage: Some(0x1E),
            state: KeyState::Released,
            ..
        }
    ));
    let up_ctrl = state.route(
        Some(&target_b),
        0xA2,
        0x1D,
        false,
        false,
        HookPhysicalModifiers::default(),
    );
    assert_eq!(up_ctrl.deliveries[0].owner, target_a.registration_id);

    let mut state = HookCaptureState::default();
    let _ = state.route(Some(&target_a), 0xA2, 0x1D, false, true, phys_ctrl());
    let _ = state.route(Some(&target_a), 0x31, 0x02, false, true, phys_ctrl());
    let drained = state.release_owner(target_a.registration_id);
    assert!(
        drained
            .iter()
            .any(|d| matches!(d.event, ReliableInputEvent::ReleaseAllModifiers))
    );
    assert!(
        drained
            .iter()
            .filter(|d| matches!(
                d.event,
                ReliableInputEvent::Key {
                    state: KeyState::Released,
                    ..
                }
            ))
            .count()
            >= 2
    );
    assert_eq!(state.owned_count(), 0);
    let stale_up = state.route(Some(&target_b), 0x31, 0x02, false, false, phys_ctrl());
    assert!(stale_up.suppress_local);
    assert!(
        stale_up.deliveries.is_empty(),
        "leftover KeyUp after cleanup must not be sent to new session"
    );
    let stale_ctrl_up = state.route(
        Some(&target_b),
        0xA2,
        0x1D,
        false,
        false,
        HookPhysicalModifiers::default(),
    );
    assert!(stale_ctrl_up.suppress_local && stale_ctrl_up.deliveries.is_empty());

    let new_ctrl = state.route(Some(&target_b), 0xA2, 0x1D, false, true, phys_ctrl());
    assert_eq!(new_ctrl.deliveries[0].owner, target_b.registration_id);
    assert_eq!(new_ctrl.deliveries.len(), 1);
}

#[test]
fn right_modifiers_altgr_extended_and_numpad_map_correctly() {
    assert_eq!(normalize_hook_scancode(0x4B, true), 0xE04B);
    assert_eq!(normalize_hook_scancode(0x1D, true), 0xE01D);
    assert_eq!(
        HookCaptureState::resolve_hid_usage(0x25, 0x4B, true),
        Some(usage::ARROW_LEFT)
    );
    assert_eq!(
        HookCaptureState::resolve_hid_usage(0x27, 0x4D, true),
        Some(usage::ARROW_RIGHT)
    );
    assert_eq!(
        HookCaptureState::resolve_hid_usage(0x61, 0x4F, false),
        Some(0x59),
        "numpad 1 should map to HID Numpad 1"
    );
    assert_eq!(
        HookCaptureState::resolve_hid_usage(0xA3, 0x1D, true),
        Some(usage::CONTROL_RIGHT)
    );

    let target = desktop_target();
    let mut state = HookCaptureState::default();
    let right_alt_phys = HookPhysicalModifiers {
        alt: true,
        ralt: true,
        ..Default::default()
    };
    let alt_down = state.route(Some(&target), 0xA5, 0x38, true, true, right_alt_phys);
    assert!(matches!(
        alt_down.deliveries[0].event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::ALT_RIGHT),
            state: KeyState::Pressed,
            ..
        }
    ));

    let pseudo_phys = HookPhysicalModifiers {
        ctrl: true,
        alt: true,
        lctrl: true,
        ralt: true,
        ..right_alt_phys
    };
    let pseudo_ctrl = state.route(Some(&target), 0xA2, 0x1D, false, true, pseudo_phys);
    assert!(pseudo_ctrl.suppress_local);
    assert!(
        pseudo_ctrl.deliveries.is_empty(),
        "AltGr synthetic LCtrl must not be sent to remote"
    );

    let q_down = state.route(Some(&target), 0x51, 0x10, false, true, pseudo_phys);
    assert!(q_down.suppress_local);
    let q_event = &q_down.deliveries[0].event;
    assert!(matches!(
        q_event,
        ReliableInputEvent::Key {
            hid_usage: Some(0x14),
            state: KeyState::Pressed,
            ..
        }
    ));
    if let ReliableInputEvent::Key { modifiers, .. } = q_event {
        assert!(!modifiers.contains(ModifierFlags::CTRL));
        assert!(modifiers.contains(ModifierFlags::ALT));
    }

    let pseudo_ctrl_up = state.route(Some(&target), 0xA2, 0x1D, false, false, right_alt_phys);
    assert!(pseudo_ctrl_up.suppress_local && pseudo_ctrl_up.deliveries.is_empty());
    let alt_up = state.route(
        Some(&target),
        0xA5,
        0x38,
        true,
        false,
        HookPhysicalModifiers::default(),
    );
    assert!(matches!(
        alt_up.deliveries[0].event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::ALT_RIGHT),
            state: KeyState::Released,
            ..
        }
    ));

    let right_ctrl_phys = HookPhysicalModifiers {
        ctrl: true,
        rctrl: true,
        ..Default::default()
    };
    let rctrl_down = state.route(Some(&target), 0xA3, 0x1D, true, true, right_ctrl_phys);
    assert!(matches!(
        rctrl_down.deliveries[0].event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::CONTROL_RIGHT),
            state: KeyState::Pressed,
            ..
        }
    ));
    let rctrl_up = state.route(
        Some(&target),
        0xA3,
        0x1D,
        true,
        false,
        HookPhysicalModifiers::default(),
    );
    assert!(matches!(
        rctrl_up.deliveries[0].event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::CONTROL_RIGHT),
            state: KeyState::Released,
            ..
        }
    ));
}

#[test]
fn queue_overflow_advances_epoch_and_requires_release_barrier() {
    let gate = ReliableInputSequenceGate::new();
    assert_eq!(gate.snapshot_epoch(), 0);
    assert!(!gate.barrier_pending());
    assert_eq!(gate.take_barrier(), None);

    assert_eq!(gate.mark_overflow(), 1);
    assert!(gate.barrier_pending());
    assert!(
        gate.is_stale(0),
        "old events queued before overflow must all become stale"
    );
    assert!(
        !gate.is_stale(1),
        "new epoch events after overflow may continue delivery after barrier"
    );
    assert_eq!(gate.take_barrier(), Some(1));
    assert!(!gate.barrier_pending());
    assert_eq!(gate.take_barrier(), None);

    assert_eq!(gate.mark_overflow(), 2);
    assert!(gate.is_stale(1));
    assert!(!gate.is_stale(2));
    assert_eq!(gate.take_barrier(), Some(2));
}

#[test]
fn hook_captured_ctrl_v_preserves_pre_paste_detection() {
    let target = desktop_target();
    let mut state = HookCaptureState::default();
    let _ = state.route(Some(&target), 0xA2, 0x1D, false, true, phys_ctrl());
    let v_down = state.route(Some(&target), 0x56, 0x2F, false, true, phys_ctrl());
    assert!(v_down.suppress_local);
    let v_event = &v_down.deliveries[0].event;
    assert!(
        is_paste_forward_event(v_event),
        "Ctrl+V captured by hook must still trigger pre-paste clipboard sync"
    );

    let plain_v = ReliableInputEvent::Key {
        scancode: 0x2F,
        hid_usage: Some(0x19),
        state: KeyState::Pressed,
        modifiers: ModifierFlags::default(),
    };
    assert!(!is_paste_forward_event(&plain_v));
    let released_v = ReliableInputEvent::Key {
        scancode: 0x2F,
        hid_usage: Some(0x19),
        state: KeyState::Released,
        modifiers: ModifierFlags(ModifierFlags::CTRL),
    };
    assert!(!is_paste_forward_event(&released_v));
    let meta_v = ReliableInputEvent::Key {
        scancode: 0x2F,
        hid_usage: Some(0x19),
        state: KeyState::Pressed,
        modifiers: ModifierFlags(ModifierFlags::META),
    };
    assert!(is_paste_forward_event(&meta_v));
}

#[test]
fn suppressed_modifier_ledger_is_authoritative_for_shortcut_classification() {
    let target = desktop_target();
    let mut state = HookCaptureState::default();
    let blind = HookPhysicalModifiers::default();

    let ctrl_down = state.route(Some(&target), 0xA2, 0x1D, false, true, blind);
    assert!(ctrl_down.suppress_local);
    assert_eq!(
        key_events(&ctrl_down),
        vec![(usage::CONTROL_LEFT, KeyState::Pressed)]
    );

    let digit_down = state.route(Some(&target), 0x31, 0x02, false, true, blind);
    assert!(digit_down.suppress_local);
    let (hid, st, modifiers) = first_key(&digit_down);
    assert_eq!((hid, st), (0x1E, KeyState::Pressed));
    assert!(modifiers.contains(ModifierFlags::CTRL));
    assert!(
        state
            .route(Some(&target), 0x31, 0x02, false, false, blind)
            .suppress_local
    );

    let c_down = state.route(Some(&target), 0x43, 0x2E, false, true, blind);
    assert!(c_down.suppress_local && c_down.local_action.is_none());
    let (c_hid, c_state, c_modifiers) = first_key(&c_down);
    assert_eq!((c_hid, c_state), (0x06, KeyState::Pressed));
    assert!(c_modifiers.contains(ModifierFlags::CTRL));
    let _ = state.route(Some(&target), 0x43, 0x2E, false, false, blind);

    let v_down = state.route(Some(&target), 0x56, 0x2F, false, true, blind);
    assert!(v_down.suppress_local);
    let (v_hid, _, v_modifiers) = first_key(&v_down);
    assert_eq!(v_hid, 0x19);
    assert!(v_modifiers.contains(ModifierFlags::CTRL));
    assert!(
        is_paste_forward_event(&v_down.deliveries[0].event),
        "suppressed Ctrl must not cause Ctrl+V to lose pre-paste detection"
    );
    let _ = state.route(Some(&target), 0x56, 0x2F, false, false, blind);

    let alt_down = state.route(Some(&target), 0xA4, 0x38, false, true, blind);
    assert!(alt_down.suppress_local);
    let m_down = state.route(Some(&target), 0x4D, 0x32, false, true, blind);
    assert_eq!(
        m_down.local_action,
        Some(HookLocalAction::LocalShortcut(
            LocalShortcutAction::ToggleControlCenter
        ))
    );
    assert!(
        m_down
            .deliveries
            .iter()
            .any(|delivery| matches!(delivery.event, ReliableInputEvent::ReleaseAllModifiers))
    );

    for (vk, scan) in [(0x4Du32, 0x32u32), (0xA4, 0x38), (0xA2, 0x1D)] {
        let up = state.route(Some(&target), vk, scan, false, false, blind);
        assert!(up.suppress_local && up.deliveries.is_empty());
    }
    assert!(!state.has_pending_hook_state());
}

#[test]
fn modifiers_held_before_capture_are_synthesized_from_sampled_state() {
    let target = desktop_target();
    let mut state = HookCaptureState::default();
    let pre_held = HookPhysicalModifiers {
        ctrl: true,
        lctrl: true,
        ..Default::default()
    };
    let x_down = state.route(Some(&target), 0x58, 0x2D, false, true, pre_held);
    assert!(x_down.suppress_local);
    assert_eq!(
        key_events(&x_down),
        vec![
            (usage::CONTROL_LEFT, KeyState::Pressed),
            (0x1B, KeyState::Pressed)
        ]
    );
    let (_, _, modifiers) = first_key(&x_down);
    assert!(modifiers.contains(ModifierFlags::CTRL));
}

#[test]
fn right_win_never_synthesizes_phantom_left_win() {
    let target = desktop_target();
    let mut state = HookCaptureState::default();
    let right_win = HookPhysicalModifiers {
        rwin: true,
        ..Default::default()
    };
    let space = state.route(Some(&target), 0x20, 0x39, false, true, right_win);
    assert!(space.suppress_local);
    let events = key_events(&space);
    assert!(
        events.contains(&(usage::META_RIGHT, KeyState::Pressed)),
        "actual events: {events:?}"
    );
    assert!(
        !events.iter().any(|(hid, _)| *hid == usage::META_LEFT),
        "holding only Right Win must not synthesize Left Win: {events:?}"
    );
    let (_, _, modifiers) = first_key(&space);
    assert!(modifiers.contains(ModifierFlags::META));

    let space_up = state.route(Some(&target), 0x20, 0x39, false, false, right_win);
    assert_eq!(key_events(&space_up), vec![(0x2C, KeyState::Released)]);
    let right_win_up = state.route(
        Some(&target),
        0x5C,
        0x5B,
        true,
        false,
        HookPhysicalModifiers::default(),
    );
    assert_eq!(
        key_events(&right_win_up),
        vec![(usage::META_RIGHT, KeyState::Released)]
    );
    assert_eq!(state.owned_count(), 0);

    let mut state = HookCaptureState::default();
    let left_win = HookPhysicalModifiers {
        lwin: true,
        ..Default::default()
    };
    let space = state.route(Some(&target), 0x20, 0x39, false, true, left_win);
    let events = key_events(&space);
    assert!(events.contains(&(usage::META_LEFT, KeyState::Pressed)));
    assert!(!events.iter().any(|(hid, _)| *hid == usage::META_RIGHT));
}

#[test]
fn hook_events_apply_modifier_mapping_policy() {
    let ctrl_v = ReliableInputEvent::Key {
        scancode: 0x2F,
        hid_usage: Some(usage::CONTROL_LEFT),
        state: KeyState::Pressed,
        modifiers: ModifierFlags(ModifierFlags::CTRL),
    };
    let policy = ModifierMappingPolicy::ToMacOs(MacKeyMapping::ctrl_command_swap());
    let remapped = remap_hook_event_for_policy(ctrl_v.clone(), policy);
    let ReliableInputEvent::Key {
        scancode,
        hid_usage,
        state,
        modifiers,
    } = remapped
    else {
        panic!("key event must remain a key event after remapping");
    };
    assert_eq!(
        hid_usage,
        Some(usage::META_LEFT),
        "Ctrl must map to Command"
    );
    assert_eq!(state, KeyState::Pressed);
    assert!(modifiers.contains(ModifierFlags::META));
    assert!(!modifiers.contains(ModifierFlags::CTRL));
    assert_eq!(
        scancode,
        ghostdesk_ui::hid_to_wire_scancode(usage::META_LEFT),
        "wire scancode must follow remapped HID"
    );
    assert_eq!(
        remap_hook_event_for_policy(ctrl_v.clone(), ModifierMappingPolicy::Identity),
        ctrl_v
    );
    assert_eq!(
        remap_hook_event_for_policy(ReliableInputEvent::ReleaseAllModifiers, policy),
        ReliableInputEvent::ReleaseAllModifiers
    );

    let v_after_remap = ReliableInputEvent::Key {
        scancode: 0x2F,
        hid_usage: Some(0x19),
        state: KeyState::Pressed,
        modifiers: modifiers.with(0),
    };
    assert!(
        is_paste_forward_event_for_policy(&v_after_remap, policy),
        "`Cmd+V` after Ctrl->Command remap must still trigger pre-paste sync"
    );
    assert!(is_paste_forward_event(&v_after_remap));
    assert!(!is_paste_forward_event_for_policy(
        &ReliableInputEvent::Key {
            scancode: 0x2F,
            hid_usage: Some(0x19),
            state: KeyState::Released,
            modifiers,
        },
        policy
    ));
}

fn hook_ctrl_press(key_vk: u32, key_scan: u32) -> ghostdesk_desktop::win_key_hook::HookKeyRoute {
    let target = desktop_target();
    let mut state = HookCaptureState::default();
    let _ = state.route(Some(&target), 0xA2, 0x1D, false, true, phys_ctrl());
    let route = state.route(Some(&target), key_vk, key_scan, false, true, phys_ctrl());
    assert!(
        route.suppress_local,
        "Ctrl combo must be intercepted by hook and forwarded to remote"
    );
    route
}

fn hook_pressed_event(
    route: &ghostdesk_desktop::win_key_hook::HookKeyRoute,
    hid: u16,
) -> ReliableInputEvent {
    route
        .deliveries
        .iter()
        .find(|delivery| {
            matches!(
                &delivery.event,
                ReliableInputEvent::Key {
                    hid_usage: Some(delivered),
                    state: KeyState::Pressed,
                    ..
                } if *delivered == hid
            )
        })
        .map(|delivery| delivery.event.clone())
        .unwrap_or_else(|| panic!("hook must emit press event for HID 0x{hid:02X}"))
}

fn expect_key(event: &ReliableInputEvent) -> (u32, u16, KeyState, ModifierFlags) {
    match event {
        ReliableInputEvent::Key {
            scancode,
            hid_usage: Some(hid),
            state,
            modifiers,
        } => (*scancode, *hid, *state, *modifiers),
        other => panic!("expected key event, got {other:?}"),
    }
}

#[test]
fn session_bridge_hook_sender_applies_modifier_mapping_policy() {
    const TARGETS: [MacModifierTarget; 3] = [
        MacModifierTarget::Command,
        MacModifierTarget::Option,
        MacModifierTarget::Control,
    ];
    let snapshot = HookModifierPolicySnapshot::new(ModifierMappingPolicy::Identity);
    assert_eq!(snapshot.load(), ModifierMappingPolicy::Identity);
    for win_key in TARGETS {
        for alt_key in TARGETS {
            for ctrl_key in TARGETS {
                let mapping = MacKeyMapping {
                    win_key,
                    alt_key,
                    ctrl_key,
                };
                for policy in [
                    ModifierMappingPolicy::ToMacOs(mapping),
                    ModifierMappingPolicy::FromMacOs(mapping),
                ] {
                    snapshot.store(policy);
                    assert_eq!(
                        snapshot.load(),
                        policy,
                        "policy snapshot must round-trip losslessly: {policy:?}"
                    );
                }
            }
        }
    }

    snapshot.store(ModifierMappingPolicy::ToMacOs(
        MacKeyMapping::ctrl_command_swap(),
    ));

    let ctrl_target = desktop_target();
    let mut ctrl_state = HookCaptureState::default();
    let ctrl_down = ctrl_state.route(Some(&ctrl_target), 0xA2, 0x1D, false, true, phys_ctrl());
    let (ctrl_event, ctrl_pre_paste) = prepare_hook_event_for_policy(
        hook_pressed_event(&ctrl_down, usage::CONTROL_LEFT),
        snapshot.load(),
    );
    let (ctrl_scancode, ctrl_hid, ctrl_key_state, ctrl_modifiers) = expect_key(&ctrl_event);
    assert_eq!(
        ctrl_hid,
        usage::META_LEFT,
        "Windows Ctrl must map to macOS Command"
    );
    assert_eq!(ctrl_key_state, KeyState::Pressed);
    assert_eq!(
        ctrl_scancode,
        ghostdesk_ui::hid_to_wire_scancode(usage::META_LEFT),
        "wire scancode must follow remapped HID"
    );
    assert!(ctrl_modifiers.contains(ModifierFlags::META));
    assert!(!ctrl_modifiers.contains(ModifierFlags::CTRL));
    assert!(
        !ctrl_pre_paste,
        "modifier press must not be treated as a paste trigger key"
    );

    let (c_press, c_pre_paste) = prepare_hook_event_for_policy(
        hook_pressed_event(&hook_ctrl_press(0x43, 0x2E), 0x06),
        snapshot.load(),
    );
    let (c_scancode, c_hid, c_key_state, c_modifiers) = expect_key(&c_press);
    assert_eq!((c_hid, c_key_state), (0x06, KeyState::Pressed));
    assert_eq!(
        c_scancode, 0x2E,
        "wire scancode must be preserved when HID is unchanged"
    );
    assert!(c_modifiers.contains(ModifierFlags::META));
    assert!(!c_modifiers.contains(ModifierFlags::CTRL));
    assert!(!c_pre_paste);

    let (v_press, v_pre_paste) = prepare_hook_event_for_policy(
        hook_pressed_event(&hook_ctrl_press(0x56, 0x2F), 0x19),
        snapshot.load(),
    );
    let (_, v_hid, v_key_state, v_modifiers) = expect_key(&v_press);
    assert_eq!((v_hid, v_key_state), (0x19, KeyState::Pressed));
    assert!(v_modifiers.contains(ModifierFlags::META));
    assert!(!v_modifiers.contains(ModifierFlags::CTRL));
    assert!(
        v_pre_paste,
        "`Cmd+V` after Ctrl->Command remap must still trigger pre-paste sync"
    );

    snapshot.store(ModifierMappingPolicy::FromMacOs(
        MacKeyMapping::ctrl_command_swap(),
    ));
    let (meta_press, _) = prepare_hook_event_for_policy(
        ReliableInputEvent::Key {
            scancode: ghostdesk_ui::hid_to_wire_scancode(usage::META_LEFT),
            hid_usage: Some(usage::META_LEFT),
            state: KeyState::Pressed,
            modifiers: ModifierFlags(ModifierFlags::META),
        },
        snapshot.load(),
    );
    let (meta_scancode, meta_hid, _, meta_modifiers) = expect_key(&meta_press);
    assert_eq!(meta_hid, usage::CONTROL_LEFT);
    assert_eq!(
        meta_scancode,
        ghostdesk_ui::hid_to_wire_scancode(usage::CONTROL_LEFT)
    );
    assert!(meta_modifiers.contains(ModifierFlags::CTRL));
    assert!(!meta_modifiers.contains(ModifierFlags::META));

    let (cmd_v, cmd_v_pre_paste) = prepare_hook_event_for_policy(
        ReliableInputEvent::Key {
            scancode: 0x2F,
            hid_usage: Some(0x19),
            state: KeyState::Pressed,
            modifiers: ModifierFlags(ModifierFlags::META),
        },
        snapshot.load(),
    );
    let (_, cmd_v_hid, _, cmd_v_modifiers) = expect_key(&cmd_v);
    assert_eq!(cmd_v_hid, 0x19);
    assert!(cmd_v_modifiers.contains(ModifierFlags::CTRL));
    assert!(
        cmd_v_pre_paste,
        "`Cmd+V` remapped to `Ctrl+V` must still trigger pre-paste sync"
    );
}

static HOOK_REGISTRY_TEST_LOCK: Mutex<()> = Mutex::new(());

type HookEventLog = Arc<Mutex<Vec<ReliableInputEvent>>>;
type HookInputSender = Arc<dyn Fn(ReliableInputEvent) + Send + Sync>;

fn recording_sender() -> (HookEventLog, HookInputSender) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let sender: HookInputSender = Arc::new(move |event| {
        sink.lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(event);
    });
    (events, sender)
}

#[test]
fn unfocused_physical_release_clears_suppression_before_reactivation() {
    let _serial = HOOK_REGISTRY_TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let (events, sender) = recording_sender();
    let handle = register_keyboard_capture_hook(
        ghostdesk_domain::SessionId::new(),
        KeyboardCaptureMode::Desktop,
        sender,
        Arc::new(|_| {}),
    );
    handle.update_capture_target(0x100, KeyboardCaptureMode::Desktop, 1, true, true);
    assert!(hook_processing_required());

    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(0x100)
        ),
        Some(true)
    );

    handle.update_state(false, false);
    assert!(
        hook_processing_required(),
        "low-level hook must still process physical KeyUp after focus loss or suppression leaks forever"
    );

    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            false,
            HookPhysicalModifiers::default(),
            Some(0x100)
        ),
        Some(true)
    );
    assert!(
        !hook_processing_required(),
        "ledger must be cleared after physical KeyUp so fast path is no longer blocked"
    );

    handle.update_capture_target(0x100, KeyboardCaptureMode::Desktop, 2, true, true);
    events
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(0x100)
        ),
        Some(true)
    );
    assert_eq!(
        route_physical_key(
            0x56,
            0x2F,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(0x100)
        ),
        Some(true)
    );
    let captured = events
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    assert_eq!(
        captured
            .iter()
            .filter_map(|event| match event {
                ReliableInputEvent::Key {
                    hid_usage: Some(hid),
                    state,
                    ..
                } => Some((*hid, *state)),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![
            (usage::CONTROL_LEFT, KeyState::Pressed),
            (0x19, KeyState::Pressed)
        ],
        "first Ctrl+V after returning from focus loss must be forwarded completely"
    );
    assert!(
        is_paste_forward_event(captured.last().expect("V Pressed")),
        "Ctrl+V after returning from focus loss must still trigger pre-paste sync"
    );

    for (vk, scan) in [(0x56u32, 0x2Fu32), (0xA2, 0x1D)] {
        let _ = route_physical_key(
            vk,
            scan,
            false,
            false,
            HookPhysicalModifiers::default(),
            Some(0x100),
        );
    }
    drop(handle);
    assert!(!hook_processing_required());
}

#[test]
fn dropped_handle_dispatches_pending_release_before_unregistering() {
    let _serial = HOOK_REGISTRY_TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let (events, sender) = recording_sender();
    let handle = register_keyboard_capture_hook(
        ghostdesk_domain::SessionId::new(),
        KeyboardCaptureMode::Desktop,
        sender,
        Arc::new(|_| {}),
    );
    handle.update_capture_target(0x100, KeyboardCaptureMode::Desktop, 1, true, true);
    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(0x100)
        ),
        Some(true)
    );

    drop(handle);
    let captured = events
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    assert!(
        captured.iter().any(|event| matches!(
            event,
            ReliableInputEvent::Key {
                hid_usage: Some(usage::CONTROL_LEFT),
                state: KeyState::Released,
                ..
            }
        )),
        "handle drop must release still-held Ctrl: {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|event| matches!(event, ReliableInputEvent::ReleaseAllModifiers)),
        "handle drop must also send ReleaseAllModifiers barrier: {captured:?}"
    );

    assert!(hook_processing_required());
    let _ = route_physical_key(
        0xA2,
        0x1D,
        false,
        false,
        HookPhysicalModifiers::default(),
        None,
    );
    assert!(!hook_processing_required());
}
