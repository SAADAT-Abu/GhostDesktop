//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use chrono::Utc;
use ghostdesk_application::{
    AppError, AuthMethod, ClipboardPayload, ControlMessage, DefaultHostAuthVerifier,
    DisplayDescriptor, FileTransferService, HostSessionConfig, HostSessionOrchestrator, KeyState,
    ModifierFlags, ReliableInputEvent, ShutdownDeadline, ViewerConnectRequest,
    ports::{
        media::{
            CaptureOutcome, CapturedFrame, DisplayInfo, InputInjector, PixelFormat, ScreenCapturer,
        },
        system::ClipboardPort,
        transport::TransportEndpoint,
    },
};
use ghostdesk_desktop::{
    host_service::{HostRuntimeDeps, HostRuntimeService},
    session_bridge::DesktopSessionBridge,
    shared_peer::{current_device_os, now_unix_us},
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{AccessMode, AccessPolicy, SessionPhase, StreamProfile, VideoCodecKind};
use ghostdesk_infrastructure::{
    ClipboardBackend, InfraError, MemoryClipboardBackend, SystemClipboardPort,
    SystemControlAdapter, SystemControlBackend,
};
use ghostdesk_protocol::CodecCapabilities;
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use ghostdesk_ui::SessionCommandBridge;
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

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
        Ok(Vec::new())
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        let stride = TEST_WIDTH * 4;
        let mut data = vec![0u8; (stride * TEST_HEIGHT) as usize];
        let value = ((self.frame_index * 13) & 0xFF) as u8;
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk[0] = value;
            chunk[1] = 255u8.wrapping_sub(value);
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
            capture_timestamp_us: now_unix_us(),
            dirty_rects: Vec::new(),
            data,
            cursor: None,
        }))
    }
}

fn h264_software_caps() -> CodecCapabilities {
    CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264],
        supports_yuv444: false,
        supports_hdr10: false,
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
        supports_virtual_display: false,
        supports_opus_audio: false,
        prefers_constrained_baseline: true,
        ..CodecCapabilities::default()
    }
}

#[derive(Default)]
struct RecordingSystemControl;

impl SystemControlBackend for RecordingSystemControl {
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

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), InfraError> {
        Ok(())
    }
}

struct OrderedSlowClipboard {
    log: Arc<Mutex<Vec<&'static str>>>,
    delay: Duration,
}

#[async_trait]
impl ClipboardPort for OrderedSlowClipboard {
    async fn read(&self) -> Result<Option<ClipboardPayload>, AppError> {
        Ok(None)
    }

    async fn write(&self, _payload: &ClipboardPayload) -> Result<(), AppError> {
        tokio::time::sleep(self.delay).await;
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push("clipboard_write");
        Ok(())
    }
}

struct OrderedInjector {
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl InputInjector for OrderedInjector {
    fn inject_reliable(&mut self, event: &ReliableInputEvent) -> Result<(), AppError> {
        if matches!(event, ReliableInputEvent::Key { .. }) {
            self.log
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push("input_key");
        }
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

    fn update_displays(&mut self, _displays: Vec<DisplayInfo>) {}
}

struct DelayedReadBackend {
    seq: AtomicU64,
    delay_ms: Mutex<u64>,
    slot: Mutex<Option<ClipboardPayload>>,
}

impl DelayedReadBackend {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(1),
            delay_ms: Mutex::new(0),
            slot: Mutex::new(None),
        }
    }

    fn simulate_local_copy(&self, payload: ClipboardPayload, delay_ms: u64) {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload);
        *self.delay_ms.lock().unwrap_or_else(|p| p.into_inner()) = delay_ms;
        self.seq.fetch_add(1, Ordering::SeqCst);
    }

    fn set_delay_ms(&self, delay_ms: u64) {
        *self.delay_ms.lock().unwrap_or_else(|p| p.into_inner()) = delay_ms;
    }
}

impl ClipboardBackend for DelayedReadBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        let delay = *self.delay_ms.lock().unwrap_or_else(|p| p.into_inner());
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        Ok(self.slot.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(self.seq.load(Ordering::SeqCst))
    }
}

struct ClipboardHarness {
    _temp: TempDir,
    host: Arc<HostRuntimeService>,
    viewer_ep: Arc<IrohTransportEndpoint>,
    host_ep: Arc<IrohTransportEndpoint>,
    viewer: Arc<LiveViewerSession>,
    bridge: Arc<DesktopSessionBridge>,
}

impl ClipboardHarness {
    async fn connect(
        host_clip: Arc<dyn ClipboardPort>,
        viewer_clip: Arc<dyn ClipboardPort>,
        viewer_sys_clip: Option<Arc<SystemClipboardPort>>,
        injector_builder: ghostdesk_desktop::host_service::InjectorBuilder,
    ) -> Result<Self, Box<dyn Error>> {
        let temp = TempDir::new()?;
        let host_ep = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
        let viewer_ep = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
        let host_addr = host_ep.local_peer_address()?;
        let host_config = HostSessionConfig {
            host_name: "clip-reg-host".to_owned(),
            host_os: current_device_os(),
            capabilities: h264_software_caps(),
            displays: vec![DisplayDescriptor {
                id: 0,
                name: "Clipboard Display".to_owned(),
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
        let orchestrator = Arc::new(HostSessionOrchestrator::new(
            AccessPolicy::default(),
            host_config,
            Arc::new(DefaultHostAuthVerifier),
            None,
        )?);
        let pin = orchestrator
            .rotate_temporary_pin([7, 3, 1, 9, 5, 2, 8, 6], Utc::now(), 300, false)?
            .code()
            .to_owned();
        let downloads = temp.path().join("downloads");
        let downloads_for_resolver = downloads.clone();
        let deps = HostRuntimeDeps {
            endpoint: Arc::clone(&host_ep),
            orchestrator,
            file_transfer: Arc::new(FileTransferService::new()),
            clipboard: Some(host_clip),
            system_control: Arc::new(SystemControlAdapter::with_backend(Arc::new(
                RecordingSystemControl,
            ))),
            audio_endpoint: None,
            sleep_inhibitor: None,
            terminal_port: None,
            displays: vec![DisplayInfo {
                id: 0,
                name: "Clipboard Display".to_owned(),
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
            download_dir: downloads,
            download_dir_resolver: Arc::new(move || downloads_for_resolver.clone()),
            allow_file_transfer: Arc::new(AtomicBool::new(true)),
            prefer_hardware_encoder: false,
            prefer_vram_zero_copy: false,
            enable_audio_capture: false,
            use_paired_capture_and_input: false,
            capturer_builder: Arc::new(|_, _| Ok(Box::new(PatternCapturer::new()))),
            injector_builder,
            on_sessions_changed: None,
            encoder_override: None,
        };
        let host = HostRuntimeService::start(&tokio::runtime::Handle::current(), deps);
        let viewer = LiveViewerSession::create(ViewerSessionInit {
            device_name: "clip-reg-host".to_owned(),
            runtime: tokio::runtime::Handle::current(),
            endpoint: Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
            request: ViewerConnectRequest {
                target: host_addr,
                device_id: None,
                access_mode: AccessMode::FullControl,
                profile: StreamProfile::balanced(),
                auth_method: AuthMethod::TemporaryPin,
                credential: pin.into_bytes(),
                capabilities: h264_software_caps(),
                client_name: "clip-reg-viewer".to_owned(),
                client_os: current_device_os(),
            },
            file_transfer: Arc::new(FileTransferService::new()),
            clipboard: Some(viewer_clip),
            diagnostics_dir: temp.path().to_path_buf(),
            prefer_hardware_decoder: false,
            enable_audio_playback: false,
        })?;
        if let Some(sys_clip) = viewer_sys_clip {
            viewer.set_system_clipboard(Some(sys_clip));
        }
        let snapshot = viewer
            .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(8)))
            .await?;
        assert_eq!(snapshot.phase, SessionPhase::Streaming);
        let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));
        Ok(Self {
            _temp: temp,
            host,
            viewer_ep,
            host_ep,
            viewer,
            bridge,
        })
    }

    async fn shutdown(self) {
        let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(5));
        let _ = self
            .viewer
            .disconnect_and_stop("clipboard regression test done", deadline)
            .await;
        let _ = self.host.shutdown(deadline).await;
        let _ = self.viewer_ep.shutdown(deadline.as_instant()).await;
        let _ = self.host_ep.shutdown(deadline.as_instant()).await;
    }
}

#[tokio::test]
async fn prepaste_timeout_does_not_poison_polling_so_controller_copy_reaches_host() -> TestResult {
    let host_backend = Arc::new(MemoryClipboardBackend::new());
    let host_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(host_backend.clone()));
    let viewer_backend = Arc::new(DelayedReadBackend::new());
    let viewer_sys = Arc::new(SystemClipboardPort::with_backend(viewer_backend.clone()));
    let harness = ClipboardHarness::connect(
        host_clip,
        Arc::clone(&viewer_sys) as Arc<dyn ClipboardPort>,
        Some(Arc::clone(&viewer_sys)),
        Arc::new(|_| {
            Ok(Box::new(OrderedInjector {
                log: Arc::new(Mutex::new(Vec::new())),
            }))
        }),
    )
    .await?;

    tokio::time::sleep(Duration::from_millis(80)).await;
    let expected = ClipboardPayload::Text("controller-copied-after-prepaste-timeout".to_owned());
    viewer_backend.simulate_local_copy(expected.clone(), 120);
    harness.bridge.pre_paste_clipboard_sync();
    viewer_backend.set_delay_ms(0);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if host_backend.read_raw().ok().flatten() == Some(expected.clone()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "regular polling did not deliver newly copied viewer content to host after pre-paste sync timeout"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    harness.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_to_b_to_a_copy_reaches_host_again() -> TestResult {
    let host_backend = Arc::new(MemoryClipboardBackend::new());
    let host_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(host_backend.clone()));
    let viewer_backend = Arc::new(DelayedReadBackend::new());
    let viewer_sys = Arc::new(SystemClipboardPort::with_backend(viewer_backend.clone()));
    let harness = ClipboardHarness::connect(
        host_clip,
        Arc::clone(&viewer_sys) as Arc<dyn ClipboardPort>,
        Some(Arc::clone(&viewer_sys)),
        Arc::new(|_| {
            Ok(Box::new(OrderedInjector {
                log: Arc::new(Mutex::new(Vec::new())),
            }))
        }),
    )
    .await?;

    let alpha = ClipboardPayload::Text("alpha-original".to_owned());
    let bravo = ClipboardPayload::Text("bravo-from-host".to_owned());

    viewer_backend.simulate_local_copy(alpha.clone(), 0);
    wait_for_payload(&host_backend, &alpha, "initial A did not reach host").await;

    host_backend.simulate_local_copy(Some(bravo.clone()))?;
    host_backend.simulate_change_sequence(1_000);
    wait_for_payload(
        &viewer_backend,
        &bravo,
        "host B was not written to viewer clipboard",
    )
    .await;

    viewer_backend.simulate_local_copy(alpha.clone(), 0);
    wait_for_payload(
        &host_backend,
        &alpha,
        "second A in A -> B -> A did not reach host",
    )
    .await;

    harness.shutdown().await;
    Ok(())
}

async fn wait_for_payload(
    backend: &Arc<impl ClipboardBackend + 'static>,
    expected: &ClipboardPayload,
    message: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if backend.read_raw().ok().flatten().as_ref() == Some(expected) {
            return;
        }
        assert!(Instant::now() < deadline, "{message}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn host_waits_for_pending_clipboard_write_before_injecting_paste_key() -> TestResult {
    let order_log = Arc::new(Mutex::new(Vec::new()));
    let host_clip: Arc<dyn ClipboardPort> = Arc::new(OrderedSlowClipboard {
        log: Arc::clone(&order_log),
        delay: Duration::from_millis(80),
    });
    let log_for_injector = Arc::clone(&order_log);
    let harness = ClipboardHarness::connect(
        host_clip,
        Arc::new(SystemClipboardPort::with_backend(Arc::new(
            MemoryClipboardBackend::new(),
        ))) as Arc<dyn ClipboardPort>,
        None,
        Arc::new(move |_| {
            Ok(Box::new(OrderedInjector {
                log: Arc::clone(&log_for_injector),
            }))
        }),
    )
    .await?;

    let transport = harness.viewer.active_transport().expect("active transport");
    transport
        .send_control(&ControlMessage::ClipboardUpdate(ClipboardPayload::Text(
            "paste-must-see-this".to_owned(),
        )))
        .await?;
    transport
        .send_control(&ControlMessage::InputReliable(ReliableInputEvent::Key {
            scancode: 0x2f,
            hid_usage: Some(0x19),
            state: KeyState::Pressed,
            modifiers: ModifierFlags(ModifierFlags::CTRL),
        }))
        .await?;

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if order_log.lock().unwrap_or_else(|p| p.into_inner()).len() >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "host did not complete clipboard write and paste key injection"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let order = order_log.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(
        order,
        vec!["clipboard_write", "input_key"],
        "host must flush clipboard write before injecting paste key"
    );
    harness.shutdown().await;
    Ok(())
}
