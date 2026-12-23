//! @author kongweiguang

use ghostdesk_application::{
    DiagHealthLevel, LinkDiagReport, LinkPathMode, MacKeyMapping, NatTopologyKind,
    PeerNetEnvSnapshot,
};
use ghostdesk_domain::{DeviceOs, TelemetrySnapshot, TransportPathKind, VideoCodecKind};
use ghostdesk_ui::{
    LocalNetProbeSnapshot,
    link_diagnostics_panel::{
        DiagCopyTarget, DiagVisualTone, LinkDiagPanelModel, LinkDiagViewState,
        build_ai_prompt_clipboard_text, build_local_ai_prompt_clipboard_text,
        build_proxy_rules_clipboard_text, synthesize_passive_link_report,
    },
    session::{
        NetworkPopoverInput, NetworkPopoverModel,
        paste_and_drag_out::{
            EdgeDragOutCheck, is_remote_paste_keystroke, should_trigger_edge_drag_out,
        },
    },
};
use gpui_kit::{Keystroke, Modifiers};

#[test]
fn peer_capabilities_ext_authoritatively_drives_hw_encode_and_capture_backend_without_chinese_guessing()
 {
    let snap = TelemetrySnapshot {
        path_kind: TransportPathKind::DirectLan,
        rtt_ms: 2,
        codec: Some(VideoCodecKind::Hevc),
        hw_accelerated: true,
        host_hw_encode: Some(false),
        capture_backend: Some("WGC".to_owned()),
        ..TelemetrySnapshot::default()
    };
    let model = NetworkPopoverModel::build(NetworkPopoverInput {
        telemetry: &snap,
        force_relay: false,
        negotiated: None,
        effective_res: (2560, 1440),
        remote_os: Some(DeviceOs::Windows),
        hardware_codec_enabled: true,
        local_os: DeviceOs::Windows,
        local_arch: "x86_64",
        client_version: "0.1.10",
    });
    assert_eq!(model.codec_accel_label, "SW encode / HW decode");
    assert_eq!(model.capture_method_label, "WGC");

    let hw_snap = TelemetrySnapshot {
        path_kind: TransportPathKind::DirectWan,
        rtt_ms: 15,
        codec: Some(VideoCodecKind::H264),
        hw_accelerated: false,
        host_hw_encode: Some(true),
        capture_backend: Some("PipeWire".to_owned()),
        ..TelemetrySnapshot::default()
    };
    let hw_model = NetworkPopoverModel::build(NetworkPopoverInput {
        telemetry: &hw_snap,
        force_relay: false,
        negotiated: None,
        effective_res: (1920, 1080),
        remote_os: Some(DeviceOs::Linux),
        hardware_codec_enabled: false,
        local_os: DeviceOs::Windows,
        local_arch: "x86_64",
        client_version: "0.1.10",
    });
    assert_eq!(hw_model.codec_accel_label, "HW encode / SW decode");
    assert_eq!(hw_model.capture_method_label, "PipeWire");
}

#[test]
fn link_diag_panel_preserves_stable_rows_during_loading_and_rejects_stale_generations() {
    let mut state = LinkDiagViewState::default();
    let gen1 = state
        .begin_probe()
        .expect("initial trigger should return a valid generation");
    assert!(state.running);
    assert_eq!(
        state.begin_probe(),
        None,
        "re-entry must be blocked while in flight"
    );

    let base_report = synthesize_passive_link_report(
        Some(&TelemetrySnapshot {
            path_kind: TransportPathKind::Relay,
            rtt_ms: 48,
            jitter_ms: 5,
            bitrate_kbps: 12_400,
            tx_bitrate_kbps: 800,
            ..TelemetrySnapshot::default()
        }),
        PeerNetEnvSnapshot {
            nat_kind: NatTopologyKind::Cone,
            has_global_ipv6: false,
            tun_interface: Some("Mihomo".to_owned()),
            proxy_detected: true,
            ..PeerNetEnvSnapshot::default()
        },
    );
    let loading_model = LinkDiagPanelModel::build(&base_report, true, state.running, None);
    assert_eq!(loading_model.probe_button_label, "Diagnosing…");
    assert!(loading_model.probe_button_disabled);
    assert_eq!(loading_model.level, DiagHealthLevel::Warning);
    assert!(loading_model.headline.contains("TUN"));
    assert!(loading_model.local_env_line.contains("Mihomo"));

    state.reset_report();
    assert!(!state.finish_probe(gen1, Ok(base_report.clone())));
    assert!(state.last_report.is_none());

    let gen2 = state
        .begin_probe()
        .expect("should allow starting a new probe after reset");
    assert!(state.finish_probe(gen2, Ok(base_report.clone())));
    assert!(!state.running);
    let ready_model = LinkDiagPanelModel::build(&base_report, true, state.running, None);
    assert_eq!(ready_model.probe_button_label, "Seamless diagnostics");
    assert!(!ready_model.probe_button_disabled);
}

#[test]
fn proxy_rules_and_ai_prompt_include_custom_endpoints_and_process_names() {
    let endpoints = vec![
        "https://desk.example.com:8787".to_owned(),
        "203.0.113.10:3340".to_owned(),
    ];
    let rules = build_proxy_rules_clipboard_text(&endpoints);
    assert!(rules.contains("PROCESS-NAME,ghostdesk-desktop.exe,DIRECT"));
    assert!(rules.contains("DOMAIN,desk.example.com,DIRECT"));
    assert!(rules.contains("IP-CIDR,203.0.113.10/32,DIRECT"));
    assert!(rules.contains("fake-ip-filter:"));

    let report = LinkDiagReport {
        path_mode: LinkPathMode::Relay,
        rtt_avg_ms: 52,
        local_env: PeerNetEnvSnapshot {
            nat_kind: NatTopologyKind::Cone,
            tun_interface: Some("Clash".to_owned()),
            ..PeerNetEnvSnapshot::default()
        },
        ..LinkDiagReport::default()
    };
    let prompt = build_ai_prompt_clipboard_text(&report, &endpoints, "Windows 64-bit");
    assert!(prompt.contains("Clash"));
    assert!(prompt.contains("desk.example.com"));
    assert!(prompt.contains("ghostdesk-bak"));
}

#[test]
fn remote_paste_keystroke_and_edge_drag_out_respect_platform_mappings_and_thresholds() {
    let ctrl_v = Keystroke {
        modifiers: Modifiers {
            control: true,
            ..Modifiers::default()
        },
        key: "v".to_owned(),
        key_char: None,
    };
    let cmd_v = Keystroke {
        modifiers: Modifiers {
            platform: true,
            ..Modifiers::default()
        },
        key: "v".to_owned(),
        key_char: None,
    };
    assert!(is_remote_paste_keystroke(
        &ctrl_v,
        Some(DeviceOs::Windows),
        DeviceOs::Windows,
        MacKeyMapping::default(),
    ));
    assert!(is_remote_paste_keystroke(
        &ctrl_v,
        Some(DeviceOs::MacOs),
        DeviceOs::Windows,
        MacKeyMapping::ctrl_command_swap(),
    ));
    assert!(is_remote_paste_keystroke(
        &cmd_v,
        Some(DeviceOs::MacOs),
        DeviceOs::MacOs,
        MacKeyMapping::default(),
    ));

    assert!(should_trigger_edge_drag_out(EdgeDragOutCheck {
        has_offered_files: true,
        left_button_dragging: true,
        already_triggered_this_drag: false,
        drag_origin: (300.0, 200.0),
        current_pos: (4.0, 205.0),
        canvas_size: (1280.0, 720.0),
    }));
    assert!(!should_trigger_edge_drag_out(EdgeDragOutCheck {
        has_offered_files: true,
        left_button_dragging: true,
        already_triggered_this_drag: false,
        drag_origin: (6.0, 200.0),
        current_pos: (2.0, 202.0),
        canvas_size: (1280.0, 720.0),
    }));
    assert!(!should_trigger_edge_drag_out(EdgeDragOutCheck {
        has_offered_files: false,
        left_button_dragging: true,
        already_triggered_this_drag: false,
        drag_origin: (300.0, 200.0),
        current_pos: (4.0, 205.0),
        canvas_size: (1280.0, 720.0),
    }));
}

#[test]
fn local_only_diagnostics_uses_five_state_neutral_tone_and_zero_fake_remote_claims() {
    let unprobed = LocalNetProbeSnapshot::default();
    let neutral_model = LinkDiagPanelModel::build_local(&unprobed, false, None);
    assert_eq!(neutral_model.tone, DiagVisualTone::Neutral);
    assert_eq!(neutral_model.collapsed_badge, "Not checked");
    assert!(neutral_model.remote_env_line.is_none());

    let mut view_state = LinkDiagViewState::default();
    let copy_gen = view_state.mark_copied(DiagCopyTarget::ProxyRules);
    let probing_model = LinkDiagPanelModel::build_local(&unprobed, true, None)
        .with_copy_feedback(view_state.active_copied_target());
    assert_eq!(probing_model.tone, DiagVisualTone::Probing);
    assert_eq!(probing_model.collapsed_badge, "Detecting…");
    assert_eq!(probing_model.rules_button_label, "Copied ✓");
    assert!(view_state.clear_copied(copy_gen));
    assert_eq!(view_state.active_copied_target(), None);

    let probed = LocalNetProbeSnapshot {
        env: PeerNetEnvSnapshot {
            nat_kind: NatTopologyKind::Cone,
            has_global_ipv6: true,
            ..PeerNetEnvSnapshot::default()
        },
        probed: true,
        probe_elapsed_ms: Some(19),
        reflexive_addr: Some("203.0.113.8:54120".to_owned()),
        checked_at_label: Some("18:20:05".to_owned()),
    };
    let good_model = LinkDiagPanelModel::build_local(&probed, false, None);
    assert_eq!(good_model.tone, DiagVisualTone::Good);
    assert_eq!(good_model.collapsed_badge, "Direct ready");
    assert!(good_model.remote_env_line.is_none());
    assert!(good_model.metrics_line.contains("19 ms"));
    assert!(good_model.metrics_line.contains("203.0.113.8:54120"));

    let local_prompt = build_local_ai_prompt_clipboard_text(
        &probed,
        &["desk.example.com".to_owned()],
        "Windows 64-bit",
    );
    assert!(local_prompt.contains("one-sided"), "{}", local_prompt);
    assert!(!local_prompt.contains("[Peer network]"));
    assert!(!local_prompt.contains("peer did not respond"));
}
