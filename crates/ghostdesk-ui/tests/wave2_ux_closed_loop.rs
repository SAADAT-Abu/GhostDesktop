//! @author kongweiguang

use chrono::Utc;
use ghostdesk_application::ports::storage::AppSettings;
use ghostdesk_domain::{
    ChromaSubsampling, Device, DeviceOs, EndpointIdentity, SessionPhase, VideoCodecKind,
};
use ghostdesk_ui::{
    InMemoryUiBridge, PortForwardRuleView, UiAppBridge,
    console::{
        NoticeKind,
        port_forward_drawer::{
            resolve_port_forward_add_feedback, resolve_port_forward_toggle_feedback,
        },
    },
    encode_terminal_keystroke,
    gpui_kit::{Keystroke, Modifiers},
    session::{
        ControlCenterTab, SOFTWARE_CODEC_LIMIT_NOTE, control_center::ControlCenterState,
        guard_software_codec_profile_change, resolve_escape_disconnect_reason,
    },
    should_consume_terminal_escape,
};

fn make_sample_port_forward_rule_view() -> PortForwardRuleView {
    let now = Utc::now();
    let local = EndpointIdentity::parse("gd1local00010").expect("valid local endpoint");
    let peer = EndpointIdentity::parse("gd1peera00010").expect("valid peer endpoint");
    let dev = Device::new("Office Dev PC", peer, DeviceOs::Windows, now).expect("valid device");
    let dev_id = dev.id;
    let bridge = InMemoryUiBridge::new(local, vec![dev], Vec::new(), AppSettings::default());
    bridge
        .add_port_forward_rule(dev_id, 15432, "127.0.0.1".to_owned(), 5432)
        .expect("create port forward rule")
}

#[test]
fn port_forward_feedback_is_honest_for_disconnected_vs_listening_rules() {
    let mut view = make_sample_port_forward_rule_view();
    view.rule.enabled = true;
    view.active_local_addr = Some("127.0.0.1:15432".to_owned());

    let (add_ok_kind, add_ok_msg) = resolve_port_forward_add_feedback(&view);
    assert_eq!(add_ok_kind, NoticeKind::Success);
    assert!(
        add_ok_msg.contains("Port forwarding started: 127.0.0.1:15432 → 127.0.0.1:5432"),
        "should report the concrete bind address after a real listener starts, got: {add_ok_msg}"
    );

    let mut offline_saved = view.clone();
    offline_saved.rule.enabled = false;
    offline_saved.active_local_addr = None;
    let (offline_kind, offline_msg) = resolve_port_forward_add_feedback(&offline_saved);
    assert_eq!(offline_kind, NoticeKind::Info);
    assert!(
        offline_msg.contains("Port forwarding rule saved") && !offline_msg.contains("started"),
        "should honestly report rule saved only when offline and disconnected, got: {offline_msg}"
    );

    let mut enabled_without_socket = view.clone();
    enabled_without_socket.rule.enabled = true;
    enabled_without_socket.active_local_addr = None;
    let (no_addr_kind, _) = resolve_port_forward_add_feedback(&enabled_without_socket);
    assert_eq!(no_addr_kind, NoticeKind::Info);

    let (off_kind, off_msg) = resolve_port_forward_toggle_feedback(&offline_saved, false);
    assert_eq!(off_kind, NoticeKind::Info);
    assert_eq!(off_msg, "Port forwarding tunnel stopped");

    let (unavail_kind, unavail_msg) =
        resolve_port_forward_toggle_feedback(&enabled_without_socket, true);
    assert_eq!(unavail_kind, NoticeKind::Info);
    assert!(unavail_msg.contains("The device is not connected"));

    let (on_kind, on_msg) = resolve_port_forward_toggle_feedback(&view, true);
    assert_eq!(on_kind, NoticeKind::Success);
    assert!(on_msg.contains("Port forwarding started: 127.0.0.1:15432"));
}

#[test]
fn software_codec_guard_blocks_hevc_444_hdr_with_clear_guidance_and_allows_h264() {
    assert_eq!(
        guard_software_codec_profile_change(false, Some(VideoCodecKind::Hevc), None, None),
        Some(SOFTWARE_CODEC_LIMIT_NOTE)
    );
    assert_eq!(
        guard_software_codec_profile_change(false, Some(VideoCodecKind::Av1), None, None),
        Some(SOFTWARE_CODEC_LIMIT_NOTE)
    );
    assert_eq!(
        guard_software_codec_profile_change(false, None, Some(ChromaSubsampling::Yuv444), None),
        Some(SOFTWARE_CODEC_LIMIT_NOTE)
    );
    assert_eq!(
        guard_software_codec_profile_change(false, None, None, Some(true)),
        Some(SOFTWARE_CODEC_LIMIT_NOTE)
    );
    assert!(SOFTWARE_CODEC_LIMIT_NOTE.contains("Hardware encoding acceleration"));

    assert_eq!(
        guard_software_codec_profile_change(false, Some(VideoCodecKind::H264), None, None),
        None
    );
    assert_eq!(
        guard_software_codec_profile_change(false, None, Some(ChromaSubsampling::Yuv420), None),
        None
    );
    assert_eq!(
        guard_software_codec_profile_change(false, None, None, Some(false)),
        None
    );
    assert_eq!(
        guard_software_codec_profile_change(false, None, None, None),
        None
    );

    assert_eq!(
        guard_software_codec_profile_change(
            true,
            Some(VideoCodecKind::Hevc),
            Some(ChromaSubsampling::Yuv444),
            Some(true),
        ),
        None
    );
}

#[test]
fn escape_peels_control_center_layers_one_by_one_and_terminal_popups_block_pty_esc() {
    let mut state = ControlCenterState::default();
    assert!(!state.dismiss_top_layer());

    state.open_menu();
    state.select_tab(ControlCenterTab::Display);
    state.show_more_resolutions = true;
    state.show_more_scales = true;
    assert!(state.open);

    assert!(state.dismiss_top_layer());
    assert!(state.open);
    assert!(!state.show_more_resolutions);
    assert!(state.show_more_scales);

    assert!(state.dismiss_top_layer());
    assert!(state.open);
    assert!(!state.show_more_scales);

    assert!(state.dismiss_top_layer());
    assert!(!state.open);

    assert!(!state.dismiss_top_layer());

    assert!(should_consume_terminal_escape(true, false));
    assert!(should_consume_terminal_escape(false, true));
    assert!(should_consume_terminal_escape(true, true));
    assert!(!should_consume_terminal_escape(false, false));

    let esc_stroke = Keystroke {
        modifiers: Modifiers::default(),
        key: "escape".to_owned(),
        key_char: None,
    };
    assert_eq!(encode_terminal_keystroke(&esc_stroke), Some(vec![0x1b]));
}

#[test]
fn escape_disconnect_covers_connecting_failed_and_error_closed_without_touching_streaming() {
    for phase in [
        SessionPhase::ResolvingPeer,
        SessionPhase::ConnectingTransport,
        SessionPhase::Authenticating,
        SessionPhase::NegotiatingStream,
    ] {
        assert_eq!(
            resolve_escape_disconnect_reason(phase, false),
            Some("User pressed Esc to cancel the connection")
        );
    }

    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Failed, false),
        Some("User pressed Esc to close the failed session")
    );
    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Failed, true),
        Some("User pressed Esc to close the failed session")
    );
    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Closed, true),
        Some("User pressed Esc to close the failed session")
    );

    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Closed, false),
        None
    );
    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Streaming, false),
        None
    );
    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Reconnecting { attempt: 2 }, true),
        None
    );
    assert_eq!(
        resolve_escape_disconnect_reason(SessionPhase::Idle, false),
        None
    );
}
