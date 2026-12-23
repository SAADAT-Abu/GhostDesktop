//! @author kongweiguang

#[path = "viewer_pumps_telemetry_loop.rs"]
mod telemetry_loop;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, IdrReason,
    ports::{media::EncodedFrame, transport::IncomingVideoFrame},
};

use ghostdesk_domain::VideoCodecKind;
use ghostdesk_media::{
    DEFAULT_FRAME_POOL_MAX_BYTES, DecoderFactory, FrameBufferPool, ViewerMediaRunner,
};
use ghostdesk_protocol::FrameFlags;
use ghostdesk_transport::VideoRecvEvent;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub use telemetry_loop::{
    H264FallbackGate, build_h264_fallback_profile, resolve_measured_rtt_ms,
    update_telemetry_ewma_ms,
};
pub(super) use telemetry_loop::{TelemetryTaskArgs, spawn_telemetry_and_watchdog_task};

use super::VIEWER_DECODE_QUEUE_DEPTH;
use crate::{
    shared_peer::now_unix_us,
    viewer_clock_sync::{ClockSyncFilter, EncodeTimingTracker},
    viewer_session::LiveViewerSession,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameRecoveryDecision {
    pub submit_to_decoder: bool,
    pub request_idr: bool,
}

#[derive(Debug, Default)]
pub struct ViewerFrameRecoveryGate {
    last_seq: Option<u64>,
    awaiting_idr: bool,
    last_idr_req_at: Option<Instant>,
}

impl ViewerFrameRecoveryGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_awaiting_idr(&self) -> bool {
        self.awaiting_idr
    }

    pub fn on_incoming_frame(
        &mut self,
        frame_seq: u64,
        is_keyframe: bool,
        rtt_ms: u64,
        now: Instant,
    ) -> FrameRecoveryDecision {
        let seq_gap = self
            .last_seq
            .is_some_and(|prev| frame_seq > prev.saturating_add(1));
        self.last_seq = Some(frame_seq);

        if is_keyframe {
            self.awaiting_idr = false;
            return FrameRecoveryDecision {
                submit_to_decoder: true,
                request_idr: false,
            };
        }
        if self.awaiting_idr || seq_gap {
            self.awaiting_idr = true;
            return FrameRecoveryDecision {
                submit_to_decoder: false,
                request_idr: self.should_send_idr_request(rtt_ms, now),
            };
        }
        FrameRecoveryDecision {
            submit_to_decoder: true,
            request_idr: false,
        }
    }

    pub fn on_multiplexed_frame(
        &mut self,
        is_keyframe: bool,
        rtt_ms: u64,
        now: Instant,
    ) -> FrameRecoveryDecision {
        if is_keyframe {
            self.awaiting_idr = false;
            return FrameRecoveryDecision {
                submit_to_decoder: true,
                request_idr: false,
            };
        }
        if self.awaiting_idr {
            return FrameRecoveryDecision {
                submit_to_decoder: false,
                request_idr: self.should_send_idr_request(rtt_ms, now),
            };
        }
        FrameRecoveryDecision {
            submit_to_decoder: true,
            request_idr: false,
        }
    }

    pub fn mark_wire_gap(&mut self) {
        self.awaiting_idr = true;
    }

    pub fn on_submit_dropped(&mut self, rtt_ms: u64, now: Instant) -> bool {
        self.awaiting_idr = true;
        self.should_send_idr_request(rtt_ms, now)
    }

    pub fn reset_awaiting_idr(&mut self) {
        self.last_seq = None;
        self.awaiting_idr = true;
        self.last_idr_req_at = None;
    }

    fn should_send_idr_request(&mut self, rtt_ms: u64, now: Instant) -> bool {
        let cooldown = Duration::from_millis((rtt_ms.saturating_mul(3)).clamp(250, 2_500));
        let cooled_down = self
            .last_idr_req_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= cooldown);
        if cooled_down {
            self.last_idr_req_at = Some(now);
            true
        } else {
            false
        }
    }
}

pub(super) const INTERACTIVE_NO_FRAME_WATCHDOG_US: u64 = 800_000;

pub const FIRST_FRAME_IDR_RETRY_CAP: Duration = Duration::from_secs(5);

pub const fn first_frame_idr_retry_delay(attempt: u32) -> Duration {
    let secs = if attempt < 1 { 1 } else { attempt } as u64;
    let capped = if secs > FIRST_FRAME_IDR_RETRY_CAP.as_secs() {
        FIRST_FRAME_IDR_RETRY_CAP.as_secs()
    } else {
        secs
    };
    Duration::from_secs(capped)
}

pub(super) async fn recv_next_video_event(
    transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    iroh_peer: Option<&Arc<ghostdesk_transport::IrohPeerTransport>>,
) -> Result<Option<VideoRecvEvent>, AppError> {
    if let Some(peer) = iroh_peer {
        peer.recv_video_event().await
    } else {
        transport
            .recv_video_frame()
            .await
            .map(|frame| frame.map(VideoRecvEvent::Frame))
    }
}

pub(super) async fn run_first_frame_idr_retry_loop(
    runner_arc: Arc<Mutex<Option<ViewerMediaRunner>>>,
    cancel: CancellationToken,
    first_frame_stop: CancellationToken,
    retry_delay: impl Fn(u32) -> Duration,
    mut request_idr: impl FnMut(),
) {
    let mut attempt = 0u32;
    loop {
        attempt = attempt.saturating_add(1);
        let delay = retry_delay(attempt);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = first_frame_stop.cancelled() => break,
            _ = tokio::time::sleep(delay) => {}
        }
        if cancel.is_cancelled() || first_frame_stop.is_cancelled() {
            break;
        }
        let still_waiting_for_first_frame = runner_arc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|runner| runner.stats().decoded_frames == 0);
        if !still_waiting_for_first_frame {
            break;
        }
        request_idr();
    }
}

pub(super) fn update_frame_encode_timing(
    incoming: &IncomingVideoFrame,
    encode_timing: &EncodeTimingTracker,
    clock_sync: &ClockSyncFilter,
) {
    encode_timing.on_video_frame(
        incoming.header.encode_time_us,
        incoming.header.capture_timestamp_us,
        now_unix_us(),
        clock_sync,
    );
}

#[derive(Clone, Default)]
pub(super) struct IdrRequestDispatcher {
    pending: Arc<Mutex<HashMap<Option<u16>, IdrReason>>>,
    notify: Arc<Notify>,
}

impl IdrRequestDispatcher {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn request(&self, display_id: Option<u16>, reason: IdrReason) {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(display_id, reason);
        self.notify.notify_one();
    }

    pub(super) fn spawn_worker(
        &self,
        session: Arc<LiveViewerSession>,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let pending = Arc::clone(&self.pending);
        let notify = Arc::clone(&self.notify);
        tokio::spawn(async move {
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let batch: Vec<(Option<u16>, IdrReason)> = {
                    let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
                    guard.drain().collect()
                };
                if batch.is_empty() {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        _ = notified => continue,
                    }
                }
                for (display_id, reason) in batch {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let res = match display_id {
                        Some(did) => {
                            session
                                .orchestrator
                                .request_idr_for_display(did, reason)
                                .await
                        }
                        None => session.orchestrator.request_idr(reason).await,
                    };
                    if res.is_err() && cancel.is_cancelled() {
                        return;
                    }
                }
            }
        })
    }
}

pub(super) fn bind_decoder_idr_callback(
    runner: &ViewerMediaRunner,
    idr_dispatcher: &IdrRequestDispatcher,
    secondary_display_id: Option<u16>,
) {
    let dispatcher = idr_dispatcher.clone();
    runner.set_on_idr_needed(Arc::new(move || {
        dispatcher.request(secondary_display_id, IdrReason::DecoderReset);
    }));
}

pub(super) async fn spawn_decoder_runner_blocking(
    codec: VideoCodecKind,
    prefer_hw: bool,
) -> Result<(bool, ViewerMediaRunner), AppError> {
    tokio::task::spawn_blocking(move || {
        let pool = FrameBufferPool::new(4, DEFAULT_FRAME_POOL_MAX_BYTES);
        match DecoderFactory::create(codec, prefer_hw) {
            Ok((backend, decoder)) => {
                let runner =
                    ViewerMediaRunner::spawn(decoder, VIEWER_DECODE_QUEUE_DEPTH, Some(pool))?;
                Ok::<_, AppError>((backend.is_hardware(), runner))
            }
            Err(err) => {
                tracing::warn!(?codec, "Failed to create the initial video decoder; switching to lazy start on the first packet: {err}");
                let runner = ViewerMediaRunner::spawn_lazy(
                    prefer_hw,
                    VIEWER_DECODE_QUEUE_DEPTH,
                    Some(pool),
                )?;
                Ok::<_, AppError>((false, runner))
            }
        }
    })
    .await
    .map_err(|err| AppError::Media(format!("The background video decoder initialization thread failed: {err}")))?
}

pub(super) struct SecondaryFrameDispatch {
    pub display_id: u16,
    pub incoming: IncomingVideoFrame,
    pub rtt_ms: u64,
    pub now: Instant,
}

pub(super) async fn dispatch_to_secondary_decoder(
    session: &Arc<LiveViewerSession>,
    secondary_decoders: &Arc<Mutex<HashMap<u16, ViewerMediaRunner>>>,
    secondary_gates: &mut HashMap<u16, ViewerFrameRecoveryGate>,
    active_negotiated: &Arc<Mutex<ghostdesk_application::StreamNegotiation>>,
    dispatch: SecondaryFrameDispatch,
    idr_dispatcher: &IdrRequestDispatcher,
) {
    let SecondaryFrameDispatch {
        display_id,
        incoming,
        rtt_ms,
        now,
    } = dispatch;
    let missing = !secondary_decoders
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains_key(&display_id);
    if missing {
        let negotiated_codec = active_negotiated
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .selected_codec;
        let codec = incoming.header.codec_kind().unwrap_or(negotiated_codec);
        let prefer_hw = session.prefer_hardware_decoder();
        if let Ok((_, runner)) = spawn_decoder_runner_blocking(codec, prefer_hw).await {
            bind_decoder_idr_callback(&runner, idr_dispatcher, Some(display_id));
            session.bind_display_slot(display_id, runner.latest_frame_slot());
            secondary_decoders
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(display_id, runner);
            let mut init_gate = ViewerFrameRecoveryGate::new();
            init_gate.reset_awaiting_idr();
            secondary_gates.insert(display_id, init_gate);
        } else {
            return;
        }
    }

    let is_keyframe = (incoming.header.flags & FrameFlags::KEY_FRAME) != 0;
    let gate = secondary_gates.entry(display_id).or_default();
    let decoder_errored = secondary_decoders
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&display_id)
        .is_some_and(ViewerMediaRunner::take_decoder_idr_request);
    let mut req_idr = if decoder_errored && !is_keyframe {
        gate.on_submit_dropped(rtt_ms, now)
    } else {
        false
    };
    let decision = gate.on_multiplexed_frame(is_keyframe, rtt_ms, now);
    req_idr |= decision.request_idr;
    if decision.submit_to_decoder {
        let submitted = secondary_decoders
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .is_some_and(|runner| {
                runner.try_submit_encoded(EncodedFrame {
                    header: incoming.header,
                    payload: incoming.payload,
                })
            });
        if !submitted {
            req_idr |= gate.on_submit_dropped(rtt_ms, now);
        }
    }
    if req_idr {
        idr_dispatcher.request(Some(display_id), IdrReason::PacketLoss);
    }
}
