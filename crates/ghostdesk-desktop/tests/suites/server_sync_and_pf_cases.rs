//! @author kongweiguang

use super::*;

#[test]
fn account_http_sync_vault_restore_and_same_account_pinless_handshake() {
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let (server_url, server_state, server_task) = tokio_rt.block_on(spawn_mock_ghostdesk_server());

    let dir_a = TempDir::new().expect("dir_a");
    let dir_b = TempDir::new().expect("dir_b");
    let layout_a = DataDirLayout::from_root(dir_a.path()).expect("layout_a");
    let layout_b = DataDirLayout::from_root(dir_b.path()).expect("layout_b");

    let node_a = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout_a.clone(),
            true,
        ))
        .expect("start node_a");
    let node_b = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout_b,
            true,
        ))
        .expect("start node_b");

    let bridge_a = node_a.ui_bridge();
    let bridge_b = node_b.ui_bridge();

    let probe = bridge_a
        .test_server_connection(&server_url)
        .expect("probe server health");
    assert!(probe.relay_status.contains("registration mode: open"));

    let snap_a = bridge_a
        .register_account(&server_url, "alice", "strong-pass-99", None)
        .expect("node_a register");
    assert!(snap_a.signed_in);
    assert_eq!(snap_a.username.as_deref(), Some("alice"));

    let snap_b = bridge_b
        .login_account(&server_url, "alice", "strong-pass-99")
        .expect("node_b login");
    assert!(snap_b.signed_in);
    let synced_a = bridge_a.sync_account_devices().expect("node_a sync");
    assert_eq!(
        synced_a, 2,
        "both online devices under the same account must finish bidirectional sync"
    );

    let ep_a = node_a.endpoint.local_endpoint_id();
    let ep_b = node_b.endpoint.local_endpoint_id();
    assert!(
        node_a
            .host_orchestrator
            .access_policy()
            .trusted_peers
            .iter()
            .any(|tp| tp.peer_endpoint == ep_b && !tp.revoked),
        "after signing into the same account, host must inject same-account peer into TrustedPeer allowlist"
    );

    let reg_json = serde_json::to_value(ghostdesk_desktop::server_client::RegisterDeviceRequest {
        endpoint_id: ep_b.as_str().to_owned(),
        name: "Self-Node".to_owned(),
        os: "windows".to_owned(),
        role: None,
        favorite: None,
        wol_mac: None,
        wol_broadcast: None,
        relay_url: None,
        direct_addrs: Vec::new(),
    })
    .expect("serialize RegisterDeviceRequest");
    assert!(
        reg_json.get("favorite").is_none(),
        "favorite=None during device registration must omit the field to avoid overwriting cloud favorite status"
    );

    let devs_b = bridge_b.devices();
    assert!(
        !devs_b.iter().any(|d| d.endpoint_id == ep_b),
        "cloud sync list must filter out the local self endpoint so it does not appear as a self-connect entry"
    );
    let target_dev = devs_b
        .iter()
        .find(|d| d.endpoint_id == ep_a)
        .expect("node_b should have synced node_a device");
    assert_eq!(
        target_dev.status,
        DeviceStatus::Online,
        "cloud online status must map to the SQLite device snapshot"
    );

    let session = node_b
        .launch_viewer_session(SessionLaunchRequest {
            device_id: Some(target_dev.id),
            target_input: ep_a.as_str().to_owned(),
            credential: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            preferred_display_id: Some(0),
        })
        .expect("launch pinless same-account session");

    let wait_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = session.snapshot();
        if snap.phase == SessionPhase::Streaming {
            break;
        }
        if snap.phase == SessionPhase::Failed {
            let err = snap.last_error.clone().unwrap_or_default();
            assert!(
                !err.contains("Authentication") && !err.contains("AuthFailed"),
                "same-account PIN-less connect must not be rejected with auth failure: {err}"
            );
            break;
        }
        assert!(
            Instant::now() < wait_deadline,
            "same-account PIN-less handshake timed out"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = tokio_rt.block_on(session.disconnect_and_stop(
        "pinless verified",
        ShutdownDeadline::from_timeout(Duration::from_secs(3)),
    ));

    bridge_b
        .rename_device(target_dev.id, "Studio-Node-A".to_owned())
        .expect("rename synced device");
    let patch_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let patched = server_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .patched_names
            .iter()
            .any(|(ep, name)| ep == ep_a.as_str() && name == "Studio-Node-A");
        if patched {
            break;
        }
        assert!(
            Instant::now() < patch_deadline,
            "device rename did not asynchronously PATCH to the self-hosted server"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    tokio_rt
        .block_on(node_a.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))))
        .expect("shutdown node_a");
    let node_a_restarted = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout_a,
            true,
        ))
        .expect("restart node_a");
    let bridge_a2 = node_a_restarted.ui_bridge();
    let restore_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = bridge_a2.account_snapshot();
        if snap.signed_in && snap.username.as_deref() == Some("alice") {
            break;
        }
        assert!(
            Instant::now() < restore_deadline,
            "did not automatically restore account session from encrypted Vault after restart: {snap:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    bridge_a2.logout_account().expect("logout node_a");
    assert!(!bridge_a2.account_snapshot().signed_in);

    tokio_rt
        .block_on(node_a_restarted.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))))
        .expect("shutdown node_a_restarted");
    tokio_rt
        .block_on(node_b.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))))
        .expect("shutdown node_b");
    server_task.abort();
}

#[tokio::test]
async fn plane3_tcp_port_forward_end_to_end_roundtrip() {
    let temp = TempDir::new().expect("temp");
    let harness = setup_real_host(temp.path().join("downloads"), AccessPolicy::default()).await;
    let host_addr = harness.host_ep.local_peer_address().expect("host addr");

    let echo_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind echo server");
    let echo_port = echo_listener.local_addr().expect("echo addr").port();
    let echo_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = echo_listener.accept().await {
            let mut buf = [0u8; 1024];
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if sock.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        }
    });

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "pf-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&harness.viewer_ep) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: host_addr,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: harness.pin.as_bytes().to_vec(),
            capabilities: h264_software_caps(),
            client_name: "pf-viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create viewer");
    let snap = viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(8)))
        .await
        .expect("viewer connect");
    assert_eq!(snap.phase, SessionPhase::Streaming);

    let free_port = {
        let probe = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("probe free port");
        probe.local_addr().expect("probe addr").port()
    };
    let rule = PortMappingRule {
        id: Uuid::new_v4(),
        name: "Echo-Tunnel".to_owned(),
        protocol: PortProtocol::Tcp,
        direction: PortForwardDirection::LocalToRemote,
        bind_host: "127.0.0.1".to_owned(),
        bind_port: free_port,
        target_host: "127.0.0.1".to_owned(),
        target_port: echo_port,
        enabled: true,
    };
    let pf_runtime = PortForwardRuntime::new();
    let transport = viewer.active_transport().expect("active transport");
    let _first_bound = pf_runtime
        .start_tcp_forward(rule.clone(), Arc::clone(&transport))
        .await
        .expect("start tcp port forward");
    let bound_addr = pf_runtime
        .start_tcp_forward(rule, transport)
        .await
        .expect("rebind same rule_id and local port without EADDRINUSE");

    let mut client = TcpStream::connect(bound_addr)
        .await
        .expect("connect mapped local tcp port");
    let message = b"ghostdesk-plane3-tcp-port-forward-ok";
    client.write_all(message).await.expect("write tunnel");
    let mut echoed = vec![0u8; message.len()];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut echoed))
        .await
        .expect("tunnel read timeout")
        .expect("tunnel read bytes");
    assert_eq!(echoed, message);
    drop(client);

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    pf_runtime.shutdown_all().await;
    let _ = viewer.disconnect_and_stop("pf done", sd).await;
    echo_task.abort();
    let _ = harness.shutdown().await;
}

#[test]
fn invite_registration_policy_probe_and_structured_error_closure() {
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let (server_url, server_state, server_task) = tokio_rt.block_on(spawn_mock_ghostdesk_server());
    {
        let mut st = server_state.lock().unwrap_or_else(|p| p.into_inner());
        st.registration_mode = "invite".to_owned();
        st.invite_code = Some("INV-2026".to_owned());
    }
    let dir = TempDir::new().expect("dir");
    let layout = DataDirLayout::from_root(dir.path()).expect("layout");
    let node = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout,
            true,
        ))
        .expect("start node");
    let bridge = node.ui_bridge();

    let before_settings = bridge.settings();
    let probe = bridge
        .probe_server_registration_policy(&server_url)
        .expect("probe invite policy");
    assert_eq!(probe.registration_mode, RegistrationMode::Invite);
    assert!(!probe.embedded_relay_enabled);
    assert_eq!(bridge.settings().revision, before_settings.revision);
    assert!(!bridge.account_snapshot().signed_in);

    let missing = bridge
        .register_account(&server_url, "carol", "strong-pass-99", None)
        .expect_err("missing invite must fail");
    assert_eq!(missing.kind, RegistrationErrorKind::InviteCodeInvalid);
    assert_eq!(missing.kind.as_wire(), "invite_code_invalid");
    assert!(missing.message.contains("invite code"), "err={missing}");
    assert!(!missing.message.contains("(forbidden)"), "err={missing}");

    let wrong = bridge
        .register_account(&server_url, "carol", "strong-pass-99", Some("WRONG"))
        .expect_err("wrong invite must fail");
    assert_eq!(wrong.kind, RegistrationErrorKind::InviteCodeInvalid);

    {
        let mut st = server_state.lock().unwrap_or_else(|p| p.into_inner());
        st.legacy_registration_error = true;
    }
    let legacy = bridge
        .register_account(&server_url, "carol", "strong-pass-99", None)
        .expect_err("legacy invite error must fail");
    assert_eq!(legacy.kind, RegistrationErrorKind::InviteCodeInvalid);
    {
        let mut st = server_state.lock().unwrap_or_else(|p| p.into_inner());
        st.legacy_registration_error = false;
    }

    let snap = bridge
        .register_account(&server_url, "carol", "strong-pass-99", Some(" INV-2026 "))
        .expect("invite registration succeeds");
    assert!(snap.signed_in);
    assert_eq!(snap.username.as_deref(), Some("carol"));
    bridge.logout_account().expect("logout");

    {
        let mut st = server_state.lock().unwrap_or_else(|p| p.into_inner());
        st.registration_mode = "closed".to_owned();
    }
    let closed_probe = bridge
        .probe_server_registration_policy(&server_url)
        .expect("probe closed policy");
    assert_eq!(closed_probe.registration_mode, RegistrationMode::Closed);
    {
        let mut st = server_state.lock().unwrap_or_else(|p| p.into_inner());
        st.legacy_registration_error = true;
    }
    let legacy_closed = bridge
        .register_account(&server_url, "dave", "strong-pass-99", None)
        .expect_err("legacy closed registration must fail");
    assert_eq!(
        legacy_closed.kind,
        RegistrationErrorKind::RegistrationClosed
    );
    {
        let mut st = server_state.lock().unwrap_or_else(|p| p.into_inner());
        st.legacy_registration_error = false;
    }
    let closed = bridge
        .register_account(&server_url, "dave", "strong-pass-99", None)
        .expect_err("closed registration must fail");
    assert_eq!(closed.kind, RegistrationErrorKind::RegistrationClosed);
    assert_eq!(closed.kind.as_wire(), "registration_closed");
    assert!(closed.message.contains("Registration is closed"));

    tokio_rt
        .block_on(node.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))))
        .expect("shutdown node");
    server_task.abort();
}
