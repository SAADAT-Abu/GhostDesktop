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
    host_net_diag::{
        ClipboardPostReadGate, LegacyClipboardFilesOutcome, PreparedLegacyClipboardFilesOutcome,
        collect_offered_clipboard_files_since, commit_file_offer_sent,
        evaluate_clipboard_slow_read_gate, prepare_offered_clipboard_files_since,
        should_skip_poll_for_same_seq, should_skip_pre_paste_for_offered_files,
    },
    host_service::{HostRuntimeDeps, HostRuntimeService},
    session_bridge::DesktopSessionBridge,
    shared_peer::{current_device_os, now_unix_us},
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{AccessMode, AccessPolicy, SessionPhase, StreamProfile, VideoCodecKind};
use ghostdesk_infrastructure::{
    ClipboardBackend, ClipboardOutboundGuard, FileAccessOperation, FileSessionTrust,
    HostFileAccessGuard, HostFileAccessPolicy, InfraError, MemoryClipboardBackend,
    SystemClipboardPort, SystemControlAdapter, SystemControlBackend,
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

/// Turns a small readable number into a sequence that no real clipboard reaches.
///
/// Design: on macOS some tests here put remote files on the real pasteboard, and the app remembers
/// that change count for the whole process as its own copy. A fresh machine starts counting near
/// zero, so a fake clipboard with small numbers could be taken for that copy and skipped.
const fn fake_seq(number: u64) -> u64 {
    (1 << 40) + number
}

struct DelayedReadBackend {
    seq: AtomicU64,
    delay_ms: Mutex<u64>,
    slot: Mutex<Option<ClipboardPayload>>,
}

impl DelayedReadBackend {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(fake_seq(1)),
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

struct FaultInjectingFilesBackend {
    seq: AtomicU64,
    text_slot: Mutex<Option<ClipboardPayload>>,
    files_slot: Mutex<Vec<std::path::PathBuf>>,
    fail_files_once: AtomicBool,
}

impl FaultInjectingFilesBackend {
    fn new(seq: u64) -> Self {
        Self {
            seq: AtomicU64::new(fake_seq(seq)),
            text_slot: Mutex::new(None),
            files_slot: Mutex::new(Vec::new()),
            fail_files_once: AtomicBool::new(false),
        }
    }

    fn copy_files(&self, seq: u64, files: Vec<std::path::PathBuf>) {
        *self.files_slot.lock().unwrap_or_else(|p| p.into_inner()) = files;
        self.seq.store(fake_seq(seq), Ordering::SeqCst);
    }
}

impl ClipboardBackend for FaultInjectingFilesBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        Ok(self
            .text_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone())
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        *self.text_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(self.seq.load(Ordering::SeqCst))
    }

    fn read_files_raw(&self) -> Result<Vec<std::path::PathBuf>, InfraError> {
        if self.fail_files_once.swap(false, Ordering::AcqRel) {
            return Err(InfraError::Clipboard {
                reason: "simulated busy clipboard".to_owned(),
            });
        }
        Ok(self
            .files_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone())
    }
}

struct LockFreePanicSysBackend {
    seq: Arc<AtomicU64>,
    armed: AtomicBool,
    awaiting_first_seq_on_tick: AtomicBool,
    panicked_once: AtomicBool,
    fell_through_before_recovery: AtomicBool,
    recovered_after_panic: AtomicBool,
}

impl LockFreePanicSysBackend {
    fn new(seq: Arc<AtomicU64>) -> Self {
        Self {
            seq,
            armed: AtomicBool::new(false),
            awaiting_first_seq_on_tick: AtomicBool::new(false),
            panicked_once: AtomicBool::new(false),
            fell_through_before_recovery: AtomicBool::new(false),
            recovered_after_panic: AtomicBool::new(false),
        }
    }

    fn arm_next_blocking_panic(&self) {
        self.awaiting_first_seq_on_tick
            .store(true, Ordering::SeqCst);
        self.armed.store(true, Ordering::SeqCst);
    }
}

impl ClipboardBackend for LockFreePanicSysBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        Ok(None)
    }

    fn write_raw(&self, _payload: &ClipboardPayload) -> Result<(), InfraError> {
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        let cur = self.seq.load(Ordering::SeqCst);
        if self.armed.load(Ordering::SeqCst) {
            if self
                .awaiting_first_seq_on_tick
                .swap(false, Ordering::SeqCst)
            {
                return Some(cur);
            }
            if self.armed.swap(false, Ordering::SeqCst) {
                self.panicked_once.store(true, Ordering::SeqCst);
                panic!("simulated panic in the clipboard file task, to test the JoinError branch");
            }
        }
        Some(cur)
    }

    fn read_files_raw(&self) -> Result<Vec<std::path::PathBuf>, InfraError> {
        if self.panicked_once.load(Ordering::SeqCst) {
            self.recovered_after_panic.store(true, Ordering::SeqCst);
        }
        Ok(Vec::new())
    }
}

struct ObservedTextBackend {
    seq: Arc<AtomicU64>,
    text_slot: Mutex<Option<ClipboardPayload>>,
    sys: Arc<LockFreePanicSysBackend>,
}

impl ClipboardBackend for ObservedTextBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        if self.sys.panicked_once.load(Ordering::SeqCst)
            && !self.sys.recovered_after_panic.load(Ordering::SeqCst)
        {
            self.sys
                .fell_through_before_recovery
                .store(true, Ordering::SeqCst);
        }
        Ok(self
            .text_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone())
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        *self.text_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(self.seq.load(Ordering::SeqCst))
    }
}

#[test]
fn legacy_collect_offered_files_since_retries_and_resets_text_dedup() -> TestResult {
    let temp = TempDir::new()?;
    let cfg_root = temp.path().join("cfg");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&cfg_root)?;
    std::fs::create_dir_all(&work)?;
    let shared = work.join("report.txt");
    let vault = cfg_root.join("vault.toml");
    std::fs::write(&shared, b"report")?;
    std::fs::write(&vault, b"secret")?;

    let backend = Arc::new(FaultInjectingFilesBackend::new(10));
    backend.copy_files(10, vec![shared.clone(), vault.clone()]);
    let clipboard = SystemClipboardPort::with_backend(backend.clone());
    let file_guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![cfg_root],
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: false,
    });

    let mut last_files_seq = None;
    let mut last_polled_seq = Some(fake_seq(9));
    let outbound = ClipboardOutboundGuard::new();
    let text_a = blake3::hash(b"T:alpha");
    let mut last_sent = Some((outbound.generation(), text_a));

    backend.fail_files_once.store(true, Ordering::Release);
    let mut candidate = last_files_seq;
    assert_eq!(
        collect_offered_clipboard_files_since(&clipboard, &mut candidate, Some(&file_guard)),
        LegacyClipboardFilesOutcome::RetryLater
    );
    assert_eq!(candidate, None);
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_err()
    );

    let mut attempt1 = last_files_seq;
    match collect_offered_clipboard_files_since(&clipboard, &mut attempt1, Some(&file_guard)) {
        LegacyClipboardFilesOutcome::Offered(files) => {
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].file_name, "report.txt");
        }
        other => panic!("the first read must return Offered, got {other:?}"),
    }
    assert_eq!(attempt1, Some(fake_seq(10)));
    assert_eq!(last_files_seq, None);
    assert!(outbound.is_duplicate(last_sent, text_a));

    let mut attempt2 = last_files_seq;
    match collect_offered_clipboard_files_since(&clipboard, &mut attempt2, Some(&file_guard)) {
        LegacyClipboardFilesOutcome::Offered(files) => {
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].file_name, "report.txt");
        }
        other => panic!(
            "the same sequence number must be readable again after a failed send, got {other:?}"
        ),
    }
    assert!(
        file_guard
            .authorize(&vault, FileAccessOperation::ReadDownload)
            .is_err()
    );

    commit_file_offer_sent(
        &mut last_files_seq,
        &mut last_polled_seq,
        &mut last_sent,
        attempt2,
        Some(fake_seq(10)),
    );
    assert_eq!(last_files_seq, Some(fake_seq(10)));
    assert_eq!(last_polled_seq, Some(fake_seq(10)));
    assert!(last_sent.is_none());
    assert!(!outbound.is_duplicate(last_sent, text_a));

    backend.copy_files(11, vec![vault]);
    let mut filtered_cursor = last_files_seq;
    assert_eq!(
        collect_offered_clipboard_files_since(&clipboard, &mut filtered_cursor, Some(&file_guard)),
        LegacyClipboardFilesOutcome::Empty
    );
    assert_eq!(filtered_cursor, Some(fake_seq(11)));
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_err()
    );
    Ok(())
}

#[test]
fn prepare_commit_whitelist_separation_and_post_read_gate() -> TestResult {
    let temp = TempDir::new()?;
    let old_file = temp.path().join("old.txt");
    let new_file = temp.path().join("new.txt");
    std::fs::write(&old_file, b"old")?;
    std::fs::write(&new_file, b"new")?;

    let file_guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: Vec::new(),
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: false,
    });
    let accepted_old = file_guard.replace_clipboard_offered_files(std::slice::from_ref(&old_file));
    assert_eq!(accepted_old.len(), 1);

    let backend = Arc::new(FaultInjectingFilesBackend::new(20));
    backend.copy_files(20, vec![new_file.clone()]);
    let clipboard = SystemClipboardPort::with_backend(backend);

    let mut cursor = None;
    let prepared =
        match prepare_offered_clipboard_files_since(&clipboard, &mut cursor, Some(&file_guard)) {
            PreparedLegacyClipboardFilesOutcome::Prepared(prep) => prep,
            other => panic!("expected Prepared, got {other:?}"),
        };
    assert_eq!(prepared.files().len(), 1);
    assert!(
        file_guard
            .authorize(&old_file, FileAccessOperation::ReadDownload)
            .is_ok()
    );
    assert!(
        file_guard
            .authorize(&new_file, FileAccessOperation::ReadDownload)
            .is_err(),
        "prepare must never change the allowlist"
    );

    assert_eq!(
        evaluate_clipboard_slow_read_gate(false, Some(20), Some(20)),
        ClipboardPostReadGate::Cancelled
    );
    assert_eq!(
        evaluate_clipboard_slow_read_gate(true, Some(20), Some(21)),
        ClipboardPostReadGate::RetryLater
    );
    assert_eq!(
        evaluate_clipboard_slow_read_gate(true, Some(20), Some(20)),
        ClipboardPostReadGate::Proceed
    );

    prepared.commit_whitelist(Some(&file_guard));
    assert!(
        file_guard
            .authorize(&new_file, FileAccessOperation::ReadDownload)
            .is_ok(),
        "the new file must be allowed after an explicit commit_whitelist"
    );
    assert!(
        file_guard
            .authorize(&old_file, FileAccessOperation::ReadDownload)
            .is_err(),
        "committing a new allowlist must replace the old one atomically"
    );
    Ok(())
}

#[tokio::test]
async fn viewer_pump_skips_spawn_blocking_join_error_and_recovers_next_tick() -> TestResult {
    let host_backend = Arc::new(MemoryClipboardBackend::new());
    let host_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(host_backend.clone()));
    let shared_seq = Arc::new(AtomicU64::new(fake_seq(1)));
    let sys_backend = Arc::new(LockFreePanicSysBackend::new(Arc::clone(&shared_seq)));
    let text_backend = Arc::new(ObservedTextBackend {
        seq: Arc::clone(&shared_seq),
        text_slot: Mutex::new(None),
        sys: Arc::clone(&sys_backend),
    });
    let viewer_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(text_backend.clone()));
    let viewer_sys = Arc::new(SystemClipboardPort::with_backend(sys_backend.clone()));
    let harness = ClipboardHarness::connect(
        host_clip,
        viewer_clip,
        Some(viewer_sys),
        Arc::new(|_| {
            Ok(Box::new(OrderedInjector {
                log: Arc::new(Mutex::new(Vec::new())),
            }))
        }),
    )
    .await?;

    tokio::time::sleep(Duration::from_millis(80)).await;
    let expected = ClipboardPayload::Text("after-join-error-recovery".to_owned());
    *text_backend
        .text_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(expected.clone());
    // As if another test had just put remote files on a real clipboard with a low change count.
    ghostdesk_infrastructure::record_virtual_clipboard_sequence(2);
    sys_backend.arm_next_blocking_panic();
    shared_seq.store(fake_seq(2), Ordering::SeqCst);

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut delivered = false;
    while Instant::now() < deadline {
        if host_backend.read_raw().ok().flatten().as_ref() == Some(&expected) {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    harness.shutdown().await;

    assert!(
        sys_backend.panicked_once.load(Ordering::SeqCst),
        "the test did not trigger the spawn_blocking panic"
    );
    assert!(
        !sys_backend
            .fell_through_before_recovery
            .load(Ordering::SeqCst),
        "a JoinError in spawn_blocking must not fall through to the text branch"
    );
    assert!(
        delivered,
        "after a JoinError the round was not skipped, or syncing did not recover on the next tick"
    );
    Ok(())
}

#[derive(Default)]
struct RecordingHostClipboardBackend {
    writes: Mutex<Vec<ClipboardPayload>>,
}

impl ClipboardBackend for RecordingHostClipboardBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        Ok(None)
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        self.writes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(payload.clone());
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(1)
    }
}

#[tokio::test]
async fn desktop_prepaste_skips_offered_file_seq_and_syncs_new_text_seq() -> TestResult {
    assert!(should_skip_poll_for_same_seq(Some(10), Some(10)));
    assert!(!should_skip_poll_for_same_seq(Some(0), Some(0)));
    assert!(!should_skip_poll_for_same_seq(Some(11), Some(10)));
    assert!(!should_skip_poll_for_same_seq(None, Some(10)));

    assert!(should_skip_pre_paste_for_offered_files(Some(10), 10));
    assert!(!should_skip_pre_paste_for_offered_files(Some(0), 0));
    assert!(!should_skip_pre_paste_for_offered_files(Some(11), 10));
    assert!(!should_skip_pre_paste_for_offered_files(None, 10));

    let temp = TempDir::new()?;
    let shared_file = temp.path().join("bundle.txt");
    std::fs::write(&shared_file, b"bundle")?;

    let host_backend = Arc::new(RecordingHostClipboardBackend::default());
    let host_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(host_backend.clone()));
    let viewer_backend = Arc::new(FaultInjectingFilesBackend::new(1));
    let mixed_text = ClipboardPayload::Text(shared_file.to_string_lossy().into_owned());
    let viewer_sys = Arc::new(SystemClipboardPort::with_backend(viewer_backend.clone()));
    let injected_keys = Arc::new(Mutex::new(Vec::new()));
    let injector_log = Arc::clone(&injected_keys);
    let harness = ClipboardHarness::connect(
        host_clip,
        Arc::clone(&viewer_sys) as Arc<dyn ClipboardPort>,
        Some(Arc::clone(&viewer_sys)),
        Arc::new(move |_| {
            Ok(Box::new(OrderedInjector {
                log: Arc::clone(&injector_log),
            }))
        }),
    )
    .await?;

    let caps_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < caps_deadline {
        if harness
            .viewer
            .remote_capabilities_ext()
            .is_some_and(|ext| ext.supports(ghostdesk_protocol::FEAT_BIDIR_VIRTUAL_FILE_TREE))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    *viewer_backend
        .text_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(mixed_text.clone());
    viewer_backend.copy_files(10, vec![shared_file]);
    let offer_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < offer_deadline {
        if harness.viewer.last_offered_file_seq() == fake_seq(10) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let observed_file_seq = harness.viewer.last_offered_file_seq();
    tokio::time::sleep(Duration::from_millis(350)).await;
    harness.bridge.pre_paste_clipboard_sync();
    harness
        .bridge
        .send_reliable_input(ReliableInputEvent::Key {
            scancode: 0x2f,
            hid_usage: Some(0x19),
            state: KeyState::Pressed,
            modifiers: ModifierFlags(ModifierFlags::CTRL),
        })?;
    let key1_deadline = Instant::now() + Duration::from_secs(2);
    while injected_keys
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_empty()
    {
        assert!(
            Instant::now() < key1_deadline,
            "the seq 10 paste key never reached the host (cannot confirm that paste_sync_now ran)"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let writes_during_file_seq = host_backend
        .writes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    let deadline = Instant::now() + Duration::from_secs(2);
    let fresh_text = ClipboardPayload::Text("fresh-text-seq-11".to_owned());
    *viewer_backend
        .text_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(fresh_text.clone());
    viewer_backend.copy_files(11, Vec::new());
    harness.bridge.pre_paste_clipboard_sync();
    harness
        .bridge
        .send_reliable_input(ReliableInputEvent::Key {
            scancode: 0x2f,
            hid_usage: Some(0x19),
            state: KeyState::Pressed,
            modifiers: ModifierFlags(ModifierFlags::CTRL),
        })?;
    let mut delivered_fresh = false;
    while Instant::now() < deadline {
        let key_count = injected_keys
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        if key_count >= 2
            && host_backend
                .writes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&fresh_text)
            && harness.viewer.last_offered_file_seq() == 0
        {
            delivered_fresh = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    harness.shutdown().await;

    assert_eq!(
        observed_file_seq,
        fake_seq(10),
        "the first tick with mixed formats must really send the file offer and record sequence 10"
    );
    assert!(
        !writes_during_file_seq.contains(&mixed_text),
        "polling and pre-paste sync must not resend mixed text for the offered file sequence 10, got: {writes_during_file_seq:?}"
    );
    assert!(
        delivered_fresh,
        "new text with sequence 11 must reach the host and reset last_offered_file_seq"
    );
    Ok(())
}

struct OneShotBarrier {
    armed: AtomicBool,
    entered: Mutex<bool>,
    entered_cv: std::sync::Condvar,
    released: Mutex<bool>,
    released_cv: std::sync::Condvar,
}

impl OneShotBarrier {
    fn disarmed() -> Self {
        Self {
            armed: AtomicBool::new(false),
            entered: Mutex::new(false),
            entered_cv: std::sync::Condvar::new(),
            released: Mutex::new(false),
            released_cv: std::sync::Condvar::new(),
        }
    }

    fn arm(&self) {
        *self.entered.lock().unwrap_or_else(|p| p.into_inner()) = false;
        *self.released.lock().unwrap_or_else(|p| p.into_inner()) = false;
        self.armed.store(true, Ordering::Release);
    }

    fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    fn pause_once(&self) {
        if !self.armed.swap(false, Ordering::AcqRel) {
            return;
        }
        *self.entered.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.entered_cv.notify_all();
        let mut released = self.released.lock().unwrap_or_else(|p| p.into_inner());
        while !*released {
            let (guard, timeout) = self
                .released_cv
                .wait_timeout(released, Duration::from_secs(3))
                .unwrap_or_else(|p| p.into_inner());
            released = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn wait_entered(&self) {
        let mut entered = self.entered.lock().unwrap_or_else(|p| p.into_inner());
        while !*entered {
            let (guard, timeout) = self
                .entered_cv
                .wait_timeout(entered, Duration::from_secs(3))
                .unwrap_or_else(|p| p.into_inner());
            entered = guard;
            assert!(
                !timeout.timed_out(),
                "timed out waiting for the test barrier"
            );
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.released_cv.notify_all();
    }
}

struct BarrierMixedDesktopBackend {
    seq: AtomicU64,
    text_slot: Mutex<Option<ClipboardPayload>>,
    files_slot: Mutex<Vec<std::path::PathBuf>>,
    poll_thread: Mutex<Option<std::thread::ThreadId>>,
    skip_poll_seq_calls: AtomicU64,
    file_barrier: Arc<OneShotBarrier>,
    prepaste_barrier: Arc<OneShotBarrier>,
}

impl ClipboardBackend for BarrierMixedDesktopBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        self.prepaste_barrier.pause_once();
        Ok(self
            .text_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone())
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        *self.text_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        let should_pause = {
            let mut slot = self.poll_thread.lock().unwrap_or_else(|p| p.into_inner());
            if *slot == Some(std::thread::current().id()) {
                if self.skip_poll_seq_calls.load(Ordering::Acquire) > 0 {
                    self.skip_poll_seq_calls.fetch_sub(1, Ordering::AcqRel);
                    false
                } else {
                    *slot = None;
                    true
                }
            } else {
                false
            }
        };
        if should_pause {
            self.file_barrier.pause_once();
        }
        Some(self.seq.load(Ordering::SeqCst))
    }

    fn read_files_raw(&self) -> Result<Vec<std::path::PathBuf>, InfraError> {
        let files = self
            .files_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if !files.is_empty() && self.file_barrier.is_armed() {
            self.skip_poll_seq_calls.store(1, Ordering::Release);
            *self.poll_thread.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(std::thread::current().id());
        }
        Ok(files)
    }
}

#[tokio::test]
async fn desktop_prepaste_arbiter_blocks_stale_text_after_concurrent_file_offer() -> TestResult {
    use ghostdesk_infrastructure::platform::clipboard_privacy::PRE_PASTE_SYNC_BUDGET;

    let temp = TempDir::new()?;
    let shared_file = temp.path().join("desktop_raced.txt");
    std::fs::write(&shared_file, b"desktop-raced")?;

    let host_backend = Arc::new(RecordingHostClipboardBackend::default());
    let host_clip: Arc<dyn ClipboardPort> =
        Arc::new(SystemClipboardPort::with_backend(host_backend.clone()));
    let file_barrier = Arc::new(OneShotBarrier::disarmed());
    let prepaste_barrier = Arc::new(OneShotBarrier::disarmed());
    let viewer_backend = Arc::new(BarrierMixedDesktopBackend {
        seq: AtomicU64::new(fake_seq(1)),
        text_slot: Mutex::new(None),
        files_slot: Mutex::new(Vec::new()),
        poll_thread: Mutex::new(None),
        skip_poll_seq_calls: AtomicU64::new(0),
        file_barrier: Arc::clone(&file_barrier),
        prepaste_barrier: Arc::clone(&prepaste_barrier),
    });
    let viewer_sys = Arc::new(SystemClipboardPort::with_backend(viewer_backend.clone()));
    let injected_keys = Arc::new(Mutex::new(Vec::new()));
    let injector_log = Arc::clone(&injected_keys);
    let harness = ClipboardHarness::connect(
        host_clip,
        Arc::clone(&viewer_sys) as Arc<dyn ClipboardPort>,
        Some(Arc::clone(&viewer_sys)),
        Arc::new(move |_| {
            Ok(Box::new(OrderedInjector {
                log: Arc::clone(&injector_log),
            }))
        }),
    )
    .await?;

    let caps_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < caps_deadline {
        if harness
            .viewer
            .remote_capabilities_ext()
            .is_some_and(|ext| ext.supports(ghostdesk_protocol::FEAT_BIDIR_VIRTUAL_FILE_TREE))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mixed_text = ClipboardPayload::Text(shared_file.to_string_lossy().into_owned());
    file_barrier.arm();
    prepaste_barrier.arm();
    *viewer_backend
        .text_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(mixed_text.clone());
    *viewer_backend
        .files_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = vec![shared_file];
    viewer_backend.seq.store(fake_seq(10), Ordering::SeqCst);

    let fb = Arc::clone(&file_barrier);
    tokio::task::spawn_blocking(move || fb.wait_entered()).await?;
    assert_eq!(harness.viewer.last_offered_file_seq(), 0);

    harness.bridge.pre_paste_clipboard_sync();
    harness
        .bridge
        .send_reliable_input(ReliableInputEvent::Key {
            scancode: 0x2f,
            hid_usage: Some(0x19),
            state: KeyState::Pressed,
            modifiers: ModifierFlags(ModifierFlags::CTRL),
        })?;
    let pb = Arc::clone(&prepaste_barrier);
    tokio::task::spawn_blocking(move || pb.wait_entered()).await?;
    let prepaste_blocked_at = Instant::now();

    file_barrier.release();
    let offer_deadline = Instant::now() + Duration::from_secs(2);
    while harness.viewer.last_offered_file_seq() != fake_seq(10) {
        assert!(
            Instant::now() < offer_deadline,
            "the desktop file offer for seq 10 was not sent"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let blocked_elapsed = prepaste_blocked_at.elapsed();
    prepaste_barrier.release();
    assert!(
        blocked_elapsed < PRE_PASTE_SYNC_BUDGET,
        "releasing the desktop sync barrier took {blocked_elapsed:?}, over the budget, so an early timeout cannot be ruled out"
    );

    let key_deadline = Instant::now() + Duration::from_secs(2);
    while injected_keys
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_empty()
    {
        assert!(
            Instant::now() < key_deadline,
            "the paste key was not forwarded after the pre-paste sync finished"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let writes = host_backend
        .writes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    harness.shutdown().await;

    assert!(
        !writes.contains(&mixed_text),
        "the send lock must keep pre-paste sync from sending ClipboardUpdate for the same sequence, got: {writes:?}"
    );
    Ok(())
}

#[test]
fn legacy_whitelist_rollback_preserves_a_and_ignores_post_clear_rollback() -> TestResult {
    let temp = TempDir::new()?;
    let file_a = temp.path().join("a.txt");
    let file_b = temp.path().join("b.txt");
    std::fs::write(&file_a, b"alpha")?;
    std::fs::write(&file_b, b"bravo")?;

    let file_guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: Vec::new(),
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: false,
    });
    let backend = Arc::new(FaultInjectingFilesBackend::new(30));
    backend.copy_files(30, vec![file_a.clone()]);
    let clipboard = SystemClipboardPort::with_backend(backend.clone());

    let mut cursor = None;
    let prep_a =
        match prepare_offered_clipboard_files_since(&clipboard, &mut cursor, Some(&file_guard)) {
            PreparedLegacyClipboardFilesOutcome::Prepared(prep) => prep,
            other => panic!("expected A to return Prepared, got {other:?}"),
        };
    let _rb_a = prep_a
        .commit_whitelist_with_rollback(Some(&file_guard))
        .expect("rollback A");

    backend.copy_files(31, vec![file_b.clone()]);
    let mut candidate_cursor = cursor;
    let prep_b = match prepare_offered_clipboard_files_since(
        &clipboard,
        &mut candidate_cursor,
        Some(&file_guard),
    ) {
        PreparedLegacyClipboardFilesOutcome::Prepared(prep) => prep,
        other => panic!("expected B to return Prepared, got {other:?}"),
    };
    let rb_b = prep_b
        .commit_whitelist_with_rollback(Some(&file_guard))
        .expect("rollback B");
    assert!(file_guard.rollback_clipboard_offered_files(rb_b));
    assert!(
        file_guard
            .authorize(&file_a, FileAccessOperation::ReadDownload)
            .is_ok()
    );
    assert!(
        file_guard
            .authorize(&file_b, FileAccessOperation::ReadDownload)
            .is_err()
    );

    let rb_b2 = prep_b
        .commit_whitelist_with_rollback(Some(&file_guard))
        .expect("rollback B2");
    file_guard.clear_clipboard_offered_files();
    assert!(!file_guard.rollback_clipboard_offered_files(rb_b2));
    assert!(
        file_guard
            .authorize(&file_a, FileAccessOperation::ReadDownload)
            .is_err()
    );
    Ok(())
}
