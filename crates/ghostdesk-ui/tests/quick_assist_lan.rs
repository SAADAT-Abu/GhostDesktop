//! @author kongweiguang

use std::sync::Arc;

use chrono::Utc;
use ghostdesk_application::ports::{storage::AppSettings, transport::DiscoveredLanPeer};
use ghostdesk_domain::{AccessMode, DeviceOs, EndpointIdentity, StreamProfile};
use ghostdesk_ui::{
    InMemoryUiBridge, MainConsoleView, UiAppBridge,
    console::quick_assist::{
        LAN_CONNECT_CREDENTIAL_HELP, build_lan_connect_session_request,
        build_lan_peer_target_ticket, preferred_lan_address_label,
    },
};
use gpui_kit::AppContext as _;

#[path = "support/lan_fault_bridge.rs"]
mod lan_fault_bridge;
use lan_fault_bridge::{INJECTED_OPEN_SESSION_ERROR, OpenSessionFaultBridge};

fn sample_peer() -> DiscoveredLanPeer {
    DiscoveredLanPeer {
        endpoint_id: EndpointIdentity::parse("lan-peer-issue41").expect("valid endpoint"),
        device_name: "Dev Workstation".to_owned(),
        os: DeviceOs::Windows,
        addresses: vec![
            "61.183.115.202:51820".to_owned(),
            "192.168.1.42:51820".to_owned(),
        ],
        discovered_at: Utc::now(),
    }
}

#[test]
fn lan_connect_request_trims_credentials_and_preserves_target_and_profile() {
    let ticket = "gd1:issue41-target";
    let profile = StreamProfile::high_refresh_game();
    let cases = [
        ("", None),
        ("   ", None),
        ("123456", Some("123456")),
        ("  847291  ", Some("847291")),
        ("correct horse", Some("correct horse")),
        ("  café-passphrase  ", Some("café-passphrase")),
    ];

    for (raw, expected) in cases {
        let request = build_lan_connect_session_request(ticket, raw, profile.clone());
        assert_eq!(request.device_id, None);
        assert_eq!(request.target_input, ticket);
        assert_eq!(request.credential.as_deref(), expected, "raw={raw:?}");
        assert_eq!(request.access_mode, AccessMode::FullControl);
        assert_eq!(request.profile, profile);
        assert_eq!(request.preferred_display_id, None);
    }
}

#[test]
fn lan_peer_ticket_preserves_discovery_address_and_identity() {
    let peer = sample_peer();
    let encoded = build_lan_peer_target_ticket(&peer);
    assert!(encoded.starts_with("gd1:"));
    let ticket = ghostdesk_application::ShareTicket::decode(&encoded).expect("decode LAN ticket");
    assert_eq!(ticket.address.endpoint_id, peer.endpoint_id);
    assert_eq!(ticket.address.direct_addrs, peer.addresses);
    assert_eq!(ticket.address.relay_url, None);
    assert_eq!(ticket.device_name.as_deref(), Some("Dev Workstation"));
    assert_eq!(ticket.os, Some(DeviceOs::Windows));
    assert_eq!(
        preferred_lan_address_label(&peer.addresses),
        "192.168.1.42",
        "popover display address must not be replaced by a public reflexive address"
    );
}

#[test]
fn lan_enter_subscription_has_ime_guard_and_accurate_credential_help() {
    let connect_source = include_str!("../src/console/quick_assist_lan_connect.rs");
    assert!(connect_source.contains("InputEvent::PressEnter"));
    assert!(connect_source.contains("!crate::is_ime_composing(input, window, cx)"));
    assert!(LAN_CONNECT_CREDENTIAL_HELP.contains("6 digits are verified as a temporary PIN"));
    assert!(
        LAN_CONNECT_CREDENTIAL_HELP.contains("other text is verified as the unattended password")
    );
}

#[gpui_kit::test]
fn lan_modal_window_flow_submits_and_clears_credentials(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt;

    cx.update(gpui_kit::init);
    let peer = sample_peer();
    let endpoint = peer.endpoint_id.as_str().to_owned();
    let local = EndpointIdentity::parse("local-lan-issue41").expect("valid local endpoint");
    let bridge = Arc::new(InMemoryUiBridge::new(
        local,
        Vec::new(),
        vec![peer],
        AppSettings::default(),
    ));
    let handle = cx.add_window(|window, cx| MainConsoleView::new(bridge.clone(), window, cx));
    let connect_id = format!("lan-connect-{endpoint}");

    let initial_focus = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let initial_focus = window.focused(cx);
            window.click(connect_id.clone(), cx);
            assert!(window.try_find("lan_connect_credential_input").is_some());
            let modal_has_focus = |window: &gpui_kit::Window| {
                [
                    "lan_connect_credential_input",
                    "modal-lan-connect-close",
                    "modal-lan-connect-cancel",
                    "modal-lan-connect-submit",
                ]
                .into_iter()
                .any(|id| window.find(id).focused() == Some(true))
            };
            assert!(modal_has_focus(window));
            let cancel = window.find("modal-lan-connect-cancel").bounds();
            let submit = window.find("modal-lan-connect-submit").bounds();
            assert!(
                cancel.origin.x < submit.origin.x,
                "secondary cancel button must be positioned to the left of primary submit button"
            );
            assert!(
                f32::from(cancel.center().y - submit.center().y).abs() < 0.01,
                "footer buttons must share the same vertical center line"
            );
            for _ in 0..8 {
                window.press("tab", cx);
                assert!(
                    modal_has_focus(window),
                    "Tab must not escape LAN modal focus containment"
                );
            }
            for _ in 0..8 {
                window.press("shift-tab", cx);
                assert!(
                    modal_has_focus(window),
                    "Shift+Tab must not escape LAN modal focus containment"
                );
            }
            initial_focus
        })
        .unwrap();
    assert!(
        bridge.launched_sessions().is_empty(),
        "inline Connect must only open the modal and never silently submit"
    );

    cx.update_window(handle.into(), |_, window, cx| {
        window.input(" 847291 ", cx);
        window.press("enter", cx);
    })
    .unwrap();
    let launched = bridge.launched_sessions();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].credential.as_deref(), Some("847291"));
    assert!(
        bridge.devices().is_empty(),
        "credentials must never be written into the device book"
    );

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(connect_id.clone(), cx);
        window.click("modal-lan-connect-submit", cx);
    })
    .unwrap();
    let launched = bridge.launched_sessions();
    assert_eq!(launched.len(), 2);
    assert_eq!(launched[1].credential, None);

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(connect_id.clone(), cx);
        window.input("secret-password", cx);
        window.press("escape", cx);
        assert!(window.try_find("lan_connect_credential_input").is_none());
        assert_eq!(
            window.focused(cx).as_ref(),
            initial_focus.as_ref(),
            "focus must return to the triggering control after Escape closes the modal"
        );
        window.click(connect_id.clone(), cx);
        window.click("modal-lan-connect-submit", cx);
    })
    .unwrap();
    let launched = bridge.launched_sessions();
    assert_eq!(launched.len(), 3);
    assert_eq!(launched[2].credential, None);
    assert!(
        bridge
            .recent_assist_targets()
            .iter()
            .all(|target| !target.contains("847291") && !target.contains("secret-password")),
        "recent connections may only store target tickets, never credentials"
    );
}

#[gpui_kit::test]
fn lan_modal_open_session_failure_preserves_input_and_clears_error_on_edit(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt;

    cx.update(gpui_kit::init);
    let peer = sample_peer();
    let endpoint = peer.endpoint_id.as_str().to_owned();
    let local = EndpointIdentity::parse("local-lan-fault-issue41").expect("valid local endpoint");
    let inner = Arc::new(InMemoryUiBridge::new(
        local,
        Vec::new(),
        vec![peer],
        AppSettings::default(),
    ));
    let bridge = Arc::new(OpenSessionFaultBridge::new(inner.clone()));
    let attempts = Arc::clone(&bridge.attempts);
    let handle = cx.add_window(|window, cx| MainConsoleView::new(bridge, window, cx));
    let connect_id = format!("lan-connect-{endpoint}");

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(connect_id, cx);
    })
    .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.input("secret-password", cx);
    })
    .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    {
        let attempts = attempts.lock().expect("attempts mutex poisoned");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].credential.as_deref(), Some("secret-password"));
    }

    cx.update_window(handle.into(), |_, window, _cx| {
        assert!(
            window.try_find("lan_connect_credential_input").is_some(),
            "launch failure must not close the LAN credential modal"
        );
        let error = window.find("lan_connect_error");
        assert!(
            error.visible(),
            "failure reason must be visible inside the modal"
        );
        assert_eq!(error.role(), Some(gpui_kit::Role::Alert));
        assert_eq!(error.label(), Some(INJECTED_OPEN_SESSION_ERROR));
    })
    .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.click("lan_connect_credential_input", cx);
        window.input("!", cx);
    })
    .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        assert!(
            window.try_find("lan_connect_error").is_none(),
            "editing credentials must immediately clear the previous error"
        );
        window.click("modal-lan-connect-submit", cx);
    })
    .unwrap();
    cx.update_window(handle.into(), |_, window, _cx| {
        assert!(
            window.try_find("lan_connect_credential_input").is_some(),
            "retry failure must still keep the modal open"
        );
        assert_eq!(
            window.find("lan_connect_error").label(),
            Some(INJECTED_OPEN_SESSION_ERROR)
        );
    })
    .unwrap();

    let attempts = attempts.lock().expect("attempts mutex poisoned");
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].credential.as_deref(), Some("secret-password"));
    assert!(
        attempts[1].credential.as_deref().is_some_and(|credential| {
            credential.contains("secret-password") && credential.contains('!')
        }),
        "second request must preserve both original credential and edited text, got {:?}",
        attempts[1].credential
    );
    assert!(inner.launched_sessions().is_empty());
    assert!(
        inner.recent_assist_targets().is_empty(),
        "failure must not record target or credential into recent connections"
    );
}
