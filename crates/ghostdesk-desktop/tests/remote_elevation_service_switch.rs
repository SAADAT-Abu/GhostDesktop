//! @author kongweiguang

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crossbeam_channel::unbounded;
use ghostdesk_application::{
    AppError, AssistAuthMode, AuthMethod, CodecCapabilities, ControlMessage,
    DefaultHostAuthVerifier, DisplayDescriptor, FileTransferService, HostSessionConfig,
    HostSessionOrchestrator, ReliableInputEvent, ShutdownDeadline, SystemControlKind,
    ViewerConnectRequest,
    ports::{media::InputInjector, transport::TransportEndpoint},
};
use ghostdesk_desktop::{
    acceptance_capturer::AcceptanceDesktopCapturer,
    host_control_os::{
        AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL, AUTO_SWITCH_QUIC_FLUSH_DELAY,
        finalize_elevation_success_with,
    },
    host_service::{HostRuntimeDeps, HostRuntimeService},
    runtime::WindowCommand,
    session_bridge::DesktopSessionBridge,
    shared_peer::current_device_os,
    viewer_pumps::should_auto_reconnect_for_service_takeover,
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{AccessMode, AccessPolicy, SessionPhase, StreamProfile, VideoCodecKind};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use ghostdesk_ui::SessionCommandBridge;
use tempfile::TempDir;

struct NoopInjector;

impl InputInjector for NoopInjector {
    fn inject_reliable(&mut self, _: &ReliableInputEvent) -> Result<(), AppError> {
        Ok(())
    }
    fn inject_mouse_move(&mut self, _: u16, _: u16, _: u16) -> Result<(), AppError> {
        Ok(())
    }
    fn inject_mouse_relative(&mut self, _: i16, _: i16) -> Result<(), AppError> {
        Ok(())
    }
    fn release_all_modifiers(&mut self) -> Result<(), AppError> {
        Ok(())
    }
}

fn h264_caps() -> CodecCapabilities {
    CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264],
        supports_opus_audio: false,
        prefers_constrained_baseline: true,
        ..CodecCapabilities::default()
    }
}

#[tokio::test]
async fn finalize_elevation_success_flushes_ack_before_relaunch_and_skips_in_isolated_mode() {
    assert_eq!(AUTO_SWITCH_QUIC_FLUSH_DELAY, Duration::from_millis(300));
    assert!(should_auto_reconnect_for_service_takeover(Some(
        AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL
    )));
    assert!(should_auto_reconnect_for_service_takeover(Some(
        "The host elevated system service is ready and switching to service hosting to reconnect..."
    )));
    assert!(!should_auto_reconnect_for_service_takeover(Some(
        "The host is already running in elevated system service mode"
    )));
    assert!(!should_auto_reconnect_for_service_takeover(None));

    let events: Arc<Mutex<Vec<(String, Instant)>>> = Arc::new(Mutex::new(Vec::new()));
    let (win_tx, win_rx) = unbounded();
    let flush_delay = Duration::from_millis(60);

    let ev_ack = Arc::clone(&events);
    let ev_relaunch = Arc::clone(&events);
    let relaunched = finalize_elevation_success_with(
        true,
        "Static fallback description".to_owned(),
        flush_delay,
        move |kind, detail| {
            let ev_ack = Arc::clone(&ev_ack);
            async move {
                assert_eq!(kind, SystemControlKind::HostServiceTakeover);
                assert_eq!(detail, AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL);
                ev_ack
                    .lock()
                    .expect("events lock")
                    .push(("ack_sent".to_owned(), Instant::now()));
            }
        },
        move || {
            ev_relaunch
                .lock()
                .expect("events lock")
                .push(("relaunch_called".to_owned(), Instant::now()));
            win_tx.send(WindowCommand::QuitApplication).is_ok()
        },
    )
    .await;

    assert!(relaunched);
    assert!(matches!(
        win_rx.try_recv(),
        Ok(WindowCommand::QuitApplication)
    ));
    let recorded = events.lock().expect("events lock").clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].0, "ack_sent");
    assert_eq!(recorded[1].0, "relaunch_called");
    assert!(
        recorded[1].1.saturating_duration_since(recorded[0].1) >= Duration::from_millis(45),
        "self-restart exit must happen only after sending the ack and yielding to flush QUIC frames"
    );

    let fallback = "Host background system service installed and started".to_owned();
    let skipped = finalize_elevation_success_with(
        false,
        fallback.clone(),
        AUTO_SWITCH_QUIC_FLUSH_DELAY,
        move |kind, detail| {
            let fallback = fallback.clone();
            async move {
                assert_eq!(kind, SystemControlKind::EnableHostService);
                assert_eq!(detail, fallback);
            }
        },
        || panic!("isolated mode must never trigger self-restart"),
    )
    .await;
    assert!(!skipped);

    let failed_kinds: Arc<Mutex<Vec<SystemControlKind>>> = Arc::new(Mutex::new(Vec::new()));
    let fk = Arc::clone(&failed_kinds);
    let failed_relaunch = finalize_elevation_success_with(
        true,
        "Please restart GhostDesk manually".to_owned(),
        Duration::ZERO,
        move |kind, _detail| {
            let fk = Arc::clone(&fk);
            async move {
                fk.lock().expect("fk").push(kind);
            }
        },
        || false,
    )
    .await;
    assert!(!failed_relaunch);
    assert_eq!(
        *failed_kinds.lock().expect("fk"),
        vec![
            SystemControlKind::HostServiceTakeover,
            SystemControlKind::EnableHostService
        ]
    );
}

fn start_loopback_host(
    host_ep: &Arc<IrohTransportEndpoint>,
    temp: &TempDir,
    unattended_secret: &[u8],
    win_tx: Option<crossbeam_channel::Sender<WindowCommand>>,
) -> Arc<HostRuntimeService> {
    let host_config = HostSessionConfig {
        host_name: "elevate-switch-host".to_owned(),
        host_os: current_device_os(),
        capabilities: h264_caps(),
        displays: vec![DisplayDescriptor {
            width: 1920,
            height: 1080,
            ..DisplayDescriptor::default()
        }],
        default_profile: StreamProfile::balanced(),
    };
    let policy = AccessPolicy {
        default_access_mode: AccessMode::FullControl,
        allow_unattended: true,
        ..AccessPolicy::default()
    };
    let orch = Arc::new(
        HostSessionOrchestrator::new(policy, host_config, Arc::new(DefaultHostAuthVerifier), None)
            .expect("host orch"),
    );
    orch.set_unattended_secret(Some(unattended_secret.to_vec()));
    orch.set_assist_auth_mode(AssistAuthMode::Both);

    let mut deps = HostRuntimeDeps::production(
        Arc::clone(host_ep),
        orch,
        Arc::new(FileTransferService::new()),
        None,
        vec![AcceptanceDesktopCapturer::display_info(320, 240)],
        temp.path().join("dl"),
    );
    deps.prefer_hardware_encoder = false;
    deps.prefer_vram_zero_copy = false;
    deps.enable_audio_capture = false;
    deps.use_paired_capture_and_input = false;
    deps.capturer_builder = Arc::new(|_, _| Ok(Box::new(AcceptanceDesktopCapturer::new(320, 240))));
    deps.injector_builder = Arc::new(|_| Ok(Box::new(NoopInjector)));
    let svc = HostRuntimeService::start(&tokio::runtime::Handle::current(), deps);
    if let Some(tx) = win_tx {
        svc.set_window_command_sender(tx);
    }
    svc
}

#[tokio::test]
async fn viewer_automatically_reconnects_when_elevated_host_restarts_into_service_delegation() {
    let temp = TempDir::new().expect("tempdir");
    let secret = b"service-handover-secret-2026";
    let host_seed = [0x42u8; 32];

    let host_ep = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback().with_secret_key(host_seed))
            .await
            .expect("bind host_ep"),
    );
    let viewer_ep = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind viewer_ep"),
    );

    let (win_tx, win_rx) = unbounded();
    let host_svc_embedded = start_loopback_host(&host_ep, &temp, secret, Some(win_tx.clone()));

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "elevate-switch-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: host_ep.local_peer_address().expect("host addr"),
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::UnattendedPassword,
            credential: secret.to_vec(),
            capabilities: h264_caps(),
            client_name: "elevate-viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create viewer");

    let initial_snap = viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(8)))
        .await
        .expect("initial connect");
    assert_eq!(initial_snap.phase, SessionPhase::Streaming);
    let initial_gen = initial_snap.generation;
    let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));

    let pump_ready_deadline = Instant::now() + Duration::from_secs(3);
    while host_svc_embedded.active_session_count().await == 0 {
        assert!(
            Instant::now() < pump_ready_deadline,
            "timed out waiting for host to register active session"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let host_for_ack = Arc::clone(&host_svc_embedded);
    finalize_elevation_success_with(
        true,
        String::new(),
        Duration::from_millis(60),
        move |kind, detail| {
            let host_for_ack = Arc::clone(&host_for_ack);
            async move {
                let sent = host_for_ack
                    .broadcast_control_to_active_sessions(&ControlMessage::SystemControlAck {
                        action: kind,
                        accepted: true,
                        detail: Some(detail),
                    })
                    .await;
                assert_eq!(sent, 1);
            }
        },
        || win_tx.send(WindowCommand::QuitApplication).is_ok(),
    )
    .await;
    assert!(matches!(
        win_rx.try_recv(),
        Ok(WindowCommand::QuitApplication)
    ));

    let ack_deadline = Instant::now() + Duration::from_secs(3);
    let received_ack = loop {
        if let Some(ack) = bridge
            .poll_system_control_acks()
            .into_iter()
            .find(|a| a.action == SystemControlKind::HostServiceTakeover)
        {
            break ack;
        }
        assert!(
            Instant::now() < ack_deadline,
            "timed out waiting for elevation takeover ack"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(received_ack.accepted);
    assert_eq!(
        received_ack.detail.as_deref(),
        Some(AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL)
    );

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = host_svc_embedded
        .disconnect_all_incoming_sessions("Switching to elevated system service hosting")
        .await;
    host_svc_embedded.shutdown(sd).await.expect("stop embedded");

    let host_svc_service = start_loopback_host(&host_ep, &temp, secret, None);

    let reconnect_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = viewer.snapshot();
        assert_ne!(
            snap.phase,
            SessionPhase::Failed,
            "fullscreen failure state must not flash during service takeover auto-reconnect: {snap:?}"
        );
        if snap.phase == SessionPhase::Streaming && snap.generation != initial_gen {
            break;
        }
        assert!(
            Instant::now() < reconnect_deadline,
            "viewer failed to auto-reconnect and resume streaming after host switched to service hosting; snapshot: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let teardown_sd = ShutdownDeadline::from_timeout(Duration::from_secs(4));
    let _ = viewer.disconnect_and_stop("test done", teardown_sd).await;
    host_svc_service
        .shutdown(teardown_sd)
        .await
        .expect("stop service host");
    viewer_ep
        .shutdown(teardown_sd.as_instant())
        .await
        .expect("stop viewer_ep");
    host_ep
        .shutdown(teardown_sd.as_instant())
        .await
        .expect("stop host_ep");
}
