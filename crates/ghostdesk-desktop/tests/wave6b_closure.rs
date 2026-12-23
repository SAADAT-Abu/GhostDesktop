//! @author kongweiguang

mod common;

use std::{
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

use chrono::Utc;
use ghostdesk_application::{
    AuthMethod, DefaultHostAuthVerifier, DisplayDescriptor, FileTransferService, HostSessionConfig,
    HostSessionOrchestrator, ShutdownDeadline, ViewerConnectRequest,
    ports::{
        media::DisplayInfo,
        system::{ClipboardPayload, ClipboardPort},
        transport::TransportEndpoint,
    },
};
use ghostdesk_desktop::{
    desktop_prefs::DesktopPrefsManager,
    host_service::{HostRuntimeDeps, HostRuntimeService},
    session_bridge::DesktopSessionBridge,
    shared_peer::current_device_os,
    transfer_manager::TransferManager,
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{
    AccessMode, AccessPolicy, ChromaSubsampling, ColorDepth, SessionPhase, StreamProfile,
    TransferState,
};
use ghostdesk_infrastructure::{
    ClipboardBackend, MemoryClipboardBackend, SystemClipboardPort, SystemControlAdapter,
};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use ghostdesk_ui::{AssistAuthMode, SessionCommandBridge, UiExtraPreferences};
use tempfile::TempDir;

use crate::common::{
    CountingInjector, PatternCapturer, RecordingSystemControl, TEST_HEIGHT, TEST_WIDTH,
    h264_software_caps, setup_real_host,
};

#[tokio::test]
async fn disconnect_with_auto_lock_orders_lock_before_guard_release_and_honest_audio_controls() {
    let temp = TempDir::new().expect("temp");
    let harness = setup_real_host(temp.path().join("downloads"), AccessPolicy::default()).await;
    let host_addr = harness.host_ep.local_peer_address().expect("host addr");

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "lock-host".to_owned(),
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
            client_name: "lock-viewer".to_owned(),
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
        .expect("connect");
    assert_eq!(snap.phase, SessionPhase::Streaming);

    let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));
    assert!(
        bridge.set_mic_passthrough(true).is_err(),
        "must not fabricate virtual microphone success when paired virtual sound card is missing"
    );
    assert!(
        bridge.set_voice_intercom(true).is_err(),
        "must not fabricate voice intercom success when speaker intercom capability is missing"
    );
    bridge.set_host_muted(true).expect("mute host playback");
    assert!(viewer.is_host_muted());

    bridge.set_lock_remote_input(true).expect("lock input");
    bridge.set_privacy_screen(true).expect("privacy on");
    let pre_deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let evs = harness
            .system_control_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if evs.iter().any(|e| e == "input_locked:true")
            && evs.iter().any(|e| e == "privacy_screen:true")
        {
            break;
        }
        assert!(
            Instant::now() < pre_deadline,
            "host did not receive input-lock/privacy-screen command: {evs:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    bridge
        .disconnect_with_auto_lock(true)
        .expect("disconnect_with_auto_lock");
    let post_deadline = Instant::now() + Duration::from_secs(5);
    let final_events = loop {
        let evs = harness
            .system_control_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let has_lock = evs.iter().any(|e| e == "lock_screen");
        let has_unlock_input = evs.iter().any(|e| e == "input_locked:false");
        let has_unlock_privacy = evs.iter().any(|e| e == "privacy_screen:false");
        if has_lock
            && has_unlock_input
            && has_unlock_privacy
            && harness.host_orch.active_sessions().is_empty()
        {
            break evs;
        }
        assert!(
            Instant::now() < post_deadline,
            "expected lock_screen and automatic input-lock/privacy-screen release on exit, got: {evs:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    let lock_idx = final_events
        .iter()
        .position(|e| e == "lock_screen")
        .expect("lock_screen recorded");
    let release_input_idx = final_events
        .iter()
        .position(|e| e == "input_locked:false")
        .expect("input_locked:false recorded");
    assert!(
        lock_idx < release_input_idx,
        "LockScreen must reach the host before session disconnect triggers Guard cleanup: {final_events:?}"
    );

    let _ = harness.shutdown().await;
}

#[tokio::test]
async fn bidirectional_clipboard_poll_pumps_sync_both_ways_without_echo_loop() {
    let temp = TempDir::new().expect("temp");
    let host_backend = Arc::new(MemoryClipboardBackend::new());
    let viewer_backend = Arc::new(MemoryClipboardBackend::new());
    let host_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(host_backend.clone()));
    let viewer_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(viewer_backend.clone()));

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
    let host_addr = host_ep.local_peer_address().expect("host addr");
    let host_config = HostSessionConfig {
        host_name: "clip-host".to_owned(),
        host_os: current_device_os(),
        capabilities: h264_software_caps(),
        displays: vec![DisplayDescriptor {
            id: 0,
            name: "Clip Display".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 30,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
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
    let pin = host_orch
        .rotate_temporary_pin([3, 1, 4, 1, 5, 9, 2, 6], Utc::now(), 300, false)
        .expect("pin")
        .code()
        .to_owned();

    let dl_dir = temp.path().join("dl");
    let dl_for_resolver = dl_dir.clone();
    let deps = HostRuntimeDeps {
        endpoint: Arc::clone(&host_ep),
        orchestrator: Arc::clone(&host_orch),
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: Some(host_clip),
        system_control: Arc::new(SystemControlAdapter::with_backend(Arc::new(
            RecordingSystemControl::default(),
        ))),
        audio_endpoint: None,
        sleep_inhibitor: None,
        terminal_port: None,
        displays: vec![DisplayInfo {
            id: 0,
            name: "Clip Display".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 30,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }],
        download_dir: dl_dir,
        download_dir_resolver: Arc::new(move || dl_for_resolver.clone()),
        allow_file_transfer: Arc::new(AtomicBool::new(true)),
        prefer_hardware_encoder: false,
        prefer_vram_zero_copy: false,
        enable_audio_capture: false,
        use_paired_capture_and_input: false,
        capturer_builder: Arc::new(|_, _| Ok(Box::new(PatternCapturer::new()))),
        injector_builder: Arc::new(|_| {
            Ok(Box::new(CountingInjector::new(Arc::new(Mutex::new(0)))))
        }),
        on_sessions_changed: None,
        encoder_override: None,
    };
    let host_service = HostRuntimeService::start(&tokio::runtime::Handle::current(), deps);

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "clip-host".to_owned(),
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
            client_name: "clip-viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: Some(viewer_clip),
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("viewer");
    let snap = viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(8)))
        .await
        .expect("connect");
    assert_eq!(snap.phase, SessionPhase::Streaming);

    viewer_backend
        .simulate_local_copy(Some(ClipboardPayload::Text("viewer-to-host-6b".to_owned())))
        .expect("viewer copy");
    let v2h_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if host_backend.read_raw().ok().flatten()
            == Some(ClipboardPayload::Text("viewer-to-host-6b".to_owned()))
        {
            break;
        }
        assert!(
            Instant::now() < v2h_deadline,
            "viewer clipboard did not auto-sync to host"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    host_backend
        .simulate_local_copy(Some(ClipboardPayload::Text("host-to-viewer-6b".to_owned())))
        .expect("host copy");
    let h2v_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if viewer_backend.read_raw().ok().flatten()
            == Some(ClipboardPayload::Text("host-to-viewer-6b".to_owned()))
        {
            break;
        }
        assert!(
            Instant::now() < h2v_deadline,
            "host clipboard did not reverse-sync to viewer"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        viewer_backend.read_raw().ok().flatten(),
        Some(ClipboardPayload::Text("host-to-viewer-6b".to_owned()))
    );
    assert_eq!(
        host_backend.read_raw().ok().flatten(),
        Some(ClipboardPayload::Text("host-to-viewer-6b".to_owned()))
    );

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = viewer.disconnect_and_stop("clip done", sd).await;
    host_service.shutdown(sd).await.expect("host shutdown");
    viewer_ep
        .shutdown(sd.as_instant())
        .await
        .expect("viewer ep");
    host_ep.shutdown(sd.as_instant()).await.expect("host ep");
}

struct PendingConnectEndpoint {
    id: ghostdesk_domain::EndpointIdentity,
}

#[async_trait::async_trait]
impl TransportEndpoint for PendingConnectEndpoint {
    fn local_endpoint_id(&self) -> ghostdesk_domain::EndpointIdentity {
        self.id.clone()
    }

    async fn apply_relay_policy(
        &self,
        _policy: ghostdesk_application::ports::transport::RelayPolicy,
    ) -> Result<(), ghostdesk_application::AppError> {
        Ok(())
    }

    async fn connect(
        &self,
        _target: ghostdesk_application::ports::transport::PeerAddress,
        _deadline: Instant,
    ) -> Result<
        Box<dyn ghostdesk_application::ports::transport::PeerTransport>,
        ghostdesk_application::AppError,
    > {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Err(ghostdesk_application::AppError::Timeout(
            "dial timeout".into(),
        ))
    }

    async fn accept(
        &self,
    ) -> Result<
        Box<dyn ghostdesk_application::ports::transport::PeerTransport>,
        ghostdesk_application::AppError,
    > {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Err(ghostdesk_application::AppError::Cancelled("closed".into()))
    }

    async fn shutdown(&self, _deadline: Instant) -> Result<(), ghostdesk_application::AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn disconnect_cancels_in_flight_connect_immediately_without_waiting_dial_timeout() {
    let temp = TempDir::new().expect("temp");
    let unreachable_id = ghostdesk_domain::EndpointIdentity::parse(
        "5866666666666666666666666666666666666666666666666666666666666666",
    )
    .expect("valid ed25519 endpoint id");
    let viewer_ep: Arc<dyn TransportEndpoint> = Arc::new(PendingConnectEndpoint {
        id: unreachable_id.clone(),
    });
    let target = ghostdesk_application::ports::transport::PeerAddress {
        endpoint_id: unreachable_id,
        relay_url: None,
        direct_addrs: vec!["127.0.0.1:65431".parse().expect("socket addr")],
    };

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "unreachable-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: viewer_ep,
        request: ViewerConnectRequest {
            target,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: b"123456".to_vec(),
            capabilities: h264_software_caps(),
            client_name: "cancel-viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create viewer");

    let v_connect = Arc::clone(&viewer);
    let connect_handle = tokio::spawn(async move {
        v_connect
            .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(30)))
            .await
    });

    let wait_connecting = Instant::now() + Duration::from_secs(2);
    while viewer.snapshot().phase != SessionPhase::ConnectingTransport {
        assert!(
            Instant::now() < wait_connecting,
            "did not enter ConnectingTransport"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let cancel_started = Instant::now();
    let snap = viewer
        .disconnect_and_stop(
            "User pressed Esc to cancel the connection",
            ShutdownDeadline::from_timeout(Duration::from_secs(3)),
        )
        .await
        .expect("disconnect_and_stop");
    let elapsed = cancel_started.elapsed();
    assert!(
        elapsed < Duration::from_millis(200),
        "connection cancellation was blocked on lifecycle_lock for too long: {elapsed:?}"
    );
    assert_eq!(snap.phase, SessionPhase::Closed);
    assert!(connect_handle.await.expect("join").is_err());
}

#[path = "suites/wave6b_profile_and_retry.rs"]
mod wave6b_profile_and_retry;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn voice_intercom_and_virtual_mic_capabilities_are_independent() {
    let temp = TempDir::new().expect("temp");
    let harness = setup_real_host(temp.path().join("downloads"), AccessPolicy::default()).await;
    let mut caps = harness.host_orch.platform_capabilities();
    caps.supports_mic_passthrough = false;
    caps.supports_voice_intercom = true;
    harness.host_orch.set_platform_capabilities(caps);

    let host_addr = harness.host_ep.local_peer_address().expect("host addr");
    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "voice-split-host".to_owned(),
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
            client_name: "voice-split-viewer".to_owned(),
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
        .expect("connect");
    assert_eq!(snap.phase, SessionPhase::Streaming);
    let remote_caps = snap
        .remote_capabilities
        .as_ref()
        .expect("remote capabilities");
    assert!(!remote_caps.supports_mic_passthrough);
    assert!(remote_caps.supports_voice_intercom);

    let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));
    let mic_err = bridge
        .set_mic_passthrough(true)
        .expect_err("virtual microphone must be rejected without a paired virtual sound card");
    assert!(
        mic_err.contains("virtual sound card"),
        "error message should guide user to configure a virtual sound card: {mic_err}"
    );
    bridge
        .set_voice_intercom(true)
        .expect("voice intercom should be allowed when supports_voice_intercom is enabled");
    assert!(viewer.is_voice_intercom_requested());
    bridge.clear_pending_voice_requests();
    assert!(!viewer.is_voice_intercom_requested());
    assert!(!viewer.is_mic_requested());
    bridge
        .set_voice_intercom(false)
        .expect("turning off voice intercom should succeed");

    let mut updated_caps = harness.host_orch.platform_capabilities();
    updated_caps.supports_virtual_display = true;
    updated_caps.supports_mic_passthrough = true;
    updated_caps.supports_system_audio = true;
    harness.host_orch.set_platform_capabilities(updated_caps);
    let sent = harness.host_service.broadcast_host_info().await;
    assert_eq!(
        sent, 1,
        "should successfully broadcast updated HostInfo to the 1 active connected session"
    );

    let broadcast_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(live_caps) = viewer.snapshot().remote_capabilities
            && live_caps.supports_virtual_display
            && live_caps.supports_mic_passthrough
            && live_caps.supports_system_audio
        {
            break;
        }
        assert!(
            Instant::now() < broadcast_deadline,
            "viewer did not receive hot-broadcast HostInfo capability bits without reconnecting"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = viewer
        .disconnect_and_stop(
            "done",
            ShutdownDeadline::from_timeout(Duration::from_secs(3)),
        )
        .await;
    let _ = harness
        .host_service
        .shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(3)))
        .await;
}
