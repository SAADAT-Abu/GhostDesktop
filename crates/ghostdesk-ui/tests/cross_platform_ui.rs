//! @author kongweiguang

use std::sync::Mutex;

use ghostdesk_application::{
    CursorShapeUpdate, HostPlatformCapabilities, IdrReason, KeyState, MacKeyMapping,
    MacModifierTarget, ModifierFlags, ReliableInputEvent, RemotePowerAction, SystemControlKind,
    ViewerSessionSnapshot, hid,
    ports::{
        media::VirtualDisplaySpec,
        storage::AppSettings,
        system::{PermissionStatus, PlatformPermissionState},
    },
};
use ghostdesk_domain::{
    AccessMode, CursorMode, DeviceOs, EndpointIdentity, SessionGeneration, SessionId, SessionPhase,
    StreamProfile, TelemetrySnapshot,
};
use ghostdesk_ui::{
    BannerTone, CursorOverlayStore, InMemoryUiBridge, InputBridge, KeyDispatchOutcome,
    LocalShortcutAction, MACOS_TRAFFIC_LIGHT_INSET_PX, ScaleMode, SessionCommandBridge,
    SessionFeature, SystemControlAck, SystemControlAckTracker, ThemeTokens, UiAppBridge,
    ViewportGeometry, WHEEL_SEQUENCE_RESET_TIMEOUT, WheelDeltaAccumulator, WheelSystemScrollScale,
    compute_cursor_overlay_bounds, console_titlebar_budget, control_center_right_offset_px,
    evaluate_feature_capability, format_shortcut_for_os,
    gpui_kit::{Keystroke, Modifiers, ScrollDelta, point, px},
    is_modifier_hid, key_name_to_scancode, map_scroll_delta_to_wheel, permission_banner_summary,
    resolve_key_name_to_hid, resolve_local_display_spec,
    session::capabilities::{
        CustomCursorGateInput, evaluate_custom_cursor_render, should_refresh_local_display_spec,
        sync_input_bridge_from_snapshot,
    },
    session_topbar_budget, settings_shortcut_labels_for_os,
};

fn make_keystroke(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

#[test]
fn hid_hub_populates_hid_usage_across_all_key_paths_and_extended_keys() {
    assert_eq!(resolve_key_name_to_hid("numpad0"), Some(0x62));
    assert_eq!(resolve_key_name_to_hid("numpad_5"), Some(0x5D));
    assert_eq!(
        resolve_key_name_to_hid("kp_enter"),
        Some(hid::usage::NUMPAD_ENTER)
    );
    assert_eq!(resolve_key_name_to_hid("numpadadd"), Some(0x57));
    assert_eq!(
        resolve_key_name_to_hid("controlright"),
        Some(hid::usage::CONTROL_RIGHT)
    );
    assert_eq!(
        resolve_key_name_to_hid("right_control"),
        Some(hid::usage::CONTROL_RIGHT)
    );
    assert_eq!(
        resolve_key_name_to_hid("shiftright"),
        Some(hid::usage::SHIFT_RIGHT)
    );
    assert_eq!(
        resolve_key_name_to_hid("altright"),
        Some(hid::usage::ALT_RIGHT)
    );
    assert_eq!(
        resolve_key_name_to_hid("metaright"),
        Some(hid::usage::META_RIGHT)
    );
    assert_eq!(
        resolve_key_name_to_hid("contextmenu"),
        Some(hid::usage::CONTEXT_MENU)
    );
    assert_eq!(
        resolve_key_name_to_hid("apps"),
        Some(hid::usage::CONTEXT_MENU)
    );
    assert_eq!(resolve_key_name_to_hid("pause"), Some(hid::usage::PAUSE));
    assert_eq!(resolve_key_name_to_hid("break"), Some(hid::usage::PAUSE));

    assert_eq!(key_name_to_scancode("numpadenter"), Some(0xE01C));
    assert_eq!(key_name_to_scancode("controlright"), Some(0xE01D));
    assert_eq!(key_name_to_scancode("contextmenu"), Some(0xE05D));
    assert_eq!(key_name_to_scancode("pause"), Some(0x0045));

    let mut bridge = InputBridge::with_local_os(DeviceOs::Windows);
    bridge.set_remote_os(Some(DeviceOs::Windows));

    // 1. on_modifiers_changed Pressed
    let mod_down = bridge.on_modifiers_changed(
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert_eq!(mod_down.len(), 1);
    assert!(matches!(
        mod_down[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::SHIFT_LEFT),
            state: KeyState::Pressed,
            ..
        }
    ));

    // 2. on_key_down
    let ks_num5 = make_keystroke("numpad5", Modifiers::none());
    let down = bridge.on_key_down(&ks_num5, AccessMode::FullControl, true, false);
    match down {
        KeyDispatchOutcome::RemoteEvents(events) => {
            assert_eq!(events.len(), 1);
            assert!(matches!(
                events[0],
                ReliableInputEvent::Key {
                    hid_usage: Some(0x5D),
                    state: KeyState::Pressed,
                    ..
                }
            ));
        }
        other => panic!("expected RemoteEvents, got {other:?}"),
    }

    // 3. on_key_up
    let up = bridge.on_key_up(&ks_num5, AccessMode::FullControl);
    assert!(matches!(
        up,
        Some(ReliableInputEvent::Key {
            hid_usage: Some(0x5D),
            state: KeyState::Released,
            ..
        })
    ));

    // 4. on_modifiers_changed Released
    let mod_up = bridge.on_modifiers_changed(Modifiers::none(), AccessMode::FullControl);
    assert!(matches!(
        mod_up.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::SHIFT_LEFT),
            state: KeyState::Released,
            ..
        }]
    ));

    let ks_rmeta = make_keystroke("metaright", Modifiers::none());
    let ks_a = make_keystroke("a", Modifiers::none());
    let _ = bridge.on_key_down(&ks_rmeta, AccessMode::FullControl, true, false);
    let _ = bridge.on_key_down(&ks_a, AccessMode::FullControl, true, false);
    let guard_events = bridge.on_focus_lost(AccessMode::FullControl);
    assert_eq!(guard_events.len(), 3);
    assert!(matches!(
        guard_events[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::A),
            state: KeyState::Released,
            ..
        }
    ));
    assert!(matches!(
        guard_events[1],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::META_RIGHT),
            state: KeyState::Released,
            ..
        }
    ));
    assert_eq!(guard_events[2], ReliableInputEvent::ReleaseAllModifiers);
}

#[test]
fn mac_key_mapping_remaps_bidirectionally_after_local_shortcuts() {
    let mut win_to_mac = InputBridge::with_local_os(DeviceOs::Windows);
    win_to_mac.set_remote_os(Some(DeviceOs::MacOs));
    win_to_mac.set_mac_key_mapping(MacKeyMapping::ctrl_command_swap());

    let ctrl_down = win_to_mac.on_modifiers_changed(
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert!(matches!(
        ctrl_down.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::META_LEFT),
            state: KeyState::Pressed,
            modifiers,
            ..
        }] if modifiers.contains(ModifierFlags::META) && !modifiers.contains(ModifierFlags::CTRL)
    ));

    let ctrl_c = make_keystroke(
        "c",
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
    );
    match win_to_mac.on_key_down(&ctrl_c, AccessMode::FullControl, true, false) {
        KeyDispatchOutcome::RemoteEvents(events) => {
            assert!(matches!(
                events.as_slice(),
                [ReliableInputEvent::Key {
                    hid_usage: Some(0x06),
                    state: KeyState::Pressed,
                    modifiers,
                    ..
                }] if modifiers.contains(ModifierFlags::META) && !modifiers.contains(ModifierFlags::CTRL)
            ));
        }
        other => panic!("expected remapped Cmd+C passthrough, got {other:?}"),
    }

    let local_fs = make_keystroke(
        "f",
        Modifiers {
            control: true,
            alt: true,
            ..Modifiers::none()
        },
    );
    assert!(matches!(
        win_to_mac.on_key_down(&local_fs, AccessMode::FullControl, true, false),
        KeyDispatchOutcome::LocalShortcut {
            action: LocalShortcutAction::ToggleFullscreen,
            ..
        }
    ));

    let mut mac_to_win = InputBridge::with_local_os(DeviceOs::MacOs);
    mac_to_win.set_remote_os(Some(DeviceOs::Windows));
    mac_to_win.set_mac_key_mapping(MacKeyMapping {
        win_key: MacModifierTarget::Control,
        alt_key: MacModifierTarget::Option,
        ctrl_key: MacModifierTarget::Command,
    });

    let cmd_down = mac_to_win.on_modifiers_changed(
        Modifiers {
            platform: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert!(matches!(
        cmd_down.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            modifiers,
            ..
        }] if modifiers.contains(ModifierFlags::CTRL) && !modifiers.contains(ModifierFlags::META)
    ));
}

#[test]
fn macos_cmd_swallowed_keyup_compensation_releases_non_modifiers_before_modifier() {
    let mut bridge = InputBridge::with_local_os(DeviceOs::MacOs);
    bridge.set_remote_os(Some(DeviceOs::MacOs));

    let _ = bridge.on_modifiers_changed(
        Modifiers {
            platform: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );

    let cmd_mod = Modifiers {
        platform: true,
        ..Modifiers::none()
    };
    let _ = bridge.on_key_down(
        &make_keystroke("c", cmd_mod),
        AccessMode::FullControl,
        true,
        false,
    );
    let _ = bridge.on_key_down(
        &make_keystroke("v", cmd_mod),
        AccessMode::FullControl,
        true,
        false,
    );
    assert_eq!(bridge.tracked_key_count(), 2);

    let released = bridge.on_modifiers_changed(Modifiers::none(), AccessMode::FullControl);
    assert_eq!(bridge.tracked_key_count(), 0);
    assert_eq!(released.len(), 3);

    let released_hids: Vec<u16> = released
        .iter()
        .map(|ev| match ev {
            ReliableInputEvent::Key {
                hid_usage: Some(code),
                state: KeyState::Released,
                ..
            } => *code,
            other => panic!("expected Key Released with hid_usage, got {other:?}"),
        })
        .collect();

    assert!(!is_modifier_hid(released_hids[0]));
    assert!(!is_modifier_hid(released_hids[1]));
    assert_eq!(released_hids[2], hid::usage::META_LEFT);
}

#[test]
fn windows_simultaneous_ctrl_alt_preserves_both_modifiers_without_false_altgr() {
    let mut bridge = InputBridge::with_local_os(DeviceOs::Windows);
    bridge.set_remote_os(Some(DeviceOs::Linux));

    let ctrl_alt_down = bridge.on_modifiers_changed(
        Modifiers {
            control: true,
            alt: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert_eq!(ctrl_alt_down.len(), 2);
    assert!(matches!(
        ctrl_alt_down[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            modifiers,
            ..
        } if modifiers.contains(ModifierFlags::CTRL) && modifiers.contains(ModifierFlags::ALT)
    ));
    assert!(matches!(
        ctrl_alt_down[1],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::ALT_LEFT),
            state: KeyState::Pressed,
            modifiers,
            ..
        } if modifiers.contains(ModifierFlags::CTRL) && modifiers.contains(ModifierFlags::ALT)
    ));

    let q_down = bridge.on_key_down(
        &make_keystroke(
            "q",
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::none()
            },
        ),
        AccessMode::FullControl,
        true,
        false,
    );
    match q_down {
        KeyDispatchOutcome::RemoteEvents(events) => {
            assert!(matches!(
                events.as_slice(),
                [ReliableInputEvent::Key {
                    hid_usage: Some(0x14),
                    modifiers,
                    ..
                }] if modifiers.contains(ModifierFlags::CTRL) && modifiers.contains(ModifierFlags::ALT)
            ));
        }
        other => panic!("expected Q passthrough carrying both Ctrl+Alt, got {other:?}"),
    }

    let ctrl_alt_up = bridge.on_modifiers_changed(Modifiers::none(), AccessMode::FullControl);
    assert_eq!(ctrl_alt_up.len(), 2);
    assert!(matches!(
        ctrl_alt_up[0],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::ALT_LEFT),
            state: KeyState::Released,
            ..
        }
    ));
    assert!(matches!(
        ctrl_alt_up[1],
        ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Released,
            ..
        }
    ));

    let step1 = bridge.on_modifiers_changed(
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert!(matches!(
        step1.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            ..
        }]
    ));
    let step2 = bridge.on_modifiers_changed(
        Modifiers {
            control: true,
            alt: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert!(matches!(
        step2.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::ALT_LEFT),
            state: KeyState::Pressed,
            ..
        }]
    ));
}

#[test]
fn platform_adaptive_shortcuts_cover_macbook_and_linux_alternatives() {
    let ctrl_alt = Modifiers {
        control: true,
        alt: true,
        ..Modifiers::none()
    };
    assert_eq!(
        InputBridge::match_local_shortcut(&make_keystroke("backspace", ctrl_alt)),
        Some(LocalShortcutAction::SendCtrlAltDel)
    );
    assert_eq!(
        InputBridge::match_local_shortcut(&make_keystroke("delete", ctrl_alt)),
        Some(LocalShortcutAction::SendCtrlAltDel)
    );
    assert_eq!(
        InputBridge::match_local_shortcut(&make_keystroke("[", ctrl_alt)),
        Some(LocalShortcutAction::PrevDisplay)
    );
    assert_eq!(
        InputBridge::match_local_shortcut(&make_keystroke("]", ctrl_alt)),
        Some(LocalShortcutAction::NextDisplay)
    );

    assert_eq!(
        format_shortcut_for_os(LocalShortcutAction::ToggleFullscreen, DeviceOs::MacOs),
        "⌃⌥F"
    );
    assert_eq!(
        format_shortcut_for_os(LocalShortcutAction::SendCtrlAltDel, DeviceOs::MacOs),
        "⌃⌥⌫"
    );
    assert_eq!(
        format_shortcut_for_os(LocalShortcutAction::NextDisplay, DeviceOs::Linux),
        "Ctrl+Alt+→ / ]"
    );
    assert_eq!(
        format_shortcut_for_os(LocalShortcutAction::ToggleFullscreen, DeviceOs::Windows),
        "Ctrl+Alt+F"
    );

    let mac_list = settings_shortcut_labels_for_os(DeviceOs::MacOs);
    assert!(
        mac_list
            .iter()
            .all(|(_, text)| text.contains("⌃⌥") || text.contains("⌥⇧"))
    );
    let linux_list = settings_shortcut_labels_for_os(DeviceOs::Linux);
    assert!(linux_list.iter().any(|(_, text)| text.contains("[ / ]")));
}

#[test]
fn scroll_wheel_contract_eliminates_120x120_multiplier_bug() {
    assert_eq!(
        map_scroll_delta_to_wheel(ScrollDelta::Lines(point(0.0, 1.0))),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: false,
        })
    );
    assert_eq!(
        map_scroll_delta_to_wheel(ScrollDelta::Lines(point(-2.0, -3.0))),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: -2,
            delta_y: -3,
            high_resolution: false,
        })
    );

    assert_eq!(
        map_scroll_delta_to_wheel(ScrollDelta::Pixels(point(px(0.0), px(40.0)))),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 120,
            high_resolution: true,
        })
    );
    assert_eq!(
        map_scroll_delta_to_wheel(ScrollDelta::Pixels(point(px(-10.0), px(10.0)))),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: -30,
            delta_y: 30,
            high_resolution: true,
        })
    );
    assert_eq!(
        map_scroll_delta_to_wheel(ScrollDelta::Pixels(point(px(0.0), px(0.1)))),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: true,
        })
    );
    assert_eq!(
        map_scroll_delta_to_wheel(ScrollDelta::Lines(point(0.0, 0.0))),
        None
    );
}

#[test]
fn native_one_to_one_dpi_scaling_and_cursor_overlay_math_are_exact() {
    let retina = ViewportGeometry::new_with_scale_factor(
        1440.0,
        900.0,
        1920,
        1080,
        ScaleMode::NativeOneToOne,
        2.0,
    );
    let (ox, oy, w, h) = retina.image_bounds();
    assert!((w - 960.0).abs() < 0.01);
    assert!((h - 540.0).abs() < 0.01);
    assert!((ox - 240.0).abs() < 0.01);
    assert!((oy - 180.0).abs() < 0.01);
    assert_eq!(retina.map_to_remote_pixel(240.0, 180.0), Some((0, 0)));
    assert_eq!(retina.map_to_remote_pixel(720.0, 450.0), Some((960, 540)));

    let clamped = ViewportGeometry::clamp_native_scroll_with_scale(
        1200.0,
        800.0,
        2560,
        1440,
        1.5,
        (9999.0, 9999.0),
    );
    assert!((clamped.0 - (2560.0 / 1.5 - 1200.0)).abs() < 0.1);
    assert!((clamped.1 - (1440.0 / 1.5 - 800.0)).abs() < 0.1);

    let cursor_rect = compute_cursor_overlay_bounds(&retina, (400.0, 300.0), 32, 32, 6, 4)
        .expect("should return cursor overlay rect inside valid canvas");
    assert!((cursor_rect.0 - 397.0).abs() < 0.01);
    assert!((cursor_rect.1 - 298.0).abs() < 0.01);
    assert!((cursor_rect.2 - 16.0).abs() < 0.01);
    assert!((cursor_rect.3 - 16.0).abs() < 0.01);
    assert_eq!(
        compute_cursor_overlay_bounds(&retina, (10.0, 10.0), 32, 32, 0, 0),
        None
    );

    let mut store = CursorOverlayStore::default();
    let update1 = CursorShapeUpdate {
        shape_id: 101,
        visible: true,
        width: 2,
        height: 1,
        hotspot_x: 1,
        hotspot_y: 0,
        rgba_pixels: vec![0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x80],
    };
    assert!(store.apply_update(&update1).is_ok());
    assert!(store.is_active());
    assert_eq!(store.metrics(), (2, 1, 1, 0));
    let (img1, _) = store.current_image_with_flag().expect("cursor image");
    assert_eq!(
        img1.as_bytes(0),
        Some([0x33, 0x22, 0x11, 0xFF, 0xCC, 0xBB, 0xAA, 0x80].as_slice())
    );
    store.mark_current_painted();

    let update1_same = CursorShapeUpdate {
        hotspot_x: 0,
        ..update1.clone()
    };
    assert!(store.apply_update(&update1_same).is_ok());
    assert_eq!(store.retired_count(), 0);
    assert_eq!(store.metrics().2, 0);

    let update2 = CursorShapeUpdate {
        shape_id: 102,
        visible: true,
        width: 1,
        height: 1,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0xFF, 0x00, 0x00, 0xFF],
    };
    assert!(store.apply_update(&update2).is_ok());
    assert_eq!(store.retired_count(), 1);
    store.mark_current_painted();
    assert_eq!(store.drain_all().len(), 2);
    assert!(!store.is_active());
}

#[test]
fn macos_titlebar_layout_budget_and_cross_platform_fonts_are_consistent() {
    let mac_console = console_titlebar_budget(DeviceOs::MacOs, 46.0, 3);
    assert_eq!(mac_console.left_inset_px, MACOS_TRAFFIC_LIGHT_INSET_PX);
    assert!(!mac_console.show_right_window_controls);
    assert_eq!(mac_console.right_controls_width_px, 0.0);

    let mac_session = session_topbar_budget(DeviceOs::MacOs, 46.0, 3);
    assert_eq!(mac_session.left_inset_px, 76.0);
    assert!(!mac_session.show_right_window_controls);

    let win_session = session_topbar_budget(DeviceOs::Windows, 46.0, 3);
    assert_eq!(win_session.left_inset_px, 10.0);
    assert!(win_session.show_right_window_controls);
    assert_eq!(win_session.right_controls_width_px, 138.0);

    assert_eq!(
        control_center_right_offset_px(DeviceOs::MacOs, false, 46.0, 3),
        10.0
    );
    assert_eq!(
        control_center_right_offset_px(DeviceOs::Windows, false, 46.0, 3),
        148.0
    );
    assert_eq!(
        control_center_right_offset_px(DeviceOs::Windows, false, 46.0, 2),
        102.0
    );
    assert_eq!(
        control_center_right_offset_px(DeviceOs::MacOs, true, 46.0, 3),
        16.0
    );

    assert_ne!(
        ThemeTokens::mono_font_family_for_os(DeviceOs::Linux).as_ref(),
        "JetBrains Mono"
    );
    assert_eq!(
        ThemeTokens::mono_font_family_for_os(DeviceOs::Linux).as_ref(),
        "monospace"
    );
    assert_eq!(
        ThemeTokens::ui_font_fallbacks_for_os(DeviceOs::Linux)[0],
        ".SystemUIFont"
    );
}

#[test]
fn capability_gating_ack_state_machine_local_display_spec_and_permission_banner_work() {
    let mac_caps = HostPlatformCapabilities {
        supports_privacy_screen: false,
        supports_lock_input: false,
        supports_host_mute: true,
        supports_virtual_display: false,
        supports_ctrl_alt_del: false,
        supports_system_audio: false,
        supports_clipboard: true,
        supports_mic_passthrough: false,
        supports_voice_intercom: true,
        supports_display_mode_switch: true,
        supports_display_scale_switch: false,
        supports_quick_launch: false,
        supports_remote_terminal: false,
        missing_permissions: vec!["Screen recording".to_owned()],
    };

    let privacy = evaluate_feature_capability(
        SessionFeature::PrivacyScreen,
        Some(DeviceOs::MacOs),
        Some(&mac_caps),
    );
    assert!(!privacy.enabled);
    let reason = privacy
        .disabled_reason
        .expect("should provide a readable disabled reason");
    assert!(reason.contains("macOS"));
    assert!(reason.contains("Screen recording"));

    let cad = evaluate_feature_capability(
        SessionFeature::CtrlAltDel,
        Some(DeviceOs::MacOs),
        Some(&mac_caps),
    );
    assert!(!cad.enabled);

    let mute = evaluate_feature_capability(
        SessionFeature::HostMute,
        Some(DeviceOs::MacOs),
        Some(&mac_caps),
    );
    assert!(mute.enabled);
    assert_eq!(mute.disabled_reason, None);

    assert!(
        evaluate_feature_capability(SessionFeature::PrivacyScreen, Some(DeviceOs::Windows), None)
            .enabled
    );

    let mut tracker = SystemControlAckTracker::default();
    let _ = tracker.begin_privacy_screen(true);
    assert!(
        !tracker.privacy_screen_enabled,
        "must never optimistically flip toggle before Ack arrives"
    );
    let fail = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: false,
        detail: Some("Driver not installed".to_owned()),
    });
    assert!(!tracker.privacy_screen_enabled);
    assert_eq!(fail.tone, BannerTone::Error);
    assert!(fail.message.contains("Driver not installed"));

    let _ = tracker.begin_privacy_screen(true);
    let ok = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: None,
    });
    assert!(tracker.privacy_screen_enabled);
    assert_eq!(ok.tone, BannerTone::Success);

    let power_fail = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PowerAction(RemotePowerAction::Restart),
        accepted: false,
        detail: Some("Insufficient permissions".to_owned()),
    });
    assert_eq!(power_fail.tone, BannerTone::Error);
    assert!(power_fail.message.contains("Insufficient permissions"));

    let from_window = resolve_local_display_spec(None, Some((1728.0, 1117.0)), 2.0, Some(120));
    assert_eq!(from_window.width, 3456);
    assert_eq!(from_window.height, 2234);
    assert_eq!(from_window.refresh_hz, 120);

    let from_bridge = resolve_local_display_spec(
        Some(VirtualDisplaySpec::super_screen(3440, 1440, 165)),
        Some((1280.0, 720.0)),
        1.0,
        Some(60),
    );
    assert_eq!(from_bridge.width, 3440);
    assert_eq!(from_bridge.refresh_hz, 165);

    let fallback = resolve_local_display_spec(None, None, 1.0, None);
    assert_eq!(fallback.width, 1920);
    assert_eq!(fallback.height, 1080);
    assert_eq!(fallback.refresh_hz, 60);

    let missing = PlatformPermissionState {
        screen_capture: PermissionStatus::Denied,
        input_injection: PermissionStatus::Denied,
        audio_capture: PermissionStatus::Granted,
        missing_permissions: vec!["Screen recording".to_owned(), "Accessibility".to_owned()],
        guidance: None,
    };
    let (summary, primary) = permission_banner_summary(&missing)
        .expect("should generate guidance banner when permissions are missing");
    assert!(summary.contains("Screen recording"));
    assert!(summary.contains("Accessibility"));
    assert_eq!(primary, "Screen recording");

    let ready = PlatformPermissionState {
        screen_capture: PermissionStatus::Granted,
        input_injection: PermissionStatus::Granted,
        audio_capture: PermissionStatus::Granted,
        missing_permissions: Vec::new(),
        guidance: None,
    };
    assert_eq!(permission_banner_summary(&ready), None);

    let ep = EndpointIdentity::parse("b87e34129900aabbccddfaae").expect("valid endpoint");
    let bridge = InMemoryUiBridge::new(ep, Vec::new(), Vec::new(), AppSettings::default());
    assert!(bridge.platform_permission_state().is_ready_for_host());
    bridge.set_permission_state(missing);
    assert!(!bridge.platform_permission_state().is_ready_for_host());
    bridge
        .open_permission_settings("Screen recording")
        .expect("open permission settings");
    assert_eq!(
        bridge.opened_permission_settings(),
        vec!["Screen recording"]
    );
}

struct MockSessionBridge {
    can_hide_local_cursor: Option<bool>,
    mac_key_mapping: Mutex<MacKeyMapping>,
}

impl MockSessionBridge {
    fn new(can_hide_local_cursor: Option<bool>, mapping: MacKeyMapping) -> Self {
        Self {
            can_hide_local_cursor,
            mac_key_mapping: Mutex::new(mapping),
        }
    }

    fn set_mac_key_mapping(&self, mapping: MacKeyMapping) {
        *self.mac_key_mapping.lock().expect("mapping lock") = mapping;
    }
}

impl SessionCommandBridge for MockSessionBridge {
    fn send_reliable_input(&self, _event: ReliableInputEvent) -> Result<(), String> {
        Ok(())
    }

    fn send_mouse_move(&self, _display_id: u16, _x_norm: u16, _y_norm: u16) -> Result<(), String> {
        Ok(())
    }

    fn send_mouse_relative(&self, _dx: i16, _dy: i16) -> Result<(), String> {
        Ok(())
    }

    fn release_all_modifiers(&self) -> Result<(), String> {
        Ok(())
    }

    fn switch_display(&self, _display_id: u16) -> Result<(), String> {
        Ok(())
    }

    fn request_virtual_display(&self, _spec: VirtualDisplaySpec) -> Result<(), String> {
        Ok(())
    }

    fn restore_physical_displays(&self) -> Result<(), String> {
        Ok(())
    }

    fn update_profile(&self, _profile: StreamProfile) -> Result<(), String> {
        Ok(())
    }

    fn request_idr(&self, _reason: IdrReason) -> Result<(), String> {
        Ok(())
    }

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_lock_remote_input(&self, _locked: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_host_muted(&self, _muted: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_mic_passthrough(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_always_on_top(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn send_power_action(&self, _action: RemotePowerAction) -> Result<(), String> {
        Ok(())
    }

    fn capture_screenshot(&self) -> Result<String, String> {
        Ok("ok".to_owned())
    }

    fn export_diagnostics(&self) -> Result<String, String> {
        Ok("ok".to_owned())
    }

    fn upload_dropped_files(&self, _paths: Vec<String>) -> Result<(), String> {
        Ok(())
    }

    fn open_file_transfer(&self) -> Result<(), String> {
        Ok(())
    }

    fn open_port_forward(&self) -> Result<(), String> {
        Ok(())
    }

    fn reconnect(&self) -> Result<(), String> {
        Ok(())
    }

    fn disconnect(&self, _reason: &str) -> Result<(), String> {
        Ok(())
    }

    fn mac_key_mapping(&self) -> MacKeyMapping {
        *self.mac_key_mapping.lock().expect("mapping lock")
    }

    fn supports_local_cursor_hiding(&self) -> bool {
        self.can_hide_local_cursor
            .unwrap_or(cfg!(any(windows, target_os = "macos")))
    }
}

fn make_streaming_snapshot(remote_os: Option<DeviceOs>) -> ViewerSessionSnapshot {
    ViewerSessionSnapshot {
        session_id: SessionId::new(),
        generation: SessionGeneration(1),
        phase: SessionPhase::Streaming,
        target_endpoint: EndpointIdentity::parse("b87e34129900aabbccddfaae").expect("endpoint"),
        access_mode: AccessMode::FullControl,
        profile: StreamProfile::default(),
        negotiated: None,
        displays: Vec::new(),
        active_display_id: Some(0),
        subscribed_displays: Vec::new(),
        force_relay: false,
        remote_os,
        remote_host_name: None,
        remote_capabilities: None,
        telemetry: TelemetrySnapshot::default(),
        last_error: None,
    }
}

#[test]
fn unsupported_local_cursor_hiding_never_renders_custom_cursor_overlay() {
    let default_bridge = MockSessionBridge::new(None, MacKeyMapping::default());
    assert_eq!(
        default_bridge.supports_local_cursor_hiding(),
        cfg!(any(windows, target_os = "macos"))
    );

    let mut cursor_store = CursorOverlayStore::default();
    cursor_store
        .apply_update(&CursorShapeUpdate {
            shape_id: 7,
            visible: true,
            width: 2,
            height: 2,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba_pixels: vec![0xFF; 16],
        })
        .expect("cursor shape update");
    assert!(cursor_store.is_active());

    let linux_bridge = MockSessionBridge::new(Some(false), MacKeyMapping::default());
    assert!(!linux_bridge.supports_local_cursor_hiding());

    let base_input = CustomCursorGateInput {
        supports_local_cursor_hiding: linux_bridge.supports_local_cursor_hiding(),
        is_streaming: true,
        cursor_mode: CursorMode::DesktopLocal,
        cursor_overlay_active: cursor_store.is_active(),
        has_blocking_overlay: false,
        canvas_size: Some((1280.0, 720.0)),
        pointer_canvas: Some((640.0, 360.0)),
        remote_resolution: (1920, 1080),
        scale_mode: ScaleMode::Fit,
        window_scale_factor: 1.0,
        native_scroll: (0.0, 0.0),
    };
    assert!(!evaluate_custom_cursor_render(base_input));

    let supported_bridge = MockSessionBridge::new(Some(true), MacKeyMapping::default());
    assert!(evaluate_custom_cursor_render(CustomCursorGateInput {
        supports_local_cursor_hiding: supported_bridge.supports_local_cursor_hiding(),
        ..base_input
    }));
    assert!(!evaluate_custom_cursor_render(CustomCursorGateInput {
        supports_local_cursor_hiding: true,
        has_blocking_overlay: true,
        ..base_input
    }));
}

#[test]
fn apply_snapshot_hot_refreshes_mac_key_mapping_and_scale_refresh_guard() {
    let bridge = MockSessionBridge::new(Some(true), MacKeyMapping::default());
    let mut input_bridge = InputBridge::with_local_os(DeviceOs::Windows);
    let snapshot = make_streaming_snapshot(Some(DeviceOs::MacOs));

    sync_input_bridge_from_snapshot(
        &mut input_bridge,
        &bridge,
        &snapshot,
        AccessMode::FullControl,
        true,
    );
    assert_eq!(input_bridge.mac_key_mapping(), MacKeyMapping::default());
    assert!(input_bridge.is_capturing());
    let before = input_bridge.on_modifiers_changed(
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert!(matches!(
        before.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            ..
        }]
    ));
    let _ = input_bridge.on_modifiers_changed(Modifiers::none(), AccessMode::FullControl);

    let swapped = MacKeyMapping::ctrl_command_swap();
    bridge.set_mac_key_mapping(swapped);
    sync_input_bridge_from_snapshot(
        &mut input_bridge,
        &bridge,
        &snapshot,
        AccessMode::FullControl,
        true,
    );
    assert_eq!(input_bridge.mac_key_mapping(), swapped);
    let after = input_bridge.on_modifiers_changed(
        Modifiers {
            control: true,
            ..Modifiers::none()
        },
        AccessMode::FullControl,
    );
    assert!(matches!(
        after.as_slice(),
        [ReliableInputEvent::Key {
            hid_usage: Some(hid::usage::META_LEFT),
            state: KeyState::Pressed,
            modifiers,
            ..
        }] if modifiers.contains(ModifierFlags::META) && !modifiers.contains(ModifierFlags::CTRL)
    ));

    assert!(!should_refresh_local_display_spec(1.0, 1.0));
    assert!(!should_refresh_local_display_spec(1.5, 1.5005));
    assert!(!should_refresh_local_display_spec(1.0, f32::NAN));
    assert!(should_refresh_local_display_spec(1.0, 1.25));
    assert!(should_refresh_local_display_spec(2.0, 1.5));
}

#[test]
fn cross_platform_wheel_scale_normalization_and_accumulator_hold_contract() {
    use std::time::{Duration, Instant};

    let t0 = Instant::now();

    for factor in [1u32, 3, 6, 10] {
        let mut acc = WheelDeltaAccumulator::new();
        let scale = WheelSystemScrollScale::from_windows_spi(Some(factor), Some(factor));
        assert_eq!(
            acc.push_at(ScrollDelta::Lines(point(0.0, factor as f32)), scale, t0),
            Some(ReliableInputEvent::MouseWheel {
                delta_x: 0,
                delta_y: 1,
                high_resolution: false,
            })
        );
        assert_eq!(
            acc.push_at(
                ScrollDelta::Lines(point(0.0, (factor * 2) as f32)),
                scale,
                t0 + Duration::from_millis(20),
            ),
            Some(ReliableInputEvent::MouseWheel {
                delta_x: 0,
                delta_y: 2,
                high_resolution: false,
            })
        );
    }

    let mut acc = WheelDeltaAccumulator::new();
    let disabled = WheelSystemScrollScale::from_windows_spi(Some(0), Some(3));
    assert_eq!(
        acc.push_at(ScrollDelta::Lines(point(0.0, 3.0)), disabled, t0),
        None
    );
    assert_eq!(
        acc.push_at(
            ScrollDelta::Lines(point(3.0, 3.0)),
            disabled,
            t0 + Duration::from_millis(10),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 1,
            delta_y: 0,
            high_resolution: false,
        })
    );
    let page_scroll = WheelSystemScrollScale::from_windows_spi(Some(u32::MAX), Some(u32::MAX));
    assert_eq!(
        acc.push_at(
            ScrollDelta::Lines(point(0.0, u32::MAX as f32)),
            page_scroll,
            t0 + Duration::from_millis(20),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: false,
        })
    );
    assert_eq!(
        acc.push_at(
            ScrollDelta::Lines(point(0.0, 1.0)),
            page_scroll,
            t0 + Duration::from_millis(30),
        ),
        None
    );
    let fallback = WheelSystemScrollScale::from_windows_spi(None, None);
    assert_eq!(
        acc.push_at(
            ScrollDelta::Lines(point(0.0, 3.0)),
            fallback,
            t0 + Duration::from_millis(40),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: false,
        })
    );

    let linux = WheelSystemScrollScale::linux_default();
    assert_eq!(
        acc.push_at(
            ScrollDelta::Lines(point(0.0, 3.0)),
            linux,
            t0 + Duration::from_millis(50),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: false,
        })
    );

    let mut frac_acc = WheelDeltaAccumulator::new();
    let mut frac_total = 0i32;
    for i in 0..4 {
        let ev = frac_acc
            .push_at(
                ScrollDelta::Lines(point(0.0, 0.75)),
                linux,
                t0 + Duration::from_millis(i * 10),
            )
            .expect("0.25 notches must give 30 steps");
        assert_eq!(
            ev,
            ReliableInputEvent::MouseWheel {
                delta_x: 0,
                delta_y: 30,
                high_resolution: true,
            }
        );
        if let ReliableInputEvent::MouseWheel { delta_y, .. } = ev {
            frac_total += i32::from(delta_y);
        }
    }
    assert_eq!(frac_total, 120);

    assert_eq!(
        frac_acc.push_at(
            ScrollDelta::Lines(point(0.0, 3.0)),
            linux,
            t0 + Duration::from_millis(50),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 120,
            high_resolution: true,
        })
    );

    assert_eq!(
        frac_acc.push_at(
            ScrollDelta::Lines(point(0.0, 3.0)),
            linux,
            t0 + Duration::from_millis(50)
                + WHEEL_SEQUENCE_RESET_TIMEOUT
                + Duration::from_millis(1),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: false,
        })
    );

    let mut px_acc = WheelDeltaAccumulator::new();
    let mac = WheelSystemScrollScale::identity();
    assert_eq!(
        px_acc.push_at(ScrollDelta::Pixels(point(px(0.0), px(40.0))), mac, t0),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 120,
            high_resolution: true,
        })
    );
    let mut tiny_total = 0i32;
    for i in 1..=10 {
        if let Some(ReliableInputEvent::MouseWheel {
            delta_x,
            delta_y,
            high_resolution,
        }) = px_acc.push_at(
            ScrollDelta::Pixels(point(px(0.0), px(0.1))),
            mac,
            t0 + Duration::from_millis(i * 10),
        ) {
            assert!(high_resolution);
            assert_eq!(delta_x, 0);
            tiny_total += i32::from(delta_y);
        }
    }
    assert_eq!(tiny_total, 3);

    let mut dual = WheelDeltaAccumulator::new();
    assert_eq!(
        dual.push_at(ScrollDelta::Pixels(point(px(0.2), px(0.2))), mac, t0),
        None
    );
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(-0.2), px(0.0))),
            mac,
            t0 + Duration::from_millis(10),
        ),
        None
    );
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(0.0), px(0.2))),
            mac,
            t0 + Duration::from_millis(20),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 1,
            high_resolution: true,
        })
    );
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(-0.2), px(0.0))),
            mac,
            t0 + Duration::from_millis(30),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: -1,
            delta_y: 0,
            high_resolution: true,
        })
    );

    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(0.2), px(0.0))),
            mac,
            t0 + Duration::from_millis(40),
        ),
        None
    );
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(0.2), px(0.0))),
            linux,
            t0 + Duration::from_millis(50),
        ),
        None
    );
    dual.reset();
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(0.2), px(0.0))),
            linux,
            t0 + Duration::from_millis(60),
        ),
        None
    );

    assert_eq!(
        dual.push_at(
            ScrollDelta::Lines(point(f32::NAN, f32::INFINITY)),
            mac,
            t0 + Duration::from_millis(70),
        ),
        None
    );
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(0.0), px(1_000_000.0))),
            mac,
            t0 + Duration::from_millis(80),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: i16::MAX,
            high_resolution: true,
        })
    );
    assert_eq!(
        dual.push_at(
            ScrollDelta::Pixels(point(px(0.0), px(1.0))),
            mac,
            t0 + Duration::from_millis(90),
        ),
        Some(ReliableInputEvent::MouseWheel {
            delta_x: 0,
            delta_y: 3,
            high_resolution: true,
        })
    );
}
