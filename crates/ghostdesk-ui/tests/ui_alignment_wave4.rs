//! @author kongweiguang

use chrono::Utc;
use ghostdesk_application::{
    IdrReason, ReliableInputEvent, RemotePowerAction, ShareTicket,
    ports::{storage::AppSettings, transport::PeerAddress},
};
use ghostdesk_domain::{AccessMode, Device, DeviceOs, EndpointIdentity, SessionId, StreamProfile};
use ghostdesk_ui::{
    ConsoleNav, InMemoryUiBridge, IncomingControllerSession, PortForwardRuleView,
    SessionCommandBridge, UiAppBridge,
    console::{
        controlled_view::{
            count_unique_controller_devices, partition_incoming_controllers,
            reconcile_controlled_nav_transition,
        },
        device_hero::{HERO_ACTION_LABELS, OFFLINE_HERO_ACTION_NOTE},
        port_forward_drawer::{
            PORT_FORWARD_TEMPLATES, evaluate_local_port_conflict, evaluate_session_port_conflict,
        },
        quick_assist::resolve_recent_target_info,
    },
    format_duration_hms,
};

struct StubSessionPortBridge {
    rules: Vec<PortForwardRuleView>,
}

impl SessionCommandBridge for StubSessionPortBridge {
    fn send_reliable_input(&self, _event: ReliableInputEvent) -> Result<(), String> {
        Ok(())
    }
    fn send_mouse_move(&self, _d: u16, _x: u16, _y: u16) -> Result<(), String> {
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
    fn request_virtual_display(
        &self,
        _spec: ghostdesk_application::ports::media::VirtualDisplaySpec,
    ) -> Result<(), String> {
        Ok(())
    }
    fn restore_physical_displays(&self) -> Result<(), String> {
        Ok(())
    }
    fn port_forward_rules(&self) -> Vec<PortForwardRuleView> {
        self.rules.clone()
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
        Ok(String::new())
    }
    fn export_diagnostics(&self) -> Result<String, String> {
        Ok(String::new())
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
}

fn make_bridge_fixture() -> (InMemoryUiBridge, ghostdesk_domain::DeviceId) {
    let now = Utc::now();
    let local = EndpointIdentity::parse("gd1localw4001").expect("valid local");
    let peer = EndpointIdentity::parse("gd1peerw40001").expect("valid peer");
    let dev =
        Device::new("Office Workstation", peer, DeviceOs::Windows, now).expect("valid device");
    let dev_id = dev.id;
    let bridge = InMemoryUiBridge::new(local, vec![dev], Vec::new(), AppSettings::default());
    (bridge, dev_id)
}

#[test]
fn named_port_forward_and_session_port_conflict_advice_work() {
    let (bridge, dev_id) = make_bridge_fixture();
    assert_eq!(PORT_FORWARD_TEMPLATES.len(), 6);

    let named = bridge
        .add_port_forward_rule_named(
            dev_id,
            Some("MySQL".to_owned()),
            13306,
            "192.168.10.25".to_owned(),
            3306,
        )
        .expect("named port forward rule");
    assert_eq!(named.rule.name, "MySQL");
    assert_eq!(named.active_local_addr.as_deref(), Some("127.0.0.1:13306"));

    let unnamed = bridge
        .add_port_forward_rule_named(
            dev_id,
            Some("   ".to_owned()),
            8080,
            "127.0.0.1".to_owned(),
            8080,
        )
        .expect("fallback default name");
    assert_eq!(unnamed.rule.name, "TCP :8080 → 127.0.0.1:8080");
    assert_eq!(bridge.port_forward_rules_for(dev_id).len(), 2);
    assert_eq!(bridge.port_forward_rules().len(), 2);

    let toggled = bridge
        .toggle_port_forward_rule(dev_id, named.rule.id, false)
        .expect("toggle off");
    assert!(!toggled.rule.enabled);
    assert!(toggled.active_local_addr.is_none());
    assert!(
        !bridge
            .port_forward_rules_for(dev_id)
            .iter()
            .find(|r| r.rule.id == named.rule.id)
            .expect("rule exists")
            .rule
            .enabled
    );
    let _ = bridge
        .toggle_port_forward_rule(dev_id, named.rule.id, true)
        .expect("toggle back on");

    bridge
        .copy_to_clipboard("127.0.0.1:13306")
        .expect("copy local endpoint");
    assert_eq!(bridge.last_copied().as_deref(), Some("127.0.0.1:13306"));

    let console_conflict =
        evaluate_local_port_conflict("13306", &bridge).expect("conflict on 13306");
    assert_eq!(console_conflict.recommended_port, 13307);

    let sess_bridge = StubSessionPortBridge {
        rules: vec![named, unnamed],
    };
    let sess_priv = evaluate_session_port_conflict("22", &sess_bridge).expect("privileged port 22");
    assert_eq!(sess_priv.recommended_port, 10022);
    let sess_conflict =
        evaluate_session_port_conflict("8080", &sess_bridge).expect("occupied 8080");
    assert_eq!(sess_conflict.recommended_port, 8081);
    assert!(evaluate_session_port_conflict("15173", &sess_bridge).is_none());
}

#[test]
fn being_controlled_partition_and_dual_state_nav_transitions_work() {
    let (bridge, dev_id) = make_bridge_fixture();
    let s1 = SessionId::new();
    let s2 = SessionId::new();
    let ep1 = EndpointIdentity::parse("gd1ctrlacct01").expect("ep1");
    let ep2 = EndpointIdentity::parse("gd1ctrlpin002").expect("ep2");

    let list = vec![
        IncomingControllerSession {
            session_id: s1,
            peer_endpoint: ep1,
            client_name: "MacBook-Pro".to_owned(),
            client_os: DeviceOs::MacOs,
            access_mode: AccessMode::FullControl,
            same_account: true,
            connected_secs: 125,
        },
        IncomingControllerSession {
            session_id: s2,
            peer_endpoint: ep2,
            client_name: "Guest-PC".to_owned(),
            client_os: DeviceOs::Windows,
            access_mode: AccessMode::ViewOnly,
            same_account: false,
            connected_secs: 3723,
        },
    ];

    let (same_acct, assist, max_secs) = partition_incoming_controllers(&list);
    assert_eq!(same_acct.len(), 1);
    assert_eq!(same_acct[0].client_name, "MacBook-Pro");
    assert_eq!(assist.len(), 1);
    assert_eq!(assist[0].client_name, "Guest-PC");
    assert_eq!(max_secs, 3723);
    assert_eq!(format_duration_hms(max_secs), "01:02:03");
    assert_eq!(count_unique_controller_devices(&list), 2);

    let mut dup_list = list.clone();
    dup_list.push(IncomingControllerSession {
        session_id: SessionId::new(),
        peer_endpoint: list[0].peer_endpoint.clone(),
        client_name: "MacBook-Pro".to_owned(),
        client_os: DeviceOs::MacOs,
        access_mode: AccessMode::ViewOnly,
        same_account: true,
        connected_secs: 20,
    });
    assert_eq!(dup_list.len(), 3);
    assert_eq!(count_unique_controller_devices(&dup_list), 2);

    let fallback = ConsoleNav::Device(dev_id);
    assert_eq!(
        reconcile_controlled_nav_transition(true, false, fallback, false, true, fallback),
        (ConsoleNav::BeingControlled, false)
    );
    assert_eq!(
        reconcile_controlled_nav_transition(
            true,
            false,
            ConsoleNav::Settings,
            false,
            false,
            fallback,
        ),
        (ConsoleNav::Settings, false)
    );
    assert_eq!(
        reconcile_controlled_nav_transition(true, false, fallback, true, false, fallback),
        (fallback, false)
    );

    assert_eq!(
        reconcile_controlled_nav_transition(
            false,
            true,
            ConsoleNav::BeingControlled,
            false,
            true,
            fallback,
        ),
        (fallback, false)
    );

    bridge.set_incoming_controllers(list);
    assert_eq!(bridge.incoming_controllers().len(), 2);
    bridge
        .disconnect_incoming_controller(s1)
        .expect("kick single controller");
    assert_eq!(bridge.incoming_controllers().len(), 1);
    assert_eq!(bridge.incoming_controllers()[0].session_id, s2);
    bridge
        .disconnect_all_incoming_controllers()
        .expect("disconnect all controllers");
    assert!(bridge.incoming_controllers().is_empty());
}

#[test]
fn recent_assist_ticket_resolves_real_hostname_and_matches_device_book() {
    let (bridge, _dev_id) = make_bridge_fixture();
    let peer_ep = EndpointIdentity::parse("gd1macstudio9").expect("peer ep");
    let ticket = ShareTicket {
        address: PeerAddress {
            endpoint_id: peer_ep.clone(),
            relay_url: None,
            direct_addrs: vec!["192.168.1.88:51066".to_owned()],
        },
        device_name: Some("Designer-MacStudio".to_owned()),
        os: Some(DeviceOs::MacOs),
    }
    .encode()
    .expect("encode share ticket");

    let before = resolve_recent_target_info(&ticket, &bridge.devices());
    assert_eq!(before.matched_device_id, None);
    assert_eq!(before.display_name.as_deref(), Some("Designer-MacStudio"));
    assert!(before.chip_label.starts_with("Designer-MacStudio · "));

    let dev = Device::new("Studio-MacStudio", peer_ep, DeviceOs::MacOs, Utc::now())
        .expect("valid device");
    let dev_id = dev.id;
    let after = resolve_recent_target_info(&ticket, &[dev]);
    assert_eq!(after.matched_device_id, Some(dev_id));
    assert_eq!(after.display_name.as_deref(), Some("Studio-MacStudio"));
    assert!(after.chip_label.starts_with("Studio-MacStudio · "));
}

#[test]
fn rename_local_device_and_offline_hero_contract_work() {
    let (bridge, _) = make_bridge_fixture();
    assert!(bridge.rename_local_device("   ".to_owned()).is_err());

    let updated = bridge
        .rename_local_device("Dev-Workstation-A1".to_owned())
        .expect("rename local device");
    assert_eq!(updated.device_name, "Dev-Workstation-A1");
    assert_eq!(bridge.settings().device_name, "Dev-Workstation-A1");

    assert_eq!(
        HERO_ACTION_LABELS,
        [
            "File transfer",
            "Remote terminal",
            "Port forwarding",
            "Power & maintenance"
        ]
    );
    assert!(
        OFFLINE_HERO_ACTION_NOTE.contains("offline"),
        "{}",
        OFFLINE_HERO_ACTION_NOTE
    );
}
