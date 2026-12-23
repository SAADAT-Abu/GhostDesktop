//! @author kongweiguang

mod common;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::Utc;
use ghostdesk_application::{
    AuthMethod, FileTransferService, RemotePowerAction, ShutdownDeadline, ViewerConnectRequest,
    ports::{
        storage::{DeviceRepository, SettingsStore},
        transport::{RelayPolicy, TransportEndpoint},
    },
};
use ghostdesk_desktop::{
    runtime::DesktopRuntime,
    shared_peer::current_device_os,
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{AccessMode, AccessPolicy, Device, DeviceOs, SessionPhase, StreamProfile};
use ghostdesk_infrastructure::DataDirLayout;
use ghostdesk_transport::build_share_ticket;
use ghostdesk_ui::SessionLaunchRequest;
use tempfile::TempDir;

use crate::common::{h264_software_caps, setup_real_host};

#[tokio::test]
async fn viewer_leaves_streaming_and_stops_decoder_when_host_disconnects() {
    let temp = TempDir::new().expect("temp dir");
    let harness = setup_real_host(temp.path().join("downloads"), AccessPolicy::default()).await;
    let host_addr = harness.host_ep.local_peer_address().expect("host addr");

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "reg-host".to_owned(),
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
            client_name: "viewer-drop-test".to_owned(),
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
        .expect("connect viewer");
    assert_eq!(snap.phase, SessionPhase::Streaming);
    assert!(viewer.is_decoder_running().await);

    let active = harness.host_orch.active_sessions();
    assert_eq!(active.len(), 1);
    harness
        .host_orch
        .disconnect_session(
            active[0].session_id,
            "host kicked viewer",
            ShutdownDeadline::from_timeout(Duration::from_secs(3)),
        )
        .await
        .expect("host disconnect session");

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = viewer.snapshot();
        let dec_running = viewer.is_decoder_running().await;
        if snap.phase == SessionPhase::Failed
            && snap.last_error.is_some()
            && !dec_running
            && viewer.active_transport().is_none()
        {
            break;
        }
        assert!(
            Instant::now() < wait_deadline,
            "viewer did not transition to Failed or stop decode thread after host disconnect: phase={:?}, err={:?}, dec_running={dec_running}",
            snap.phase,
            snap.last_error
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let releases = harness.shutdown().await;
    assert!(
        releases >= 1,
        "host must release modifiers as fallback after disconnecting a FullControl session"
    );
}

#[tokio::test]
async fn host_capture_access_denied_propagates_failed_phase_and_uac_warning() {
    let temp = TempDir::new().expect("temp dir");
    let host_ep = Arc::new(
        ghostdesk_transport::IrohTransportEndpoint::bind(
            ghostdesk_transport::EndpointConfig::loopback(),
        )
        .await
        .expect("bind host endpoint"),
    );
    let viewer_ep = Arc::new(
        ghostdesk_transport::IrohTransportEndpoint::bind(
            ghostdesk_transport::EndpointConfig::loopback(),
        )
        .await
        .expect("bind viewer endpoint"),
    );
    let host_addr = host_ep.local_peer_address().expect("host addr");

    let host_config = ghostdesk_application::HostSessionConfig {
        host_name: "uac-host".to_owned(),
        host_os: current_device_os(),
        capabilities: h264_software_caps(),
        displays: vec![ghostdesk_application::DisplayDescriptor {
            id: 0,
            name: "Display 1".to_owned(),
            model_name: None,
            width: 1280,
            height: 720,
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
        ghostdesk_application::HostSessionOrchestrator::new(
            AccessPolicy::default(),
            host_config,
            Arc::new(ghostdesk_application::DefaultHostAuthVerifier),
            None,
        )
        .expect("host orch"),
    );
    let pin = host_orch
        .rotate_temporary_pin([9, 8, 7, 6, 5, 4, 3, 2], Utc::now(), 300, false)
        .expect("pin")
        .code()
        .to_owned();

    let dl_dir = temp.path().join("downloads");
    let mut deps = ghostdesk_desktop::host_service::HostRuntimeDeps::production(
        Arc::clone(&host_ep),
        Arc::clone(&host_orch),
        Arc::new(FileTransferService::new()),
        None,
        vec![],
        dl_dir,
    );
    deps.system_control = Arc::new(
        ghostdesk_infrastructure::SystemControlAdapter::with_backend(Arc::new(
            common::RecordingSystemControl::default(),
        )),
    );
    deps.prefer_hardware_encoder = false;
    deps.prefer_vram_zero_copy = false;
    deps.enable_audio_capture = false;
    deps.use_paired_capture_and_input = false;
    deps.capturer_builder = Arc::new(|_, _| {
        Err(ghostdesk_application::AppError::Media(
            "DuplicateOutput failed: Access is denied. (0x80070005)".to_owned(),
        ))
    });
    deps.injector_builder =
        Arc::new(|_| Err(ghostdesk_application::AppError::Media("unused".to_owned())));
    let host_service = ghostdesk_desktop::host_service::HostRuntimeService::start(
        &tokio::runtime::Handle::current(),
        deps,
    );

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "uac-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: host_addr,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: pin.as_bytes().to_vec(),
            capabilities: h264_software_caps(),
            client_name: "viewer-uac-test".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create viewer");

    let _ = viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(8)))
        .await;

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = viewer.snapshot();
        if snap.phase == SessionPhase::Failed
            && snap
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("0x80070005") && e.contains("UAC"))
            && !viewer.uac_warning()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected viewer to enter Failed without leaving UAC banner warning after capturing 0x80070005, got phase={:?}, err={:?}, uac={}",
            snap.phase,
            snap.last_error,
            viewer.uac_warning()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = viewer.disconnect_and_stop("cleanup", sd).await;
    host_service.shutdown(sd).await.expect("host shutdown");
    viewer_ep
        .shutdown(sd.as_instant())
        .await
        .expect("viewer ep");
    host_ep.shutdown(sd.as_instant()).await.expect("host ep");
}

#[test]
fn desktop_runtime_session_registry_and_ui_bridge_settings_validation() {
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build multi-thread runtime");
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path()).expect("layout");

    let desktop_rt = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout,
            true,
        ))
        .expect("start desktop runtime");
    let ui_bridge = desktop_rt.ui_bridge();

    let initial_settings = ui_bridge.settings();
    let mut bad_draft = initial_settings.clone();
    bad_draft.relay_policy = RelayPolicy::Custom(vec!["not-a-valid-url".to_owned()]);
    let save_err = ui_bridge.save_settings(bad_draft, initial_settings.revision);
    assert!(
        save_err.is_err(),
        "invalid custom relay URL must return an error and not be silently saved"
    );
    let disk_settings = tokio_rt
        .block_on(desktop_rt.settings_store.load())
        .expect("reload settings");
    assert_eq!(disk_settings.revision, initial_settings.revision);
    assert_eq!(disk_settings.relay_policy, initial_settings.relay_policy);
    assert_eq!(
        ui_bridge.settings().relay_policy,
        initial_settings.relay_policy
    );

    let peer_harness = tokio_rt.block_on(setup_real_host(
        temp.path().join("peer-dl"),
        AccessPolicy::default(),
    ));
    let peer_addr = peer_harness
        .host_ep
        .local_peer_address()
        .expect("peer addr");
    let peer_ep = peer_harness.host_ep.local_endpoint_id();
    let peer_dev =
        Device::new("peer-host", peer_ep.clone(), DeviceOs::Windows, Utc::now()).expect("device");
    let dev_id = peer_dev.id;
    tokio_rt
        .block_on(desktop_rt.device_repo.save_device(&peer_dev))
        .expect("save device");

    let share_ticket = build_share_ticket(
        peer_addr,
        Some("peer-host".to_owned()),
        Some(DeviceOs::Windows),
    )
    .expect("share ticket");
    let pin = peer_harness.pin.clone();
    let s1 = desktop_rt
        .launch_viewer_session(SessionLaunchRequest {
            device_id: Some(dev_id),
            target_input: share_ticket.clone(),
            credential: Some(pin.clone()),
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            preferred_display_id: Some(0),
        })
        .expect("launch s1");
    let wait_s1 = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = s1.snapshot();
        if snap.phase == SessionPhase::Streaming {
            break;
        }
        assert!(
            snap.phase != SessionPhase::Failed && Instant::now() < wait_s1,
            "waiting for session #1 connection failed or timed out: phase={:?}, err={:?}",
            snap.phase,
            snap.last_error
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        desktop_rt
            .find_viewer_session_by_endpoint(peer_ep.as_str())
            .expect("find s1")
            .session_id(),
        s1.session_id()
    );

    tokio_rt
        .block_on(s1.disconnect_and_stop(
            "close s1",
            ShutdownDeadline::from_timeout(Duration::from_secs(3)),
        ))
        .expect("disconnect s1");
    assert!(
        desktop_rt
            .find_viewer_session_by_endpoint(peer_ep.as_str())
            .is_none(),
        "closed stale session must never be returned by find_viewer_session_by_endpoint"
    );

    let s2 = desktop_rt
        .launch_viewer_session(SessionLaunchRequest {
            device_id: Some(dev_id),
            target_input: share_ticket,
            credential: Some(pin),
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            preferred_display_id: Some(0),
        })
        .expect("launch s2");
    assert_eq!(desktop_rt.viewer_session_count(), 1);
    let wait_s2 = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = s2.snapshot();
        if snap.phase == SessionPhase::Streaming {
            break;
        }
        assert!(
            snap.phase != SessionPhase::Failed && Instant::now() < wait_s2,
            "waiting for session #2 connection failed or timed out: phase={:?}, err={:?}",
            snap.phase,
            snap.last_error
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        desktop_rt
            .find_viewer_session_by_endpoint(peer_ep.as_str())
            .expect("find s2")
            .session_id(),
        s2.session_id()
    );
    ui_bridge
        .send_power_action(dev_id, RemotePowerAction::LockScreen)
        .expect("async send_power_action should succeed without blocking");

    assert!(desktop_rt.remove_viewer_session(s2.session_id()));
    assert_eq!(desktop_rt.viewer_session_count(), 0);
    let _ = tokio_rt.block_on(s2.disconnect_and_stop(
        "close s2",
        ShutdownDeadline::from_timeout(Duration::from_secs(3)),
    ));

    let _ = tokio_rt.block_on(peer_harness.shutdown());
    tokio_rt
        .block_on(desktop_rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))))
        .expect("shutdown desktop runtime");
}

#[test]
fn viewer_frame_recovery_gate_freezes_on_gap_and_recovers_on_idr() {
    use ghostdesk_desktop::viewer_pumps::{FrameRecoveryDecision, ViewerFrameRecoveryGate};

    let mut gate = ViewerFrameRecoveryGate::new();
    let t0 = Instant::now();

    assert_eq!(
        gate.on_incoming_frame(1, true, 2, t0),
        FrameRecoveryDecision {
            submit_to_decoder: true,
            request_idr: false,
        }
    );
    assert_eq!(
        gate.on_incoming_frame(2, false, 2, t0 + Duration::from_millis(16)),
        FrameRecoveryDecision {
            submit_to_decoder: true,
            request_idr: false,
        }
    );
    assert!(!gate.is_awaiting_idr());

    assert_eq!(
        gate.on_incoming_frame(4, false, 2, t0 + Duration::from_millis(50)),
        FrameRecoveryDecision {
            submit_to_decoder: false,
            request_idr: true,
        }
    );
    assert!(gate.is_awaiting_idr());

    assert_eq!(
        gate.on_incoming_frame(5, false, 2, t0 + Duration::from_millis(150)),
        FrameRecoveryDecision {
            submit_to_decoder: false,
            request_idr: false,
        }
    );

    assert_eq!(
        gate.on_incoming_frame(6, false, 2, t0 + Duration::from_millis(320)),
        FrameRecoveryDecision {
            submit_to_decoder: false,
            request_idr: true,
        }
    );

    assert_eq!(
        gate.on_incoming_frame(7, true, 2, t0 + Duration::from_millis(350)),
        FrameRecoveryDecision {
            submit_to_decoder: true,
            request_idr: false,
        }
    );
    assert!(!gate.is_awaiting_idr());
    assert_eq!(
        gate.on_incoming_frame(8, false, 2, t0 + Duration::from_millis(366)),
        FrameRecoveryDecision {
            submit_to_decoder: true,
            request_idr: false,
        }
    );

    assert!(gate.on_submit_dropped(2, t0 + Duration::from_millis(700)));
    assert!(gate.is_awaiting_idr());

    gate.reset_awaiting_idr();
    assert!(gate.is_awaiting_idr());
    let stale_p = gate.on_incoming_frame(9, false, 2, t0 + Duration::from_millis(720));
    assert!(!stale_p.submit_to_decoder);
    let fresh_idr = gate.on_incoming_frame(1, true, 2, t0 + Duration::from_millis(740));
    assert!(fresh_idr.submit_to_decoder);
    assert!(!gate.is_awaiting_idr());
}
