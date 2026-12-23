//! @author kongweiguang

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_large_file_transfer_and_system_control_ack_roundtrip() {
    let temp = TempDir::new().expect("temp dir");
    let host_ep = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("host ep"),
    );
    let viewer_ep = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("viewer ep"),
    );

    let host_config = HostSessionConfig {
        host_name: "stream-ack-host".to_owned(),
        host_os: DeviceOs::Linux,
        capabilities: h264_software_caps(),
        displays: vec![DisplayDescriptor {
            id: 0,
            name: "DP-1".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: false,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }],
        default_profile: StreamProfile::balanced(),
    };
    let host_orch = Arc::new(
        HostSessionOrchestrator::new(
            AccessPolicy::default(),
            host_config,
            Arc::new(DefaultHostAuthVerifier),
            None,
        )
        .expect("host orch"),
    );
    let mock_power = Arc::new(MockCrossPlatformPowerPort::default());
    host_orch.set_platform_capabilities(mock_power.capabilities());
    let pin = host_orch
        .rotate_temporary_pin([4, 3, 2, 1, 8, 7, 6, 5], Utc::now(), 300, false)
        .expect("pin")
        .code()
        .to_owned();

    let download_dir = temp.path().join("host-downloads");
    let dl_res = download_dir.clone();
    let deps = HostRuntimeDeps {
        endpoint: Arc::clone(&host_ep),
        orchestrator: Arc::clone(&host_orch),
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        system_control: Arc::clone(&mock_power) as Arc<dyn HostPowerControlPort>,
        audio_endpoint: None,
        sleep_inhibitor: None,
        terminal_port: None,
        displays: vec![DisplayInfo {
            id: 0,
            name: "DP-1".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: false,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }],
        download_dir: download_dir.clone(),
        download_dir_resolver: Arc::new(move || dl_res.clone()),
        allow_file_transfer: Arc::new(AtomicBool::new(true)),
        prefer_hardware_encoder: false,
        prefer_vram_zero_copy: false,
        enable_audio_capture: false,
        use_paired_capture_and_input: false,
        capturer_builder: Arc::new(|_, _| Ok(Box::new(SyntheticCapturer::new()))),
        injector_builder: Arc::new(|_| {
            Ok(Box::new(OrderedInputRecorder {
                scancodes: Arc::new(Mutex::new(Vec::new())),
                releases: Arc::new(AtomicU32::new(0)),
                updated_displays: Arc::new(Mutex::new(Vec::new())),
            }))
        }),
        on_sessions_changed: None,
        encoder_override: None,
    };
    let host_svc = HostRuntimeService::start(&tokio::runtime::Handle::current(), deps);

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "stream-ack-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: host_ep.local_peer_address().expect("addr"),
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: pin.as_bytes().to_vec(),
            capabilities: h264_software_caps(),
            client_name: "viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("viewer");

    let snap = viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(10)))
        .await
        .expect("connect");
    assert_eq!(snap.remote_os, Some(DeviceOs::Linux));
    let remote_caps = snap
        .remote_capabilities
        .expect("HostInfo must pass through remote_capabilities");
    assert!(!remote_caps.supports_privacy_screen);
    assert!(remote_caps.supports_host_mute);

    let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));
    let shared = bridge
        .shared_control_ack_tracker()
        .expect("desktop bridge must expose session-level shared security state machine");
    {
        let mut tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tracker.begin_privacy_screen(true);
    }
    bridge.set_host_muted(true).expect("send mute");
    bridge.set_privacy_screen(true).expect("send privacy");

    let mut received_acks = Vec::new();
    let mut privacy_feedback = Vec::new();
    let ack_deadline = Instant::now() + Duration::from_secs(5);
    while received_acks.is_empty() || privacy_feedback.is_empty() {
        received_acks.extend(bridge.poll_system_control_acks());
        privacy_feedback.extend(bridge.poll_security_control_feedback());
        if !received_acks.is_empty() && !privacy_feedback.is_empty() {
            break;
        }
        assert!(
            Instant::now() < ack_deadline,
            "did not receive complete SystemControlAck and security feedback: {received_acks:?} {privacy_feedback:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mute_ack = received_acks
        .iter()
        .find(|a| a.action == SystemControlKind::MuteHostAudio)
        .expect("mute ack");
    assert!(mute_ack.accepted, "host mute should receive accepted=true");
    assert!(
        viewer.is_host_muted(),
        "local state should remain true after mute request is accepted"
    );
    assert!(
        privacy_feedback
            .iter()
            .any(|outcome| outcome.tone == ghostdesk_ui::BannerTone::Error
                && !outcome.message.trim().is_empty()),
        "when privacy screen is unsupported, session must uniquely consume and publish immutable failure feedback with zero false success: {privacy_feedback:?}"
    );
    assert!(
        !received_acks
            .iter()
            .any(|a| a.action == SystemControlKind::PrivacyScreen),
        "security ack must not leak into window shared queue"
    );

    mock_power.fail_mute_audio.store(true, Ordering::Release);
    bridge.set_host_muted(false).expect("send unmute");
    let unmute_reject_ack = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(ack) = bridge
                .poll_system_control_acks()
                .into_iter()
                .find(|a| a.action == SystemControlKind::MuteHostAudio)
            {
                break ack;
            }
            assert!(
                Instant::now() < deadline,
                "did not receive unmute rejection ack"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(!unmute_reject_ack.accepted);
    assert!(
        viewer.is_host_muted(),
        "when unmute is rejected, must revert to last confirmed muted state true"
    );

    mock_power.fail_mute_audio.store(false, Ordering::Release);
    bridge.set_host_muted(false).expect("send unmute ok");
    let unmute_ok_ack = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(ack) = bridge
                .poll_system_control_acks()
                .into_iter()
                .find(|a| a.action == SystemControlKind::MuteHostAudio)
            {
                break ack;
            }
            assert!(
                Instant::now() < deadline,
                "did not receive unmute success ack"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(unmute_ok_ack.accepted);
    assert!(!viewer.is_host_muted());

    mock_power.fail_mute_audio.store(true, Ordering::Release);
    bridge.set_host_muted(true).expect("send mute fail");
    let mute_reject_ack = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(ack) = bridge
                .poll_system_control_acks()
                .into_iter()
                .find(|a| a.action == SystemControlKind::MuteHostAudio)
            {
                break ack;
            }
            assert!(
                Instant::now() < deadline,
                "did not receive mute rejection ack"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(!mute_reject_ack.accepted);
    assert!(
        !viewer.is_host_muted(),
        "when mute request is rejected, must revert to last confirmed unmuted state false"
    );
    mock_power.fail_mute_audio.store(false, Ordering::Release);

    let src_path = temp.path().join("streaming_payload_320k.bin");
    let payload: Vec<u8> = (0..(320 * 1024 + 777))
        .map(|i| ((i * 31 + 17) % 251) as u8)
        .collect();
    let expected_hash = *blake3::hash(&payload).as_bytes();
    std::fs::write(&src_path, &payload).expect("write src");

    let transfer_mgr = TransferManager::new(Arc::new(FileTransferService::new()));
    let transport = viewer.active_transport().expect("active transport");
    transfer_mgr.spawn_uploads(
        &tokio::runtime::Handle::current(),
        transport,
        None,
        host_ep.local_endpoint_id().as_str().to_owned(),
        vec![src_path.to_string_lossy().into_owned()],
    );

    let ft_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items = transfer_mgr.list_progress_items();
        if items
            .iter()
            .any(|item| item.task.state == TransferState::Completed)
        {
            let done = &items[0].task;
            assert_eq!(done.total_bytes, payload.len() as u64);
            assert_eq!(done.transferred_bytes, payload.len() as u64);
            break;
        }
        assert!(
            Instant::now() < ft_deadline,
            "streaming file upload did not complete within 10s: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let persisted_path = download_dir.join("streaming_payload_320k.bin");
    let received_bytes = std::fs::read(&persisted_path).expect("read persisted file");
    assert_eq!(received_bytes.len(), payload.len());
    assert_eq!(*blake3::hash(&received_bytes).as_bytes(), expected_hash);

    let cap = SyntheticCapturer::new();
    let displays_cap = cap.displays().expect("displays");
    assert_eq!(displays_cap[0].width, TEST_WIDTH);
    assert_eq!(PixelFormat::Bgra8, PixelFormat::Bgra8);

    let stop = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = viewer.disconnect_and_stop("done", stop).await;
    let _ = host_svc.shutdown(stop).await;
    let _ = viewer_ep.shutdown(stop.as_instant()).await;
    let _ = host_ep.shutdown(stop.as_instant()).await;
}
