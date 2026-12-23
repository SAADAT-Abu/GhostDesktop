//! @author kongweiguang

use chrono::Utc;
use ghostdesk_application::{
    DEFAULT_SCROLLBACK_LINES, DisplayDescriptor, TerminalScreenGrid, ports::storage::AppSettings,
};
use ghostdesk_domain::{
    ChromaSubsampling, ColorDepth, CursorMode, Device, DeviceOs, EndpointIdentity, StreamProfile,
    TelemetrySnapshot, VideoCodecKind,
};
use ghostdesk_ui::{
    InMemoryTerminalBridge, InMemoryUiBridge, SessionFeature, TerminalSelection,
    TerminalSessionBridge, ThemeTokens, UiAppBridge, compute_terminal_grid_dimensions,
    console::{
        device_hero::HERO_ACTION_LABELS,
        port_forward_drawer::{PORT_FORWARD_TEMPLATES, evaluate_local_port_conflict},
    },
    contrast_ratio, encode_terminal_keystroke, evaluate_feature_capability,
    file_transfer::state::format_transfer_eta,
    gpui_kit::{Keystroke, Modifiers, px},
    session::{
        BitrateChoice, ControlCenterTab, DEFERRED_PRIORITY_CC_FLYOUT, DEFERRED_PRIORITY_CC_MAIN,
        DEFERRED_PRIORITY_CC_SUBMENU, DEFERRED_PRIORITY_MODAL, DEFERRED_PRIORITY_TOAST,
        DEFERRED_PRIORITY_TOPBAR_POPOVER, MINI_OPACITY_STEPS,
        capabilities::{CustomCursorGateInput, evaluate_custom_cursor_render},
        control_center::ControlCenterState,
        evaluate_bitrate_slider_event, resolve_chroma_hdr_transition,
        telemetry_hud::{
            FrameDelaySeverity, classify_frame_delay_severity, compute_frame_delay_ms,
            format_hud_resolution_summary, should_render_telemetry_hud,
        },
        topbar::{display_tab_label, format_display_tab_title},
        video_canvas::ScaleMode,
    },
    theme::ui_popup::{
        submenu_cascade_row, submenu_option_row, submenu_option_row_danger,
        submenu_option_row_disabled_with_badge,
    },
};

fn make_two_device_bridge() -> (
    InMemoryUiBridge,
    ghostdesk_domain::DeviceId,
    ghostdesk_domain::DeviceId,
) {
    let now = Utc::now();
    let local = EndpointIdentity::parse("gd1local00001").expect("local");
    let ep_a = EndpointIdentity::parse("gd1peera00001").expect("peer a");
    let ep_b = EndpointIdentity::parse("gd1peerb00002").expect("peer b");
    let dev_a = Device::new("Host-A", ep_a, DeviceOs::Windows, now).expect("dev a");
    let dev_b = Device::new("Host-B", ep_b, DeviceOs::Linux, now).expect("dev b");
    let id_a = dev_a.id;
    let id_b = dev_b.id;
    let bridge = InMemoryUiBridge::new(
        local,
        vec![dev_a, dev_b],
        Vec::new(),
        AppSettings::default(),
    );
    (bridge, id_a, id_b)
}

#[test]
fn hero_tool_grid_and_port_forward_templates_conflict_advice_work() {
    assert_eq!(
        HERO_ACTION_LABELS,
        [
            "File transfer",
            "Remote terminal",
            "Port forwarding",
            "Power & maintenance"
        ]
    );
    let tpl_labels: Vec<&str> = PORT_FORWARD_TEMPLATES.iter().map(|t| t.label).collect();
    assert_eq!(
        tpl_labels,
        [
            "SSH 22",
            "RDP 3389",
            "MySQL 3306",
            "Redis 6379",
            "Web 5173",
            "Web 8080"
        ]
    );

    let (bridge, id_a, id_b) = make_two_device_bridge();
    let low_port_advice =
        evaluate_local_port_conflict("22", &bridge).expect("privileged port advice");
    assert!(low_port_advice.reason.contains("1024"));
    assert!(low_port_advice.recommended_port >= 1024);

    let rule_a = bridge
        .add_port_forward_rule(id_a, 13306, "192.168.10.25".to_owned(), 3306)
        .expect("add jump-host rule");
    assert_eq!(rule_a.rule.target_host, "192.168.10.25");
    assert_eq!(bridge.port_forward_rules_for(id_a).len(), 1);
    assert!(bridge.port_forward_rules_for(id_b).is_empty());

    let occupied_advice =
        evaluate_local_port_conflict("13306", &bridge).expect("occupied port advice");
    assert_ne!(occupied_advice.recommended_port, 13306);
    assert!(bridge.is_local_port_available(occupied_advice.recommended_port));

    assert_eq!(
        format_transfer_eta(100 * 1024 * 1024, 10 * 1024 * 1024),
        Some("10s left".to_owned())
    );
    assert_eq!(format_transfer_eta(0, 1024), None);
}

#[test]
fn display_tabs_format_edid_model_super_screen_and_virtual_ordinals() {
    let physical_with_edid = DisplayDescriptor {
        id: 0,
        name: r"\\.\DISPLAY1".to_owned(),
        model_name: Some("Q27G2G3R4B".to_owned()),
        width: 2560,
        height: 1440,
        refresh_hz: 144,
        ..DisplayDescriptor::default()
    };
    assert_eq!(
        display_tab_label(&physical_with_edid),
        "Display 1 (Q27G2G3R4B)"
    );
    assert_eq!(
        format_display_tab_title(&physical_with_edid, 0, 0, false),
        "Display 1 (Q27G2G3R4B)"
    );

    let generic_pnp = DisplayDescriptor {
        id: 1,
        name: r"\\.\DISPLAY2".to_owned(),
        model_name: Some("Generic PnP Monitor".to_owned()),
        ..DisplayDescriptor::default()
    };
    assert_eq!(display_tab_label(&generic_pnp), "Display 2");

    for (id, raw_name, expected_plain, expected_with_model) in [
        (0, "Monitor", "Display 1", "Display 1 (Q27G2G3R4B)"),
        (0, "Display 1", "Display 1", "Display 1 (Q27G2G3R4B)"),
        (1, "Monitor 2", "Display 2", "Display 2 (Q27G2G3R4B)"),
        (1, "Display 2", "Display 2", "Display 2 (Q27G2G3R4B)"),
    ] {
        let plain = DisplayDescriptor {
            id,
            name: raw_name.to_owned(),
            model_name: None,
            ..DisplayDescriptor::default()
        };
        assert_eq!(display_tab_label(&plain), expected_plain);
        assert_eq!(
            format_display_tab_title(&plain, usize::from(id), 0, false),
            expected_plain
        );

        let with_edid = DisplayDescriptor {
            id,
            name: raw_name.to_owned(),
            model_name: Some("Q27G2G3R4B".to_owned()),
            ..DisplayDescriptor::default()
        };
        assert_eq!(display_tab_label(&with_edid), expected_with_model);
        assert_eq!(
            format_display_tab_title(&with_edid, usize::from(id), 0, false),
            expected_with_model
        );
    }

    let ext_vd = DisplayDescriptor {
        id: 100,
        name: "Virtual display 1".to_owned(),
        is_virtual: true,
        ..DisplayDescriptor::default()
    };
    assert_eq!(
        format_display_tab_title(&ext_vd, 1, 1, false),
        "Virtual display 1"
    );
    assert_eq!(
        format_display_tab_title(&ext_vd, 0, 1, true),
        "Dedicated virtual display"
    );
}

#[test]
fn slider_release_only_commit_chroma_hdr_exclusivity_and_flyout_state_invariants() {
    assert_eq!(MINI_OPACITY_STEPS, [100, 80, 60, 40]);

    assert_eq!(
        evaluate_bitrate_slider_event(true, false, 128.4),
        (128, None)
    );
    assert_eq!(
        evaluate_bitrate_slider_event(true, true, 128.4),
        (128, Some(BitrateChoice::Custom(128_000)))
    );
    assert_eq!(
        evaluate_bitrate_slider_event(true, true, 999.0),
        (500, Some(BitrateChoice::Custom(500_000)))
    );
    assert_eq!(evaluate_bitrate_slider_event(false, true, 60.0), (60, None));

    let mut hdr_profile = StreamProfile::ultra_hdr();
    assert_eq!(hdr_profile.color_depth, ColorDepth::Bit10);
    let (after_444, note_444) =
        resolve_chroma_hdr_transition(&hdr_profile, Some(ChromaSubsampling::Yuv444), None, true);
    assert_eq!(after_444.chroma, ChromaSubsampling::Yuv444);
    assert_eq!(after_444.color_depth, ColorDepth::Bit8);
    assert!(note_444.contains("mutually exclusive") && note_444.contains("HDR was turned off"));

    let (after_hdr, note_hdr) = resolve_chroma_hdr_transition(&after_444, None, Some(true), true);
    assert_eq!(after_hdr.color_depth, ColorDepth::Bit10);
    assert_eq!(after_hdr.chroma, ChromaSubsampling::Yuv420);
    assert_eq!(after_hdr.preferred_codec, VideoCodecKind::Hevc);
    assert!(note_hdr.contains("mutually exclusive") && note_hdr.contains("Standard 4:2:0"));
    hdr_profile = after_hdr;
    assert!(hdr_profile.validate().is_ok());

    let mut cc = ControlCenterState::default();
    cc.open_menu();
    assert_eq!(cc.active_tab, ControlCenterTab::Quality);
    assert!(!cc.select_tab(ControlCenterTab::Quality));
    assert!(cc.select_tab(ControlCenterTab::Display));
    cc.show_more_resolutions = true;
    cc.show_more_scales = true;
    for tab in [
        ControlCenterTab::Audio,
        ControlCenterTab::Security,
        ControlCenterTab::Tools,
    ] {
        assert!(cc.select_tab(tab));
        assert_eq!(cc.active_tab, tab);
        assert!(!cc.show_more_resolutions && !cc.show_more_scales);
    }
    cc.close_menu();
    assert!(!cc.open && !cc.show_more_resolutions && !cc.show_more_scales);

    let base_gate = CustomCursorGateInput {
        supports_local_cursor_hiding: true,
        is_streaming: true,
        cursor_mode: CursorMode::Smart,
        cursor_overlay_active: true,
        has_blocking_overlay: false,
        canvas_size: Some((1280.0, 720.0)),
        pointer_canvas: Some((640.0, 360.0)),
        remote_resolution: (1920, 1080),
        scale_mode: ScaleMode::Fit,
        window_scale_factor: 1.0,
        native_scroll: (0.0, 0.0),
    };
    assert!(evaluate_custom_cursor_render(base_gate));
    assert!(!evaluate_custom_cursor_render(CustomCursorGateInput {
        cursor_mode: CursorMode::RemoteRendered,
        ..base_gate
    }));
}

#[test]
fn telemetry_hud_frame_delay_severity_and_resolution_summary_are_accurate() {
    let mut snap = TelemetrySnapshot {
        encode_ms: 4.2,
        decode_ms: 3.3,
        codec: Some(VideoCodecKind::Hevc),
        hw_accelerated: true,
        chroma: Some(ChromaSubsampling::Yuv444),
        ..TelemetrySnapshot::default()
    };
    let delay_normal = compute_frame_delay_ms(&snap);
    assert!((delay_normal - 7.5).abs() < 0.01);
    assert_eq!(
        classify_frame_delay_severity(delay_normal),
        FrameDelaySeverity::Normal
    );
    assert_eq!(
        classify_frame_delay_severity(24.5),
        FrameDelaySeverity::Normal
    );
    assert_eq!(
        classify_frame_delay_severity(32.0),
        FrameDelaySeverity::Warning
    );
    assert_eq!(
        classify_frame_delay_severity(55.5),
        FrameDelaySeverity::Critical
    );

    assert_eq!(
        format_hud_resolution_summary((3840, 2160), &snap),
        "3840×2160 (4K) · HEVC HW 4:4:4"
    );
    snap.chroma = Some(ChromaSubsampling::Yuv420);
    assert_eq!(
        format_hud_resolution_summary((2560, 1440), &snap),
        "2560×1440 (2K) · HEVC HW"
    );
}

#[test]
fn remote_terminal_bridge_quota_replay_selection_copy_and_theme_contrast_work() {
    let bridge = InMemoryTerminalBridge::new();

    let mut ids = Vec::new();
    for i in 1..=5 {
        let sid = format!("s-{i}");
        let info = bridge
            .open_session(
                sid.clone(),
                format!("PowerShell {i}"),
                Some("pwsh".to_owned()),
                28,
                100,
            )
            .expect("open within 5 quota");
        assert_eq!(info.name, format!("PowerShell {i}"));
        ids.push(sid);
    }
    assert!(
        bridge
            .open_session("s-6".to_owned(), "Overflow".to_owned(), None, 28, 100)
            .is_err()
    );

    bridge
        .rename_session(&ids[0], "Backend Build".to_owned())
        .expect("rename");
    bridge.inject_stdout(
        &ids[0],
        b"\r\ncargo test --workspace\r\ntest result: ok.\r\n",
    );
    let (attached, replay) = bridge.attach_session(&ids[0], 24, 80).expect("attach");
    assert_eq!(attached.name, "Backend Build");
    assert_eq!((attached.rows, attached.cols), (24, 80));

    let mut grid = TerminalScreenGrid::new(24, 80, DEFAULT_SCROLLBACK_LINES);
    grid.feed_bytes(&replay);
    let sel = TerminalSelection {
        start: (2, 0),
        end: (2, 21),
    };
    assert!(sel.is_non_empty() && sel.contains(2, 5));
    let copied = grid.extract_selection_text(sel.start.0, sel.start.1, sel.end.0, sel.end.1);
    assert_eq!(copied, "cargo test --workspace");

    bridge.kill_session(&ids[4]).expect("kill 5th");
    assert!(
        bridge
            .open_session(
                "s-6".to_owned(),
                "CMD 1".to_owned(),
                Some("cmd".to_owned()),
                24,
                80
            )
            .is_ok()
    );

    let enter_ks = Keystroke {
        modifiers: Modifiers::none(),
        key: "enter".to_owned(),
        key_char: None,
    };
    assert_eq!(
        encode_terminal_keystroke(&enter_ks).as_deref(),
        Some(b"\r".as_slice())
    );
    let ctrl_c = Keystroke {
        modifiers: Modifiers {
            control: true,
            ..Modifiers::none()
        },
        key: "c".to_owned(),
        key_char: None,
    };
    assert_eq!(
        encode_terminal_keystroke(&ctrl_c).as_deref(),
        Some([0x03].as_slice())
    );
    let (rows, cols) = compute_terminal_grid_dimensions(900.0, 560.0, 7.8, 19.0);
    assert!(rows >= 25 && cols >= 100);

    let caps = ghostdesk_application::HostPlatformCapabilities {
        supports_remote_terminal: false,
        ..Default::default()
    };
    assert!(
        !evaluate_feature_capability(
            SessionFeature::RemoteTerminal,
            Some(DeviceOs::Windows),
            Some(&caps)
        )
        .enabled
    );
    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, px(16.0));
        assert!(contrast_ratio(tokens.term_fg, tokens.term_bg) >= 10.0);
        let _ = submenu_option_row("test-opt", tokens, "Export diagnostic logs", false, false);
        let _ = submenu_cascade_row("test-cas", tokens, "Custom", None, true);
        let _ = submenu_option_row_danger("test-danger-restart", tokens, "Restart host…");
        let _ = submenu_option_row_danger("test-danger-shutdown", tokens, "Shut down host…");
    }
}

#[test]
fn overlay_z_priority_opaque_popups_and_virtual_display_driver_badge_work() {
    let priorities = [
        DEFERRED_PRIORITY_TOPBAR_POPOVER,
        DEFERRED_PRIORITY_CC_MAIN,
        DEFERRED_PRIORITY_CC_SUBMENU,
        DEFERRED_PRIORITY_CC_FLYOUT,
        DEFERRED_PRIORITY_MODAL,
        DEFERRED_PRIORITY_TOAST,
    ];
    assert!(priorities[0] > 0 && priorities.windows(2).all(|pair| pair[0] < pair[1]));

    assert!(should_render_telemetry_hud(true, false, 520.0, 340.0));
    assert!(!should_render_telemetry_hud(true, true, 520.0, 340.0));
    assert!(should_render_telemetry_hud(true, true, 1280.0, 720.0));
    assert!(!should_render_telemetry_hud(false, false, 1280.0, 720.0));

    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, px(16.0));
        assert_eq!(tokens.popup_surface.a, 1.0);
        assert_eq!(tokens.popup_border.a, 1.0);
        let _ = submenu_option_row_disabled_with_badge(
            "test-vd-driver-badge",
            tokens,
            "Switch to dedicated virtual display",
            "Virtual display driver needed",
            "Windows host has not installed a signed IddCx virtual display driver",
            |_, _, _| {},
        );
    }

    let no_vd_caps = ghostdesk_application::HostPlatformCapabilities {
        supports_virtual_display: false,
        ..Default::default()
    };
    let win_vd = evaluate_feature_capability(
        SessionFeature::VirtualDisplay,
        Some(DeviceOs::Windows),
        Some(&no_vd_caps),
    );
    assert!(!win_vd.enabled);
    assert_eq!(win_vd.badge_or_default(), "Virtual display driver needed");
    assert!(
        win_vd
            .disabled_reason
            .as_deref()
            .is_some_and(|r| r.contains("IddCx"))
    );

    for os in [DeviceOs::MacOs, DeviceOs::Linux] {
        let other_vd = evaluate_feature_capability(
            SessionFeature::VirtualDisplay,
            Some(os),
            Some(&no_vd_caps),
        );
        assert!(!other_vd.enabled);
        assert_eq!(other_vd.badge_or_default(), "Not supported");
    }
}
