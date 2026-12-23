//! @author kongweiguang

use std::{
    error::Error,
    sync::{Arc, Barrier, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

use chrono::Utc;
use ghostdesk_application::{
    AppError, AuthMethod, DefaultHostAuthVerifier, DisplayDescriptor, FileTransferService,
    HostSessionConfig, HostSessionOrchestrator, ReliableInputEvent, ShutdownDeadline,
    SystemControlKind, ViewerConnectRequest,
    ports::{
        media::{
            CaptureOutcome, CapturedFrame, DisplayInfo, InputInjector, PixelFormat, ScreenCapturer,
        },
        transport::TransportEndpoint,
    },
};
use ghostdesk_desktop::{
    host_service::{HostRuntimeDeps, HostRuntimeService},
    session_bridge::DesktopSessionBridge,
    shared_peer::current_device_os,
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{AccessMode, AccessPolicy, DeviceOs, PrivacyScreenMode, StreamProfile};
use ghostdesk_infrastructure::{InfraError, SystemControlAdapter, SystemControlBackend};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use ghostdesk_ui::{BannerTone, SessionCommandBridge, SystemControlAck};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

static PRIVACY_GLOBAL_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const TEST_WIDTH: u32 = 640;
const TEST_HEIGHT: u32 = 360;

struct PatternCapturer {
    frame_index: u32,
}

impl PatternCapturer {
    fn new() -> Self {
        Self { frame_index: 0 }
    }
}

impl ScreenCapturer for PatternCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Privacy Display".to_owned(),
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
        }])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        let stride = TEST_WIDTH * 4;
        let mut data = vec![0u8; (stride * TEST_HEIGHT) as usize];
        let val = ((self.frame_index * 13) & 0xFF) as u8;
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk[0] = val;
            chunk[1] = 255u8.wrapping_sub(val);
            chunk[2] = 64;
            chunk[3] = 255;
        }
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: 0,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            stride,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: 0,
            dirty_rects: Vec::new(),
            data,
            cursor: None,
        }))
    }
}

struct CountingInjector;

impl InputInjector for CountingInjector {
    fn inject_reliable(&mut self, _event: &ReliableInputEvent) -> Result<(), AppError> {
        Ok(())
    }

    fn inject_mouse_move(
        &mut self,
        _display_id: u16,
        _x_norm: u16,
        _y_norm: u16,
    ) -> Result<(), AppError> {
        Ok(())
    }

    fn inject_mouse_relative(&mut self, _dx: i16, _dy: i16) -> Result<(), AppError> {
        Ok(())
    }

    fn release_all_modifiers(&mut self) -> Result<(), AppError> {
        Ok(())
    }
}

fn h264_software_caps() -> ghostdesk_protocol::CodecCapabilities {
    ghostdesk_protocol::CodecCapabilities {
        supported_codecs: vec![ghostdesk_domain::VideoCodecKind::H264],
        supports_yuv444: false,
        supports_hdr10: false,
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
        supports_virtual_display: false,
        supports_opus_audio: false,
        prefers_constrained_baseline: true,
        ..ghostdesk_protocol::CodecCapabilities::default()
    }
}

#[derive(Default)]
struct ModeRecordingBackend {
    modes: Mutex<Vec<PrivacyScreenMode>>,
}

impl ModeRecordingBackend {
    fn snapshot(&self) -> Vec<PrivacyScreenMode> {
        self.modes.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl SystemControlBackend for ModeRecordingBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn sign_out(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn restart(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn shutdown(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn set_remote_input_locked(&self, _locked: bool) -> Result<(), InfraError> {
        Ok(())
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        self.set_privacy_mode(if enabled {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        })
    }

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), InfraError> {
        self.modes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(mode);
        Ok(())
    }
}

struct ModeHostHarness {
    host_ep: Arc<IrohTransportEndpoint>,
    viewer_ep: Arc<IrohTransportEndpoint>,
    host_service: Arc<HostRuntimeService>,
    pin: String,
    backend: Arc<ModeRecordingBackend>,
}

impl ModeHostHarness {
    async fn start(download_dir: std::path::PathBuf) -> TestResult<Self> {
        let host_ep = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
        let viewer_ep = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
        let host_config = HostSessionConfig {
            host_name: "privacy-roundtrip-host".to_owned(),
            host_os: current_device_os(),
            capabilities: h264_software_caps(),
            displays: vec![DisplayDescriptor {
                id: 0,
                name: "Privacy Display".to_owned(),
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
            .expect("host orchestrator"),
        );
        let pin = host_orch
            .rotate_temporary_pin([9, 8, 7, 6, 5, 4, 3, 2], Utc::now(), 300, false)
            .expect("rotate pin")
            .code()
            .to_owned();
        let backend = Arc::new(ModeRecordingBackend::default());
        let dl_for_resolver = download_dir.clone();
        let deps = HostRuntimeDeps {
            endpoint: Arc::clone(&host_ep),
            orchestrator: Arc::clone(&host_orch),
            file_transfer: Arc::new(FileTransferService::new()),
            clipboard: None,
            system_control: Arc::new(SystemControlAdapter::with_backend(backend.clone())),
            audio_endpoint: None,
            sleep_inhibitor: None,
            terminal_port: None,
            displays: vec![DisplayInfo {
                id: 0,
                name: "Privacy Display".to_owned(),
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
            download_dir,
            download_dir_resolver: Arc::new(move || dl_for_resolver.clone()),
            allow_file_transfer: Arc::new(AtomicBool::new(true)),
            prefer_hardware_encoder: false,
            prefer_vram_zero_copy: false,
            enable_audio_capture: false,
            use_paired_capture_and_input: false,
            capturer_builder: Arc::new(|_, _| Ok(Box::new(PatternCapturer::new()))),
            injector_builder: Arc::new(|_| Ok(Box::new(CountingInjector))),
            on_sessions_changed: None,
            encoder_override: None,
        };
        let host_service = HostRuntimeService::start(&tokio::runtime::Handle::current(), deps);
        Ok(Self {
            host_ep,
            viewer_ep,
            host_service,
            pin,
            backend,
        })
    }

    async fn shutdown(self) {
        let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
        let _ = self.host_service.shutdown(sd).await;
        let _ = self.viewer_ep.shutdown(sd.as_instant()).await;
        let _ = self.host_ep.shutdown(sd.as_instant()).await;
    }
}

async fn connect_viewer(
    harness: &ModeHostHarness,
) -> Result<Arc<LiveViewerSession>, Box<dyn Error>> {
    let temp_dir = std::env::temp_dir();
    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "privacy-roundtrip-viewer".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&harness.viewer_ep) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: harness.host_ep.local_peer_address()?,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: harness.pin.as_bytes().to_vec(),
            capabilities: h264_software_caps(),
            client_name: "privacy-viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp_dir,
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })?;
    viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(10)))
        .await?;
    Ok(viewer)
}

fn poll_like_window_pump_and_render(bridge: &DesktopSessionBridge) -> Vec<SystemControlAck> {
    let pump_acks = bridge.poll_system_control_acks();
    let render_acks = bridge.poll_system_control_acks();
    assert!(
        render_acks.is_empty(),
        "window pump and render polling share the same bridge cursor and must not duplicate ACKs in the same round: {render_acks:?}"
    );
    pump_acks
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn privacy_screen_ack_roundtrip_keeps_enabled_then_sends_off_before_disconnect() -> TestResult
{
    let _serial = PRIVACY_GLOBAL_TEST_LOCK.lock().await;
    let temp = TempDir::new()?;
    let harness = ModeHostHarness::start(temp.path().join("downloads")).await?;
    let viewer = connect_viewer(&harness).await?;
    let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));
    let shared = bridge
        .shared_control_ack_tracker()
        .expect("desktop bridge must expose session-level shared security state machine");

    {
        let mut tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tracker.begin_privacy_mode(PrivacyScreenMode::BlackoutCurtain);
    }
    bridge.set_privacy_mode(PrivacyScreenMode::BlackoutCurtain)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut on_feedback = 0usize;
    while Instant::now() < deadline {
        for outcome in bridge.poll_security_control_feedback() {
            assert_eq!(outcome.tone, BannerTone::Success);
            on_feedback += 1;
        }
        let done = {
            let tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
            tracker.privacy_mode == PrivacyScreenMode::BlackoutCurtain
                && tracker.pending_privacy_screen.is_none()
        };
        if done && on_feedback > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        on_feedback, 1,
        "session-level security feedback must be consumed exactly once"
    );
    assert!(
        poll_like_window_pump_and_render(&bridge).is_empty(),
        "legacy security ack must not leak into window shared queue"
    );
    {
        let tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        assert!(tracker.privacy_screen_enabled);
        assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    }

    let duplicate_outcome =
        shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .apply_ack(&SystemControlAck {
                action: SystemControlKind::PrivacyScreen,
                accepted: true,
                detail: None,
            });
    assert!(duplicate_outcome.message.is_empty());
    {
        let tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        assert!(tracker.privacy_screen_enabled);
        assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    }

    {
        let mut tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tracker.begin_privacy_mode(PrivacyScreenMode::Off);
    }
    bridge.set_privacy_mode(PrivacyScreenMode::Off)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut off_feedback = 0usize;
    while Instant::now() < deadline {
        for outcome in bridge.poll_security_control_feedback() {
            assert_eq!(outcome.tone, BannerTone::Success);
            off_feedback += 1;
        }
        let done = {
            let tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
            tracker.privacy_mode == PrivacyScreenMode::Off
                && tracker.pending_privacy_screen.is_none()
        };
        if done && off_feedback > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        off_feedback, 1,
        "authoritative OFF feedback must be consumed exactly once"
    );
    {
        let tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        assert!(!tracker.privacy_screen_enabled);
        assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let modes = harness.backend.snapshot();
        if modes.len() >= 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let modes = harness.backend.snapshot();
    assert_eq!(
        modes,
        vec![PrivacyScreenMode::BlackoutCurtain, PrivacyScreenMode::Off],
        "host must receive exactly one enable and one disable before disconnect"
    );

    tokio::task::yield_now().await;
    assert_eq!(
        harness.backend.snapshot(),
        vec![PrivacyScreenMode::BlackoutCurtain, PrivacyScreenMode::Off]
    );

    let _ = viewer
        .disconnect_and_stop(
            "privacy roundtrip done",
            ShutdownDeadline::from_timeout(Duration::from_secs(3)),
        )
        .await;
    harness.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracked_requests_report_actual_state_and_share_session_tracker_across_windows()
-> TestResult {
    let _serial = PRIVACY_GLOBAL_TEST_LOCK.lock().await;
    let temp = TempDir::new()?;
    let harness = ModeHostHarness::start(temp.path().join("downloads")).await?;
    let viewer = connect_viewer(&harness).await?;
    let bridge_main = DesktopSessionBridge::new(Arc::clone(&viewer));
    let bridge_secondary = DesktopSessionBridge::new(Arc::clone(&viewer));
    let shared_main = bridge_main
        .shared_control_ack_tracker()
        .expect("desktop bridge must expose session-level shared security state machine");
    let shared_secondary = bridge_secondary
        .shared_control_ack_tracker()
        .expect("secondary display bridge must share the same security state machine");
    assert!(
        Arc::ptr_eq(&shared_main, &shared_secondary),
        "multiple windows detached from the same LiveViewerSession must share the same authoritative security state"
    );

    let cap_deadline = Instant::now() + Duration::from_secs(3);
    while !bridge_main.supports_tracked_system_control() {
        assert!(
            Instant::now() < cap_deadline,
            "host handshake must advertise FEAT_SYSTEM_CONTROL_TRACKED_ACK"
        );
        tokio::task::yield_now().await;
    }

    let privacy_seq = {
        let mut tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        tracker.set_tracked_protocol(true);
        let _ = tracker.begin_privacy_mode(PrivacyScreenMode::MonitorPowerOff);
        tracker
            .pending_privacy_request_seq()
            .expect("privacy request must allocate a sequence number")
    };
    bridge_main.set_privacy_mode_request(PrivacyScreenMode::MonitorPowerOff, Some(privacy_seq))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut privacy_feedback = 0usize;
    while Instant::now() < deadline {
        for outcome in bridge_main.poll_security_control_feedback() {
            assert_eq!(outcome.tone, BannerTone::Success);
            privacy_feedback += 1;
        }
        let done = {
            let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
            tracker.privacy_mode == PrivacyScreenMode::MonitorPowerOff
                && tracker.pending_privacy_screen.is_none()
                && !tracker.privacy_recovery_pending
                && !tracker.remote_input_locked
        };
        if done && privacy_feedback > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        privacy_feedback, 1,
        "tracked privacy ack must be consumed by session exactly once"
    );
    {
        let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(tracker.privacy_mode, PrivacyScreenMode::MonitorPowerOff);
        assert!(tracker.pending_privacy_screen.is_none());
        assert!(!tracker.privacy_recovery_pending);
        assert!(!tracker.remote_input_locked);
    }
    assert!(
        bridge_main.poll_tracked_system_control_acks().is_empty()
            && bridge_main.poll_system_control_acks().is_empty(),
        "authoritative tracked security ack must not enter multi-window cursor queue for duplicate submission"
    );
    let secondary_outcomes = bridge_secondary.poll_security_control_feedback();
    assert_eq!(secondary_outcomes.len(), 1);
    assert_eq!(secondary_outcomes[0].tone, BannerTone::Success);
    assert!(bridge_secondary.poll_security_control_feedback().is_empty());

    let lock_seq = {
        let mut tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tracker.begin_lock_remote_input(true);
        tracker
            .pending_input_lock_request_seq()
            .expect("lock request must allocate a sequence number")
    };
    bridge_main.set_lock_remote_input_request(true, Some(lock_seq))?;
    let lock_deadline = Instant::now() + Duration::from_secs(5);
    let mut lock_feedback = 0usize;
    while Instant::now() < lock_deadline {
        for outcome in bridge_main.poll_security_control_feedback() {
            assert_eq!(outcome.tone, BannerTone::Success);
            lock_feedback += 1;
        }
        let done = {
            let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
            tracker.remote_input_locked
                && tracker.pending_remote_input_lock.is_none()
                && !tracker.input_lock_recovery_pending
        };
        if done && lock_feedback > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        lock_feedback, 1,
        "tracked input-lock ack must be consumed by session exactly once"
    );
    {
        let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            tracker.remote_input_locked,
            "must commit the actual input-lock state held by the ledger"
        );
        assert!(tracker.pending_remote_input_lock.is_none());
        assert!(!tracker.input_lock_recovery_pending);
    }
    assert_eq!(
        harness.backend.snapshot(),
        vec![PrivacyScreenMode::MonitorPowerOff]
    );

    let off_seq = {
        let mut tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tracker.begin_privacy_mode(PrivacyScreenMode::Off);
        tracker
            .pending_privacy_request_seq()
            .expect("Off request must allocate a sequence number")
    };
    bridge_main.set_privacy_mode_request(PrivacyScreenMode::Off, Some(off_seq))?;
    let off_deadline = Instant::now() + Duration::from_secs(5);
    let mut off_feedback = 0usize;
    while Instant::now() < off_deadline {
        for outcome in bridge_main.poll_security_control_feedback() {
            assert_eq!(outcome.tone, BannerTone::Success);
            off_feedback += 1;
        }
        let done = {
            let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
            tracker.privacy_mode == PrivacyScreenMode::Off
                && tracker.pending_privacy_screen.is_none()
        };
        if done && off_feedback > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(off_feedback, 1);
    {
        let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
        assert!(tracker.pending_privacy_screen.is_none());
    }

    let fail_seq = {
        let mut tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tracker.begin_privacy_mode(PrivacyScreenMode::BlackoutCurtain);
        tracker
            .pending_privacy_request_seq()
            .expect("failure-path request must allocate a sequence number")
    };
    viewer.push_local_tracked_send_failure(
        SystemControlKind::PrivacyScreen,
        fail_seq,
        "simulated command send failure",
    );
    let fail_outcomes = bridge_main.poll_security_control_feedback();
    assert!(
        fail_outcomes
            .iter()
            .any(|o| o.tone == BannerTone::Error
                && o.message.contains("simulated command send failure")),
        "send failure must immediately produce readable error feedback"
    );
    {
        let tracker = shared_main.lock().unwrap_or_else(|p| p.into_inner());
        assert!(tracker.pending_privacy_screen.is_none());
        assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    }
    let _ = viewer
        .disconnect_and_stop(
            "tracked privacy roundtrip done",
            ShutdownDeadline::from_timeout(Duration::from_secs(3)),
        )
        .await;
    harness.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_ack_producers_publish_contiguous_sequences_without_skips() -> TestResult {
    const PRODUCERS: usize = 4;
    const PER_PRODUCER: usize = 12;
    const TOTAL: usize = PRODUCERS * PER_PRODUCER;

    let endpoint = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "ack-seq-viewer".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&endpoint) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: endpoint.local_peer_address()?,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: b"unused".to_vec(),
            capabilities: h264_software_caps(),
            client_name: "ack-seq".to_owned(),
            client_os: DeviceOs::Windows,
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: std::env::temp_dir(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })?;
    let barrier = Arc::new(Barrier::new(PRODUCERS + 1));
    let mut producers = Vec::new();
    for producer in 0..PRODUCERS {
        let session = Arc::clone(&viewer);
        let barrier = Arc::clone(&barrier);
        producers.push(std::thread::spawn(move || {
            barrier.wait();
            for index in 0..PER_PRODUCER {
                session.push_system_control_ack(SystemControlAck {
                    action: SystemControlKind::MuteHostAudio,
                    accepted: true,
                    detail: Some(format!("{producer}-{index}")),
                });
            }
        }));
    }
    let reader_session = Arc::clone(&viewer);
    let reader_barrier = Arc::clone(&barrier);
    let reader = std::thread::spawn(move || {
        reader_barrier.wait();
        let mut cursor = 0u64;
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while seen.len() < TOTAL {
            let latest = reader_session.latest_system_control_ack_seq();
            if latest > cursor {
                let (newest, acks) = reader_session.system_control_acks_since(cursor);
                if newest > cursor {
                    let expected = (newest - cursor) as usize;
                    assert_eq!(
                        acks.len(),
                        expected,
                        "observed latest seq {newest} but queue is missing acks (cursor {cursor}, received {})",
                        acks.len()
                    );
                    for ack in acks {
                        seen.push(ack.detail.unwrap_or_default());
                    }
                    cursor = newest;
                }
            }
            assert!(
                Instant::now() < deadline,
                "concurrent ACK read timed out: observed {}/{TOTAL}",
                seen.len()
            );
            std::thread::yield_now();
        }
        (cursor, seen)
    });
    for producer in producers {
        producer.join().expect("producer thread");
    }
    let (cursor, seen) = reader.join().expect("reader thread");
    assert_eq!(cursor, TOTAL as u64);
    assert_eq!(seen.len(), TOTAL);
    let mut unique = seen;
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        TOTAL,
        "all concurrent acks must be complete and unique"
    );
    let (newest, remaining) = viewer.system_control_acks_since(cursor);
    assert_eq!(newest, cursor);
    assert!(remaining.is_empty());
    assert_eq!(viewer.latest_system_control_ack_seq(), TOTAL as u64);
    let _ = endpoint
        .shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(2)).as_instant())
        .await;
    Ok(())
}
