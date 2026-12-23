//! @author kongweiguang

use super::*;
use ghostdesk_application::{
    ControlMessage, StreamNegotiation,
    ports::{
        media::{DecodedFrame, PixelFormat, VideoDecoder},
        transport::*,
    },
};
use ghostdesk_domain::{
    ChromaSubsampling, ColorDepth, SessionGeneration, StreamProfile, VideoCodecKind,
};

#[test]
fn only_unknown_resets_invalidate_all_displays() {
    let mut primary = ViewerFrameRecoveryGate::new();
    let mut secondary = HashMap::from([(2, ViewerFrameRecoveryGate::new())]);
    let mut sequences = DisplayWireSeqTracker::new();
    for display in 0..3 {
        sequences.observe(display, 42);
    }
    let now = Instant::now();
    assert!(recover_stream(
        Some(1),
        0,
        &mut primary,
        &mut secondary,
        &mut sequences,
        1,
        now
    ));
    assert!(!primary.is_awaiting_idr());
    assert!(secondary[&1].is_awaiting_idr());
    assert!(!secondary[&2].is_awaiting_idr());
    assert_eq!(sequences.last_seq(0), Some(42));
    assert_eq!(sequences.last_seq(1), None);
    assert_eq!(sequences.last_seq(2), Some(42));
    assert!(recover_stream(
        None,
        0,
        &mut primary,
        &mut secondary,
        &mut sequences,
        1,
        now
    ));
    assert!(primary.is_awaiting_idr());
    assert!(secondary[&2].is_awaiting_idr());
    assert_eq!(sequences.last_seq(0), None);
    assert_eq!(sequences.last_seq(2), None);
}

#[test]
fn first_frame_idr_retry_delay_grows_linearly_and_caps() {
    assert_eq!(first_frame_idr_retry_delay(0), Duration::from_secs(1));
    assert_eq!(first_frame_idr_retry_delay(1), Duration::from_secs(1));
    assert_eq!(first_frame_idr_retry_delay(2), Duration::from_secs(2));
    assert_eq!(first_frame_idr_retry_delay(3), Duration::from_secs(3));
    assert_eq!(first_frame_idr_retry_delay(5), Duration::from_secs(5));
    assert_eq!(first_frame_idr_retry_delay(99), FIRST_FRAME_IDR_RETRY_CAP);
}

struct ImmediateFrameDecoder;

impl ghostdesk_application::ports::media::VideoDecoder for ImmediateFrameDecoder {
    fn kind(&self) -> ghostdesk_domain::VideoCodecKind {
        ghostdesk_domain::VideoCodecKind::H264
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn decode(
        &mut self,
        frame: &EncodedFrame,
    ) -> Result<Option<ghostdesk_application::ports::media::DecodedFrame>, AppError> {
        Ok(Some(ghostdesk_application::ports::media::DecodedFrame {
            frame_seq: frame.header.frame_seq,
            capture_timestamp_us: 0,
            decode_time_us: 0,
            width: 2,
            height: 2,
            stride: 8,
            pixel_format: ghostdesk_application::ports::media::PixelFormat::Bgra8,
            data: vec![0; 16],
        }))
    }

    fn flush(&mut self) {}
}

fn test_encoded_frame(frame_seq: u64) -> EncodedFrame {
    let flags = FrameFlags::empty()
        .with(FrameFlags::KEY_FRAME)
        .with(FrameFlags::END_OF_ACCESS_UNIT);
    let header = ghostdesk_protocol::VideoFrameHeader::new(
        frame_seq,
        0,
        0,
        ghostdesk_protocol::WireVideoCodec::H264,
        flags,
        4,
    );
    let bytes = header.to_bytes().expect("encode frame header");
    EncodedFrame {
        header: ghostdesk_protocol::VideoFrameHeader::decode(&bytes).expect("decode frame header"),
        payload: vec![0, 0, 0, 1, 0x65],
    }
}

#[tokio::test]
async fn first_frame_idr_retry_is_periodic_and_stops_on_first_decoded_frame() {
    let runner = ViewerMediaRunner::spawn(Box::new(ImmediateFrameDecoder), 8, None)
        .expect("spawn viewer media runner");
    let runner_arc = Arc::new(Mutex::new(Some(runner)));
    let cancel = CancellationToken::new();
    let first_frame_stop = CancellationToken::new();
    let (request_tx, mut request_rx) = tokio::sync::mpsc::channel::<()>(32);
    let retry_task = tokio::spawn(run_first_frame_idr_retry_loop(
        Arc::clone(&runner_arc),
        cancel.clone(),
        first_frame_stop.clone(),
        |_| Duration::from_millis(15),
        move || {
            let _ = request_tx.try_send(());
        },
    ));

    tokio::time::timeout(Duration::from_secs(1), request_rx.recv())
        .await
        .expect("initial first-frame IDR request timed out")
        .expect("request count channel closed");
    tokio::time::timeout(Duration::from_secs(1), request_rx.recv())
        .await
        .expect("periodic first-frame IDR retry timed out")
        .expect("request count channel closed");

    {
        let guard = runner_arc.lock().unwrap_or_else(|p| p.into_inner());
        let runner = guard.as_ref().expect("runner still active");
        assert!(runner.try_submit_encoded(test_encoded_frame(1)));
    }
    let decode_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let decoded = runner_arc
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map_or(0, |runner| runner.stats().decoded_frames);
        if decoded > 0 {
            break;
        }
        assert!(
            Instant::now() < decode_deadline,
            "mock decoder should have produced first frame"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    first_frame_stop.cancel();
    tokio::time::timeout(Duration::from_millis(300), retry_task)
        .await
        .expect("retry task must exit immediately after first frame arrives")
        .expect("retry task exited abnormally");

    while request_rx.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        request_rx.try_recv().is_err(),
        "must not continue sending RequestIdr after first frame decoded and stopped"
    );

    let runner_to_stop = runner_arc.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(mut runner) = runner_to_stop {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = runner.shutdown(ghostdesk_application::ShutdownDeadline::from_timeout(
                Duration::from_secs(2),
            ));
        })
        .await;
    }
}

#[derive(Default)]
struct RecordingTelemetryPeer {
    sent_control: Mutex<Vec<ControlMessage>>,
}

impl RecordingTelemetryPeer {
    fn sent(&self) -> Vec<ControlMessage> {
        self.sent_control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl PeerTransport for RecordingTelemetryPeer {
    fn remote_endpoint_id(&self) -> ghostdesk_domain::EndpointIdentity {
        ghostdesk_domain::EndpointIdentity::parse("gd1peera00010").expect("peer endpoint")
    }

    fn stats(&self) -> PeerConnectionStats {
        PeerConnectionStats::default()
    }

    async fn send_control(&self, message: &ControlMessage) -> Result<(), AppError> {
        self.sent_control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(message.clone());
        Ok(())
    }

    async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
        Ok(None)
    }

    async fn send_datagram(
        &self,
        _packet: &ghostdesk_protocol::DatagramPacket,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn recv_datagram(&self) -> Result<Option<ghostdesk_protocol::DatagramPacket>, AppError> {
        Ok(None)
    }

    async fn send_video_frame(
        &self,
        _header: &ghostdesk_protocol::VideoFrameHeader,
        _payload: &[u8],
    ) -> Result<(), AppError> {
        Err(AppError::Transport("unused test video plane".to_owned()))
    }

    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        Ok(None)
    }

    async fn open_bulk_stream(
        &self,
        _kind: ghostdesk_protocol::BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        Err(AppError::Transport("unused test bulk plane".to_owned()))
    }

    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(ghostdesk_protocol::BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        Ok(None)
    }

    async fn close(&self, _reason: &str, _deadline: Instant) -> Result<(), AppError> {
        Ok(())
    }
}

fn codec_negotiation(codec: VideoCodecKind) -> StreamNegotiation {
    StreamNegotiation {
        selected_codec: codec,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        width: 1280,
        height: 720,
        target_fps: 60,
        initial_bitrate_kbps: 8_000,
        display_id: 0,
        audio_enabled: false,
        true_opus_enabled: false,
        adjustment_reasons: Vec::new(),
    }
}

#[test]
fn h264_fallback_gate_is_bounded_per_generation_and_normalizes_profile() {
    let mut gate = H264FallbackGate::new();
    let generation = SessionGeneration(7);
    let now = Instant::now();
    assert!(!gate.should_request(generation, None, VideoCodecKind::Hevc, now));
    assert!(!gate.should_request(
        generation,
        Some(VideoCodecKind::H264),
        VideoCodecKind::Hevc,
        now
    ));
    assert!(!gate.should_request(
        generation,
        Some(VideoCodecKind::Hevc),
        VideoCodecKind::H264,
        now
    ));
    assert!(gate.should_request(
        generation,
        Some(VideoCodecKind::Hevc),
        VideoCodecKind::Hevc,
        now
    ));
    assert!(!gate.should_request(
        generation,
        Some(VideoCodecKind::Hevc),
        VideoCodecKind::Hevc,
        now + Duration::from_secs(30)
    ));
    assert!(!gate.should_request(
        SessionGeneration(8),
        Some(VideoCodecKind::Hevc),
        VideoCodecKind::H264,
        now + Duration::from_secs(31)
    ));
    assert!(gate.should_request(
        SessionGeneration(9),
        Some(VideoCodecKind::Hevc),
        VideoCodecKind::Hevc,
        now + Duration::from_secs(32)
    ));
    let profile = build_h264_fallback_profile(StreamProfile::office_true_color());
    assert_eq!(profile.preferred_codec, VideoCodecKind::H264);
    assert_eq!(profile.chroma, ChromaSubsampling::Yuv420);
    assert_eq!(profile.color_depth, ColorDepth::Bit8);
    assert_eq!(
        profile.target_fps,
        StreamProfile::office_true_color().target_fps
    );
}

#[tokio::test]
async fn viewer_requests_bounded_h264_fallback_after_failed_codec_switch() {
    let runner = ViewerMediaRunner::spawn_lazy_with_rebuilder(
        true,
        8,
        None,
        Box::new(|_codec, _prefer_hw| {
            Err(AppError::Media(
                "simulated unavailable HEVC decoder".to_owned(),
            ))
        }),
    )
    .expect("spawn lazy runner");
    let runner_arc = Arc::new(Mutex::new(Some(runner)));
    {
        let guard = runner_arc.lock().unwrap_or_else(|p| p.into_inner());
        let runner = guard.as_ref().expect("runner present");
        let flags = FrameFlags::empty()
            .with(FrameFlags::KEY_FRAME)
            .with(FrameFlags::END_OF_ACCESS_UNIT);
        let header = ghostdesk_protocol::VideoFrameHeader::new(
            1,
            0,
            0,
            ghostdesk_protocol::WireVideoCodec::Hevc,
            flags,
            6,
        );
        let bytes = header.to_bytes().expect("encode frame header");
        let frame = EncodedFrame {
            header: ghostdesk_protocol::VideoFrameHeader::decode(&bytes)
                .expect("decode frame header"),
            payload: vec![0, 0, 0, 1, 0x26, 0x01],
        };
        assert!(runner.try_submit_encoded(frame));
    }
    let failed_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let failed = runner_arc
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(ViewerMediaRunner::failed_codec_switch);
        if failed == Some(VideoCodecKind::Hevc) {
            break;
        }
        assert!(
            Instant::now() < failed_deadline,
            "relay runner must record blocked HEVC codec switch"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let session = make_termination_test_session();
    let transport = Arc::new(RecordingTelemetryPeer::default());
    let active_negotiated = Arc::new(Mutex::new(codec_negotiation(VideoCodecKind::Hevc)));
    let cancel = CancellationToken::new();
    let generation = session.snapshot().generation;
    let task = spawn_telemetry_and_watchdog_task(TelemetryTaskArgs {
        session: Arc::clone(&session),
        transport: Arc::clone(&transport) as Arc<dyn PeerTransport>,
        runner_arc: Arc::clone(&runner_arc),
        active_negotiated,
        hw_decoder: Arc::new(AtomicBool::new(false)),
        rx_bytes_counter: Arc::new(AtomicU64::new(0)),
        clock_sync: Arc::new(ClockSyncFilter::new()),
        encode_timing: Arc::new(EncodeTimingTracker::new()),
        last_decoded_activity_us: Arc::new(AtomicU64::new(0)),
        idr_dispatcher: IdrRequestDispatcher::new(),
        generation,
        cancel: cancel.clone(),
        first_frame_stop: CancellationToken::new(),
    });
    let send_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let sent = transport.sent();
        if !sent.is_empty() {
            assert_eq!(
                sent.len(),
                1,
                "a session generation may request fallback negotiation only once"
            );
            let profile = sent
                .iter()
                .find_map(|message| match message {
                    ControlMessage::UpdateProfile(profile) => Some(profile.clone()),
                    _ => None,
                })
                .expect("outbound control message must be UpdateProfile");
            assert_eq!(profile.preferred_codec, VideoCodecKind::H264);
            assert_eq!(profile.chroma, ChromaSubsampling::Yuv420);
            assert_eq!(profile.color_depth, ColorDepth::Bit8);
            assert!(
                !sent
                    .iter()
                    .any(|m| matches!(m, ControlMessage::RequestIdr { .. }))
            );
            break;
        }
        assert!(
            Instant::now() < send_deadline,
            "must proactively send H.264 fallback negotiation request after decode stall"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        transport
            .sent()
            .iter()
            .filter(|m| matches!(m, ControlMessage::UpdateProfile(_)))
            .count(),
        1,
        "must not resend H.264 fallback request across telemetry intervals"
    );
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    let runner_to_stop = runner_arc.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(mut runner) = runner_to_stop {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = runner.shutdown(ghostdesk_application::ShutdownDeadline::from_timeout(
                Duration::from_secs(2),
            ));
        })
        .await;
    }
}

struct HardwareH264StubDecoder;

impl VideoDecoder for HardwareH264StubDecoder {
    fn kind(&self) -> VideoCodecKind {
        VideoCodecKind::H264
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn decode(&mut self, frame: &EncodedFrame) -> Result<Option<DecodedFrame>, AppError> {
        Ok(Some(DecodedFrame {
            frame_seq: frame.header.frame_seq,
            capture_timestamp_us: 0,
            decode_time_us: 0,
            width: 2,
            height: 2,
            stride: 8,
            pixel_format: PixelFormat::Bgra8,
            data: vec![0; 16],
        }))
    }

    fn flush(&mut self) {}
}

#[tokio::test]
async fn disabling_hardware_decode_rebuilds_active_secondary_decoders() {
    let old_runner = ViewerMediaRunner::spawn(Box::new(HardwareH264StubDecoder), 8, None)
        .expect("spawn hardware stub runner");
    assert!(old_runner.try_submit_encoded(test_encoded_frame(1)));
    let decode_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let stats = old_runner.stats();
        if stats.decoded_frames > 0 {
            assert!(stats.decoder_hardware);
            assert!(stats.prefer_hardware);
            break;
        }
        assert!(
            Instant::now() < decode_deadline,
            "stub runner should decode"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let secondary_decoders = Arc::new(Mutex::new(HashMap::from([(1u16, old_runner)])));
    let session = make_termination_test_session();
    let transport: Arc<dyn PeerTransport> = Arc::new(RecordingTelemetryPeer::default());
    let runner_arc = Arc::new(Mutex::new(None));
    let active_negotiated = Arc::new(Mutex::new(codec_negotiation(VideoCodecKind::H264)));
    let cancel = CancellationToken::new();
    let generation = session.snapshot().generation;
    let termination = Arc::new(ViewerTerminationCoordinator::new(
        Arc::clone(&session),
        generation,
        Arc::clone(&runner_arc),
        Arc::clone(&secondary_decoders),
        cancel.clone(),
    ));
    let args = super::control::ViewerControlRxArgs {
        session,
        transport,
        runner_arc,
        active_negotiated,
        hw_decoder: Arc::new(AtomicBool::new(true)),
        last_applied_prefer_hw: Arc::new(AtomicBool::new(true)),
        secondary_decoders: Arc::clone(&secondary_decoders),
        reset_recovery_gate: Arc::new(AtomicBool::new(false)),
        clock_sync: Arc::new(ClockSyncFilter::new()),
        idr_dispatcher: IdrRequestDispatcher::new(),
        generation,
        cancel,
        termination,
    };
    super::control::rebuild_secondary_decoders(&args, false).await;
    let stats = {
        let map = secondary_decoders.lock().unwrap_or_else(|p| p.into_inner());
        map.get(&1).expect("secondary runner present").stats()
    };
    assert!(
        !stats.prefer_hardware,
        "new secondary display decoder must install software decode preference"
    );
    assert!(
        !stats.decoder_hardware,
        "must not retain stale hardware decode acceleration state after rebuild"
    );
    let runners: Vec<ViewerMediaRunner> = secondary_decoders
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, runner)| runner)
        .collect();
    for mut runner in runners {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = runner.shutdown(ghostdesk_application::ShutdownDeadline::from_timeout(
                Duration::from_secs(2),
            ));
        })
        .await;
    }
}

#[tokio::test]
async fn manual_reconnect_early_failure_surfaces_error_through_bridge() {
    use ghostdesk_ui::SessionCommandBridge as _;

    let session = make_termination_test_session();
    session.force_relay.store(true, Ordering::Release);
    let bridge = crate::session_bridge::DesktopSessionBridge::new(Arc::clone(&session));
    bridge.reconnect().expect("manual reconnect dispatch");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(error) = bridge.take_reconnect_error() {
            assert!(
                error.contains(crate::viewer_force_relay::FORCE_RELAY_UNAVAILABLE_REASON),
                "early reconnect failure must report readable relay-unavailable reason: {error}"
            );
            assert!(
                bridge.take_reconnect_error().is_none(),
                "error slot must be consumed once to avoid repeated popups on subsequent polls"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "early reconnect failure must promptly wake UI and report error"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn video_stream_termination_reason_surfaces_unexpected_eof_and_transport_errors() {
    assert!(
        video_stream_termination_reason(&Ok(Some(VideoRecvEvent::StreamReset {
            display_id: Some(0),
        })))
        .is_none()
    );
    let eof_reason = video_stream_termination_reason(&Ok::<Option<VideoRecvEvent>, AppError>(None))
        .expect("EOF must not be collapsed into silent success");
    assert_eq!(
        eof_reason,
        "The remote stopped sending video; the connection was interrupted"
    );
    let err_reason = video_stream_termination_reason(&Err::<Option<VideoRecvEvent>, AppError>(
        AppError::Transport("video transport closed".to_owned()),
    ))
    .expect("transport error must surface a reason");
    assert!(err_reason.starts_with("Failed to receive the remote video: "));
    assert!(err_reason.contains("video transport closed"));
}

struct TerminationTestEndpoint {
    local_id: ghostdesk_domain::EndpointIdentity,
}

#[async_trait::async_trait]
impl ghostdesk_application::ports::transport::TransportEndpoint for TerminationTestEndpoint {
    fn local_endpoint_id(&self) -> ghostdesk_domain::EndpointIdentity {
        self.local_id.clone()
    }

    async fn apply_relay_policy(
        &self,
        _policy: ghostdesk_application::ports::transport::RelayPolicy,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn connect(
        &self,
        _target: ghostdesk_application::ports::transport::PeerAddress,
        _deadline: Instant,
    ) -> Result<Box<dyn ghostdesk_application::ports::transport::PeerTransport>, AppError> {
        Err(AppError::Transport("unused test endpoint".to_owned()))
    }

    async fn accept(
        &self,
    ) -> Result<Box<dyn ghostdesk_application::ports::transport::PeerTransport>, AppError> {
        Err(AppError::Transport("unused test endpoint".to_owned()))
    }

    async fn shutdown(&self, _deadline: Instant) -> Result<(), AppError> {
        Ok(())
    }
}

fn make_termination_test_session() -> Arc<LiveViewerSession> {
    let local_id = ghostdesk_domain::EndpointIdentity::parse("gd1local00010").expect("local id");
    let target_id = ghostdesk_domain::EndpointIdentity::parse("gd1peera00010").expect("peer id");
    let endpoint = Arc::new(TerminationTestEndpoint {
        local_id: local_id.clone(),
    });
    LiveViewerSession::create(crate::viewer_session::ViewerSessionInit {
        device_name: "reg-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint,
        request: ghostdesk_application::ViewerConnectRequest {
            target: ghostdesk_application::ports::transport::PeerAddress::from_endpoint(target_id),
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: ghostdesk_domain::StreamProfile::balanced(),
            auth_method: ghostdesk_application::AuthMethod::TemporaryPin,
            credential: Vec::new(),
            capabilities: ghostdesk_protocol::CodecCapabilities::baseline(),
            client_name: "issue24-test".to_owned(),
            client_os: ghostdesk_domain::DeviceOs::Windows,
        },
        file_transfer: Arc::new(ghostdesk_application::FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: std::env::temp_dir(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create idle viewer session")
}

fn make_test_termination_coordinator(
    session: &Arc<LiveViewerSession>,
    cancel: CancellationToken,
) -> Arc<ViewerTerminationCoordinator> {
    Arc::new(ViewerTerminationCoordinator::new(
        Arc::clone(session),
        session.snapshot().generation,
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(HashMap::new())),
        cancel,
    ))
}

#[tokio::test]
async fn unexpected_video_eof_notifies_orchestrator_and_surfaces_failure_reason() {
    let session = make_termination_test_session();
    let initial = session.snapshot();
    let runner_arc = Arc::new(Mutex::new(None));
    let secondary_decoders = Arc::new(Mutex::new(HashMap::new()));
    let cancel = CancellationToken::new();
    let reason = video_stream_termination_reason(&Ok::<Option<VideoRecvEvent>, AppError>(None))
        .expect("EOF reason");
    let coordinator = ViewerTerminationCoordinator::new(
        Arc::clone(&session),
        initial.generation,
        Arc::clone(&runner_arc),
        Arc::clone(&secondary_decoders),
        cancel.clone(),
    );
    let closed = coordinator
        .finish_remote_termination(reason)
        .await
        .expect("EOF termination must close and report the session");
    assert_eq!(closed.phase, ghostdesk_domain::SessionPhase::Closed);
    assert!(cancel.is_cancelled());
    let failed = session.snapshot();
    assert_eq!(failed.phase, ghostdesk_domain::SessionPhase::Failed);
    assert!(
        failed.last_error.as_deref()
            == Some("The remote stopped sending video; the connection was interrupted"),
        "unexpected video EOF must surface readable last_error: {:?}",
        failed.last_error
    );

    assert!(
        !session.record_remote_failure_once(
            closed.generation,
            "late same-generation reason".to_owned(),
        ),
        "must not overwrite initial failure once recorded for the same generation"
    );
    let duplicate_coordinator = ViewerTerminationCoordinator::new(
        Arc::clone(&session),
        closed.generation,
        Arc::clone(&runner_arc),
        Arc::clone(&secondary_decoders),
        CancellationToken::new(),
    );
    let second_closed = duplicate_coordinator
        .finish_remote_termination("late control stream reason".to_owned())
        .await
        .expect("duplicate same-generation teardown should still return current terminal snapshot");
    assert_eq!(second_closed.phase, ghostdesk_domain::SessionPhase::Closed);
    let still = session.snapshot();
    assert_eq!(still.phase, ghostdesk_domain::SessionPhase::Failed);
    assert!(
        still.last_error.as_deref().is_some_and(|e| e
            == "The remote stopped sending video; the connection was interrupted"
            && !e.contains("late control stream reason")),
        "first failure reason must be preserved: {:?}",
        still.last_error
    );
}

#[tokio::test]
async fn first_frame_idr_retry_stops_when_session_cancel_token_cancels() {
    let runner = ViewerMediaRunner::spawn(Box::new(ImmediateFrameDecoder), 8, None)
        .expect("spawn viewer media runner");
    let runner_arc = Arc::new(Mutex::new(Some(runner)));
    let cancel = CancellationToken::new();
    let first_frame_stop = CancellationToken::new();
    let (request_tx, mut request_rx) = tokio::sync::mpsc::channel::<()>(16);
    let retry_task = tokio::spawn(run_first_frame_idr_retry_loop(
        Arc::clone(&runner_arc),
        cancel.clone(),
        first_frame_stop,
        |attempt| Duration::from_millis(u64::from(attempt.min(50))),
        move || {
            let _ = request_tx.try_send(());
        },
    ));
    tokio::time::timeout(Duration::from_secs(1), request_rx.recv())
        .await
        .expect("timed out waiting for first periodic request")
        .expect("request channel closed");
    cancel.cancel();
    tokio::time::timeout(Duration::from_millis(250), retry_task)
        .await
        .expect("retry task must exit immediately after session cancellation")
        .expect("retry task exited abnormally");
    while request_rx.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        request_rx.try_recv().is_err(),
        "must not keep sending RequestIdr after session cancellation"
    );
    let runner_to_stop = runner_arc.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(mut runner) = runner_to_stop {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = runner.shutdown(ghostdesk_application::ShutdownDeadline::from_timeout(
                Duration::from_secs(2),
            ));
        })
        .await;
    }
}

#[tokio::test]
async fn local_disconnect_never_records_video_eof_failure() {
    let session = make_termination_test_session();
    session.closed_by_user.store(true, Ordering::Release);
    let coordinator = make_test_termination_coordinator(&session, CancellationToken::new());
    assert!(
        coordinator
            .handle_video_stream_end(Ok(None))
            .await
            .is_none(),
        "video EOF must not trigger teardown when closed_by_user is true"
    );
    assert!(
        session
            .remote_failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none(),
        "user-initiated close must not record remote_failure"
    );

    let session = make_termination_test_session();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let coordinator = make_test_termination_coordinator(&session, cancel);
    assert!(
        coordinator
            .handle_video_stream_end(Err(AppError::Transport("local cancel".to_owned())))
            .await
            .is_none(),
        "video stream error must not trigger teardown after session cancellation"
    );
    assert!(
        session
            .remote_failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none(),
        "local cancellation must not record remote_failure"
    );
}

#[tokio::test]
async fn service_takeover_auto_reconnect_survives_concurrent_video_eof() {
    let session = make_termination_test_session();
    let coordinator = make_test_termination_coordinator(&session, CancellationToken::new());
    coordinator.mark_service_takeover_auto_reconnect();
    let closed = coordinator
        .handle_video_stream_end(Ok(None))
        .await
        .expect("video EOF should tear down and close old connection");
    assert_eq!(closed.phase, ghostdesk_domain::SessionPhase::Closed);
    assert!(
        session
            .service_takeover_reconnecting
            .load(Ordering::Acquire),
        "service hosting takeover must enter Reconnecting transitional state"
    );
    assert!(
        session.auto_reconnect_in_flight.load(Ordering::Acquire),
        "service hosting takeover must start single-flight auto-reconnect"
    );
    assert!(
        session
            .remote_failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none(),
        "service hosting takeover must not write remote_failure error card"
    );
    session.closed_by_user.store(true, Ordering::Release);
}

#[tokio::test]
async fn control_closing_reason_takes_priority_over_concurrent_video_eof() {
    let session = make_termination_test_session();
    let coordinator = make_test_termination_coordinator(&session, CancellationToken::new());
    let video_coordinator = Arc::clone(&coordinator);
    let video_task =
        tokio::spawn(async move { video_coordinator.handle_video_stream_end(Ok(None)).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let control_closed = coordinator
        .handle_control_termination("explicit remote close reason".to_owned())
        .await;
    let video_closed = video_task
        .await
        .expect("video termination task should finish cleanly");
    assert!(
        control_closed.is_some() || video_closed.is_some(),
        "racing terminations must execute unified teardown exactly once"
    );
    let failed = session.snapshot();
    assert_eq!(failed.phase, ghostdesk_domain::SessionPhase::Failed);
    let last_error = failed.last_error.as_deref().unwrap_or_default();
    assert!(
        last_error.contains("explicit remote close reason"),
        "explicit control-stream close reason should take precedence over video EOF: {last_error}"
    );
    assert!(
        !last_error.contains("The remote stopped sending video"),
        "when control-stream reason wins, must not mix in generic video-disconnect reason: {last_error}"
    );
}
