//! @author kongweiguang

use super::*;

#[tokio::test]
async fn headless_host_unattended_vault_auth_host_info_virtual_display_and_acks() -> TestResult {
    let tmp = TempDirGuard::new("vault-ack")?;
    let layout = DataDirLayout::from_root(tmp.path().to_path_buf())?;
    let master_key = Arc::new(MemoryMasterKeyProvider::with_key([0x88u8; 32]));

    let settings_store = TomlSettingsStore::from_layout(&layout);
    let mut settings = AppSettings::default();
    settings.access_policy.allow_unattended = true;
    settings_store
        .save_if_revision_matches(&settings, 0)
        .await?;

    let vault = EncryptedSecretVault::new(layout.vault_path(), master_key.clone());
    let unattended_secret = b"super-secret-unattended-key-2026".to_vec();
    vault
        .store_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY, &unattended_secret)
        .await?;

    let vdisp = Arc::new(MockVirtualDisplay::default());
    let injector_log = Arc::new(Mutex::new(Vec::<Vec<DisplayInfo>>::new()));
    let sys_backend = Arc::new(ConfigurableSystemControlBackend::new(true));
    let sys_adapter = SystemControlAdapter::with_backend(sys_backend);

    let declared_caps = HostPlatformCapabilities {
        supports_privacy_screen: false,
        supports_lock_input: true,
        supports_host_mute: true,
        supports_virtual_display: true,
        supports_ctrl_alt_del: true,
        supports_system_audio: false,
        supports_clipboard: true,
        missing_permissions: vec!["privacy_driver".to_owned()],
        ..HostPlatformCapabilities::default()
    };

    let host = HeadlessHostRuntime::start(
        &tokio::runtime::Handle::current(),
        build_test_host_config(
            layout,
            master_key,
            Arc::clone(&vdisp),
            sys_adapter,
            Arc::clone(&injector_log),
            Some(AssistAuthMode::UnattendedOnly),
            Some(declared_caps.clone()),
        ),
    )
    .await?;

    assert!(host.unattended_secret_loaded());
    assert_eq!(host.assist_auth_mode(), AssistAuthMode::UnattendedOnly);
    assert_eq!(host.platform_capabilities(), declared_caps);

    let host_id = host.local_endpoint_id();
    let pin = host.initial_pin().to_owned();
    let host_addr = host.endpoint().local_peer_address()?;

    let viewer_ep = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
    let mut profile = StreamProfile::balanced();
    profile.preferred_codec = VideoCodecKind::H264;
    let mut caps = CodecCapabilities::baseline();
    caps.supported_codecs = vec![VideoCodecKind::H264];

    let pin_viewer = ViewerSessionOrchestrator::new(
        Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
        host_id.clone(),
        None,
        AccessMode::FullControl,
        profile.clone(),
    )?;
    let pin_attempt = pin_viewer
        .connect(
            ViewerConnectRequest {
                target: host_addr.clone(),
                device_id: None,
                access_mode: AccessMode::FullControl,
                profile: profile.clone(),
                auth_method: AuthMethod::TemporaryPin,
                credential: pin.into_bytes(),
                capabilities: caps.clone(),
                client_name: "Pin-Attempt".to_owned(),
                client_os: DeviceOs::Windows,
            },
            ShutdownDeadline::from_timeout(Duration::from_secs(5)),
        )
        .await;
    assert!(
        pin_attempt.is_err(),
        "UnattendedOnly mode must never allow temporary PIN login bypass"
    );

    let viewer_orch = ViewerSessionOrchestrator::new(
        Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
        host_id,
        None,
        AccessMode::FullControl,
        profile.clone(),
    )?;
    let snapshot = viewer_orch
        .connect(
            ViewerConnectRequest {
                target: host_addr,
                device_id: None,
                access_mode: AccessMode::FullControl,
                profile: profile.clone(),
                auth_method: AuthMethod::UnattendedPassword,
                credential: unattended_secret,
                capabilities: caps,
                client_name: "Unattended-Viewer".to_owned(),
                client_os: DeviceOs::Linux,
            },
            ShutdownDeadline::from_timeout(Duration::from_secs(10)),
        )
        .await?;
    assert_eq!(snapshot.remote_capabilities, Some(declared_caps));
    assert!(snapshot.remote_os.is_some());

    let transport = viewer_orch
        .active_transport()
        .ok_or("active transport handle must be present after connecting")?;

    let mut updated_profile = profile;
    updated_profile.chroma = ChromaSubsampling::Yuv444;
    updated_profile.color_depth = ColorDepth::Bit10;
    updated_profile.target_fps = 30;
    transport
        .send_control(&ControlMessage::UpdateProfile(updated_profile))
        .await?;
    let re_negotiated = wait_for_control(&transport, Duration::from_secs(3), |msg| match msg {
        ControlMessage::NegotiateStream(neg) => Some(neg),
        _ => None,
    })
    .await?;
    assert_eq!(re_negotiated.selected_codec, VideoCodecKind::H264);
    assert_eq!(re_negotiated.chroma, ChromaSubsampling::Yuv420);
    assert_eq!(re_negotiated.color_depth, ColorDepth::Bit8);
    assert_eq!(re_negotiated.target_fps, 30);

    transport
        .send_control(&ControlMessage::RequestVirtualDisplay {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            make_primary: true,
        })
        .await?;
    let mut got_vdisp_topology = None;
    let mut got_vdisp_ack = None;
    let vd_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < vd_deadline && (got_vdisp_topology.is_none() || got_vdisp_ack.is_none())
    {
        let remain = vd_deadline.saturating_duration_since(Instant::now());
        if let Ok(Ok(Some(msg))) = tokio::time::timeout(remain, transport.recv_control()).await {
            match msg {
                ControlMessage::DisplayTopology(list) => got_vdisp_topology = Some(list),
                ControlMessage::SystemControlAck {
                    action: SystemControlKind::VirtualDisplay,
                    accepted,
                    detail,
                } => got_vdisp_ack = Some((accepted, detail)),
                _ => {}
            }
        }
    }
    let topo = got_vdisp_topology.ok_or("did not receive new virtual display DisplayTopology")?;
    assert!(
        topo.iter()
            .any(|d| d.is_virtual && d.width == 1920 && d.height == 1080)
    );
    assert_eq!(got_vdisp_ack, Some((true, None)));
    {
        let logged = injector_log.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            logged.iter().any(|list| list.iter().any(|d| d.is_virtual)),
            "must synchronously call injector.update_displays after activating virtual display"
        );
    }

    transport
        .send_control(&ControlMessage::DetachVirtualDisplay { display_id: 999 })
        .await?;
    let detach_fail_ack = wait_for_control(&transport, Duration::from_secs(3), |msg| match msg {
        ControlMessage::SystemControlAck {
            action: SystemControlKind::DetachVirtualDisplay,
            accepted,
            detail,
        } => Some((accepted, detail)),
        _ => None,
    })
    .await?;
    assert!(!detach_fail_ack.0);
    assert!(detach_fail_ack.1.is_some());

    let active_virtual_id = topo
        .iter()
        .find(|d| d.is_virtual)
        .map(|d| d.id)
        .ok_or("newly created virtual display must exist in topology")?;
    transport
        .send_control(&ControlMessage::DetachVirtualDisplay {
            display_id: active_virtual_id,
        })
        .await?;
    let detach_ok_ack = wait_for_control(&transport, Duration::from_secs(3), |msg| match msg {
        ControlMessage::SystemControlAck {
            action: SystemControlKind::DetachVirtualDisplay,
            accepted,
            detail,
        } => Some((accepted, detail)),
        _ => None,
    })
    .await?;
    assert_eq!(detach_ok_ack, (true, None));

    transport
        .send_control(&ControlMessage::RestoreDisplays)
        .await?;
    let restore_ack = wait_for_control(&transport, Duration::from_secs(3), |msg| match msg {
        ControlMessage::SystemControlAck {
            action: SystemControlKind::RestoreDisplays,
            accepted,
            detail,
        } => Some((accepted, detail)),
        _ => None,
    })
    .await?;
    assert_eq!(restore_ack, (true, None));
    assert!(vdisp.restore_calls.load(Ordering::SeqCst) >= 1);

    transport
        .send_control(&ControlMessage::LockRemoteInput { locked: true })
        .await?;
    transport
        .send_control(&ControlMessage::MuteHostAudio { muted: true })
        .await?;
    transport
        .send_control(&ControlMessage::PowerAction(RemotePowerAction::LockScreen))
        .await?;
    transport
        .send_control(&ControlMessage::PrivacyScreen { enabled: true })
        .await?;

    let mut acks = Vec::new();
    let ack_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < ack_deadline && acks.len() < 4 {
        let remain = ack_deadline.saturating_duration_since(Instant::now());
        if let Ok(Ok(Some(ControlMessage::SystemControlAck {
            action,
            accepted,
            detail,
        }))) = tokio::time::timeout(remain, transport.recv_control()).await
        {
            acks.push((action, accepted, detail));
        }
    }
    assert!(
        acks.iter()
            .any(|(a, ok, _)| *a == SystemControlKind::LockRemoteInput && *ok)
    );
    assert!(
        acks.iter()
            .any(|(a, ok, _)| *a == SystemControlKind::MuteHostAudio && *ok)
    );
    assert!(acks.iter().any(|(a, ok, _)| {
        *a == SystemControlKind::PowerAction(RemotePowerAction::LockScreen) && *ok
    }));
    assert!(acks.iter().any(|(a, ok, detail)| {
        *a == SystemControlKind::PrivacyScreen && !*ok && detail.is_some()
    }));

    let _ = transport
        .close("done", Instant::now() + Duration::from_secs(2))
        .await;
    let _ = viewer_ep
        .shutdown(Instant::now() + Duration::from_secs(2))
        .await;
    host.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await?;
    Ok(())
}
