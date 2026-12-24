//! @author kongweiguang

#[path = "viewer_pumps_control.rs"]
mod control;
#[path = "viewer_pumps_telemetry.rs"]
mod telemetry;
#[path = "viewer_pumps_termination.rs"]
mod termination;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, ControlMessage, IdrReason, ViewerSessionSnapshot,
    ports::media::{AudioFrame, EncodedFrame},
    tools::VirtualClipboardShelf,
};
use ghostdesk_domain::AccessMode;
use ghostdesk_media::ViewerMediaRunner;
use ghostdesk_protocol::{DatagramPacket, FrameFlags};
use ghostdesk_transport::VideoRecvEvent;
use tokio_util::sync::CancellationToken;

pub(crate) use control::{LatestClipboardWriter, barrier_clipboard_before_paste};
pub use control::{
    ViewerAudioCommand, should_activate_uac_warning_for_rejection,
    should_auto_reconnect_for_service_takeover,
};
use control::{ViewerControlRxArgs, spawn_viewer_control_rx};
pub use telemetry::{
    FIRST_FRAME_IDR_RETRY_CAP, FrameRecoveryDecision, H264FallbackGate, ViewerFrameRecoveryGate,
    build_h264_fallback_profile, first_frame_idr_retry_delay, resolve_measured_rtt_ms,
    update_telemetry_ewma_ms,
};
use telemetry::{
    IdrRequestDispatcher, SecondaryFrameDispatch, TelemetryTaskArgs, bind_decoder_idr_callback,
    dispatch_to_secondary_decoder, recv_next_video_event, run_first_frame_idr_retry_loop,
    spawn_decoder_runner_blocking, spawn_telemetry_and_watchdog_task, update_frame_encode_timing,
};
use termination::ViewerTerminationCoordinator;

use crate::{
    shared_peer::now_unix_us,
    viewer_clock_sync::{ClockSyncFilter, EncodeTimingTracker},
    viewer_session::{ActiveViewerPipelines, LiveViewerSession},
    viewer_wire_seq::DisplayWireSeqTracker,
};

pub(crate) const VIEWER_DECODE_QUEUE_DEPTH: usize = 8;

fn recover_stream(
    display_id: Option<u16>,
    primary_id: u16,
    primary: &mut ViewerFrameRecoveryGate,
    secondary: &mut HashMap<u16, ViewerFrameRecoveryGate>,
    sequences: &mut DisplayWireSeqTracker,
    rtt_ms: u64,
    now: Instant,
) -> bool {
    if let Some(target) = display_id {
        sequences.reset_display(target);
        let gate = if target == primary_id {
            primary
        } else {
            secondary.entry(target).or_default()
        };
        gate.on_submit_dropped(rtt_ms, now)
    } else {
        sequences.clear();
        let mut request = primary.on_submit_dropped(rtt_ms, now);
        for gate in secondary.values_mut() {
            request |= gate.on_submit_dropped(rtt_ms, now);
        }
        request
    }
}

#[cfg(test)]
#[path = "../tests/suites/viewer_recovery_teardown.rs"]
mod recovery_teardown_tests;
#[cfg(test)]
#[path = "../tests/suites/viewer_recovery.rs"]
mod recovery_tests;

pub(super) fn video_stream_termination_reason(
    result: &Result<Option<VideoRecvEvent>, AppError>,
) -> Option<String> {
    match result {
        Ok(Some(_)) => None,
        Ok(None) => {
            Some("The remote stopped sending video; the connection was interrupted".to_owned())
        }
        Err(err) => Some(format!("Failed to receive the remote video: {err}")),
    }
}

pub(crate) async fn start_viewer_pipelines(
    session: &Arc<LiveViewerSession>,
    snapshot: &ViewerSessionSnapshot,
) -> Result<ActiveViewerPipelines, AppError> {
    let transport = session.orchestrator.active_transport().ok_or_else(|| {
        AppError::InvalidState(
            "No active transport handle after the session link was established".to_owned(),
        )
    })?;
    let negotiated = snapshot.negotiated.clone().ok_or_else(|| {
        AppError::InvalidState(
            "No stream negotiation parameters after the session link was established".to_owned(),
        )
    })?;

    let cancel = CancellationToken::new();
    let idr_dispatcher = IdrRequestDispatcher::new();
    let (is_hw_decoder, runner) =
        spawn_decoder_runner_blocking(negotiated.selected_codec, session.prefer_hardware_decoder())
            .await?;
    bind_decoder_idr_callback(&runner, &idr_dispatcher, None);
    let hw_decoder = Arc::new(AtomicBool::new(is_hw_decoder));
    session.bind_latest_slot(runner.latest_frame_slot());

    session.audio_enabled.store(
        negotiated.audio_enabled && session.enable_audio_playback,
        Ordering::Relaxed,
    );
    session
        .clipboard_sync
        .store(snapshot.profile.clipboard_sync, Ordering::Relaxed);
    session
        .actual_width
        .store(negotiated.width, Ordering::Relaxed);
    session
        .actual_height
        .store(negotiated.height, Ordering::Relaxed);

    let initial_display_id = snapshot
        .active_display_id
        .or_else(|| snapshot.negotiated.as_ref().map(|neg| neg.display_id))
        .unwrap_or(0);
    let runner_arc = Arc::new(Mutex::new(Some(runner)));
    let secondary_decoders: Arc<Mutex<HashMap<u16, ViewerMediaRunner>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let active_negotiated = Arc::new(Mutex::new(negotiated));
    let reset_recovery_gate = Arc::new(AtomicBool::new(false));
    let generation = snapshot.generation;
    let termination = Arc::new(ViewerTerminationCoordinator::new(
        Arc::clone(session),
        generation,
        Arc::clone(&runner_arc),
        Arc::clone(&secondary_decoders),
        cancel.clone(),
    ));
    let rx_bytes_counter = Arc::new(AtomicU64::new(0));
    let clock_sync = Arc::new(ClockSyncFilter::new());
    let encode_timing = Arc::new(EncodeTimingTracker::new());
    let last_decoded_activity_us = Arc::new(AtomicU64::new(now_unix_us()));
    let mut tasks = vec![idr_dispatcher.spawn_worker(Arc::clone(session), cancel.clone())];
    idr_dispatcher.request(None, IdrReason::InitialSync);
    let first_frame_stop = CancellationToken::new();
    let retry_runner = Arc::clone(&runner_arc);
    let retry_dispatcher = idr_dispatcher.clone();
    let retry_cancel = cancel.clone();
    let retry_first_frame_stop = first_frame_stop.clone();
    tasks.push(tokio::spawn(async move {
        run_first_frame_idr_retry_loop(
            retry_runner,
            retry_cancel,
            retry_first_frame_stop,
            first_frame_idr_retry_delay,
            move || retry_dispatcher.request(None, IdrReason::InitialSync),
        )
        .await;
    }));

    let iroh_peer = session.current_iroh_transport();
    if let Some(peer) = iroh_peer.as_ref() {
        peer.register_expected_video_display(initial_display_id);
        for display_id in session.detached_display_ids() {
            peer.register_expected_video_display(display_id);
        }
    }

    let t_video = Arc::clone(&transport);
    let sess_video = Arc::clone(session);
    let r_video = Arc::clone(&runner_arc);
    let sec_video = Arc::clone(&secondary_decoders);
    let neg_video = Arc::clone(&active_negotiated);
    let bytes_video = Arc::clone(&rx_bytes_counter);
    let clock_video = Arc::clone(&clock_sync);
    let enc_timing_video = Arc::clone(&encode_timing);
    let reset_gate_video = Arc::clone(&reset_recovery_gate);
    let idr_video = idr_dispatcher.clone();
    let c_video = cancel.clone();
    let first_frame_stop_video = first_frame_stop.clone();
    let termination_video = Arc::clone(&termination);
    tasks.push(tokio::spawn(async move {
        let mut primary_gate = ViewerFrameRecoveryGate::new();
        let mut secondary_gates: HashMap<u16, ViewerFrameRecoveryGate> = HashMap::new();
        let mut wire_seq = DisplayWireSeqTracker::new();
        loop {
            let recv_event = tokio::select! {
                biased;
                _ = c_video.cancelled() => break,
                res = recv_next_video_event(&t_video, iroh_peer.as_ref()) => match res {
                    Ok(Some(event)) => event,
                    other => {
                        if c_video.is_cancelled()
                            || sess_video.closed_by_user.load(Ordering::Acquire)
                        {
                            break;
                        }
                        let _ = termination_video.handle_video_stream_end(other).await;
                        break;
                    }
                }
            };
            let rtt_ms = clock_video.last_rtt_us() / 1000;
            let now = Instant::now();

            let incoming = match recv_event {
                VideoRecvEvent::StreamReset { display_id } => {
                    let primary_id = sess_video
                        .orchestrator
                        .snapshot()
                        .active_display_id
                        .unwrap_or(initial_display_id);
                    if recover_stream(
                        display_id,
                        primary_id,
                        &mut primary_gate,
                        &mut secondary_gates,
                        &mut wire_seq,
                        rtt_ms,
                        now,
                    ) {
                        let target_display = display_id.or(Some(primary_id));
                        idr_video.request(target_display, IdrReason::PacketLoss);
                    }
                    continue;
                }
                VideoRecvEvent::Frame(frame) => frame,
            };

            if reset_gate_video.swap(false, Ordering::AcqRel) {
                primary_gate.reset_awaiting_idr();
                for gate in secondary_gates.values_mut() {
                    gate.reset_awaiting_idr();
                }
                wire_seq.clear();
            }
            let pkt_display_id = incoming.header.display_id;
            let primary_id = sess_video
                .orchestrator
                .snapshot()
                .active_display_id
                .unwrap_or(initial_display_id);
            if wire_seq
                .observe(pkt_display_id, incoming.header.frame_seq)
                .is_gap()
            {
                if sess_video.is_display_detached(pkt_display_id) && pkt_display_id != primary_id {
                    secondary_gates
                        .entry(pkt_display_id)
                        .or_default()
                        .mark_wire_gap();
                } else {
                    primary_gate.mark_wire_gap();
                }
            }
            bytes_video.fetch_add(incoming.payload.len() as u64, Ordering::Relaxed);
            update_frame_encode_timing(&incoming, &enc_timing_video, &clock_video);

            if sess_video.is_display_detached(pkt_display_id) {
                if pkt_display_id == primary_id {
                    let disp = SecondaryFrameDispatch {
                        display_id: pkt_display_id,
                        incoming: incoming.clone(),
                        rtt_ms,
                        now,
                    };
                    dispatch_to_secondary_decoder(
                        &sess_video,
                        &sec_video,
                        &mut secondary_gates,
                        &neg_video,
                        disp,
                        &idr_video,
                    )
                    .await;
                } else {
                    let disp = SecondaryFrameDispatch {
                        display_id: pkt_display_id,
                        incoming,
                        rtt_ms,
                        now,
                    };
                    dispatch_to_secondary_decoder(
                        &sess_video,
                        &sec_video,
                        &mut secondary_gates,
                        &neg_video,
                        disp,
                        &idr_video,
                    )
                    .await;
                    continue;
                }
            }

            let is_keyframe = (incoming.header.flags & FrameFlags::KEY_FRAME) != 0;
            let decoder_errored = r_video
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .is_some_and(ViewerMediaRunner::take_decoder_idr_request);
            let mut request_idr = if decoder_errored && !is_keyframe {
                primary_gate.on_submit_dropped(rtt_ms, now)
            } else {
                false
            };
            let decision = primary_gate.on_multiplexed_frame(is_keyframe, rtt_ms, now);
            request_idr |= decision.request_idr;
            if decision.submit_to_decoder {
                let submitted = r_video
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .is_some_and(|runner| {
                        runner.try_submit_encoded(EncodedFrame {
                            header: incoming.header,
                            payload: incoming.payload,
                        })
                    });
                if !submitted {
                    request_idr |= primary_gate.on_submit_dropped(rtt_ms, now);
                }
                let decoded_any = !first_frame_stop_video.is_cancelled()
                    && r_video
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .as_ref()
                        .is_some_and(|runner| runner.stats().decoded_frames > 0);
                if decoded_any {
                    first_frame_stop_video.cancel();
                }
            }
            if request_idr {
                idr_video.request(None, IdrReason::PacketLoss);
            }
        }
    }));

    tasks.push(spawn_viewer_control_rx(ViewerControlRxArgs {
        session: Arc::clone(session),
        transport: Arc::clone(&transport),
        runner_arc: Arc::clone(&runner_arc),
        active_negotiated: Arc::clone(&active_negotiated),
        hw_decoder: Arc::clone(&hw_decoder),
        last_applied_prefer_hw: Arc::new(AtomicBool::new(session.prefer_hardware_decoder())),
        secondary_decoders: Arc::clone(&secondary_decoders),
        reset_recovery_gate: Arc::clone(&reset_recovery_gate),
        clock_sync: Arc::clone(&clock_sync),
        idr_dispatcher: idr_dispatcher.clone(),
        generation,
        cancel: cancel.clone(),
        termination: Arc::clone(&termination),
    }));

    let audio_frame_tx = if session.enable_audio_playback {
        let (tx, frame_tx) = ViewerAudioCommand::spawn_worker_split(
            session.selected_local_audio_output_device(),
            Arc::clone(&session.aec_reference_tap),
        );
        let frame_tx = frame_tx.with_generation(generation.0);
        *session
            .audio_cmd_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(tx);
        Some(frame_tx)
    } else {
        None
    };
    let mut last_audio_drop_report = 0u64;
    let t_dgram = Arc::clone(&transport);
    let clock_dgram = Arc::clone(&clock_sync);
    let enc_timing_dgram = Arc::clone(&encode_timing);
    let c_dgram = cancel.clone();
    let session_dgram = Arc::clone(session);
    tasks.push(tokio::spawn(async move {
        loop {
            let pkt = tokio::select! {
                _ = c_dgram.cancelled() => break,
                res = t_dgram.recv_datagram() => match res {
                    Ok(Some(pkt)) => pkt,
                    Ok(None) => break,
                    Err(AppError::Protocol(_)) => {
                        continue;
                    }
                    Err(_) => break,
                }
            };
            match pkt {
                DatagramPacket::OpusAudio {
                    seq,
                    timestamp_us,
                    channels,
                    frame_ms,
                    payload,
                } => {
                    let volume = session_dgram.audio_volume();
                    if !session_dgram.audio_enabled.load(Ordering::Relaxed)
                        || volume <= f32::EPSILON
                    {
                        continue;
                    }
                    if let Some(frame_tx) = &audio_frame_tx {
                        let _ = frame_tx.try_send_frame(
                            AudioFrame {
                                seq,
                                timestamp_us,
                                sample_rate: ghostdesk_media::STREAM_AUDIO_SAMPLE_RATE,
                                channels,
                                frame_ms,
                                payload,
                            },
                            volume,
                        );
                        let dropped_now = frame_tx.dropped_frames();
                        if dropped_now != last_audio_drop_report {
                            last_audio_drop_report = dropped_now;
                            tracing::debug!(
                                dropped_audio_frames = dropped_now,
                                "The controller audio frame queue is full; dropped the oldest stale frame to keep the latest audio"
                            );
                        }
                    }
                }
                DatagramPacket::TelemetryPong {
                    client_ts_us,
                    host_rx_us,
                    host_encode_us,
                    ..
                } => {
                    clock_dgram.record_pong(client_ts_us, host_rx_us, now_unix_us());
                    enc_timing_dgram.on_telemetry_pong(host_encode_us);
                }
                _ => {}
            }
        }
    }));

    let local_clip_shelf = Arc::new(VirtualClipboardShelf::new());
    if let Some(clipboard) = session.clipboard.clone()
        && snapshot.access_mode == AccessMode::FullControl
    {
        let local_clip_shelf = Arc::clone(&local_clip_shelf);
        tasks.push(
            crate::virtual_clip_bridge::spawn_viewer_virtual_file_bulk_rx_task(
                Arc::clone(&transport),
                Arc::clone(&session.file_transfer),
                Arc::clone(&local_clip_shelf),
                cancel.clone(),
            ),
        );
        let t_clip = Arc::clone(&transport);
        let c_clip = cancel.clone();
        let sess_clip = Arc::clone(session);
        sess_clip.last_offered_file_seq.store(0, Ordering::Release);
        tasks.push(tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            let mut last_polled_seq: Option<u64> = None;
            let mut last_files_seq: Option<u64> = None;
            let mut last_sent: Option<(u64, blake3::Hash)> = None;
            loop {
                tokio::select! {
                    _ = c_clip.cancelled() => break,
                    _ = interval.tick() => {
                        if !sess_clip.clipboard_sync.load(Ordering::Acquire)
                            || sess_clip.closed_by_user.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        let seq_before = clipboard.change_sequence();
                        if seq_before.is_some() && seq_before == last_polled_seq {
                            continue;
                        }
                        if let Some(sys_clip) = sess_clip.system_clipboard()
                            && let Some(remote_ext) = sess_clip.orchestrator.remote_capabilities_ext()
                            && remote_ext.supports(ghostdesk_protocol::FEAT_BIDIR_VIRTUAL_FILE_TREE)
                        {
                            let sc = Arc::clone(&sys_clip);
                            let sh = Arc::clone(&local_clip_shelf);
                            let cancelled = c_clip.clone();
                            let sess_bg = Arc::clone(&sess_clip);
                            let ext_for_msg = remote_ext.clone();
                            let sys_seq_before = sys_clip.change_sequence();
                            let prev_cursor = last_files_seq;
                            let offer = tokio::task::spawn_blocking(move || {
                                use crate::host_net_diag::{
                                    ClipboardPostReadGate, evaluate_clipboard_slow_read_gate,
                                };
                                let mut cursor = prev_cursor;
                                let paths = match sc.poll_changed_files_since(&mut cursor) {
                                    Ok(paths) => paths,
                                    Err(error) => {
                                        tracing::warn!(%error, "Could not read the viewer's clipboard files; trying again in the next round");
                                        return (prev_cursor, None, true);
                                    }
                                };
                                let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
                                    let live_ok = !cancelled.is_cancelled()
                                        && sess_bg.clipboard_sync.load(Ordering::Acquire)
                                        && !sess_bg.closed_by_user.load(Ordering::Acquire);
                                    return if evaluate_clipboard_slow_read_gate(
                                        live_ok,
                                        sys_seq_before,
                                        sc.change_sequence(),
                                    ) == ClipboardPostReadGate::Proceed
                                    {
                                        (cursor, None, false)
                                    } else {
                                        (prev_cursor, None, true)
                                    };
                                };
                                let prepared = sh.prepare_offer_paths(&paths);
                                let live_ok = !cancelled.is_cancelled()
                                    && sess_bg.clipboard_sync.load(Ordering::Acquire)
                                    && !sess_bg.closed_by_user.load(Ordering::Acquire);
                                if evaluate_clipboard_slow_read_gate(
                                    live_ok,
                                    sys_seq_before,
                                    sc.change_sequence(),
                                ) != ClipboardPostReadGate::Proceed
                                {
                                    return (prev_cursor, None, true);
                                }
                                let snapshot = sh.commit_prepared_offer(prepared);
                                let offer_id = snapshot.offer_id;
                                let message =
                                    snapshot.to_control_message_for_peer(&ext_for_msg, false);
                                if message.is_none() {
                                    sh.revoke_offer(offer_id);
                                }
                                (cursor, message.map(|msg| (offer_id, msg)), false)
                            })
                            .await;
                            let (cursor, message, skip_tick) = match offer {
                                Ok(triple) => triple,
                                Err(error) => {
                                    tracing::warn!(%error, "The viewer's clipboard file tree task ended abnormally; skipping this round");
                                    continue;
                                }
                            };
                            if skip_tick {
                                continue;
                            }
                            if let Some((offer_id, offer_msg)) = message {
                                let offer_guard = local_clip_shelf.guard_pending_offer(offer_id);
                                let _send_guard = tokio::select! {
                                    biased;
                                    _ = c_clip.cancelled() => {
                                        offer_guard.revoke();
                                        break;
                                    }
                                    guard = sess_clip.clipboard_send_arbiter.lock() => guard,
                                };
                                if c_clip.is_cancelled()
                                    || !sess_clip.clipboard_sync.load(Ordering::Acquire)
                                    || sess_clip.closed_by_user.load(Ordering::Acquire)
                                {
                                    offer_guard.disarm();
                                    local_clip_shelf.clear_and_withdraw();
                                    sess_clip.last_offered_file_seq.store(0, Ordering::Release);
                                    continue;
                                }
                                if sys_clip.change_sequence() != sys_seq_before
                                    || clipboard.change_sequence() != seq_before
                                {
                                    offer_guard.revoke();
                                    continue;
                                }
                                tracing::debug!("The viewer found local clipboard files and is sending ClipboardVirtualFilesOffer");
                                match send_clipboard_control(&t_clip, &c_clip, "clipboard_offer", &offer_msg).await {
                                    ghostdesk_application::ClipboardDelivery::Sent => {
                                        if !offer_guard.confirm() {
                                            continue;
                                        }
                                        last_files_seq = cursor;
                                        last_sent = None;
                                        last_polled_seq = seq_before;
                                        if let Some(seq) = seq_before {
                                            sess_clip.last_synced_clipboard_seq.store(seq, Ordering::Release);
                                        }
                                        sess_clip.last_offered_file_seq.store(
                                            sys_seq_before
                                                .or(seq_before)
                                                .filter(|&seq| seq != 0)
                                                .unwrap_or(0),
                                            Ordering::Release,
                                        );
                                        continue;
                                    }
                                    ghostdesk_application::ClipboardDelivery::Failed => {
                                        offer_guard.revoke();
                                        continue;
                                    }
                                    ghostdesk_application::ClipboardDelivery::Cancelled => {
                                        offer_guard.revoke();
                                        break;
                                    }
                                }
                            }
                            if c_clip.is_cancelled()
                                || !sess_clip.clipboard_sync.load(Ordering::Acquire)
                                || sess_clip.closed_by_user.load(Ordering::Acquire)
                                || sys_clip.change_sequence() != sys_seq_before
                                || clipboard.change_sequence() != seq_before
                            {
                                continue;
                            }
                            last_files_seq = cursor;
                        }
                        match clipboard.read().await {
                            Ok(Some(payload)) => {
                                if c_clip.is_cancelled()
                                    || !sess_clip.clipboard_sync.load(Ordering::Acquire)
                                    || sess_clip.closed_by_user.load(Ordering::Acquire)
                                    || clipboard.change_sequence() != seq_before
                                {
                                    continue;
                                }
                                local_clip_shelf.clear_and_withdraw();
                                sess_clip.last_offered_file_seq.store(0, Ordering::Release);
                                if !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&payload) {
                                    tracing::warn!(
                                        bytes = ghostdesk_application::clipboard_payload_len(&payload),
                                        "The controller clipboard payload exceeds the single frame budget; skipping sync this round"
                                    );
                                    last_polled_seq = seq_before;
                                    continue;
                                }
                                let digest = fast_clipboard_payload_hash(&payload);
                                if sess_clip.clipboard_outbound.is_duplicate(last_sent, digest) {
                                    last_polled_seq = seq_before;
                                    if let Some(seq) = seq_before {
                                        sess_clip.last_synced_clipboard_seq.store(seq, Ordering::Release);
                                    }
                                    continue;
                                }
                                match crate::clipboard_poll_send::send_polled_clipboard(
                                    &sess_clip.clipboard_send_arbiter,
                                    t_clip.as_ref(),
                                    &c_clip,
                                    payload,
                                    || {
                                        sess_clip.clipboard_sync.load(Ordering::Acquire)
                                            && !sess_clip.closed_by_user.load(Ordering::Acquire)
                                            && clipboard.change_sequence() == seq_before
                                    },
                                )
                                .await
                                {
                                    ghostdesk_application::ClipboardDelivery::Sent => {
                                        last_sent = Some((sess_clip.clipboard_outbound.generation(), digest));
                                        last_polled_seq = seq_before;
                                        if let Some(seq) = seq_before {
                                            sess_clip.last_synced_clipboard_seq.store(seq, Ordering::Release);
                                        }
                                    }
                                    ghostdesk_application::ClipboardDelivery::Failed => {}
                                    ghostdesk_application::ClipboardDelivery::Cancelled => break,
                                }
                            }
                            Ok(None) => {
                                if c_clip.is_cancelled()
                                    || !sess_clip.clipboard_sync.load(Ordering::Acquire)
                                    || sess_clip.closed_by_user.load(Ordering::Acquire)
                                    || clipboard.change_sequence() != seq_before
                                {
                                    continue;
                                }
                                last_polled_seq = seq_before;
                                if let Some(seq) = seq_before {
                                    sess_clip.last_synced_clipboard_seq.store(seq, Ordering::Release);
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "Failed to read the controller clipboard; waiting for the next round to retry");
                            }
                        }
                    }
                }
            }
        }));
    }

    tasks.push(spawn_telemetry_and_watchdog_task(TelemetryTaskArgs {
        session: Arc::clone(session),
        transport: Arc::clone(&transport),
        runner_arc: Arc::clone(&runner_arc),
        active_negotiated: Arc::clone(&active_negotiated),
        hw_decoder: Arc::clone(&hw_decoder),
        rx_bytes_counter,
        clock_sync,
        encode_timing,
        last_decoded_activity_us,
        idr_dispatcher,
        generation,
        cancel: cancel.clone(),
        first_frame_stop: first_frame_stop.clone(),
    }));

    Ok(ActiveViewerPipelines {
        local_clip_shelf,
        cancel,
        decoder_runner: runner_arc,
        secondary_decoders,
        tasks,
    })
}

fn fast_clipboard_payload_hash(
    payload: &ghostdesk_application::ports::system::ClipboardPayload,
) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    match payload {
        ghostdesk_application::ports::system::ClipboardPayload::Text(text) => {
            hasher.update(b"T:");
            hasher.update(text.as_bytes());
        }
        ghostdesk_application::ports::system::ClipboardPayload::ImagePng(png) => {
            hasher.update(b"I:");
            hasher.update(png);
        }
    }
    hasher.finalize()
}

async fn send_clipboard_control(
    transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    cancel: &CancellationToken,
    action: &'static str,
    message: &ControlMessage,
) -> ghostdesk_application::ClipboardDelivery {
    let (outcome, error) =
        ghostdesk_application::deliver_clipboard_control(transport.as_ref(), cancel, message).await;
    if let Some(error) = error {
        tracing::warn!(%error, action, "Failed to deliver the clipboard control frame; keeping the poll to retry next tick");
    }
    outcome
}
