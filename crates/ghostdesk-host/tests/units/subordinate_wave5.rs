//! @author kongweiguang

use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, CodecCapabilities, DefaultHostAuthVerifier, FileTransferService,
    HostPlatformCapabilities, HostSessionConfig, HostSessionOrchestrator, RemotePowerAction,
    ShutdownDeadline,
    ports::{
        media::{
            CaptureOutcome, CapturedFrame, DisplayInfo, EncodedPacketMeta, EncoderConfig,
            PixelFormat, ScreenCapturer, VideoEncoder,
        },
        system::HostPowerControlPort,
        transport::VideoSendBackpressureToken,
    },
};
use ghostdesk_domain::{
    AccessPolicy, ChromaSubsampling, ColorDepth, DeviceOs, StreamProfile, VideoCodecKind,
};
use ghostdesk_media::{
    CodecBackendKind, EffectiveVideoFormat, EncoderBackendChoice, EncoderFailureKind,
    EncoderSelectionOverride, EncoderSelectionRequest, HostEncoderFailure, HostMediaConfig,
    HostMediaRunner, plan_encoder_candidates,
};
use ghostdesk_transport::{
    EndpointConfig, IrohPeerTransport, IrohTransportEndpoint, PeerTransport, TransportEndpoint,
};
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{
    NoopInputInjector, PendingSubordinateSync, SubordinateDisplayMap, SubordinateEntry,
    SubordinateRecoveryRuntime, SubordinateRuntimeHook, SubscribeDisplayRequest,
    SyncSubordinatesRequest, stop_entry,
};
use crate::session_pumps::SessionPumpDeps;

struct NoopPowerControl;

impl HostPowerControlPort for NoopPowerControl {
    fn capabilities(&self) -> HostPlatformCapabilities {
        HostPlatformCapabilities::default()
    }

    fn execute_power_action(&self, _action: RemotePowerAction) -> Result<(), AppError> {
        Ok(())
    }

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), AppError> {
        Ok(())
    }

    fn set_input_locked(&self, _locked: bool) -> Result<(), AppError> {
        Ok(())
    }

    fn set_host_audio_muted(&self, _muted: bool) -> Result<(), AppError> {
        Ok(())
    }
}

struct Wave5Capturer {
    calls: Arc<AtomicUsize>,
    dimensions: Arc<Mutex<(u32, u32)>>,
}

impl ScreenCapturer for Wave5Capturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo::default()])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (width, height) = *self.dimensions.lock().unwrap_or_else(|p| p.into_inner());
        let stride = width * 4;
        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: 0,
            width,
            height,
            stride,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: 1_000,
            dirty_rects: Vec::new(),
            data: vec![96; (stride * height) as usize],
            cursor: None,
        }))
    }
}

struct BlockingCapturer {
    entered: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    sent_frame: bool,
    dropped: Arc<AtomicBool>,
}

struct ReleaseCaptureOnDrop(Arc<AtomicBool>);

impl Drop for ReleaseCaptureOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Drop for BlockingCapturer {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl ScreenCapturer for BlockingCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo::default()])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        self.entered.store(true, Ordering::SeqCst);
        while !self.release.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        if self.sent_frame {
            return Ok(CaptureOutcome::Unchanged);
        }
        self.sent_frame = true;
        let width = 1_280;
        let height = 720;
        let stride = width * 4;
        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: 1,
            width,
            height,
            stride,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: 1_000,
            dirty_rects: Vec::new(),
            data: vec![96; (stride * height) as usize],
            cursor: None,
        }))
    }
}

struct Wave5Encoder {
    codec: VideoCodecKind,
    hardware: bool,
    keyframe_pending: bool,
    keyframe_requests: Arc<AtomicUsize>,
    configurations: Arc<Mutex<Vec<EncoderConfig>>>,
}

fn push_test_nal(out: &mut Vec<u8>, body: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(body);
}

impl VideoEncoder for Wave5Encoder {
    fn kind(&self) -> VideoCodecKind {
        self.codec
    }

    fn is_hardware(&self) -> bool {
        self.hardware
    }

    fn reconfigure(&mut self, cfg: &EncoderConfig) -> Result<(), AppError> {
        self.configurations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(cfg.clone());
        Ok(())
    }

    fn negotiated_config(&self) -> Option<EncoderConfig> {
        self.configurations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last()
            .cloned()
    }

    fn request_keyframe(&mut self) {
        self.keyframe_pending = true;
        self.keyframe_requests.fetch_add(1, Ordering::SeqCst);
    }

    fn encode(
        &mut self,
        _frame: &CapturedFrame,
        out: &mut Vec<u8>,
    ) -> Result<EncodedPacketMeta, AppError> {
        let is_keyframe = self.keyframe_pending;
        self.keyframe_pending = false;
        out.clear();
        match (self.codec, is_keyframe) {
            (VideoCodecKind::H264, true) => {
                push_test_nal(out, &[0x67, 0x42]);
                push_test_nal(out, &[0x68, 0xce]);
                push_test_nal(out, &[0x65, 0x88]);
            }
            (VideoCodecKind::Hevc, true) => {
                push_test_nal(out, &[0x40, 0x01]);
                push_test_nal(out, &[0x42, 0x01]);
                push_test_nal(out, &[0x44, 0x01]);
                push_test_nal(out, &[0x26, 0x01]);
            }
            (VideoCodecKind::H264, false) => push_test_nal(out, &[0x41, 0x9a]),
            (VideoCodecKind::Hevc, false) => push_test_nal(out, &[0x02, 0x01]),
            _ => {
                return Err(AppError::Media(
                    "Wave 5 test encoder only supports H.264 and HEVC".to_owned(),
                ));
            }
        }
        Ok(EncodedPacketMeta {
            is_keyframe,
            encode_time_us: 1,
            is_hdr10: false,
            is_chroma_444: false,
        })
    }
}

struct ControlledEncoder {
    inner: Wave5Encoder,
    drop_notify: Option<Arc<Notify>>,
}

impl VideoEncoder for ControlledEncoder {
    fn kind(&self) -> VideoCodecKind {
        self.inner.kind()
    }

    fn is_hardware(&self) -> bool {
        self.inner.is_hardware()
    }

    fn reconfigure(&mut self, cfg: &EncoderConfig) -> Result<(), AppError> {
        self.inner.reconfigure(cfg)
    }

    fn negotiated_config(&self) -> Option<EncoderConfig> {
        self.inner.negotiated_config()
    }

    fn request_keyframe(&mut self) {
        self.inner.request_keyframe();
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        out: &mut Vec<u8>,
    ) -> Result<EncodedPacketMeta, AppError> {
        self.inner.encode(frame, out)
    }
}

impl Drop for ControlledEncoder {
    fn drop(&mut self) {
        if let Some(notify) = &self.drop_notify {
            notify.notify_one();
        }
    }
}

fn spawn_boxed_runner(
    capturer: Box<dyn ScreenCapturer>,
    encoder: Wave5Encoder,
    display_id: u16,
) -> HostMediaRunner {
    spawn_dynamic_runner(capturer, Box::new(encoder), display_id)
}

fn spawn_dynamic_runner(
    capturer: Box<dyn ScreenCapturer>,
    encoder: Box<dyn VideoEncoder>,
    display_id: u16,
) -> HostMediaRunner {
    HostMediaRunner::spawn(
        capturer,
        encoder,
        HostMediaConfig {
            initial_display_id: display_id,
            target_fps: 60,
            capture_timeout_ms: 1,
            encoded_queue_depth: 32,
            ..HostMediaConfig::default()
        },
        None,
    )
    .expect("spawn Wave 5 test media runner")
}

fn spawn_test_runner(
    capturer: Wave5Capturer,
    encoder: Wave5Encoder,
    display_id: u16,
) -> HostMediaRunner {
    spawn_boxed_runner(Box::new(capturer), encoder, display_id)
}

fn spawn_runner(display_id: u16) -> HostMediaRunner {
    spawn_test_runner(
        Wave5Capturer {
            calls: Arc::new(AtomicUsize::new(0)),
            dimensions: Arc::new(Mutex::new((64, 64))),
        },
        Wave5Encoder {
            codec: VideoCodecKind::H264,
            hardware: false,
            keyframe_pending: false,
            keyframe_requests: Arc::new(AtomicUsize::new(0)),
            configurations: Arc::new(Mutex::new(Vec::new())),
        },
        display_id,
    )
}

fn test_config(bitrate_kbps: u32) -> EncoderConfig {
    EncoderConfig {
        width: 1_920,
        height: 1_080,
        target_fps: 60,
        bitrate_kbps,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: true,
    }
}

fn test_entry(
    runner: HostMediaRunner,
    generation: u64,
    cancel: CancellationToken,
) -> SubordinateEntry {
    test_entry_with_config(
        runner,
        generation,
        cancel,
        VideoCodecKind::H264,
        false,
        test_config(300),
    )
}

fn test_entry_with_config(
    runner: HostMediaRunner,
    generation: u64,
    cancel: CancellationToken,
    codec: VideoCodecKind,
    prefer_hw: bool,
    enc_cfg: EncoderConfig,
) -> SubordinateEntry {
    let mut effective = EffectiveVideoFormat::baseline_for(codec, &enc_cfg);
    effective.hw_accelerated = prefer_hw;
    SubordinateEntry {
        runner,
        requested_codec: codec,
        requested_chroma: enc_cfg.chroma,
        requested_color_depth: enc_cfg.color_depth,
        codec,
        effective,
        prefer_hw,
        enc_cfg,
        pending_sync: None,
        generation,
        config_generation: 1,
        active_rebuild_owner: None,
        rebuild_retry_in_flight: false,
        next_rebuild_retry_at: None,
        rebuild_retry_attempts: 0,
        peer_caps: CodecCapabilities::default(),
        displays: Vec::new(),
        cancel,
        tasks: Vec::new(),
    }
}

fn test_map() -> SubordinateDisplayMap {
    SubordinateDisplayMap::new(
        Arc::new(Mutex::new(None::<HostMediaRunner>)),
        Arc::new(Mutex::new(test_config(300))),
    )
}

struct LoopbackPeers {
    host_endpoint: Arc<IrohTransportEndpoint>,
    viewer_endpoint: Arc<IrohTransportEndpoint>,
    host: Arc<IrohPeerTransport>,
    viewer: Arc<IrohPeerTransport>,
}

impl LoopbackPeers {
    async fn close(&self) {
        let _ = self
            .host
            .close("wave5 test", Instant::now() + Duration::from_secs(2))
            .await;
        let _ = self
            .viewer
            .close("wave5 test", Instant::now() + Duration::from_secs(2))
            .await;
        let _ = self
            .host_endpoint
            .shutdown(Instant::now() + Duration::from_secs(2))
            .await;
        let _ = self
            .viewer_endpoint
            .shutdown(Instant::now() + Duration::from_secs(2))
            .await;
    }
}

async fn loopback_peers() -> LoopbackPeers {
    let host_endpoint = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind Wave 5 host endpoint"),
    );
    let viewer_endpoint = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind Wave 5 viewer endpoint"),
    );
    let target = host_endpoint
        .local_peer_address()
        .expect("read Wave 5 host address");
    let (host, viewer) = tokio::join!(
        host_endpoint.accept_peer(),
        viewer_endpoint.connect_peer(target, Instant::now() + Duration::from_secs(5))
    );
    LoopbackPeers {
        host_endpoint,
        viewer_endpoint,
        host: Arc::new(host.expect("accept Wave 5 loopback connection")),
        viewer: Arc::new(viewer.expect("initiate Wave 5 loopback connection")),
    }
}

async fn stop_runner(mut runner: HostMediaRunner) {
    let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
    tokio::task::spawn_blocking(move || {
        runner
            .shutdown(deadline)
            .expect("shutdown Wave 5 test media runner");
    })
    .await
    .expect("Wave 5 stop task should not panic");
}

async fn await_bridge(bridge: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(2), bridge)
        .await
        .expect("bridge did not exit within deadline")
        .expect("bridge should not panic");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn primary_config_uses_authoritative_plan_for_five_displays() {
    let map = test_map();
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        for display_id in 1..=4u16 {
            entries.insert(
                display_id,
                test_entry(
                    spawn_runner(display_id),
                    u64::from(display_id),
                    CancellationToken::new(),
                ),
            );
        }
    }

    let configured = map.primary_config(test_config(300));
    assert_eq!(configured.bitrate_kbps, 75);
    assert_eq!(configured.target_fps, 60);

    let entries: Vec<_> = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, entry)| entry)
        .collect();
    for entry in entries {
        stop_entry(
            entry,
            ShutdownDeadline::from_timeout(Duration::from_secs(2)),
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entry_bridge_waits_for_delayed_registration() {
    let peers = loopback_peers().await;
    let map = test_map();
    let display_id = 7;
    let generation = 42;
    let cancel = CancellationToken::new();
    let runner = spawn_runner(display_id);
    let (reg_tx, reg_rx) = std::sync::mpsc::sync_channel::<bool>(1);
    let bridge = map.spawn_entry_bridge(
        display_id,
        generation,
        &runner,
        Arc::clone(&peers.host),
        cancel.clone(),
        reg_rx,
    );

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !bridge.is_finished(),
        "bridge must not check generation and exit before entry is committed"
    );
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        entries.insert(display_id, test_entry(runner, generation, cancel.clone()));
    }
    reg_tx
        .send(true)
        .expect("bridge for committed entry should still be waiting for registration result");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !bridge.is_finished(),
        "bridge should continue forwarding after successful registration with matching generation"
    );

    cancel.cancel();
    let entry = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&display_id);
    if let Some(entry) = entry {
        stop_entry(
            entry,
            ShutdownDeadline::from_timeout(Duration::from_secs(2)),
        )
        .await;
    }
    await_bridge(bridge).await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entry_bridge_exits_on_rejection_disconnect_and_cancellation() {
    #[derive(Clone, Copy, Debug)]
    enum RegistrationEnd {
        Reject,
        Disconnect,
        Cancel,
    }

    let peers = loopback_peers().await;
    for end in [
        RegistrationEnd::Reject,
        RegistrationEnd::Disconnect,
        RegistrationEnd::Cancel,
    ] {
        let map = test_map();
        let cancel = CancellationToken::new();
        let runner = spawn_runner(7);
        let (reg_tx, reg_rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let bridge = map.spawn_entry_bridge(
            7,
            42,
            &runner,
            Arc::clone(&peers.host),
            cancel.clone(),
            reg_rx,
        );
        tokio::time::sleep(Duration::from_millis(75)).await;
        assert!(
            !bridge.is_finished(),
            "{end:?}: bridge should still be waiting beforehand"
        );

        match end {
            RegistrationEnd::Reject => {
                reg_tx
                    .send(false)
                    .expect("bridge should still be waiting on rejection");
            }
            RegistrationEnd::Disconnect => drop(reg_tx),
            RegistrationEnd::Cancel => cancel.cancel(),
        }
        await_bridge(bridge).await;
        cancel.cancel();
        stop_runner(runner).await;
    }
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_bridge_drains_residual_frames_without_publishing() {
    let peers = loopback_peers().await;
    let map = test_map();
    let display_id = 7;
    let generation = 42;
    let cancel = CancellationToken::new();
    let runner = spawn_runner(display_id);
    runner
        .encoded_receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("runner should emit startup frame first");
    tokio::time::sleep(Duration::from_millis(50)).await;
    runner.set_budget_paused(true);
    assert!(
        !runner.encoded_receiver().is_empty(),
        "test precondition: residual encoded frames must accumulate before pause"
    );

    let (reg_tx, reg_rx) = std::sync::mpsc::sync_channel::<bool>(1);
    let bridge = map.spawn_entry_bridge(
        display_id,
        generation,
        &runner,
        Arc::clone(&peers.host),
        cancel.clone(),
        reg_rx,
    );
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        entries.insert(display_id, test_entry(runner, generation, cancel.clone()));
    }
    reg_tx
        .send(true)
        .expect("bridge should be waiting for registration result");
    wait_for_condition("paused bridge did not drain residual queue", || {
        map.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .is_some_and(|entry| entry.runner.encoded_receiver().is_empty())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        map.wire_seqs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .is_none(),
        "residual frames during pause must not enter send path or advance wire_seq"
    );

    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        entries
            .get(&display_id)
            .expect("resumed subordinate display should remain")
            .runner
            .set_budget_paused(false);
    }
    wait_for_condition("bridge did not forward new frames after resume", || {
        map.wire_seqs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&display_id)
    })
    .await;

    cancel.cancel();
    let entry = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&display_id);
    if let Some(entry) = entry {
        stop_entry(
            entry,
            ShutdownDeadline::from_timeout(Duration::from_secs(2)),
        )
        .await;
    }
    await_bridge(bridge).await;
    peers.close().await;
}

fn test_descriptor(id: u16, width: u32, height: u32) -> ghostdesk_protocol::DisplayDescriptor {
    ghostdesk_protocol::DisplayDescriptor {
        id,
        name: format!("display-{id}"),
        model_name: None,
        width,
        height,
        refresh_hz: 60,
        x: 0,
        y: 0,
        is_primary: id == 0,
        is_virtual: true,
        scale_percent: 100,
        dpi_scale_percent: 100,
    }
}

fn test_orchestrator() -> Arc<HostSessionOrchestrator> {
    let config = HostSessionConfig {
        host_name: "wave6-test".to_owned(),
        host_os: DeviceOs::Windows,
        capabilities: CodecCapabilities::default(),
        displays: vec![test_descriptor(0, 1_920, 1_080)],
        default_profile: StreamProfile::balanced(),
    };
    Arc::new(
        HostSessionOrchestrator::new(
            AccessPolicy::default(),
            config,
            Arc::new(DefaultHostAuthVerifier),
            None,
        )
        .expect("build Wave 6 test orchestrator"),
    )
}

fn recording_encoder_override(
    configurations: Arc<Mutex<Vec<EncoderConfig>>>,
) -> EncoderSelectionOverride {
    Arc::new(move |candidate| {
        let hardware = candidate.backend == EncoderBackendChoice::Hardware;
        let backend = if hardware {
            CodecBackendKind::MfGenericHardware
        } else {
            CodecBackendKind::OpenH264Software
        };
        configurations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(candidate.config.clone());
        let encoder: Box<dyn VideoEncoder> = Box::new(Wave5Encoder {
            codec: candidate.codec,
            hardware,
            keyframe_pending: false,
            keyframe_requests: Arc::new(AtomicUsize::new(0)),
            configurations: Arc::clone(&configurations),
        });
        Ok((backend, encoder))
    })
}

#[derive(Clone)]
struct RebuildControl {
    fail_all: Arc<AtomicBool>,
    fail_after_block: Arc<AtomicBool>,
    block_hevc: Arc<AtomicBool>,
    hevc_entered: Arc<AtomicBool>,
    hevc_release: Arc<(Mutex<bool>, Condvar)>,
    block_h264: Arc<AtomicBool>,
    h264_entered: Arc<AtomicBool>,
    h264_release: Arc<(Mutex<bool>, Condvar)>,
    hevc_dropped: Arc<Notify>,
    h264_dropped: Arc<Notify>,
    candidate_configs: Arc<Mutex<Vec<EncoderConfig>>>,
    attempts: Arc<AtomicUsize>,
}

impl RebuildControl {
    fn new() -> Self {
        Self {
            fail_all: Arc::new(AtomicBool::new(false)),
            fail_after_block: Arc::new(AtomicBool::new(false)),
            block_hevc: Arc::new(AtomicBool::new(false)),
            hevc_entered: Arc::new(AtomicBool::new(false)),
            hevc_release: Arc::new((Mutex::new(false), Condvar::new())),
            block_h264: Arc::new(AtomicBool::new(false)),
            h264_entered: Arc::new(AtomicBool::new(false)),
            h264_release: Arc::new((Mutex::new(false), Condvar::new())),
            hevc_dropped: Arc::new(Notify::new()),
            h264_dropped: Arc::new(Notify::new()),
            candidate_configs: Arc::new(Mutex::new(Vec::new())),
            attempts: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn release_hevc(&self) {
        let (lock, changed) = &*self.hevc_release;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        changed.notify_all();
    }

    fn release_h264(&self) {
        let (lock, changed) = &*self.h264_release;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        changed.notify_all();
    }

    fn arm_h264(&self) {
        let (lock, _) = &*self.h264_release;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = false;
        self.h264_entered.store(false, Ordering::SeqCst);
        self.block_h264.store(true, Ordering::SeqCst);
    }
}

struct ReleaseHevcOnDrop(RebuildControl);

impl Drop for ReleaseHevcOnDrop {
    fn drop(&mut self) {
        self.0.release_hevc();
        self.0.release_h264();
    }
}

fn controlled_encoder_override(
    control: &RebuildControl,
    configurations: Arc<Mutex<Vec<EncoderConfig>>>,
) -> EncoderSelectionOverride {
    let control = control.clone();
    Arc::new(move |candidate| {
        control.attempts.fetch_add(1, Ordering::SeqCst);
        if control.fail_all.load(Ordering::SeqCst) {
            return Err(AppError::Media(
                "injected rebuild resource failure".to_owned(),
            ));
        }
        if candidate.codec == VideoCodecKind::Hevc && control.block_hevc.load(Ordering::SeqCst) {
            control.hevc_entered.store(true, Ordering::SeqCst);
            let (lock, changed) = &*control.hevc_release;
            let mut released = lock.lock().unwrap_or_else(|p| p.into_inner());
            while !*released {
                released = changed.wait(released).unwrap_or_else(|p| p.into_inner());
            }
        }
        if candidate.codec == VideoCodecKind::H264 && control.block_h264.load(Ordering::SeqCst) {
            control.h264_entered.store(true, Ordering::SeqCst);
            let (lock, changed) = &*control.h264_release;
            let mut released = lock.lock().unwrap_or_else(|p| p.into_inner());
            while !*released {
                released = changed.wait(released).unwrap_or_else(|p| p.into_inner());
            }
        }
        if control.fail_after_block.load(Ordering::SeqCst) {
            return Err(AppError::Media(
                "injected rebuild resource failure after block".to_owned(),
            ));
        }
        let hardware = candidate.backend == EncoderBackendChoice::Hardware;
        let backend = if hardware {
            CodecBackendKind::MfGenericHardware
        } else {
            CodecBackendKind::OpenH264Software
        };
        configurations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(candidate.config.clone());
        control
            .candidate_configs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(candidate.config.clone());
        let drop_notify = match candidate.codec {
            VideoCodecKind::Hevc => Some(Arc::clone(&control.hevc_dropped)),
            VideoCodecKind::H264 => Some(Arc::clone(&control.h264_dropped)),
            VideoCodecKind::Av1 => None,
        };
        let encoder = ControlledEncoder {
            inner: Wave5Encoder {
                codec: candidate.codec,
                hardware,
                keyframe_pending: false,
                keyframe_requests: Arc::new(AtomicUsize::new(0)),
                configurations: Arc::clone(&configurations),
            },
            drop_notify,
        };
        Ok((backend, Box::new(encoder)))
    })
}

fn host_deps(
    capture_calls: Arc<AtomicUsize>,
    dimensions: Arc<Mutex<(u32, u32)>>,
    encoder_override: EncoderSelectionOverride,
) -> SessionPumpDeps {
    SessionPumpDeps {
        config_root: None,
        is_system_service: false,
        screen_only: false,
        viewport_fit: None,
        orchestrator: test_orchestrator(),
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        system_control: Arc::new(NoopPowerControl),
        audio_endpoint: None,
        preferred_virtual_mic: Arc::new(std::sync::RwLock::new(None)),
        terminal_backend: crate::RemoteTerminalBackend::default(),
        default_profile: StreamProfile::balanced(),
        displays: vec![DisplayInfo::default()],
        displays_override: None,
        download_dir: std::env::temp_dir(),
        allow_file_transfer: false,
        prefer_hardware_encoder: false,
        prefer_vram_zero_copy: false,
        enable_audio_capture: false,
        capturer_factory: Arc::new(move |_, _| {
            Ok(Box::new(Wave5Capturer {
                calls: Arc::clone(&capture_calls),
                dimensions: Arc::clone(&dimensions),
            }))
        }),
        injector_factory: Arc::new(|_| Ok(Box::new(NoopInputInjector))),
        encoder_override: Some(encoder_override),
    }
}

async fn wait_for_condition(description: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "{description}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn current_wire_seq(map: &SubordinateDisplayMap, display_id: u16) -> u64 {
    map.wire_seqs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&display_id)
        .copied()
        .unwrap_or(0)
}

#[derive(Default)]
struct TestSubordinateHook {
    recovery_claim_calls: Arc<AtomicUsize>,
    media_config_log: Arc<Mutex<Vec<HostMediaConfig>>>,
    recovery_backoff_started: Arc<Notify>,
    recovery_backoff_release: Arc<Notify>,
    recovery_backoff_manual: Arc<AtomicBool>,
}

impl TestSubordinateHook {
    fn media_config_log(&self) -> Vec<HostMediaConfig> {
        self.media_config_log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn recovery_claim_calls(&self) -> usize {
        self.recovery_claim_calls.load(Ordering::SeqCst)
    }
}

impl SubordinateRuntimeHook for TestSubordinateHook {
    fn on_media_config(&self, config: &HostMediaConfig) {
        self.media_config_log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(config.clone());
    }

    fn on_recovery_claim(&self) {
        self.recovery_claim_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn manual_backoff_wait(
        &self,
        _backoff: Duration,
    ) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> {
        if !self.recovery_backoff_manual.load(Ordering::SeqCst) {
            return None;
        }
        self.recovery_backoff_started.notify_one();
        let release = Arc::clone(&self.recovery_backoff_release);
        Some(Box::pin(async move {
            release.notified().await;
        }))
    }
}

fn install_test_hook(map: &SubordinateDisplayMap) -> Arc<TestSubordinateHook> {
    let hook = Arc::new(TestSubordinateHook::default());
    let runtime_hook: Arc<dyn SubordinateRuntimeHook> = hook.clone();
    *map.runtime_hook.lock().unwrap_or_else(|p| p.into_inner()) = Some(runtime_hook);
    hook
}

async fn wait_for_manual_backoff(hook: &TestSubordinateHook) {
    tokio::time::timeout(
        Duration::from_secs(2),
        hook.recovery_backoff_started.notified(),
    )
    .await
    .expect("watcher did not enter manual backoff wait");
}

fn assert_media_configs_bind_backpressure(
    configs: &[HostMediaConfig],
    display_id: u16,
    target_token: &VideoSendBackpressureToken,
    other_token: &VideoSendBackpressureToken,
) {
    assert_eq!(configs.len(), 4);
    assert!(
        configs.iter().all(|config| {
            config.initial_display_id == display_id && config.backpressure_hook.is_some()
        }),
        "all four entry points must construct a non-null backpressure hook for the target display"
    );

    target_token.clear();
    other_token.clear();
    assert!(
        configs.iter().all(|config| !config.is_backpressured()),
        "all four target display configs must be non-backpressured after initial clear"
    );

    other_token.update_lag(Duration::from_millis(30), Duration::from_millis(25));
    assert!(other_token.is_backpressured());
    assert!(
        configs.iter().all(|config| !config.is_backpressured()),
        "backpressuring another display must not affect target display configs"
    );

    target_token.update_lag(Duration::from_millis(30), Duration::from_millis(25));
    assert!(target_token.is_backpressured());
    assert!(
        configs.iter().all(|config| config.is_backpressured()),
        "all four configs must transition together when target display goes false -> true"
    );

    other_token.update_lag(Duration::ZERO, Duration::from_millis(25));
    assert!(!other_token.is_backpressured());
    assert!(
        configs.iter().all(|config| config.is_backpressured()),
        "clearing backpressure on another display must not affect still-backpressured target display configs"
    );

    target_token.update_lag(Duration::ZERO, Duration::from_millis(25));
    assert!(!target_token.is_backpressured());
    assert!(
        configs.iter().all(|config| !config.is_backpressured()),
        "all four configs must recover together when target display goes true -> false"
    );

    other_token.update_lag(Duration::from_millis(30), Duration::from_millis(25));
    assert!(
        configs.iter().all(|config| !config.is_backpressured()),
        "after target display recovers, backpressuring another display must not leak across displays"
    );
}

async fn wait_for_config(
    configurations: &Arc<Mutex<Vec<EncoderConfig>>>,
    predicate: impl Fn(&EncoderConfig) -> bool,
) -> EncoderConfig {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let found = configurations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .rev()
            .find(|cfg| predicate(cfg))
            .cloned();
        if let Some(config) = found {
            return config;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for encoder config to apply"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_capture_paused(capture_calls: &AtomicUsize) {
    let before = capture_calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        capture_calls.load(Ordering::SeqCst),
        before,
        "paused subordinate display must not keep capturing during sync"
    );
}

#[test]
fn display_switch_policy_waits_for_confirmation_and_caps_retries() {
    use super::super::media::{
        DisplaySwitchAction, MAX_DISPLAY_SWITCH_RETRIES, display_switch_action,
    };

    assert_eq!(display_switch_action(0, 4, 0), DisplaySwitchAction::Send);
    assert_eq!(
        display_switch_action(0, 4, MAX_DISPLAY_SWITCH_RETRIES - 1),
        DisplaySwitchAction::Send
    );
    assert_eq!(
        display_switch_action(0, 4, MAX_DISPLAY_SWITCH_RETRIES),
        DisplaySwitchAction::Exhausted
    );
    assert_eq!(
        display_switch_action(4, 4, MAX_DISPLAY_SWITCH_RETRIES),
        DisplaySwitchAction::Confirmed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn effective_primary_prefers_confirmed_runner_over_desired_topology() {
    use super::super::media::effective_primary_display_id;

    let runner = spawn_runner(0);
    let runner_slot = Arc::new(Mutex::new(Some(runner)));
    let mut fallback_called = false;
    let effective = effective_primary_display_id(&runner_slot, || {
        fallback_called = true;
        Some(4)
    });
    assert_eq!(effective, 0);
    assert!(
        !fallback_called,
        "must not read orchestrator target when runner is present"
    );

    let runner = runner_slot.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(runner) = runner {
        stop_runner(runner).await;
    }
    let effective = effective_primary_display_id(&runner_slot, || Some(4));
    assert_eq!(
        effective, 4,
        "orchestrator fallback value is only allowed when no runner exists"
    );
}

#[test]
fn paused_secondary_standby_bitrate_is_64_at_300_over_5() {
    let plan = ghostdesk_domain::stream::plan_display_budgets(300, 5, 60);
    assert_eq!(super::secondary_sync_bitrate(true, &plan), 75);
    assert_eq!(super::secondary_sync_bitrate(false, &plan), 64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runner_instance_change_rearms_display_switch_budget() {
    use super::super::media::{
        DisplaySwitchAction, MAX_DISPLAY_SWITCH_RETRIES, display_switch_action,
        settle_display_switch, sync_runner_switch_state,
    };

    let old_runner = spawn_runner(0);
    let new_runner = spawn_runner(0);
    let replacement_runner = spawn_runner(0);
    let old_instance = old_runner.instance_id();
    let new_instance = new_runner.instance_id();
    let replacement_instance = replacement_runner.instance_id();
    assert!(new_instance > old_instance);
    assert!(replacement_instance > new_instance);
    let mut last_instance = None;
    let mut pending = None;
    let mut retries = 0;

    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((old_instance, 0)),
        Some(4),
    );
    assert_eq!(pending, Some(4));
    pending = None;
    retries = 3;
    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((old_instance, 4)),
        Some(4),
    );
    assert_eq!(
        display_switch_action(4, 4, retries),
        DisplaySwitchAction::Confirmed
    );

    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((new_instance, 0)),
        Some(4),
    );
    assert_eq!(last_instance, Some(new_instance));
    assert_eq!(pending, Some(4));
    assert_eq!(
        retries, 0,
        "new runner must get a fresh budget of 8 retries"
    );
    assert_eq!(
        display_switch_action(0, 4, retries),
        DisplaySwitchAction::Send
    );

    retries = MAX_DISPLAY_SWITCH_RETRIES;
    pending = Some(4);
    let action = display_switch_action(0, 4, retries);
    assert_eq!(action, DisplaySwitchAction::Exhausted);
    settle_display_switch(action, &mut pending, &mut retries);
    assert_eq!(pending, None);
    assert_eq!(
        retries, MAX_DISPLAY_SWITCH_RETRIES,
        "exhausted decision itself must not reset retry count"
    );

    pending = Some(0);
    let action = display_switch_action(0, 0, retries);
    assert_eq!(action, DisplaySwitchAction::Confirmed);
    settle_display_switch(action, &mut pending, &mut retries);
    assert_eq!(
        retries, MAX_DISPLAY_SWITCH_RETRIES,
        "exhausted instance must not reset retries on confirmation even when target equals actual display"
    );

    pending = Some(5);
    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((new_instance, 0)),
        Some(5),
    );
    assert_eq!(pending, Some(5));
    assert_eq!(
        retries, MAX_DISPLAY_SWITCH_RETRIES,
        "changing target display on same instance must not rearm budget"
    );
    let action = display_switch_action(0, 5, retries);
    settle_display_switch(action, &mut pending, &mut retries);
    assert_eq!(pending, None);
    assert_eq!(retries, MAX_DISPLAY_SWITCH_RETRIES);

    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        None,
        Some(5),
    );
    assert_eq!(last_instance, Some(new_instance));
    assert_eq!(pending, None);
    assert_eq!(
        retries, MAX_DISPLAY_SWITCH_RETRIES,
        "transient runner absence must not clear exhaustion latch for the same instance"
    );
    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((new_instance, 0)),
        Some(5),
    );
    assert_eq!(retries, MAX_DISPLAY_SWITCH_RETRIES);

    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((replacement_instance, 0)),
        Some(4),
    );
    assert_eq!(last_instance, Some(replacement_instance));
    assert_eq!(pending, Some(4));
    assert_eq!(retries, 0, "only a new instance may rearm the retry budget");
    assert_eq!(
        display_switch_action(0, 4, retries),
        DisplaySwitchAction::Send
    );
    stop_runner(old_runner).await;
    stop_runner(new_runner).await;
    stop_runner(replacement_runner).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_sync_survives_full_command_queue_and_applies_before_resume() {
    let peers = loopback_peers().await;
    let capture_calls = Arc::new(AtomicUsize::new(0));
    let dimensions = Arc::new(Mutex::new((1_280, 720)));
    let configurations = Arc::new(Mutex::new(Vec::new()));
    let deps = host_deps(
        Arc::clone(&capture_calls),
        Arc::clone(&dimensions),
        recording_encoder_override(Arc::clone(&configurations)),
    );
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let _release_guard = ReleaseCaptureOnDrop(Arc::clone(&release));
    let mut old_cfg = test_config(100);
    old_cfg.width = 640;
    old_cfg.height = 360;
    let runner = spawn_boxed_runner(
        Box::new(BlockingCapturer {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            sent_frame: false,
            dropped: Arc::new(AtomicBool::new(false)),
        }),
        Wave5Encoder {
            codec: VideoCodecKind::Hevc,
            hardware: true,
            keyframe_pending: false,
            keyframe_requests: Arc::new(AtomicUsize::new(0)),
            configurations: Arc::clone(&configurations),
        },
        1,
    );
    wait_for_condition("blocking capturer has not entered capture yet", || {
        entered.load(Ordering::SeqCst)
    })
    .await;
    for _ in 0..32 {
        runner
            .reconfigure(old_cfg.clone())
            .expect("reconfigure before filling 32-entry command queue should succeed");
    }
    assert!(
        runner.reconfigure(old_cfg.clone()).is_err(),
        "test precondition: 33rd command must fail due to full queue"
    );

    let total = Arc::new(Mutex::new(old_cfg.clone()));
    let map = SubordinateDisplayMap::new(
        Arc::new(Mutex::new(None::<HostMediaRunner>)),
        Arc::clone(&total),
    );
    let cancel = CancellationToken::new();
    map.inner.lock().unwrap_or_else(|p| p.into_inner()).insert(
        1,
        test_entry_with_config(
            runner,
            1,
            cancel.child_token(),
            VideoCodecKind::Hevc,
            true,
            old_cfg.clone(),
        ),
    );
    map.bind_peer(&peers.host);
    map.rebalance();

    let mut new_cfg = old_cfg.clone();
    new_cfg.width = 1_280;
    new_cfg.height = 720;
    new_cfg.chroma = ChromaSubsampling::Yuv444;
    new_cfg.color_depth = ColorDepth::Bit10;
    *total.lock().unwrap_or_else(|p| p.into_inner()) = new_cfg.clone();
    let peer_caps = CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264, VideoCodecKind::Hevc],
        supports_yuv444: true,
        max_width: 1_920,
        max_height: 1_080,
        max_fps: 60,
        ..CodecCapabilities::default()
    };
    let displays = vec![test_descriptor(1, 1_280, 720)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::Hevc,
            base_cfg: &new_cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: true,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("failed subordinate display should remain");
        let pending = entry
            .pending_sync
            .as_ref()
            .expect("failed target must remain pending");
        assert_eq!(entry.requested_chroma, ChromaSubsampling::Yuv420);
        assert_eq!(entry.effective.chroma, ChromaSubsampling::Yuv420);
        assert_eq!(pending.enc_cfg.chroma, ChromaSubsampling::Yuv444);
        assert_eq!(pending.enc_cfg.color_depth, ColorDepth::Bit10);
        assert_eq!(pending.enc_cfg.bitrate_kbps, 64);
        assert!(entry.runner.is_budget_paused());
    }

    release.store(true, Ordering::SeqCst);
    let mut resume_cfg = new_cfg.clone();
    resume_cfg.bitrate_kbps = 500;
    *total.lock().unwrap_or_else(|p| p.into_inner()) = resume_cfg;
    wait_for_condition("pending format was not applied before resume", || {
        map.rebalance();
        let applied = configurations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|cfg| {
                cfg.bitrate_kbps == 250
                    && cfg.chroma == ChromaSubsampling::Yuv444
                    && cfg.color_depth == ColorDepth::Bit10
                    && (cfg.width, cfg.height) == (1_280, 720)
            });
        let cleared = map
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&1)
            .is_some_and(|entry| entry.pending_sync.is_none());
        applied && cleared
    })
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("resumed subordinate display should remain");
        assert!(!entry.runner.is_budget_paused());
        assert!(entry.pending_sync.is_none());
        assert_eq!(entry.requested_chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.effective.chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.enc_cfg.bitrate_kbps, 250);
        assert_eq!(entry.enc_cfg.color_depth, ColorDepth::Bit10);
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_subordinates_sync_full_format_and_resume_with_latest_config() {
    let peers = loopback_peers().await;
    let capture_calls = Arc::new(AtomicUsize::new(0));
    let dimensions = Arc::new(Mutex::new((1_280, 720)));
    let configurations = Arc::new(Mutex::new(Vec::new()));
    let deps = host_deps(
        Arc::clone(&capture_calls),
        Arc::clone(&dimensions),
        recording_encoder_override(Arc::clone(&configurations)),
    );
    let total = Arc::new(Mutex::new(test_config(100)));
    let map = SubordinateDisplayMap::new(
        Arc::new(Mutex::new(None::<HostMediaRunner>)),
        Arc::clone(&total),
    );
    let cancel = CancellationToken::new();
    let initial_runner = spawn_test_runner(
        Wave5Capturer {
            calls: Arc::clone(&capture_calls),
            dimensions: Arc::clone(&dimensions),
        },
        Wave5Encoder {
            codec: VideoCodecKind::Hevc,
            hardware: true,
            keyframe_pending: false,
            keyframe_requests: Arc::new(AtomicUsize::new(0)),
            configurations: Arc::clone(&configurations),
        },
        1,
    );
    map.inner.lock().unwrap_or_else(|p| p.into_inner()).insert(
        1,
        test_entry_with_config(
            initial_runner,
            1,
            cancel.child_token(),
            VideoCodecKind::Hevc,
            true,
            test_config(100),
        ),
    );
    map.bind_peer(&peers.host);
    map.rebalance();
    assert!(
        map.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&1)
            .is_some_and(|entry| entry.runner.is_budget_paused())
    );

    let mut hevc_cfg = test_config(100);
    hevc_cfg.width = 1_280;
    hevc_cfg.height = 720;
    hevc_cfg.chroma = ChromaSubsampling::Yuv444;
    hevc_cfg.color_depth = ColorDepth::Bit10;
    *total.lock().unwrap_or_else(|p| p.into_inner()) = hevc_cfg.clone();
    let peer_caps = CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264, VideoCodecKind::Hevc],
        supports_yuv444: true,
        max_width: 1_920,
        max_height: 1_080,
        max_fps: 60,
        ..CodecCapabilities::default()
    };
    let displays = vec![test_descriptor(1, 1_280, 720)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::Hevc,
            base_cfg: &hevc_cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: true,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("paused subordinate display should remain");
        assert!(entry.runner.is_budget_paused());
        assert_eq!(entry.requested_codec, VideoCodecKind::Hevc);
        assert!(entry.prefer_hw);
        assert_eq!(entry.enc_cfg.chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.enc_cfg.color_depth, ColorDepth::Bit10);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (1_280, 720));
    }
    wait_for_config(&configurations, |cfg| {
        cfg.bitrate_kbps == ghostdesk_domain::stream::MIN_ENCODER_BITRATE_KBPS
            && cfg.chroma == ChromaSubsampling::Yuv444
            && cfg.color_depth == ColorDepth::Bit10
            && (cfg.width, cfg.height) == (1_280, 720)
    })
    .await;
    assert_capture_paused(&capture_calls).await;

    let mut hevc_resume = hevc_cfg.clone();
    hevc_resume.bitrate_kbps = 500;
    *total.lock().unwrap_or_else(|p| p.into_inner()) = hevc_resume;
    map.rebalance();
    wait_for_config(&configurations, |cfg| {
        cfg.bitrate_kbps == 250
            && cfg.chroma == ChromaSubsampling::Yuv444
            && cfg.color_depth == ColorDepth::Bit10
            && (cfg.width, cfg.height) == (1_280, 720)
    })
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("resumed subordinate display should remain");
        assert!(!entry.runner.is_budget_paused());
        assert_eq!(entry.enc_cfg.bitrate_kbps, 250);
        assert_eq!(entry.enc_cfg.chroma, ChromaSubsampling::Yuv444);
    }

    *dimensions.lock().unwrap_or_else(|p| p.into_inner()) = (640, 360);
    let mut h264_cfg = test_config(100);
    h264_cfg.width = 640;
    h264_cfg.height = 360;
    *total.lock().unwrap_or_else(|p| p.into_inner()) = h264_cfg.clone();
    map.rebalance();
    let displays = vec![test_descriptor(1, 640, 360)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::H264,
            base_cfg: &h264_cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: false,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("rebuilt subordinate display should remain");
        assert!(entry.runner.is_budget_paused());
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert!(!entry.prefer_hw);
        assert_eq!(entry.codec, VideoCodecKind::H264);
        assert_eq!(entry.enc_cfg.chroma, ChromaSubsampling::Yuv420);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (640, 360));
    }
    wait_for_config(&configurations, |cfg| {
        cfg.bitrate_kbps == ghostdesk_domain::stream::MIN_ENCODER_BITRATE_KBPS
            && cfg.chroma == ChromaSubsampling::Yuv420
            && (cfg.width, cfg.height) == (640, 360)
    })
    .await;
    assert_capture_paused(&capture_calls).await;

    let mut h264_resume = h264_cfg.clone();
    h264_resume.bitrate_kbps = 500;
    *total.lock().unwrap_or_else(|p| p.into_inner()) = h264_resume;
    map.rebalance();
    wait_for_config(&configurations, |cfg| {
        cfg.bitrate_kbps == 250
            && cfg.chroma == ChromaSubsampling::Yuv420
            && (cfg.width, cfg.height) == (640, 360)
    })
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("second-resume subordinate display should remain");
        assert!(!entry.runner.is_budget_paused());
        assert_eq!(entry.codec, VideoCodecKind::H264);
        assert!(!entry.prefer_hw);
        assert_eq!(entry.enc_cfg.bitrate_kbps, 250);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (640, 360));
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

fn wave8_map() -> SubordinateDisplayMap {
    let map = SubordinateDisplayMap::new(
        Arc::new(Mutex::new(None::<HostMediaRunner>)),
        Arc::new(Mutex::new(test_config(500))),
    );
    map.next_generation.store(2, Ordering::SeqCst);
    map
}

fn wave8_config() -> EncoderConfig {
    let mut cfg = test_config(500);
    cfg.width = 64;
    cfg.height = 64;
    cfg
}

fn wave8_peer_caps() -> CodecCapabilities {
    CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264, VideoCodecKind::Hevc],
        supports_yuv444: true,
        max_width: 1_920,
        max_height: 1_080,
        max_fps: 60,
        ..CodecCapabilities::default()
    }
}

struct Wave8Fixture {
    capture_calls: Arc<AtomicUsize>,
    dimensions: Arc<Mutex<(u32, u32)>>,
    configurations: Arc<Mutex<Vec<EncoderConfig>>>,
    keyframe_requests: Arc<AtomicUsize>,
}

impl Wave8Fixture {
    fn insert_h264(map: &SubordinateDisplayMap, cancel: &CancellationToken) -> Self {
        Self::insert_with_hardware(map, cancel, false)
    }

    fn insert_h264_hardware(map: &SubordinateDisplayMap, cancel: &CancellationToken) -> Self {
        Self::insert_with_hardware(map, cancel, true)
    }

    fn insert_with_hardware(
        map: &SubordinateDisplayMap,
        cancel: &CancellationToken,
        hardware: bool,
    ) -> Self {
        let capture_calls = Arc::new(AtomicUsize::new(0));
        let dimensions = Arc::new(Mutex::new((64, 64)));
        let configurations = Arc::new(Mutex::new(Vec::new()));
        let keyframe_requests = Arc::new(AtomicUsize::new(0));
        let mut initial_cfg = wave8_config();
        initial_cfg.bitrate_kbps = 250;
        let runner = spawn_dynamic_runner(
            Box::new(Wave5Capturer {
                calls: Arc::clone(&capture_calls),
                dimensions: Arc::clone(&dimensions),
            }),
            Box::new(ControlledEncoder {
                inner: Wave5Encoder {
                    codec: VideoCodecKind::H264,
                    hardware,
                    keyframe_pending: false,
                    keyframe_requests: Arc::clone(&keyframe_requests),
                    configurations: Arc::clone(&configurations),
                },
                drop_notify: None,
            }),
            1,
        );
        map.inner.lock().unwrap_or_else(|p| p.into_inner()).insert(
            1,
            test_entry_with_config(
                runner,
                1,
                cancel.child_token(),
                VideoCodecKind::H264,
                hardware,
                initial_cfg,
            ),
        );
        Self {
            capture_calls,
            dimensions,
            configurations,
            keyframe_requests,
        }
    }
}

fn start_controlled_recovery_watcher(
    map: &SubordinateDisplayMap,
    deps: &SessionPumpDeps,
    peer: &Arc<IrohPeerTransport>,
    cancel: &CancellationToken,
) -> (u64, watch::Sender<Option<HostEncoderFailure>>) {
    start_controlled_recovery_watcher_on_display(map, 1, deps, peer, cancel)
}

fn start_controlled_recovery_watcher_on_display(
    map: &SubordinateDisplayMap,
    display_id: u16,
    deps: &SessionPumpDeps,
    peer: &Arc<IrohPeerTransport>,
    cancel: &CancellationToken,
) -> (u64, watch::Sender<Option<HostEncoderFailure>>) {
    let (sender, receiver) = watch::channel(None);
    let (generation, entry_cancel) = {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&display_id)
            .expect("recovery subordinate display should be registered");
        (entry.generation, entry.cancel.clone())
    };
    map.spawn_subordinate_recovery_watcher(
        display_id,
        generation,
        entry_cancel,
        SubordinateRecoveryRuntime {
            deps: deps.clone(),
            peer: Arc::clone(peer),
            session_cancel: cancel.clone(),
        },
        receiver,
    );
    (generation, sender)
}

fn recovery_failure(sequence: u32) -> HostEncoderFailure {
    HostEncoderFailure {
        codec: VideoCodecKind::H264,
        consecutive_failures: sequence,
        kind: EncoderFailureKind::EncodeFailed,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn periodic_rebalance_retries_rebuild_after_resource_recovers() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.fail_all.store(true, Ordering::SeqCst);
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let initial_generation = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&1)
        .expect("initial subordinate display")
        .generation;
    let cfg = wave8_config();
    let peer_caps = wave8_peer_caps();
    let displays = vec![test_descriptor(1, 64, 64)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::Hevc,
            base_cfg: &cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: true,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("failed subordinate display should remain");
        assert_eq!(
            entry.pending_sync.as_ref().map(|pending| pending.codec),
            Some(VideoCodecKind::Hevc)
        );
        assert_eq!(entry.config_generation, 2);
        assert!(entry.next_rebuild_retry_at.is_some());
        assert!(entry.runner.is_budget_paused());
    }

    let attempts_before_recovery = control.attempts.load(Ordering::SeqCst);
    control.fail_all.store(false, Ordering::SeqCst);
    wait_for_condition(
        "periodic rebalance did not automatically recover HEVC subordinate display",
        || {
            map.rebalance();
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.requested_codec == VideoCodecKind::Hevc
                        && entry.pending_sync.is_none()
                        && !entry.rebuild_retry_in_flight
                        && !entry.runner.is_budget_paused()
                })
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("auto-recovered subordinate display should remain");
        assert!(entry.generation > initial_generation);
        assert_eq!(
            entry.config_generation, 2,
            "background retry must not increment user config_generation"
        );
        assert!(entry.prefer_hw);
        assert_eq!(entry.rebuild_retry_attempts, 0);
        assert!(entry.next_rebuild_retry_at.is_none());
    }
    assert!(control.attempts.load(Ordering::SeqCst) > attempts_before_recovery);

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn latest_config_generation_rejects_stale_hevc_rebuild() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.fail_all.store(true, Ordering::SeqCst);
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let peer_caps = wave8_peer_caps();
    let displays = vec![test_descriptor(1, 64, 64)];
    let mut hevc_cfg = wave8_config();
    hevc_cfg.chroma = ChromaSubsampling::Yuv444;
    hevc_cfg.color_depth = ColorDepth::Bit10;
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::Hevc,
            base_cfg: &hevc_cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: true,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let pending = entries
            .get(&1)
            .and_then(|entry| entry.pending_sync.as_ref())
            .expect("initial HEVC failure must record pending sync");
        assert_eq!(pending.codec, VideoCodecKind::Hevc);
        assert_eq!(pending.enc_cfg.chroma, ChromaSubsampling::Yuv444);
        assert_eq!(pending.enc_cfg.color_depth, ColorDepth::Bit10);
    }

    control.fail_all.store(false, Ordering::SeqCst);
    control.block_hevc.store(true, Ordering::SeqCst);
    let _release_guard = ReleaseHevcOnDrop(control.clone());
    wait_for_condition(
        "background HEVC rebuild has not reached block point",
        || {
            map.rebalance();
            control.hevc_entered.load(Ordering::SeqCst)
        },
    )
    .await;
    let stale_runner_generation = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&1)
        .expect("old subordinate display")
        .generation;

    let h264_cfg = wave8_config();
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::H264,
            base_cfg: &h264_cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: false,
        },
    )
    .await;
    let latest = {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("latest H.264 subordinate display should remain");
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert!(entry.pending_sync.is_none());
        assert_eq!(
            entry.generation, stale_runner_generation,
            "only config_generation changes in this scenario; runner generation remains orthogonal"
        );
        assert_eq!(entry.config_generation, 3);
        (entry.generation, entry.config_generation)
    };

    control.release_hevc();
    tokio::time::timeout(Duration::from_secs(2), control.hevc_dropped.notified())
        .await
        .expect("stale HEVC candidate was not dropped before timeout");
    wait_for_condition(
        "ownership of stale HEVC candidate was not cleaned up",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.active_rebuild_owner.is_none() && !entry.rebuild_retry_in_flight
                })
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("latest subordinate display must not be replaced by stale task");
        assert_eq!((entry.generation, entry.config_generation), latest);
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert_eq!(entry.codec, VideoCodecKind::H264);
        assert_eq!(entry.requested_chroma, ChromaSubsampling::Yuv420);
        assert_eq!(entry.requested_color_depth, ColorDepth::Bit8);
        assert_eq!(entry.effective.chroma, ChromaSubsampling::Yuv420);
        assert_eq!(entry.effective.color_depth, ColorDepth::Bit8);
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert!(!entry.rebuild_retry_in_flight);
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_rebuild_stays_paused_without_idr_across_rebalances() {
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264(&map, &cancel);
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&1)
            .expect("subordinate display awaiting rebuild should remain");
        entry.pending_sync = Some(PendingSubordinateSync::new(
            VideoCodecKind::Hevc,
            true,
            wave8_config(),
            wave8_peer_caps(),
            vec![test_descriptor(1, 64, 64)],
        ));
        entry.runner.set_budget_paused(true);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let requests_before = fixture.keyframe_requests.load(Ordering::SeqCst);
    for _ in 0..4 {
        map.rebalance();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            entries
                .get(&1)
                .expect("subordinate display should remain")
                .runner
                .is_budget_paused()
        );
        assert_eq!(
            fixture.keyframe_requests.load(Ordering::SeqCst),
            requests_before
        );
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn budget_gate_fast_toggle_drops_old_seq_and_non_idr() {
    let runner = spawn_runner(7);
    runner
        .encoded_receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("runner should emit old seq=1 frame first");
    let gate = runner.budget_gate();
    let mut cursor = ghostdesk_media::pipeline::host_runner::HostBudgetGateCursor::new(&gate);
    runner.set_budget_paused(true);
    runner.set_budget_paused(false);
    let min_active_seq = gate.min_active_seq.load(Ordering::Acquire);
    assert!(min_active_seq > 1);
    assert!(
        !cursor.should_forward(&gate, 1, true),
        "pre-pause seq=1 must be dropped even if IDR"
    );
    assert!(
        !cursor.should_forward(&gate, min_active_seq, false),
        "non-IDR after resume watermark must not be forwarded"
    );
    assert!(
        cursor.should_forward(&gate, min_active_seq, true),
        "new-generation IDR must be forwarded"
    );
    assert!(cursor.should_forward(&gate, min_active_seq + 1, false));
    stop_runner(runner).await;
}

#[test]
fn same_instance_correction_uses_remaining_switch_budget() {
    use super::super::media::{
        DisplaySwitchAction, MAX_DISPLAY_SWITCH_RETRIES, display_switch_action,
        settle_display_switch, sync_runner_switch_state,
    };

    let mut last_instance = Some(9);
    let mut pending = None;
    let mut retries = 3;
    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((9, 4)),
        Some(4),
    );
    let action = display_switch_action(4, 4, retries);
    settle_display_switch(action, &mut pending, &mut retries);
    assert_eq!(
        retries, 3,
        "transient confirmation must not refill instance budget"
    );

    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((9, 0)),
        Some(4),
    );
    assert_eq!(pending, Some(4));
    assert_eq!(retries, 3);
    for expected in 4..=MAX_DISPLAY_SWITCH_RETRIES {
        let action = display_switch_action(0, 4, retries);
        assert_eq!(action, DisplaySwitchAction::Send);
        retries = retries.saturating_add(1);
        settle_display_switch(action, &mut pending, &mut retries);
        sync_runner_switch_state(
            &mut last_instance,
            &mut pending,
            &mut retries,
            Some((9, 0)),
            Some(4),
        );
        assert_eq!(retries, expected);
    }
    let action = display_switch_action(0, 4, retries);
    assert_eq!(action, DisplaySwitchAction::Exhausted);
    settle_display_switch(action, &mut pending, &mut retries);
    assert_eq!(retries, MAX_DISPLAY_SWITCH_RETRIES);
    assert_eq!(pending, None);
    sync_runner_switch_state(
        &mut last_instance,
        &mut pending,
        &mut retries,
        Some((9, 0)),
        Some(4),
    );
    assert_eq!(
        pending, None,
        "exhausted instance must not rearm due to actual frame correction"
    );
    assert_eq!(retries, MAX_DISPLAY_SWITCH_RETRIES);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_event_never_supersedes_active_explicit_rebuild() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.block_hevc.store(true, Ordering::SeqCst);
    control.arm_h264();
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let (initial_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &cancel);
    let task_map = map.clone();
    let task_deps = deps.clone();
    let task_peer = Arc::clone(&peers.host);
    let task_cancel = cancel.clone();
    let explicit_task = tokio::spawn(async move {
        let cfg = wave8_config();
        let peer_caps = wave8_peer_caps();
        let displays = vec![test_descriptor(1, 64, 64)];
        task_map
            .sync_all_runners(
                &task_deps,
                &task_peer,
                &task_cancel,
                SyncSubordinatesRequest {
                    codec: VideoCodecKind::Hevc,
                    base_cfg: &cfg,
                    peer_caps: &peer_caps,
                    displays: &displays,
                    prefer_hw: true,
                },
            )
            .await;
    });
    wait_for_condition(
        "explicit HEVC candidate has not entered construction point",
        || control.hevc_entered.load(Ordering::SeqCst),
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("explicitly rebuilt subordinate display");
        assert_eq!(entry.config_generation, 2);
        assert!(entry.active_rebuild_owner.is_some());
        assert!(entry.rebuild_retry_in_flight);
    }

    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("send first controlled recovery version");
    wait_for_condition("first Busy version has not been evaluated once yet", || {
        hook.recovery_claim_calls() == 1
    })
    .await;
    recovery_tx
        .send(Some(recovery_failure(2)))
        .expect("send second controlled recovery version");
    wait_for_condition(
        "second Busy version has not been evaluated once yet",
        || hook.recovery_claim_calls() == 2,
    )
    .await;
    assert!(
        !control.h264_entered.load(Ordering::SeqCst),
        "Busy version must not preempt explicit HEVC rebuild"
    );

    control.release_hevc();
    tokio::time::timeout(Duration::from_secs(3), explicit_task)
        .await
        .expect("explicit HEVC sync task did not complete")
        .expect("explicit HEVC sync task panicked");
    wait_for_condition(
        "explicit HEVC candidate has not finished commit and budget recovery",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.generation > initial_generation
                        && entry.active_rebuild_owner.is_none()
                        && !entry.rebuild_retry_in_flight
                        && !entry.runner.is_budget_paused()
                })
        },
    )
    .await;
    assert!(
        !control.h264_entered.load(Ordering::SeqCst),
        "old H264 recovery candidate must not start after HEVC commit"
    );
    assert_eq!(control.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        hook.recovery_claim_calls(),
        2,
        "each of the two watch versions must be evaluated only once without Busy replay or spin loop"
    );
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.get(&1).expect("explicit HEVC subordinate display");
        assert!(entry.generation > initial_generation);
        assert_eq!(entry.config_generation, 2);
        assert_eq!(entry.requested_codec, VideoCodecKind::Hevc);
        assert_eq!(entry.effective.codec, VideoCodecKind::Hevc);
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert!(!entry.rebuild_retry_in_flight);
        assert!(!entry.runner.is_budget_paused());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_recovery_candidate_is_destroyed_and_watcher_accepts_next_event() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.arm_h264();
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let (initial_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &cancel);

    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("send first stale recovery version");
    wait_for_condition(
        "first H264 recovery candidate has not entered construction point",
        || control.h264_entered.load(Ordering::SeqCst),
    )
    .await;
    wait_for_condition("first recovery version has not been evaluated yet", || {
        hook.recovery_claim_calls() == 1
    })
    .await;

    let mut latest_cfg = wave8_config();
    latest_cfg.chroma = ChromaSubsampling::Yuv444;
    latest_cfg.color_depth = ColorDepth::Bit10;
    let latest_caps = wave8_peer_caps();
    let latest_displays = vec![test_descriptor(1, 64, 64)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::H264,
            base_cfg: &latest_cfg,
            peer_caps: &latest_caps,
            displays: &latest_displays,
            prefer_hw: true,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.get(&1).expect("latest synced subordinate display");
        assert_eq!(entry.generation, initial_generation);
        assert_eq!(entry.config_generation, 2);
        assert_eq!(entry.requested_chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.requested_color_depth, ColorDepth::Bit10);
        assert_eq!(entry.enc_cfg.chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.enc_cfg.color_depth, ColorDepth::Bit10);
        assert!(entry.active_rebuild_owner.is_some());
    }

    control.release_h264();
    tokio::time::timeout(Duration::from_secs(2), control.h264_dropped.notified())
        .await
        .expect("stale H264 recovery candidate was not actually dropped");
    wait_for_condition(
        "ownership of stale H264 candidate was not cleaned up",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| entry.active_rebuild_owner.is_none())
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("stale candidate must not overwrite latest subordinate display");
        assert_eq!(entry.generation, initial_generation);
        assert_eq!(entry.config_generation, 2);
        assert_eq!(entry.requested_chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.requested_color_depth, ColorDepth::Bit10);
        assert_eq!(entry.enc_cfg.chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.enc_cfg.color_depth, ColorDepth::Bit10);
        assert!(entry.pending_sync.is_none());
    }
    assert_eq!(
        hook.recovery_claim_calls(),
        1,
        "stale version must not replay"
    );
    assert_eq!(control.attempts.load(Ordering::SeqCst), 1);

    recovery_tx
        .send(Some(recovery_failure(2)))
        .expect("send second independent recovery version");
    wait_for_condition(
        "second recovery candidate has not finished committing",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.generation > initial_generation
                        && entry.active_rebuild_owner.is_none()
                        && !entry.rebuild_retry_in_flight
                        && !entry.runner.is_budget_paused()
                })
        },
    )
    .await;
    assert_eq!(control.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        hook.recovery_claim_calls(),
        2,
        "second version must wake up exactly once"
    );
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("second recovery should commit a new runner");
        assert!(entry.generation > initial_generation);
        assert_eq!(entry.config_generation, 2);
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert_eq!(entry.requested_chroma, ChromaSubsampling::Yuv444);
        assert_eq!(entry.requested_color_depth, ColorDepth::Bit10);
        assert_eq!(entry.effective.codec, VideoCodecKind::H264);
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert!(!entry.runner.is_budget_paused());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_exhaustion_same_config_retries_after_resource_recovers() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.fail_all.store(true, Ordering::SeqCst);
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let (initial_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &cancel);
    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("send first-round recovery failure");
    wait_for_condition(
        "first-round recovery construction has not exhausted and released owner",
        || {
            control.attempts.load(Ordering::SeqCst) >= 3
                && map
                    .inner
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&1)
                    .is_some_and(|entry| entry.active_rebuild_owner.is_none())
        },
    )
    .await;
    let failed_attempts = control.attempts.load(Ordering::SeqCst);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("failed subordinate display still listening after exhaustion");
        assert_eq!(entry.generation, initial_generation);
        assert_eq!(entry.config_generation, 1);
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert!(entry.rebuild_retry_in_flight);
        assert!(entry.runner.is_budget_paused());
    }

    control.fail_all.store(false, Ordering::SeqCst);
    wait_for_condition(
        "same-config backoff retry did not automatically recover",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.generation > initial_generation
                        && entry.active_rebuild_owner.is_none()
                        && !entry.rebuild_retry_in_flight
                        && !entry.runner.is_budget_paused()
                })
        },
    )
    .await;
    assert!(control.attempts.load(Ordering::SeqCst) > failed_attempts);
    assert_eq!(hook.recovery_claim_calls(), 2);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("subordinate display recovered by automatic retry");
        assert_eq!(entry.config_generation, 1);
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert_eq!(entry.effective.codec, VideoCodecKind::H264);
        assert!(entry.pending_sync.is_none());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_exhaustion_config_change_preserves_latest_and_watcher_survives() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.arm_h264();
    control.fail_after_block.store(true, Ordering::SeqCst);
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let (initial_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &cancel);
    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("send failure that will become stale during construction");
    wait_for_condition(
        "first recovery candidate has not entered block point",
        || control.h264_entered.load(Ordering::SeqCst),
    )
    .await;

    let latest_cfg = wave8_config();
    let latest_caps = wave8_peer_caps();
    let latest_displays = vec![test_descriptor(1, 128, 128)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::H264,
            base_cfg: &latest_cfg,
            peer_caps: &latest_caps,
            displays: &latest_displays,
            prefer_hw: true,
        },
    )
    .await;
    control.release_h264();
    wait_for_condition(
        "stale task after config change has not cleaned up and restored latest budget",
        || {
            control.attempts.load(Ordering::SeqCst) >= 3
                && map
                    .inner
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&1)
                    .is_some_and(|entry| {
                        entry.active_rebuild_owner.is_none()
                            && !entry.rebuild_retry_in_flight
                            && !entry.runner.is_budget_paused()
                    })
        },
    )
    .await;
    let failed_attempts = control.attempts.load(Ordering::SeqCst);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("stale exhausted task must not overwrite latest config");
        assert_eq!(entry.generation, initial_generation);
        assert_eq!(entry.config_generation, 2);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (128, 128));
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
    }
    assert_eq!(hook.recovery_claim_calls(), 1);

    control.fail_after_block.store(false, Ordering::SeqCst);
    control.block_h264.store(false, Ordering::SeqCst);
    recovery_tx
        .send(Some(recovery_failure(2)))
        .expect("send new recovery version after config change");
    wait_for_condition(
        "watcher failed to commit new candidate after config change",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.generation > initial_generation
                        && entry.active_rebuild_owner.is_none()
                        && !entry.rebuild_retry_in_flight
                        && !entry.runner.is_budget_paused()
                })
        },
    )
    .await;
    assert!(control.attempts.load(Ordering::SeqCst) > failed_attempts);
    assert_eq!(hook.recovery_claim_calls(), 2);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("subordinate display recovered under new version");
        assert_eq!(entry.config_generation, 2);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (128, 128));
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backoff_rebalance_preserves_pause_and_watcher_commits_once() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.fail_all.store(true, Ordering::SeqCst);
    let _release_control = ReleaseHevcOnDrop(control.clone());
    let capture_calls = Arc::new(AtomicUsize::new(0));
    let dimensions = Arc::new(Mutex::new((128, 128)));
    let configurations = Arc::new(Mutex::new(Vec::new()));
    let deps = host_deps(
        Arc::clone(&capture_calls),
        Arc::clone(&dimensions),
        controlled_encoder_override(&control, Arc::clone(&configurations)),
    );
    let entered = Arc::new(AtomicBool::new(false));
    let release_capture = Arc::new(AtomicBool::new(false));
    let old_capture_dropped = Arc::new(AtomicBool::new(false));
    let _release_capture_guard = ReleaseCaptureOnDrop(Arc::clone(&release_capture));
    let mut old_cfg = wave8_config();
    old_cfg.width = 1_280;
    old_cfg.height = 720;
    old_cfg.bitrate_kbps = 250;
    let runner = spawn_boxed_runner(
        Box::new(BlockingCapturer {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release_capture),
            sent_frame: false,
            dropped: Arc::clone(&old_capture_dropped),
        }),
        Wave5Encoder {
            codec: VideoCodecKind::H264,
            hardware: true,
            keyframe_pending: false,
            keyframe_requests: Arc::new(AtomicUsize::new(0)),
            configurations: Arc::clone(&configurations),
        },
        1,
    );
    wait_for_condition("blocking capturer has not entered capture yet", || {
        entered.load(Ordering::SeqCst)
    })
    .await;
    for _ in 0..32 {
        runner
            .reconfigure(old_cfg.clone())
            .expect("reconfigure before filling command queue should succeed");
    }
    assert!(
        runner.reconfigure(old_cfg.clone()).is_err(),
        "test precondition: 33 commands must trigger queue full"
    );

    let map = wave8_map();
    let hook = install_test_hook(&map);
    hook.recovery_backoff_manual.store(true, Ordering::SeqCst);
    let session_cancel = CancellationToken::new();
    let old_entry_cancel = session_cancel.child_token();
    map.inner.lock().unwrap_or_else(|p| p.into_inner()).insert(
        1,
        test_entry_with_config(
            runner,
            1,
            old_entry_cancel.clone(),
            VideoCodecKind::H264,
            true,
            old_cfg.clone(),
        ),
    );
    let mut pending_cfg = wave8_config();
    pending_cfg.width = 128;
    pending_cfg.height = 128;
    pending_cfg.bitrate_kbps = 250;
    let peer_caps = wave8_peer_caps();
    let displays = vec![test_descriptor(1, 128, 128)];
    let initial_generation = {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&1)
            .expect("faulted subordinate display with full queue");
        entry.pending_sync = Some(
            PendingSubordinateSync::new(
                VideoCodecKind::H264,
                true,
                pending_cfg,
                peer_caps.clone(),
                displays.clone(),
            )
            .with_requires_rebuild(false),
        );
        entry.runner.set_budget_paused(true);
        entry.generation
    };
    map.bind_rebuild_runtime(&deps, &peers.host, &session_cancel);
    let (watched_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &session_cancel);
    assert_eq!(watched_generation, initial_generation);
    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("trigger recovery and backoff for queue-full subordinate display");
    wait_for_condition(
        "queue-full subordinate display has not entered exhausted backoff",
        || {
            control.attempts.load(Ordering::SeqCst) >= 3
                && map
                    .inner
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&1)
                    .is_some_and(|entry| {
                        entry.active_rebuild_owner.is_none()
                            && entry.rebuild_retry_in_flight
                            && entry
                                .pending_sync
                                .as_ref()
                                .is_some_and(|pending| pending.requires_rebuild)
                    })
        },
    )
    .await;
    wait_for_manual_backoff(&hook).await;

    for _ in 0..3 {
        map.rebalance();
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("old runner that must not be preempted during backoff");
        assert_eq!(entry.generation, initial_generation);
        assert!(entry.active_rebuild_owner.is_none());
        assert!(entry.rebuild_retry_in_flight);
        assert!(
            entry
                .pending_sync
                .as_ref()
                .is_some_and(|pending| pending.requires_rebuild)
        );
        assert!(entry.runner.is_budget_paused());
        assert!(
            entry.runner.reconfigure(old_cfg.clone()).is_err(),
            "command queue must remain full during blocked capture; rebalance must not clear pending"
        );
    }
    assert_eq!(control.attempts.load(Ordering::SeqCst), 3);
    assert_eq!(hook.recovery_claim_calls(), 1);
    assert_eq!(hook.media_config_log().len(), 1);

    control.fail_all.store(false, Ordering::SeqCst);
    hook.recovery_backoff_release.notify_one();
    map.rebalance();
    wait_for_condition(
        "watcher after backoff has not completed unique replacement",
        || {
            map.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.generation > initial_generation
                        && entry.pending_sync.is_none()
                        && entry.active_rebuild_owner.is_none()
                        && !entry.rebuild_retry_in_flight
                        && !entry.runner.is_budget_paused()
                })
        },
    )
    .await;

    wait_for_condition(
        "old entry token has not been cancelled by replacement path",
        || old_entry_cancel.is_cancelled(),
    )
    .await;
    assert!(
        old_entry_cancel.is_cancelled(),
        "old entry token must be cancelled"
    );
    assert!(
        !session_cancel.is_cancelled(),
        "stopping old entry must not cancel the entire test session"
    );
    assert_eq!(control.attempts.load(Ordering::SeqCst), 4);
    assert_eq!(hook.recovery_claim_calls(), 2);
    assert_eq!(hook.media_config_log().len(), 2);
    let (new_entry_cancel, new_generation) = {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("subordinate display replaced by single valid candidate");
        assert_eq!(entry.config_generation, 1);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (128, 128));
        assert_eq!(entry.enc_cfg.bitrate_kbps, 250);
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert_eq!(
            entry.tasks.len(),
            1,
            "new entry must retain real bridge task"
        );
        assert!(
            entry.tasks.iter().all(|task| !task.is_finished()),
            "new bridge must not exit early after replacement"
        );
        (entry.cancel.clone(), entry.generation)
    };
    assert!(
        !new_entry_cancel.is_cancelled(),
        "entry token for new runner, bridge, and watcher must remain alive"
    );
    {
        let recorded = configurations.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(
            recorded.len(),
            1,
            "background scheduling and watcher must not build duplicate candidates"
        );
        assert_eq!(recorded[0].width, 128);
        assert_eq!(recorded[0].bitrate_kbps, 250);
    }

    let wire_seq_before_release = current_wire_seq(&map, 1);
    release_capture.store(true, Ordering::SeqCst);
    wait_for_condition(
        "old capturer has not been dropped along with old runner reclamation",
        || old_capture_dropped.load(Ordering::SeqCst),
    )
    .await;
    assert!(
        old_capture_dropped.load(Ordering::SeqCst),
        "old capturer must drop with old runner reclamation after release"
    );

    assert!(
        !session_cancel.is_cancelled(),
        "test session must remain alive after old runner reclamation"
    );
    assert!(
        !new_entry_cancel.is_cancelled(),
        "new entry token must remain alive after old runner reclamation"
    );
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("new subordinate display after old runner reclamation");
        assert_eq!(entry.generation, new_generation);
        assert_eq!(
            entry.tasks.len(),
            1,
            "new entry must still retain real bridge"
        );
        assert!(
            entry.tasks.iter().all(|task| !task.is_finished()),
            "new bridge must not exit after old runner reclamation"
        );
    }

    let wire_seq_after_old_recovery = current_wire_seq(&map, 1);
    wait_for_condition(
        "new bridge has not forwarded target display video frames after old runner reclamation",
        || current_wire_seq(&map, 1) > wire_seq_after_old_recovery,
    )
    .await;
    let forwarded_wire_seq = current_wire_seq(&map, 1);
    assert!(
        forwarded_wire_seq > wire_seq_after_old_recovery
            && forwarded_wire_seq > wire_seq_before_release,
        "new bridge must advance target display wire_seq after old runner reclamation"
    );

    let attempts_before_rebalance = control.attempts.load(Ordering::SeqCst);
    let candidate_configs_before_rebalance = control
        .candidate_configs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .len();
    let media_configs_before_rebalance = hook.media_config_log().len();
    map.rebalance();
    let wire_seq_after_rebalance = current_wire_seq(&map, 1);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("new subordinate display after rebalance");
        assert_eq!(
            entry.generation, new_generation,
            "healthy new runner generation must not change due to rebalance"
        );
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert!(!entry.rebuild_retry_in_flight);
    }
    wait_for_condition(
        "new bridge stopped forwarding target display video frames after rebalance",
        || current_wire_seq(&map, 1) > wire_seq_after_rebalance,
    )
    .await;
    assert_eq!(
        control.attempts.load(Ordering::SeqCst),
        attempts_before_rebalance,
        "rebalance must not cause duplicate candidate build attempts"
    );
    assert_eq!(
        control
            .candidate_configs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len(),
        candidate_configs_before_rebalance,
        "rebalance must not increase candidate config build count"
    );
    assert_eq!(
        hook.media_config_log().len(),
        media_configs_before_rebalance,
        "rebalance must not build media config again"
    );
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("new subordinate display after final rebalance");
        assert_eq!(entry.generation, new_generation);
        assert!(!entry.cancel.is_cancelled());
        assert!(
            entry.tasks.iter().all(|task| !task.is_finished()),
            "new bridge must still be alive after final rebalance"
        );
    }
    assert!(!session_cancel.is_cancelled());
    assert!(!new_entry_cancel.is_cancelled());

    session_cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backoff_config_update_rejects_stale_timer_and_preserves_latest() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    control.fail_all.store(true, Ordering::SeqCst);
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    hook.recovery_backoff_manual.store(true, Ordering::SeqCst);
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let (initial_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &cancel);
    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("trigger first-round recovery and enter backoff");
    wait_for_condition("first-round recovery has not exhausted yet", || {
        control.attempts.load(Ordering::SeqCst) >= 3
            && map
                .inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&1)
                .is_some_and(|entry| {
                    entry.active_rebuild_owner.is_none() && entry.rebuild_retry_in_flight
                })
    })
    .await;
    wait_for_manual_backoff(&hook).await;
    let failed_attempts = control.attempts.load(Ordering::SeqCst);
    let failed_config_logs = hook.media_config_log().len();
    let claims_before_timer = hook.recovery_claim_calls();
    *fixture.dimensions.lock().unwrap_or_else(|p| p.into_inner()) = (128, 128);

    let latest_cfg = wave8_config();
    let latest_caps = wave8_peer_caps();
    let latest_displays = vec![test_descriptor(1, 128, 128)];
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::H264,
            base_cfg: &latest_cfg,
            peer_caps: &latest_caps,
            displays: &latest_displays,
            prefer_hw: true,
        },
    )
    .await;
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("latest subordinate display upgraded during backoff");
        assert_eq!(entry.config_generation, 2);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (128, 128));
        assert!(entry.active_rebuild_owner.is_none());
    }

    let recorded_before_timer = control
        .candidate_configs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .len();
    control.fail_all.store(false, Ordering::SeqCst);
    hook.recovery_backoff_release.notify_one();
    wait_for_condition(
        "stale backoff timer has not executed stale claim yet",
        || hook.recovery_claim_calls() > claims_before_timer,
    )
    .await;
    recovery_tx
        .send(Some(recovery_failure(2)))
        .expect("send new recovery version under latest config");
    wait_for_condition("latest config recovery has not completed yet", || {
        map.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&1)
            .is_some_and(|entry| {
                entry.generation > initial_generation
                    && entry.config_generation == 2
                    && entry.enc_cfg.width == 128
                    && entry.active_rebuild_owner.is_none()
                    && !entry.rebuild_retry_in_flight
                    && !entry.runner.is_budget_paused()
            })
    })
    .await;

    assert_eq!(
        control.attempts.load(Ordering::SeqCst),
        failed_attempts + 1,
        "stale timer must not build candidates; only latest config may build once"
    );
    assert_eq!(hook.recovery_claim_calls(), claims_before_timer + 2);
    assert_eq!(hook.media_config_log().len(), failed_config_logs + 1);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("subordinate display won by latest config");
        assert_eq!(entry.config_generation, 2);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (128, 128));
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
    }
    {
        let recorded = control
            .candidate_configs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert!(
            recorded.len() > recorded_before_timer,
            "latest config recovery must produce a new candidate config"
        );
        assert!(
            recorded[recorded_before_timer..]
                .iter()
                .all(|config| config.width == 128),
            "releasing stale timer must not leave stale 64x64 candidate config"
        );
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_media_config_entries_bind_backpressure() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    let cancel = CancellationToken::new();
    let display_id = 2;
    let other_display_id = 1;
    let capture_calls = Arc::new(AtomicUsize::new(0));
    let dimensions = Arc::new(Mutex::new((64, 64)));
    let configurations = Arc::new(Mutex::new(Vec::new()));
    let deps = host_deps(
        Arc::clone(&capture_calls),
        Arc::clone(&dimensions),
        controlled_encoder_override(&control, Arc::clone(&configurations)),
    );
    let cfg = wave8_config();
    let peer_caps = wave8_peer_caps();
    let displays = vec![test_descriptor(display_id, 64, 64)];
    map.subscribe_display(
        &deps,
        &peers.host,
        &cancel,
        SubscribeDisplayRequest {
            display_id,
            codec: VideoCodecKind::H264,
            base_cfg: &cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: false,
        },
    )
    .await
    .expect("initial subscribe should succeed");
    let initial_generation = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&display_id)
        .expect("initially subscribed subordinate display")
        .generation;
    assert_eq!(hook.media_config_log().len(), 1);

    control.fail_all.store(true, Ordering::SeqCst);
    map.sync_all_runners(
        &deps,
        &peers.host,
        &cancel,
        SyncSubordinatesRequest {
            codec: VideoCodecKind::Hevc,
            base_cfg: &cfg,
            peer_caps: &peer_caps,
            displays: &displays,
            prefer_hw: true,
        },
    )
    .await;
    assert_eq!(hook.media_config_log().len(), 2);

    control.fail_all.store(false, Ordering::SeqCst);
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&display_id)
            .expect("subordinate display awaiting background rebuild");
        entry.next_rebuild_retry_at = Some(Instant::now());
    }
    map.rebalance();
    wait_for_condition("background rebuild has not completed yet", || {
        map.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .is_some_and(|entry| {
                entry.generation > initial_generation
                    && entry.pending_sync.is_none()
                    && entry.active_rebuild_owner.is_none()
                    && !entry.rebuild_retry_in_flight
            })
    })
    .await;
    assert_eq!(hook.media_config_log().len(), 3);
    let background_generation = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&display_id)
        .expect("background-rebuilt subordinate display")
        .generation;

    let (recovery_generation, recovery_tx) =
        start_controlled_recovery_watcher_on_display(&map, display_id, &deps, &peers.host, &cancel);
    assert_eq!(recovery_generation, background_generation);
    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("trigger fourth fault recovery entry point");
    wait_for_condition("fault recovery has not completed yet", || {
        map.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .is_some_and(|entry| {
                entry.generation > recovery_generation
                    && entry.active_rebuild_owner.is_none()
                    && !entry.rebuild_retry_in_flight
                    && !entry.runner.is_budget_paused()
            })
    })
    .await;

    let configs = hook.media_config_log();
    let target_token = peers.host.video_send_backpressure_token(display_id);
    let other_token = peers.host.video_send_backpressure_token(other_display_id);
    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;

    assert_media_configs_bind_backpressure(&configs, display_id, &target_token, &other_token);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openh264_last_candidate_recovery_restarts_full_chain() {
    let peers = loopback_peers().await;
    let control = RebuildControl::new();
    let _release = ReleaseHevcOnDrop(control.clone());
    let map = wave8_map();
    let hook = install_test_hook(&map);
    let cancel = CancellationToken::new();
    let fixture = Wave8Fixture::insert_h264(&map, &cancel);
    let deps = host_deps(
        Arc::clone(&fixture.capture_calls),
        Arc::clone(&fixture.dimensions),
        controlled_encoder_override(&control, Arc::clone(&fixture.configurations)),
    );
    let (effective, cfg, caps) = {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("OpenH264 last-candidate subordinate display");
        (
            entry.effective,
            entry.enc_cfg.clone(),
            entry.peer_caps.clone(),
        )
    };
    let request = EncoderSelectionRequest::for_recovery(
        effective,
        cfg,
        false,
        caps.supported_codecs.clone(),
        ghostdesk_application::resolve_h264_profile_hint(&caps),
    );
    let candidates = plan_encoder_candidates(&request);
    assert!(
        !candidates.is_empty(),
        "test precondition: OpenH264 base candidate must exist"
    );
    let current_index = candidates.iter().position(|candidate| {
        candidate.codec == effective.codec
            && candidate.config.chroma == effective.chroma
            && candidate.config.color_depth == effective.color_depth
            && (candidate.backend == EncoderBackendChoice::Hardware) == effective.hw_accelerated
    });
    assert_eq!(
        current_index,
        Some(candidates.len() - 1),
        "test precondition: current OpenH264 must be at the tail of base chain so recovery pruning yields empty"
    );

    let (initial_generation, recovery_tx) =
        start_controlled_recovery_watcher(&map, &deps, &peers.host, &cancel);
    recovery_tx
        .send(Some(recovery_failure(1)))
        .expect("trigger OpenH264 last-candidate recovery");
    wait_for_condition("OpenH264 full-chain recovery has not committed yet", || {
        map.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&1)
            .is_some_and(|entry| {
                entry.generation > initial_generation
                    && entry.active_rebuild_owner.is_none()
                    && !entry.rebuild_retry_in_flight
                    && !entry.runner.is_budget_paused()
            })
    })
    .await;
    assert_eq!(control.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(hook.recovery_claim_calls(), 1);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("subordinate display recovered via OpenH264");
        assert_eq!(entry.config_generation, 1);
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert_eq!(entry.effective.codec, VideoCodecKind::H264);
        assert!(!entry.effective.hw_accelerated);
        assert!(!entry.prefer_hw);
        assert!(entry.pending_sync.is_none());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
    peers.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_retry_claim_rejects_stale_config_generation() {
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let _fixture = Wave8Fixture::insert_h264(&map, &cancel);
    let generation = {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&1)
            .expect("backoff retry subordinate display");
        let generation = entry.generation;
        entry.config_generation = 2;
        entry.pending_sync = Some(
            PendingSubordinateSync::new(
                entry.requested_codec,
                entry.prefer_hw,
                wave8_config(),
                wave8_peer_caps(),
                vec![test_descriptor(1, 64, 64)],
            )
            .with_requires_rebuild(false),
        );
        generation
    };

    let outcome = map.claim_recovery(1, generation, Some(1));
    assert!(matches!(outcome, super::RecoveryClaim::StaleConfig));
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("stale retry must not modify latest subordinate display");
        assert_eq!(entry.config_generation, 2);
        assert!(entry.active_rebuild_owner.is_none());
        assert!(!entry.rebuild_retry_in_flight);
        assert!(
            entry
                .pending_sync
                .as_ref()
                .is_some_and(|pending| !pending.requires_rebuild)
        );
        assert!(!entry.runner.is_budget_paused());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_recovery_pending_inplace_retry_cannot_release_in_flight() {
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let _fixture = Wave8Fixture::insert_h264(&map, &cancel);
    let generation = {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&1)
            .expect("inplace pending subordinate display");
        entry.pending_sync = Some(
            PendingSubordinateSync::new(
                entry.requested_codec,
                entry.prefer_hw,
                wave8_config(),
                wave8_peer_caps(),
                vec![test_descriptor(1, 64, 64)],
            )
            .with_requires_rebuild(false),
        );
        entry.runner.set_budget_paused(true);
        entry.generation
    };
    let task_id = match map.claim_recovery(1, generation, None) {
        super::RecoveryClaim::Acquired(_, task_id) => task_id,
        _ => panic!("inplace pending should be claimable by recovery claim"),
    };

    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let before = entries
            .get(&1)
            .expect("subordinate display pending retry")
            .enc_cfg
            .clone();
        super::retry_pending_inplace(
            &mut entries,
            &std::collections::HashSet::from([1]),
            &ghostdesk_domain::stream::plan_display_budgets(500, 2, 60),
        );
        let entry = entries
            .get(&1)
            .expect("inplace retry must not clear rebuild state");
        assert_eq!(entry.enc_cfg, before);
        assert_eq!(entry.active_rebuild_owner, Some(task_id));
        assert!(entry.rebuild_retry_in_flight);
        assert!(
            entry
                .pending_sync
                .as_ref()
                .is_some_and(|pending| pending.requires_rebuild)
        );
        assert!(entry.runner.is_budget_paused());
    }

    map.rebalance();
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("rebalance must not prematurely resume faulted runner");
        assert_eq!(entry.active_rebuild_owner, Some(task_id));
        assert!(entry.rebuild_retry_in_flight);
        assert!(entry.runner.is_budget_paused());
    }

    let config_generation = map
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&1)
        .expect("exhausted retry subordinate display")
        .config_generation;
    let action = map.complete_recovery_exhaustion(1, generation, config_generation, task_id, 1);
    assert!(matches!(action, super::RecoveryExhaustionAction::Retry(_)));
    let retry_task_id = match map.claim_recovery(1, generation, Some(config_generation)) {
        super::RecoveryClaim::Acquired(snapshot, retry_task_id) => {
            assert_eq!(snapshot.config_generation, config_generation);
            assert!(
                snapshot
                    .pending_sync
                    .as_ref()
                    .is_some_and(|pending| pending.requires_rebuild)
            );
            retry_task_id
        }
        _ => panic!("pending after current round exhaustion must not misclassify itself as Busy"),
    };
    assert_ne!(retry_task_id, task_id);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("recovery must remain allowed after exhaustion");
        assert_eq!(entry.active_rebuild_owner, Some(retry_task_id));
        assert!(entry.rebuild_retry_in_flight);
        assert!(entry.runner.is_budget_paused());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requires_rebuild_pending_is_never_downgraded_to_inplace() {
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let _fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&1)
            .expect("subordinate display pending rebuild");
        entry.pending_sync = Some(
            PendingSubordinateSync::new(
                entry.requested_codec,
                entry.prefer_hw,
                wave8_config(),
                wave8_peer_caps(),
                vec![test_descriptor(1, 64, 64)],
            )
            .with_requires_rebuild(true),
        );
        let before = entry.enc_cfg.clone();
        super::retry_pending_inplace(
            &mut entries,
            &std::collections::HashSet::from([1]),
            &ghostdesk_domain::stream::plan_display_budgets(500, 2, 60),
        );
        let entry = entries
            .get(&1)
            .expect("rebuild pending subordinate display");
        assert_eq!(entry.enc_cfg, before);
        assert!(
            entry
                .pending_sync
                .as_ref()
                .is_some_and(|pending| pending.requires_rebuild),
            "pending requiring rebuild must not be cleared by Reconfigure"
        );
    }
    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_rebuild_failure_preserves_latest_inplace_configuration() {
    let map = wave8_map();
    let cancel = CancellationToken::new();
    let _fixture = Wave8Fixture::insert_h264_hardware(&map, &cancel);
    let task_id = 41;
    {
        let mut entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&1)
            .expect("latest inplace-configured subordinate display");
        entry.config_generation = 2;
        entry.enc_cfg.width = 128;
        entry.enc_cfg.height = 128;
        entry.active_rebuild_owner = Some(task_id);
        entry.rebuild_retry_in_flight = true;
        entry.runner.set_budget_paused(false);
    }
    let stale = PendingSubordinateSync::new(
        VideoCodecKind::Hevc,
        true,
        wave8_config(),
        wave8_peer_caps(),
        vec![test_descriptor(1, 64, 64)],
    );
    map.fail_rebuild_owner(1, task_id, 1, stale);
    {
        let entries = map.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get(&1)
            .expect("stale failure must not corrupt latest subordinate display");
        assert_eq!(entry.config_generation, 2);
        assert_eq!(entry.requested_codec, VideoCodecKind::H264);
        assert_eq!((entry.enc_cfg.width, entry.enc_cfg.height), (128, 128));
        assert!(entry.pending_sync.is_none());
        assert!(entry.active_rebuild_owner.is_none());
        assert!(!entry.rebuild_retry_in_flight);
        assert_eq!(entry.rebuild_retry_attempts, 0);
        assert!(entry.next_rebuild_retry_at.is_none());
        assert!(!entry.runner.is_budget_paused());
    }

    cancel.cancel();
    map.shutdown_all(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .await;
}

#[path = "../shared/cursor_wave13_unit_shared.rs"]
mod wave13_contract;
