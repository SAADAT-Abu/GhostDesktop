//! @author kongweiguang

use super::*;

#[test]
fn win_key_hook_never_swallows_untracked_key_up_and_preserves_meta_and_combo_order() {
    let mut intercepted_down: HashMap<u32, u16> = HashMap::new();

    assert_eq!(
        resolve_intercepted_hook_events(
            &mut intercepted_down,
            0x5B,
            0x5B,
            false,
            HookPhysicalModifiers::default(),
        ),
        None,
        "LWin KeyUp without an intercepted KeyDown must never be swallowed or local Win key will get stuck"
    );
    assert_eq!(
        resolve_intercepted_hook_events(
            &mut intercepted_down,
            0x09,
            0x0F,
            false,
            HookPhysicalModifiers {
                alt: true,
                ..Default::default()
            },
        ),
        None,
        "Alt+Tab KeyUp without an intercepted KeyDown must never be swallowed"
    );
    assert_eq!(
        resolve_intercepted_hook_events(
            &mut intercepted_down,
            0x73,
            0x3E,
            false,
            HookPhysicalModifiers {
                alt: true,
                ..Default::default()
            },
        ),
        None,
        "Alt+F4 KeyUp without an intercepted KeyDown must never be swallowed"
    );
    assert_eq!(
        resolve_intercepted_hook_events(
            &mut intercepted_down,
            0x2C,
            0x37,
            false,
            HookPhysicalModifiers::default(),
        ),
        None,
        "PrintScreen KeyUp without an intercepted KeyDown must never be swallowed"
    );

    let lwin_down = resolve_intercepted_hook_events(
        &mut intercepted_down,
        0x5B,
        0x5B,
        true,
        HookPhysicalModifiers::default(),
    )
    .expect("LWin KeyDown must be intercepted");
    assert_eq!(lwin_down.len(), 1);
    assert!(intercepted_down.contains_key(&0x5B));
    let mods_with_swallowed_lwin = build_hook_modifiers(
        0x2C,
        true,
        HookPhysicalModifiers::default(),
        &intercepted_down,
    );
    assert!(
        mods_with_swallowed_lwin.contains(ModifierFlags::META),
        "after LWin is swallowed by low-level hook, intercepted_down must still supply the META modifier bit"
    );

    let lwin_up = resolve_intercepted_hook_events(
        &mut intercepted_down,
        0x5B,
        0x5B,
        false,
        HookPhysicalModifiers::default(),
    )
    .expect("matching LWin KeyUp must be intercepted");
    assert_eq!(lwin_up.len(), 1);
    assert!(matches!(
        lwin_up[0],
        ReliableInputEvent::Key {
            hid_usage: Some(0xE3),
            state: KeyState::Released,
            modifiers,
            ..
        } if !modifiers.contains(ModifierFlags::META)
    ));
    assert_eq!(
        resolve_intercepted_hook_events(
            &mut intercepted_down,
            0x5B,
            0x5B,
            false,
            HookPhysicalModifiers::default(),
        ),
        None
    );

    let alt_tab_down = resolve_intercepted_hook_events(
        &mut intercepted_down,
        0x09,
        0x0F,
        true,
        HookPhysicalModifiers {
            alt: true,
            ..Default::default()
        },
    )
    .expect("Alt+Tab KeyDown must be intercepted");
    assert_eq!(alt_tab_down.len(), 2);
    assert!(matches!(
        alt_tab_down[0],
        ReliableInputEvent::Key {
            hid_usage: Some(0xE2),
            state: KeyState::Pressed,
            ..
        }
    ));
    assert!(matches!(
        alt_tab_down[1],
        ReliableInputEvent::Key {
            hid_usage: Some(0x2B),
            state: KeyState::Pressed,
            ..
        }
    ));
    let alt_tab_up = resolve_intercepted_hook_events(
        &mut intercepted_down,
        0x09,
        0x0F,
        false,
        HookPhysicalModifiers {
            alt: true,
            ..Default::default()
        },
    )
    .expect("matching Tab KeyUp must be intercepted");
    assert_eq!(alt_tab_up.len(), 1);
    assert!(matches!(
        alt_tab_up[0],
        ReliableInputEvent::Key {
            hid_usage: Some(0x2B),
            state: KeyState::Released,
            ..
        }
    ));

    let ctrl_esc_down = resolve_intercepted_hook_events(
        &mut intercepted_down,
        0x1B,
        0x01,
        true,
        HookPhysicalModifiers {
            ctrl: true,
            ..Default::default()
        },
    )
    .expect("Ctrl+Esc KeyDown must be intercepted");
    assert_eq!(ctrl_esc_down.len(), 2);
    assert!(matches!(
        ctrl_esc_down[0],
        ReliableInputEvent::Key {
            hid_usage: Some(0xE0),
            state: KeyState::Pressed,
            ..
        }
    ));
    assert!(matches!(
        ctrl_esc_down[1],
        ReliableInputEvent::Key {
            hid_usage: Some(0x29),
            state: KeyState::Pressed,
            ..
        }
    ));
}

#[test]
fn mini_window_dpi_scaling_matches_standard_and_hidpi_factors() {
    assert_eq!(scale_mini_window_size_for_dpi(0), (520, 340));
    assert_eq!(scale_mini_window_size_for_dpi(96), (520, 340));
    assert_eq!(scale_mini_window_size_for_dpi(120), (650, 425));
    assert_eq!(scale_mini_window_size_for_dpi(144), (780, 510));
    assert_eq!(scale_mini_window_size_for_dpi(192), (1040, 680));
}
