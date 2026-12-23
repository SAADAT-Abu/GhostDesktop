//! @author kongweiguang

#[path = "session_pumps_vram.rs"]
mod vram;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, CodecCapabilities, ControlMessage, HostSessionOrchestrator, SessionTopologySyncState,
    StreamNegotiation,
    ports::media::{AudioFrame, DisplayInfo, EncoderConfig, InputInjector},
    resolve_h264_profile_hint,
};
use ghostdesk_domain::{SessionId, StreamProfile, VideoCodecKind};
use ghostdesk_media::{
    AudioCapturerFactory, CaptureFactory, EffectiveVideoFormat, FrameBufferPool, HostMediaConfig,
    HostMediaRunner, capture::is_display_resolution_drifted, has_audio_capture_endpoint,
};
use ghostdesk_protocol::{DatagramPacket, DisplayDescriptor};
use ghostdesk_transport::{AbrConfig, AbrController, IrohPeerTransport};
use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::{
    SessionPumpDeps,
    session_cursor::{CursorPublisher, CursorTransport},
    subordinate::SubordinateDisplayMap,
};
use crate::{
    host_ext_handlers::WebRtcSessionSlot, host_net_diag::default_platform_capture_backend_label,
};

pub(super) fn spawn_cursor_publisher(
    peer: Arc<IrohPeerTransport>,
    slot: WebRtcSessionSlot,
    cancel: CancellationToken,
) -> (CursorPublisher, JoinHandle<()>) {
    let transport: CursorTransport = Arc::new(move |message| {
        let peer = Arc::clone(&peer);
        let slot = slot.clone();
        Box::pin(async move { slot.send_control_prefer_p2p(&peer, &message).await.is_ok() })
    });
    CursorPublisher::spawn(transport, 64, cancel)
}

pub fn build_negotiated_stream_profile(
    base: &StreamProfile,
    negotiated: &StreamNegotiation,
) -> StreamProfile {
    let mut profile = base.clone();
    profile.preferred_codec = negotiated.selected_codec;
    profile.chroma = negotiated.chroma;
    profile.color_depth = negotiated.color_depth;
    profile.target_fps = negotiated.target_fps.clamp(1, 240);
    profile.audio_enabled = negotiated.audio_enabled;
    let init_kbps = negotiated.initial_bitrate_kbps.max(256);
    profile.min_bitrate_kbps = base.min_bitrate_kbps.min(init_kbps).max(256);
    profile.max_bitrate_kbps = base
        .max_bitrate_kbps
        .max(init_kbps)
        .max(profile.min_bitrate_kbps);
    profile
}

pub fn build_negotiated_abr_controller(
    base: &StreamProfile,
    negotiated: &StreamNegotiation,
) -> AbrController {
    let negotiated_profile = build_negotiated_stream_profile(base, negotiated);
    let mut cfg = AbrConfig::from_profile(&negotiated_profile);
    cfg.initial_bitrate_kbps = negotiated
        .initial_bitrate_kbps
        .clamp(cfg.min_bitrate_kbps, cfg.max_bitrate_kbps);
    AbrController::new(cfg)
}

pub(crate) struct StartedHostMedia {
    pub runner: HostMediaRunner,
    pub effective: EffectiveVideoFormat,
    pub encoder_config: EncoderConfig,
    pub hw_encode: bool,
    pub capture_backend: &'static str,
}

pub(crate) async fn start_host_media_runner_with_meta(
    deps: &SessionPumpDeps,
    codec: VideoCodecKind,
    enc_cfg: EncoderConfig,
    media_config: HostMediaConfig,
    pool: FrameBufferPool,
    peer_capabilities: &CodecCapabilities,
) -> Result<StartedHostMedia, AppError> {
    let h264_hint = resolve_h264_profile_hint(peer_capabilities);
    let request = ghostdesk_media::EncoderSelectionRequest::new(
        codec,
        enc_cfg,
        deps.prefer_hardware_encoder,
        peer_capabilities.supported_codecs.clone(),
        h264_hint,
    );
    start_host_media_runner_with_request(deps, request, media_config, pool).await
}

pub(crate) async fn start_host_media_runner_with_request(
    deps: &SessionPumpDeps,
    request: ghostdesk_media::EncoderSelectionRequest,
    media_config: HostMediaConfig,
    pool: FrameBufferPool,
) -> Result<StartedHostMedia, AppError> {
    let prefer_hw = request.prefer_hardware;
    let prefer_vram = deps.prefer_vram_zero_copy && request.resume_after.is_none();
    let capturer_factory = Arc::clone(&deps.capturer_factory);
    let encoder_override = deps.encoder_override.clone();
    let h264_hint = request.h264_profile_hint;

    tokio::task::spawn_blocking(move || {
        if prefer_vram
            && let Some(started) = vram::try_spawn_zero_copy_host_runner(
                prefer_vram,
                prefer_hw,
                request.codec,
                &request.config,
                h264_hint,
                &media_config,
                &pool,
            )
        {
            return Ok(started);
        }

        let selected = ghostdesk_media::select_encoder(&request, encoder_override.as_ref(), None)?;
        let effective = selected.effective;
        let encoder_config = selected.config;
        let hw_encode = effective.hw_accelerated;
        let encoder = selected.encoder;
        let display_id = media_config.initial_display_id;
        let requested_cursor_mode = media_config.cursor_capture_mode;
        let pool_for_cap = pool.clone();
        let runner = HostMediaRunner::spawn_validated_with_capturer_builder(
            move || {
                let mut capturer = (capturer_factory)(display_id, pool_for_cap.clone())?;
                match capturer.set_cursor_capture_mode(requested_cursor_mode) {
                    Ok(_) => Ok(capturer),
                    Err(AppError::InvalidState(_))
                        if capturer.backend_label() == Some("PipeWire") =>
                    {
                        drop(capturer);
                        CaptureFactory::create_with_cursor_mode(
                            Some(display_id),
                            pool_for_cap,
                            requested_cursor_mode,
                        )
                        .map(|(_, capturer)| capturer)
                    }
                    Err(err) => Err(err),
                }
            },
            encoder,
            media_config,
            Some(pool),
        )?;
        let capture_backend = runner
            .capture_backend_label()
            .unwrap_or_else(default_platform_capture_backend_label);
        Ok(StartedHostMedia {
            runner,
            effective,
            encoder_config,
            hw_encode,
            capture_backend,
        })
    })
    .await
    .map_err(|err| {
        AppError::Internal(format!(
            "Starting the headless host media pipeline in the background failed: {err}"
        ))
    })?
}

pub(crate) fn spawn_runner_bridges(
    runner: &HostMediaRunner,
    peer: Arc<IrohPeerTransport>,
    subordinate_runners: SubordinateDisplayMap,
    bridge_cancel: CancellationToken,
    runner_generation: u64,
) -> JoinHandle<()> {
    let encoded_rx = runner.encoded_receiver().clone();
    let video_cancel = bridge_cancel.clone();
    tokio::task::spawn_blocking(move || {
        while !video_cancel.is_cancelled() {
            match encoded_rx.recv_timeout(Duration::from_millis(25)) {
                Ok(frame) => {
                    if let Err(err) = subordinate_runners.send_sequenced_video_frame_owned(
                        &peer,
                        frame.header,
                        frame.payload,
                        runner_generation,
                    ) {
                        debug!("The headless host video send stream ended: {err}");
                        break;
                    }
                }
                Err(err) if err.is_timeout() => {}
                Err(_) => break,
            }
        }
    })
}

fn descriptors_to_display_infos(descriptors: &[DisplayDescriptor]) -> Vec<DisplayInfo> {
    descriptors
        .iter()
        .map(|d| DisplayInfo {
            id: d.id,
            name: d.name.clone(),
            model_name: d.model_name.clone(),
            width: d.width,
            height: d.height,
            refresh_hz: d.refresh_hz,
            x: d.x,
            y: d.y,
            is_primary: d.is_primary,
            is_virtual: d.is_virtual,
            scale_percent: d.scale_percent,
            dpi_scale_percent: d.dpi_scale_percent,
        })
        .collect()
}

pub(super) struct TopologyDriftSync {
    pub session_id: SessionId,
    pub orchestrator: Arc<HostSessionOrchestrator>,
    pub injector: Arc<Mutex<Box<dyn InputInjector>>>,
    pub allow_live_enumerate: bool,
}

pub(super) const MAX_DISPLAY_SWITCH_RETRIES: u8 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DisplaySwitchAction {
    Send,
    Confirmed,
    Exhausted,
}

pub(super) const fn display_switch_action(
    active_display_id: u16,
    target_display_id: u16,
    retries: u8,
) -> DisplaySwitchAction {
    if active_display_id == target_display_id {
        DisplaySwitchAction::Confirmed
    } else if retries >= MAX_DISPLAY_SWITCH_RETRIES {
        DisplaySwitchAction::Exhausted
    } else {
        DisplaySwitchAction::Send
    }
}

pub(super) fn settle_display_switch(
    action: DisplaySwitchAction,
    pending_display_switch: &mut Option<u16>,
    _display_switch_retries: &mut u8,
) {
    if action != DisplaySwitchAction::Send {
        *pending_display_switch = None;
    }
}

pub(super) fn sync_runner_switch_state(
    last_runner_instance_id: &mut Option<u64>,
    pending_display_switch: &mut Option<u16>,
    display_switch_retries: &mut u8,
    current_runner: Option<(u64, u16)>,
    desired_display_id: Option<u16>,
) {
    match current_runner {
        Some((instance_id, active_display_id)) if *last_runner_instance_id != Some(instance_id) => {
            *last_runner_instance_id = Some(instance_id);
            *display_switch_retries = 0;
            *pending_display_switch =
                desired_display_id.filter(|target| *target != active_display_id);
        }
        Some((_, active_display_id)) => {
            if *display_switch_retries < MAX_DISPLAY_SWITCH_RETRIES
                && let Some(target) = desired_display_id
                && (active_display_id != target || pending_display_switch.is_some())
            {
                *pending_display_switch = Some(target);
            }
        }
        None => {
            *pending_display_switch = None;
        }
    }
}

pub(super) fn effective_primary_display_id(
    runner: &Mutex<Option<HostMediaRunner>>,
    fallback: impl FnOnce() -> Option<u16>,
) -> u16 {
    runner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map_or_else(
            || fallback().unwrap_or(0),
            HostMediaRunner::active_display_id,
        )
}

pub(super) struct AbrTaskArgs {
    pub peer: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub streams: SubordinateDisplayMap,
    pub media_runner: Arc<Mutex<Option<HostMediaRunner>>>,
    pub abr: Arc<Mutex<AbrController>>,
    pub active_enc_cfg: Arc<Mutex<EncoderConfig>>,
    pub drift_sync: TopologyDriftSync,
    pub cancel: CancellationToken,
}

pub(super) fn spawn_abr_task(args: AbrTaskArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let AbrTaskArgs {
            peer,
            webrtc_slot,
            streams,
            media_runner,
            abr,
            active_enc_cfg,
            drift_sync,
            cancel,
        } = args;
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let mut last_abr_idr_at: Option<Instant> = None;
        let mut sync_state = SessionTopologySyncState::for_startup();
        let mut last_active_display = drift_sync
            .orchestrator
            .active_display_id(drift_sync.session_id);
        streams.bind_peer(&peer);
        let initial_primary_id = effective_primary_display_id(&media_runner, || {
            drift_sync
                .orchestrator
                .active_display_id(drift_sync.session_id)
        });
        streams.rebalance_with_peer(initial_primary_id, &peer);
        let mut pending_display_switch: Option<u16> = None;
        let mut display_switch_retries = 0u8;
        let mut last_runner_instance_id: Option<u64> = None;
        let mut request_primary_idr_next_tick = false;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = interval.tick() => {
                    let is_keepalive = streams.all_idle();
                    let current_active = drift_sync
                        .orchestrator
                        .active_display_id(drift_sync.session_id);
                    if current_active != last_active_display {
                        last_active_display = current_active;
                        if pending_display_switch != current_active {
                            pending_display_switch = current_active;
                        }
                    }
                    let mut switch_to_confirm = None;
                    let (is_deferred_recovery, captured_dims, effective_primary_id) = {
                        let runner_guard = media_runner.lock().unwrap_or_else(|p| p.into_inner());
                        let current_runner = runner_guard
                            .as_ref()
                            .map(|runner| (runner.instance_id(), runner.active_display_id()));
                        sync_runner_switch_state(
                            &mut last_runner_instance_id,
                            &mut pending_display_switch,
                            &mut display_switch_retries,
                            current_runner,
                            current_active,
                        );
                        let cursor_route_diverged = current_active.is_some_and(|target| {
                            streams.primary_cursor_route_needs_recovery(target)
                        });
                        if cursor_route_diverged
                            && display_switch_retries < MAX_DISPLAY_SWITCH_RETRIES
                            && pending_display_switch.is_none()
                            && let Some(target) = current_active
                        {
                            pending_display_switch = Some(target);
                        }
                        if let Some(target_display) = pending_display_switch
                            && let Some(runner) = runner_guard.as_ref()
                        {
                            let action = if cursor_route_diverged
                                && display_switch_retries < MAX_DISPLAY_SWITCH_RETRIES
                            {
                                DisplaySwitchAction::Send
                            } else {
                                display_switch_action(
                                    runner.active_display_id(),
                                    target_display,
                                    display_switch_retries,
                                )
                            };
                            match action {
                                DisplaySwitchAction::Confirmed => runner.request_idr(),
                                DisplaySwitchAction::Exhausted => {
                                    tracing::warn!(
                                        session_id = %drift_sync.session_id,
                                        display_id = target_display,
                                        actual_display_id = runner.active_display_id(),
                                        max_retries = MAX_DISPLAY_SWITCH_RETRIES,
                                        "The headless host display switch retries are exhausted and still unconfirmed; keeping the actual primary display and stopping resends"
                                    );
                                }
                                DisplaySwitchAction::Send => {
                                    switch_to_confirm = Some(target_display);
                                }
                            }
                            settle_display_switch(
                                action,
                                &mut pending_display_switch,
                                &mut display_switch_retries,
                            );
                        }
                        if request_primary_idr_next_tick {
                            if let Some(runner) = runner_guard.as_ref() {
                                runner.request_idr();
                            }
                            request_primary_idr_next_tick = false;
                        }
                        let effective_primary_id = runner_guard.as_ref().map_or_else(
                            || current_active.unwrap_or(0),
                            HostMediaRunner::active_display_id,
                        );
                        let (is_deferred_recovery, captured_dims) = runner_guard
                            .as_ref()
                            .map_or((false, None), |runner| {
                                (
                                    runner.is_in_deferred_recovery(),
                                    runner.captured_display_dimensions(),
                                )
                            });
                        (is_deferred_recovery, captured_dims, effective_primary_id)
                    };
                    if let Some(target_display) = switch_to_confirm {
                        display_switch_retries = display_switch_retries.saturating_add(1);
                        match streams
                            .confirm_primary_display_switch(target_display, "")
                            .await
                        {
                            Ok(_) => settle_display_switch(
                                DisplaySwitchAction::Confirmed,
                                &mut pending_display_switch,
                                &mut display_switch_retries,
                            ),
                            Err(err) => tracing::warn!(
                                session_id = %drift_sync.session_id,
                                display_id = target_display,
                                attempt = display_switch_retries,
                                max_retries = MAX_DISPLAY_SWITCH_RETRIES,
                                "The headless host failed to confirm the display switch; keeping the pending state: {err}"
                            ),
                        }
                    }
                    let resync_requested = drift_sync
                        .injector
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take_topology_resync_requested();
                    let (base_gen, cached_displays) =
                        drift_sync.orchestrator.displays_with_generation();
                    let drifted = captured_dims.and_then(|(cap_id, cap_w, cap_h)| {
                        cached_displays
                            .iter()
                            .find(|d| d.id == cap_id)
                            .filter(|d| is_display_resolution_drifted(d.width, d.height, cap_w, cap_h))
                            .map(|display| (display, cap_w, cap_h))
                    });
                    let now = Instant::now();
                    if drift_sync.allow_live_enumerate
                        && sync_state.should_probe_drift(
                            now,
                            Duration::from_secs(1),
                            resync_requested,
                            drifted.is_some(),
                        )
                    {
                        sync_state.mark_probed(now);
                        let refreshed = tokio::task::spawn_blocking(|| {
                            CaptureFactory::enumerate_displays().unwrap_or_default()
                        })
                        .await
                        .unwrap_or_default();
                        let descriptors = SessionTopologySyncState::probe_descriptors(&refreshed);
                        if !cancel.is_cancelled() && drifted.is_none_or(|(previous, cap_w, cap_h)| {
                            sync_state.accepts_drift_probe(previous, &descriptors, |display| {
                                !is_display_resolution_drifted(display.width, display.height, cap_w, cap_h)
                            })
                        }) {
                            let _ = sync_state.commit_probe(
                                &drift_sync.orchestrator,
                                drift_sync.session_id,
                                base_gen,
                                descriptors,
                            );
                        }
                    }
                    if let Some((cur_gen, need_inj_sync, descriptors)) =
                        sync_state.pending_delivery(&drift_sync.orchestrator, drift_sync.session_id)
                    {
                        if need_inj_sync {
                            let mut injector = drift_sync.injector.lock().unwrap_or_else(|p| p.into_inner());
                            if !cancel.is_cancelled() && drift_sync.orchestrator.session_has_topology(drift_sync.session_id, cur_gen) {
                                injector.update_displays(descriptors_to_display_infos(&descriptors));
                                sync_state.mark_injector_synced(cur_gen);
                            }
                        }
                        if !cancel.is_cancelled() && drift_sync.orchestrator.session_has_topology(drift_sync.session_id, cur_gen) && webrtc_slot
                            .send_control_prefer_p2p(
                                &peer,
                                &ControlMessage::DisplayTopology(descriptors),
                            )
                            .await
                            .is_ok()
                        {
                            sync_state.mark_delivered(cur_gen);
                        }
                    }
                    if is_deferred_recovery {
                        streams.rebalance_with_peer(effective_primary_id, &peer);
                        continue;
                    }
                    let (sample, activity) = webrtc_slot.sample_abr_inputs(&peer, is_keepalive);
                    let decision = {
                        let mut guard = abr.lock().unwrap_or_else(|p| p.into_inner());
                        guard.observe_with_activity(&sample, activity)
                    };
                    {
                        let mut cfg = active_enc_cfg.lock().unwrap_or_else(|p| p.into_inner());
                        let diff = cfg.bitrate_kbps.abs_diff(decision.recommended_bitrate_kbps);
                        let min_diff = (cfg.bitrate_kbps / 12).clamp(250, 1_500);
                        if decision.recommended_bitrate_kbps < cfg.bitrate_kbps || diff >= min_diff || cfg.target_fps != decision.recommended_fps {
                            cfg.bitrate_kbps = decision.recommended_bitrate_kbps;
                            cfg.target_fps = decision.recommended_fps;
                        }
                    }
                    let trigger_idr = decision.should_request_idr
                        && last_abr_idr_at.is_none_or(|prev| {
                            prev.elapsed() >= Duration::from_millis(1_500)
                        });
                    streams.rebalance_with_peer(effective_primary_id, &peer);
                    if trigger_idr {
                        last_abr_idr_at = Some(Instant::now());
                        streams.request_idr_all();
                        request_primary_idr_next_tick = true;
                    }
                }
            }
        }
    })
}

const MAX_QUEUED_HEADLESS_AUDIO_FRAMES: usize = 8;
const HEADLESS_SEND_ERROR_BACKOFF_THRESHOLD: u32 = 10;
const HEADLESS_SEND_ERROR_BACKOFF: Duration = Duration::from_millis(100);

struct HeadlessAudioFrameQueueState {
    frames: std::collections::VecDeque<AudioFrame>,
    closed: bool,
}

struct HeadlessAudioFrameQueue {
    state: Mutex<HeadlessAudioFrameQueueState>,
    notify: Notify,
    capacity: usize,
    dropped_frames: std::sync::atomic::AtomicU64,
    send_errors: std::sync::atomic::AtomicU64,
}

impl HeadlessAudioFrameQueue {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(HeadlessAudioFrameQueueState {
                frames: std::collections::VecDeque::with_capacity(capacity + 1),
                closed: false,
            }),
            notify: Notify::new(),
            capacity: capacity.max(1),
            dropped_frames: std::sync::atomic::AtomicU64::new(0),
            send_errors: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn push_drop_oldest(&self, frame: AudioFrame) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed {
            return;
        }
        if state.frames.len() >= self.capacity {
            state.frames.pop_front();
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
        }
        state.frames.push_back(frame);
        drop(state);
        self.notify.notify_one();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.closed = true;
        drop(state);
        self.notify.notify_one();
    }

    fn pop_frame_or_closed(&self) -> (Option<AudioFrame>, bool) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let frame = state.frames.pop_front();
        let closed = state.closed;
        (frame, closed)
    }

    fn record_send_error(&self) {
        self.send_errors.fetch_add(1, Ordering::Relaxed);
    }

    fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }

    fn send_errors(&self) -> u64 {
        self.send_errors.load(Ordering::Relaxed)
    }
}

fn observe_output_device<'a>(
    selected: &Mutex<Option<String>>,
    changes: &'a Notify,
) -> (Option<String>, tokio::sync::futures::Notified<'a>) {
    let changed = changes.notified();
    let device = selected.lock().unwrap_or_else(|p| p.into_inner()).clone();
    (device, changed)
}

pub(super) fn spawn_audio_tx_task(
    peer_audio: Arc<IrohPeerTransport>,
    webrtc_slot: WebRtcSessionSlot,
    audio_enabled: Arc<AtomicBool>,
    selected_output_device: Arc<Mutex<Option<String>>>,
    audio_notify: Arc<Notify>,
    session_cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if !has_audio_capture_endpoint() {
            debug!(
                "This platform has no usable system loopback audio capture endpoint; skipping the headless host audio send pump"
            );
            return;
        }
        loop {
            if session_cancel.is_cancelled() {
                break;
            }
            if !audio_enabled.load(Ordering::SeqCst) {
                let notified = audio_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !audio_enabled.load(Ordering::SeqCst) {
                    tokio::select! {
                        _ = session_cancel.cancelled() => break,
                        _ = notified => continue,
                    }
                }
            }

            let Ok(mut capturer) = AudioCapturerFactory::create_system_loopback() else {
                tokio::select! {
                    _ = session_cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                }
            };
            let (target_dev, changed) =
                observe_output_device(&selected_output_device, &audio_notify);
            tokio::pin!(changed);
            if target_dev.is_some() {
                let _ = capturer.select_device(target_dev.as_deref());
            }
            let audio_stop = session_cancel.child_token();
            let queue = Arc::new(HeadlessAudioFrameQueue::new(
                MAX_QUEUED_HEADLESS_AUDIO_FRAMES,
            ));
            let queue_cap = Arc::clone(&queue);
            let c_audio = audio_stop.clone();
            let enabled_cap = Arc::clone(&audio_enabled);
            let cap_handle = tokio::task::spawn_blocking(move || {
                while !c_audio.is_cancelled() && enabled_cap.load(Ordering::SeqCst) {
                    match capturer.capture_next(20) {
                        Ok(Some(frame)) => queue_cap.push_drop_oldest(frame),
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
                queue_cap.close();
            });

            let mut consecutive_send_errors: u32 = 0;
            loop {
                if session_cancel.is_cancelled()
                    || audio_stop.is_cancelled()
                    || !audio_enabled.load(Ordering::SeqCst)
                {
                    break;
                }
                let frame = loop {
                    let notified = queue.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    tokio::select! {
                        biased;
                        _ = session_cancel.cancelled() => break None,
                        _ = audio_stop.cancelled() => break None,
                        _ = &mut changed => break None,
                        _ = tokio::task::yield_now() => {}
                    }
                    if !audio_enabled.load(Ordering::SeqCst) {
                        break None;
                    }
                    let (frame, closed) = queue.pop_frame_or_closed();
                    if let Some(frame) = frame {
                        break Some(frame);
                    }
                    if closed {
                        break None;
                    }
                    tokio::select! {
                        _ = audio_stop.cancelled() => break None,
                        _ = &mut changed => break None,
                        _ = &mut notified => {}
                    }
                };
                let Some(frame) = frame else {
                    break;
                };
                let pkt = DatagramPacket::OpusAudio {
                    seq: frame.seq,
                    timestamp_us: frame.timestamp_us,
                    channels: frame.channels,
                    frame_ms: frame.frame_ms,
                    payload: frame.payload,
                };
                if webrtc_slot
                    .send_datagram_prefer_p2p(&peer_audio, &pkt)
                    .await
                    .is_err()
                {
                    queue.record_send_error();
                    consecutive_send_errors = consecutive_send_errors.saturating_add(1);
                    if consecutive_send_errors >= HEADLESS_SEND_ERROR_BACKOFF_THRESHOLD {
                        consecutive_send_errors = 0;
                        tokio::select! {
                            _ = session_cancel.cancelled() => break,
                            _ = tokio::time::sleep(HEADLESS_SEND_ERROR_BACKOFF) => {}
                        }
                    }
                } else {
                    consecutive_send_errors = 0;
                }
            }
            audio_stop.cancel();
            let _ = tokio::time::timeout(Duration::from_millis(500), cap_handle).await;
            let dropped = queue.dropped_frames();
            let errors = queue.send_errors();
            if dropped > 0 || errors > 0 {
                debug!(
                    dropped_audio_frames = dropped,
                    audio_send_errors = errors,
                    "Headless host audio send pump stats (old frames dropped when the queue is full / transient send error count)"
                );
            }
        }
    })
}

#[cfg(test)]
#[path = "../tests/suites/audio_device_change.rs"]
mod audio_device_change;
#[cfg(test)]
#[path = "../tests/suites/audio_frame_queue.rs"]
mod audio_frame_queue;
