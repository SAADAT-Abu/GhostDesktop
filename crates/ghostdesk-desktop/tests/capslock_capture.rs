//! @author kongweiguang

use ghostdesk_desktop::win_key_hook::{
    HookCaptureDecision, HookCaptureState, HookKeyRoute, HookPhysicalModifiers,
    KeyboardCaptureMode, KeyboardCaptureTarget, classify_captured_key,
};
use ghostdesk_protocol::{KeyState, ModifierFlags, ReliableInputEvent, hid::usage};

const VK_CAPS_LOCK: u32 = 0x14;
const SCAN_CAPS_LOCK: u32 = 0x3A;
type KeyEvent = (u64, u32, u16, KeyState);

fn target(
    id: u64,
    mode: KeyboardCaptureMode,
    capture_system_combos: bool,
) -> KeyboardCaptureTarget {
    KeyboardCaptureTarget {
        registration_id: id,
        foreground_hwnd: 0x100 + id as isize,
        generation: 1,
        mode,
        enabled: true,
        capture_system_combos,
    }
}

fn phys(ctrl: bool, alt: bool, shift: bool, meta: bool) -> HookPhysicalModifiers {
    HookPhysicalModifiers {
        ctrl,
        alt,
        shift,
        lwin: meta,
        lctrl: ctrl,
        lalt: alt,
        lshift: shift,
        ..Default::default()
    }
}

fn key_events(route: &HookKeyRoute) -> Vec<KeyEvent> {
    route
        .deliveries
        .iter()
        .filter_map(|delivery| match &delivery.event {
            ReliableInputEvent::Key {
                scancode,
                hid_usage: Some(hid),
                state,
                ..
            } => Some((delivery.owner, *scancode, *hid, *state)),
            _ => None,
        })
        .collect()
}

fn key(
    state: &mut HookCaptureState,
    target: Option<&KeyboardCaptureTarget>,
    vk: u32,
    scan: u32,
    down: bool,
    phys: HookPhysicalModifiers,
) -> HookKeyRoute {
    state.route(target, vk, scan, false, down, phys)
}

fn caps_step(
    state: &mut HookCaptureState,
    target: Option<&KeyboardCaptureTarget>,
    scan: u32,
    down: bool,
) -> HookKeyRoute {
    key(state, target, VK_CAPS_LOCK, scan, down, Default::default())
}

fn caps_down(state: &mut HookCaptureState, target: Option<&KeyboardCaptureTarget>) -> HookKeyRoute {
    caps_step(state, target, SCAN_CAPS_LOCK, true)
}

fn caps_up(state: &mut HookCaptureState, target: Option<&KeyboardCaptureTarget>) -> HookKeyRoute {
    caps_step(state, target, SCAN_CAPS_LOCK, false)
}

fn assert_caps(route: &HookKeyRoute, owner: u64, state: KeyState) {
    assert!(route.suppress_local && route.local_action.is_none());
    let expected = vec![(owner, SCAN_CAPS_LOCK, usage::CAPS_LOCK, state)];
    assert_eq!(key_events(route), expected);
}

fn assert_suppressed_empty(route: &HookKeyRoute) {
    assert!(route.suppress_local && route.local_action.is_none());
    assert!(route.deliveries.is_empty());
}

fn assert_pass_through(route: &HookKeyRoute) {
    assert!(!route.suppress_local);
    assert!(route.deliveries.is_empty() && route.local_action.is_none());
}

fn assert_stale_flow(state: &mut HookCaptureState, next: &KeyboardCaptureTarget) {
    assert_suppressed_empty(&caps_down(state, Some(next)));
    assert_suppressed_empty(&caps_down(state, None));
    let stale_up = caps_up(state, Some(next));
    assert!(stale_up.suppress_local && stale_up.deliveries.is_empty());
    assert!(!state.has_pending_hook_state());
    assert_caps(
        &caps_down(state, Some(next)),
        next.registration_id,
        KeyState::Pressed,
    );
    assert_caps(
        &caps_up(state, Some(next)),
        next.registration_id,
        KeyState::Released,
    );
    assert!(!state.has_pending_hook_state());
}

fn assert_decision(
    t: &KeyboardCaptureTarget,
    p: HookPhysicalModifiers,
    expected: HookCaptureDecision,
) {
    assert_eq!(
        classify_captured_key(t, VK_CAPS_LOCK, usage::CAPS_LOCK, &p),
        expected
    );
}

#[test]
fn classification_captures_capslock_across_modes_and_system_combo_flags() {
    for mode in [KeyboardCaptureMode::Desktop, KeyboardCaptureMode::RemoteApp] {
        for combos in [false, true] {
            let t = target(11, mode, combos);
            let meta = if mode == KeyboardCaptureMode::Desktop && combos {
                HookCaptureDecision::Remote
            } else {
                HookCaptureDecision::PassThrough
            };
            let remote = HookCaptureDecision::Remote;
            assert_decision(&t, phys(false, false, false, false), remote);
            assert_decision(&t, phys(false, false, true, false), remote);
            assert_decision(&t, phys(true, false, false, false), remote);
            assert_decision(&t, phys(false, true, false, false), remote);
            assert_decision(&t, phys(true, true, false, false), remote);
            assert_decision(&t, phys(false, false, false, true), meta);
            let vk_fallback =
                classify_captured_key(&t, VK_CAPS_LOCK, 0, &phys(false, false, false, false));
            assert_eq!(
                vk_fallback, remote,
                "VK 0x14 fallback must also be recognized as CapsLock"
            );
        }
    }
}

#[test]
fn route_capslock_forwards_paired_events_and_suppresses_repeat() {
    for mode in [KeyboardCaptureMode::Desktop, KeyboardCaptureMode::RemoteApp] {
        for combos in [false, true] {
            for (scan, expected_scan) in [(SCAN_CAPS_LOCK, SCAN_CAPS_LOCK), (0, 0)] {
                let t = target(21, mode, combos);
                let mut state = HookCaptureState::default();
                let press = caps_step(&mut state, Some(&t), scan, true);
                assert!(press.suppress_local && press.local_action.is_none());
                assert_eq!(
                    key_events(&press),
                    vec![(
                        t.registration_id,
                        expected_scan,
                        usage::CAPS_LOCK,
                        KeyState::Pressed
                    )]
                );
                for _ in 0..3 {
                    let repeat = caps_step(&mut state, Some(&t), scan, true);
                    assert_suppressed_empty(&repeat);
                    assert_eq!(
                        state.owned_count(),
                        1,
                        "ledger entry must remain until real KeyUp"
                    );
                }
                let up = caps_step(&mut state, Some(&t), scan, false);
                assert!(up.suppress_local && up.local_action.is_none());
                assert_eq!(
                    key_events(&up),
                    vec![(
                        t.registration_id,
                        expected_scan,
                        usage::CAPS_LOCK,
                        KeyState::Released
                    )]
                );
                assert_eq!(state.owned_count(), 0);
                assert!(!state.has_pending_hook_state());
            }
        }
    }
}

#[test]
fn shift_capslock_preserves_physical_modifier_order() {
    let t = target(31, KeyboardCaptureMode::Desktop, true);
    let mut state = HookCaptureState::default();
    let shift = phys(false, false, true, false);
    let shift_down = key(&mut state, Some(&t), 0xA0, 0x2A, true, shift);
    let caps_down = key(
        &mut state,
        Some(&t),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    let caps_up = key(
        &mut state,
        Some(&t),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        false,
        shift,
    );
    let shift_up = key(&mut state, Some(&t), 0xA0, 0x2A, false, Default::default());
    for route in [&shift_down, &caps_down, &caps_up, &shift_up] {
        assert!(route.suppress_local);
        let barrier = route
            .deliveries
            .iter()
            .any(|d| matches!(d.event, ReliableInputEvent::ReleaseAllModifiers));
        assert!(
            !barrier,
            "Shift+CapsLock must not trigger an extra release-all-modifiers barrier"
        );
    }
    assert!(matches!(
        &caps_down.deliveries[0].event,
        ReliableInputEvent::Key {
            hid_usage: Some(usage::CAPS_LOCK),
            state: KeyState::Pressed,
            modifiers,
            ..
        } if modifiers.contains(ModifierFlags::SHIFT)
    ));
    let events: Vec<(u16, KeyState)> = [&shift_down, &caps_down, &caps_up, &shift_up]
        .into_iter()
        .flat_map(|route| {
            key_events(route)
                .into_iter()
                .map(|(_, _, hid, st)| (hid, st))
        })
        .collect();
    assert_eq!(
        events,
        vec![
            (usage::SHIFT_LEFT, KeyState::Pressed),
            (usage::CAPS_LOCK, KeyState::Pressed),
            (usage::CAPS_LOCK, KeyState::Released),
            (usage::SHIFT_LEFT, KeyState::Released),
        ]
    );
    assert!(!state.has_pending_hook_state());
}

#[test]
fn auto_repeat_during_inactive_or_switched_target_stays_suppressed() {
    let target_a = target(41, KeyboardCaptureMode::Desktop, true);
    let target_b = target(42, KeyboardCaptureMode::RemoteApp, false);
    let mut disabled_a = target_a;
    disabled_a.enabled = false;
    let mut state = HookCaptureState::default();

    assert_pass_through(&caps_down(&mut state, None));
    assert_pass_through(&caps_down(&mut state, Some(&disabled_a)));
    assert_eq!(state.owned_count(), 0);

    assert_caps(
        &caps_down(&mut state, Some(&target_a)),
        target_a.registration_id,
        KeyState::Pressed,
    );
    for (label, t) in [
        ("window switch target=None", None),
        ("target disabled", Some(&disabled_a)),
        ("owner switch", Some(&target_b)),
        ("original owner active", Some(&target_a)),
    ] {
        let repeat = caps_down(&mut state, t);
        assert!(
            repeat.suppress_local,
            "auto-repeat for {label} must not leak locally"
        );
        assert_suppressed_empty(&repeat);
        assert_eq!(state.owned_count(), 1);
    }
    assert_caps(
        &caps_up(&mut state, Some(&disabled_a)),
        target_a.registration_id,
        KeyState::Released,
    );
    assert!(!state.has_pending_hook_state());
    assert_pass_through(&caps_down(&mut state, Some(&disabled_a)));
    assert_pass_through(&caps_up(&mut state, Some(&target_b)));
    assert_caps(
        &caps_down(&mut state, Some(&target_b)),
        target_b.registration_id,
        KeyState::Pressed,
    );
    assert_caps(
        &caps_up(&mut state, Some(&target_b)),
        target_b.registration_id,
        KeyState::Released,
    );
}

#[test]
fn release_owner_emits_caps_release_barrier_and_consumes_stale_events() {
    let target_a = target(51, KeyboardCaptureMode::Desktop, true);
    let target_b = target(52, KeyboardCaptureMode::RemoteApp, false);
    let mut state = HookCaptureState::default();
    let _ = caps_down(&mut state, Some(&target_a));
    let drained = state.release_owner(target_a.registration_id);
    assert!(matches!(
        drained.first().map(|d| (&d.owner, &d.event)),
        Some((
            owner,
            ReliableInputEvent::Key {
                scancode,
                hid_usage: Some(usage::CAPS_LOCK),
                state: KeyState::Released,
                ..
            }
        )) if *owner == target_a.registration_id && *scancode == SCAN_CAPS_LOCK
    ));
    assert!(drained.iter().any(|d| {
        d.owner == target_a.registration_id
            && matches!(d.event, ReliableInputEvent::ReleaseAllModifiers)
    }));
    assert_eq!(state.owned_count(), 0);
    assert!(state.has_pending_hook_state());
    assert_stale_flow(&mut state, &target_b);
}

#[test]
fn release_owners_except_isolates_stale_capslock_from_new_owner() {
    let target_a = target(61, KeyboardCaptureMode::Desktop, true);
    let target_b = target(62, KeyboardCaptureMode::Desktop, true);
    let mut state = HookCaptureState::default();
    let _ = caps_down(&mut state, Some(&target_a));
    let drained = state.release_owners_except(target_b.registration_id);
    let caps_index = drained
        .iter()
        .position(|d| {
            d.owner == target_a.registration_id
                && matches!(
                    d.event,
                    ReliableInputEvent::Key {
                        hid_usage: Some(usage::CAPS_LOCK),
                        state: KeyState::Released,
                        ..
                    }
                )
        })
        .expect("must send CapsLock Released to old owner");
    let barrier_index = drained
        .iter()
        .position(|d| matches!(d.event, ReliableInputEvent::ReleaseAllModifiers))
        .expect("must also send ReleaseAllModifiers barrier");
    assert!(caps_index < barrier_index);
    assert_eq!(state.owned_count(), 0);
    assert_stale_flow(&mut state, &target_b);
}

#[test]
fn modifier_cross_owner_handoff_and_win_suppression_are_preserved() {
    let target_a = target(71, KeyboardCaptureMode::Desktop, true);
    let target_b = target(72, KeyboardCaptureMode::RemoteApp, false);
    let ctrl = phys(true, false, false, false);
    let mut state = HookCaptureState::default();
    let first = key(&mut state, Some(&target_a), 0xA2, 0x1D, true, ctrl);
    assert_eq!(
        key_events(&first),
        vec![(
            target_a.registration_id,
            0x1D,
            usage::CONTROL_LEFT,
            KeyState::Pressed
        )]
    );
    let handoff = key(&mut state, Some(&target_b), 0xA2, 0x1D, true, ctrl);
    assert!(handoff.suppress_local && handoff.local_action.is_none());
    assert_eq!(
        key_events(&handoff),
        vec![
            (
                target_a.registration_id,
                0x1D,
                usage::CONTROL_LEFT,
                KeyState::Released
            ),
            (
                target_b.registration_id,
                0x1D,
                usage::CONTROL_LEFT,
                KeyState::Pressed
            ),
        ]
    );
    let up = key(
        &mut state,
        Some(&target_b),
        0xA2,
        0x1D,
        false,
        Default::default(),
    );
    assert_eq!(
        key_events(&up),
        vec![(
            target_b.registration_id,
            0x1D,
            usage::CONTROL_LEFT,
            KeyState::Released
        )]
    );
    assert!(!state.has_pending_hook_state());

    let win = phys(false, false, false, true);
    let disallowed = target(74, KeyboardCaptureMode::Desktop, false);
    let mut state = HookCaptureState::default();
    let win_down = state.route(Some(&target_a), 0x5B, 0x5B, true, true, win);
    assert!(win_down.suppress_local);
    assert!(key_events(&win_down).iter().any(|&(owner, _, hid, st)| {
        owner == target_a.registration_id && hid == usage::META_LEFT && st == KeyState::Pressed
    }));
    let repeat = state.route(Some(&disallowed), 0x5B, 0x5B, true, true, win);
    assert_suppressed_empty(&repeat);
    assert_eq!(state.owned_count(), 1);
}

#[test]
fn non_lock_key_auto_repeat_keeps_forwarding_to_same_owner() {
    let t = target(81, KeyboardCaptureMode::Desktop, true);
    let mut state = HookCaptureState::default();
    let press = key(&mut state, Some(&t), 0x70, 0x3B, true, Default::default());
    assert!(press.suppress_local);
    let repeat = key(&mut state, Some(&t), 0x70, 0x3B, true, Default::default());
    assert!(repeat.suppress_local);
    assert_eq!(
        key_events(&repeat),
        vec![(t.registration_id, 0x3B, usage::F1, KeyState::Pressed)]
    );
    let up = key(&mut state, Some(&t), 0x70, 0x3B, false, Default::default());
    assert_eq!(
        key_events(&up),
        vec![(t.registration_id, 0x3B, usage::F1, KeyState::Released)]
    );
}

#[test]
fn preheld_modifiers_are_released_remotely_without_suppressing_local_key_up() {
    let t = target(91, KeyboardCaptureMode::Desktop, true);
    let modifiers = [
        (
            0xA0,
            0x2A,
            usage::SHIFT_LEFT,
            phys(false, false, true, false),
        ),
        (
            0xA2,
            0x1D,
            usage::CONTROL_LEFT,
            phys(true, false, false, false),
        ),
        (0xA4, 0x38, usage::ALT_LEFT, phys(false, true, false, false)),
        (
            0x5B,
            0x5B,
            usage::META_LEFT,
            phys(false, false, false, true),
        ),
    ];

    for (vk, scan, hid, held) in modifiers {
        let mut state = HookCaptureState::default();
        let caps = key(
            &mut state,
            Some(&t),
            VK_CAPS_LOCK,
            SCAN_CAPS_LOCK,
            true,
            held,
        );
        assert!(caps.suppress_local);
        assert!(key_events(&caps).contains(&(t.registration_id, 0, hid, KeyState::Pressed)));

        let up = key(&mut state, Some(&t), vk, scan, false, Default::default());
        assert!(
            !up.suppress_local,
            "real KeyUp of pre-held modifier must pass through locally: vk={vk:#X}"
        );
        assert_eq!(
            key_events(&up),
            vec![(t.registration_id, 0, hid, KeyState::Released)],
            "remote must still receive Released for synthetic modifier: vk={vk:#X}"
        );
        assert_caps(
            &key(
                &mut state,
                Some(&t),
                VK_CAPS_LOCK,
                SCAN_CAPS_LOCK,
                false,
                held,
            ),
            t.registration_id,
            KeyState::Released,
        );
    }
}

#[test]
fn releasing_owner_does_not_suppress_preheld_shift_key_up() {
    let t = target(92, KeyboardCaptureMode::Desktop, true);
    let shift = phys(false, false, true, false);
    let mut state = HookCaptureState::default();
    let _ = key(
        &mut state,
        Some(&t),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    let drained = state.release_owner(t.registration_id);
    assert!(drained.iter().any(|delivery| {
        delivery.owner == t.registration_id
            && matches!(
                delivery.event,
                ReliableInputEvent::Key {
                    hid_usage: Some(usage::SHIFT_LEFT),
                    state: KeyState::Released,
                    ..
                }
            )
    }));

    let shift_up = key(&mut state, Some(&t), 0xA0, 0x2A, false, Default::default());
    assert!(!shift_up.suppress_local);
    assert!(
        shift_up.deliveries.is_empty(),
        "releasing owner already sent remote Released"
    );
    let _ = key(
        &mut state,
        Some(&t),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        false,
        shift,
    );
}

#[test]
fn release_all_preserves_local_key_up_ownership_per_physical_down() {
    let t = target(93, KeyboardCaptureMode::Desktop, true);
    let shift = phys(false, false, true, false);
    let mut preheld = HookCaptureState::default();
    let _ = key(
        &mut preheld,
        Some(&t),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    let _ = preheld.release_all();
    let preheld_up = key(
        &mut preheld,
        Some(&t),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(!preheld_up.suppress_local);
    let _ = key(
        &mut preheld,
        Some(&t),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        false,
        shift,
    );

    let mut captured = HookCaptureState::default();
    let captured_down = key(&mut captured, Some(&t), 0xA0, 0x2A, true, shift);
    assert!(captured_down.suppress_local);
    let _ = captured.release_all();
    let captured_up = key(
        &mut captured,
        Some(&t),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(captured_up.suppress_local);
    assert!(captured_up.deliveries.is_empty());
}

#[test]
fn captured_shift_key_up_remains_suppressed_after_normal_or_owner_release() {
    let t = target(94, KeyboardCaptureMode::Desktop, true);
    let shift = phys(false, false, true, false);

    let mut normal = HookCaptureState::default();
    assert!(key(&mut normal, Some(&t), 0xA0, 0x2A, true, shift).suppress_local);
    let normal_up = key(&mut normal, Some(&t), 0xA0, 0x2A, false, Default::default());
    assert!(normal_up.suppress_local);
    assert_eq!(
        key_events(&normal_up),
        vec![(
            t.registration_id,
            0x2A,
            usage::SHIFT_LEFT,
            KeyState::Released
        )]
    );

    let mut released = HookCaptureState::default();
    assert!(key(&mut released, Some(&t), 0xA0, 0x2A, true, shift).suppress_local);
    let drained = released.release_owner(t.registration_id);
    assert!(drained.iter().any(|delivery| {
        matches!(
            delivery.event,
            ReliableInputEvent::Key {
                hid_usage: Some(usage::SHIFT_LEFT),
                state: KeyState::Released,
                ..
            }
        )
    }));
    let released_up = key(
        &mut released,
        Some(&t),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(released_up.suppress_local);
    assert!(released_up.deliveries.is_empty());
}

#[test]
fn modifier_repeat_and_owner_handoff_preserve_original_local_down_suppression() {
    let target_a = target(95, KeyboardCaptureMode::Desktop, true);
    let target_b = target(96, KeyboardCaptureMode::RemoteApp, false);
    let shift = phys(false, false, true, false);

    let mut preheld = HookCaptureState::default();
    let _ = key(
        &mut preheld,
        Some(&target_a),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    let repeat = key(&mut preheld, Some(&target_a), 0xA0, 0x2A, true, shift);
    assert_suppressed_empty(&repeat);
    let handed_off = key(&mut preheld, Some(&target_b), 0xA0, 0x2A, true, shift);
    assert_eq!(
        key_events(&handed_off),
        vec![
            (
                target_a.registration_id,
                0,
                usage::SHIFT_LEFT,
                KeyState::Released
            ),
            (
                target_b.registration_id,
                0x2A,
                usage::SHIFT_LEFT,
                KeyState::Pressed
            ),
        ]
    );
    let preheld_up = key(
        &mut preheld,
        Some(&target_b),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(!preheld_up.suppress_local);
    assert_eq!(
        key_events(&preheld_up),
        vec![(
            target_b.registration_id,
            0x2A,
            usage::SHIFT_LEFT,
            KeyState::Released
        )]
    );

    let mut captured = HookCaptureState::default();
    let _ = key(&mut captured, Some(&target_a), 0xA0, 0x2A, true, shift);
    let _ = key(&mut captured, Some(&target_b), 0xA0, 0x2A, true, shift);
    let captured_up = key(
        &mut captured,
        Some(&target_b),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(captured_up.suppress_local);
    assert_eq!(
        key_events(&captured_up),
        vec![(
            target_b.registration_id,
            0x2A,
            usage::SHIFT_LEFT,
            KeyState::Released
        )]
    );
}

#[test]
fn indirect_cross_owner_synthesis_releases_old_owner_and_preserves_suppression() {
    let target_a = target(97, KeyboardCaptureMode::Desktop, true);
    let target_b = target(98, KeyboardCaptureMode::Desktop, true);
    let shift = phys(false, false, true, false);

    let mut captured = HookCaptureState::default();
    assert!(key(&mut captured, Some(&target_a), 0xA0, 0x2A, true, shift).suppress_local);
    let caps_b = key(
        &mut captured,
        Some(&target_b),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    let events = key_events(&caps_b);
    let release_a_idx = events
        .iter()
        .position(|&(owner, _, hid, st)| {
            owner == target_a.registration_id
                && hid == usage::SHIFT_LEFT
                && st == KeyState::Released
        })
        .expect("indirect cross-owner handoff must release old owner's Shift first");
    let press_b_idx = events
        .iter()
        .position(|&(owner, _, hid, st)| {
            owner == target_b.registration_id && hid == usage::SHIFT_LEFT && st == KeyState::Pressed
        })
        .expect("indirect cross-owner handoff must re-send Shift to new owner");
    assert!(release_a_idx < press_b_idx);
    let up = key(
        &mut captured,
        Some(&target_b),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(
        up.suppress_local,
        "original intercepted Shift KeyUp must still be suppressed locally"
    );
    assert_eq!(
        key_events(&up),
        vec![(
            target_b.registration_id,
            0,
            usage::SHIFT_LEFT,
            KeyState::Released
        )]
    );

    let mut preheld = HookCaptureState::default();
    let _ = key(
        &mut preheld,
        Some(&target_a),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    let _ = key(
        &mut preheld,
        Some(&target_a),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        false,
        shift,
    );
    let handoff = key(
        &mut preheld,
        Some(&target_b),
        VK_CAPS_LOCK,
        SCAN_CAPS_LOCK,
        true,
        shift,
    );
    assert!(key_events(&handoff).iter().any(|&(owner, _, hid, st)| {
        owner == target_a.registration_id && hid == usage::SHIFT_LEFT && st == KeyState::Released
    }));
    let preheld_up = key(
        &mut preheld,
        Some(&target_b),
        0xA0,
        0x2A,
        false,
        Default::default(),
    );
    assert!(
        !preheld_up.suppress_local,
        "pre-held synthetic Shift KeyUp must pass through locally"
    );
}

#[test]
fn repeated_release_all_preserves_existing_suppressed_until_up_entries() {
    let t = target(99, KeyboardCaptureMode::Desktop, true);
    let mut state = HookCaptureState::default();
    assert_caps(
        &caps_down(&mut state, Some(&t)),
        t.registration_id,
        KeyState::Pressed,
    );
    let _ = state.release_owner(t.registration_id);
    assert!(state.release_all().is_empty());
    assert_suppressed_empty(&caps_down(&mut state, Some(&t)));
    let up = caps_up(&mut state, Some(&t));
    assert!(up.suppress_local && up.deliveries.is_empty());
    assert!(!state.has_pending_hook_state());
}
