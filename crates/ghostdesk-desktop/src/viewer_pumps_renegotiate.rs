//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use ghostdesk_application::{AppError, IdrReason, ShutdownDeadline, StreamNegotiation};
use ghostdesk_domain::{SessionGeneration, SessionPhase};
use ghostdesk_media::{
    DEFAULT_FRAME_POOL_MAX_BYTES, DecoderFactory, FrameBufferPool, ViewerMediaRunner,
};
use tracing::{info, warn};

use super::ViewerControlRxArgs;
use crate::{
    viewer_pumps::{
        VIEWER_DECODE_QUEUE_DEPTH,
        telemetry::{bind_decoder_idr_callback, spawn_decoder_runner_blocking},
    },
    viewer_session::LiveViewerSession,
};

struct AutoReconnectFlightGuard(Arc<LiveViewerSession>);

impl Drop for AutoReconnectFlightGuard {
    fn drop(&mut self) {
        self.0
            .auto_reconnect_in_flight
            .store(false, Ordering::Release);
        self.0
            .service_takeover_reconnecting
            .store(false, Ordering::Release);
    }
}

pub const SERVICE_TAKEOVER_RETRY_DELAYS_MS: [u64; 9] =
    [400, 1000, 1500, 2000, 2500, 3000, 3000, 3000, 3000];

pub(in crate::viewer_pumps) fn spawn_service_takeover_auto_reconnect(
    session: Arc<LiveViewerSession>,
    failed_generation: SessionGeneration,
) {
    if session
        .auto_reconnect_in_flight
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    tokio::spawn(async move {
        let _guard = AutoReconnectFlightGuard(Arc::clone(&session));
        let mut last_err: Option<String> = None;

        for delay_ms in SERVICE_TAKEOVER_RETRY_DELAYS_MS {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if session.closed_by_user.load(Ordering::Acquire) {
                return;
            }
            let raw_phase = session.orchestrator.snapshot().phase;
            if matches!(
                raw_phase,
                SessionPhase::Streaming
                    | SessionPhase::ConnectingTransport
                    | SessionPhase::Authenticating
                    | SessionPhase::NegotiatingStream
            ) {
                return;
            }

            let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(6));
            match session
                .reconnect_and_restart("The host switched to elevated system service hosting; reconnecting automatically", deadline)
                .await
            {
                Ok(_) => {
                    info!("After the host switched to elevated system service hosting, the controller reconnected automatically");
                    session
                        .service_takeover_reconnecting
                        .store(false, Ordering::Release);
                    session.notify_all_session_windows();
                    return;
                }
                Err(AppError::AuthFailed(err)) => {
                    warn!("After the host switched to the system service, the automatic reconnect needs authentication again: {err}");
                    last_err = Some(format!(
                        "The host switched to the elevated system service. Please verify again and reconnect: {err}"
                    ));
                    break;
                }
                Err(err) => {
                    if session.closed_by_user.load(Ordering::Acquire) {
                        return;
                    }
                    last_err = Some(err.to_string());
                    session
                        .service_takeover_reconnecting
                        .store(true, Ordering::Release);
                    session.notify_all_session_windows();
                }
            }
        }

        if !session.closed_by_user.load(Ordering::Acquire)
            && session.orchestrator.snapshot().phase == SessionPhase::Closed
        {
            session
                .service_takeover_reconnecting
                .store(false, Ordering::Release);
            let final_gen = session
                .orchestrator
                .snapshot()
                .generation
                .max(failed_generation);
            let reason = last_err.unwrap_or_else(|| {
                "Automatic reconnect timed out after the host switched to the elevated system service. Click reconnect to retry".to_owned()
            });
            *session
                .remote_failure
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some((final_gen, reason));
            session.notify_all_session_windows();
        }
    });
}

pub(super) async fn handle_hot_stream_renegotiation(
    args: &ViewerControlRxArgs,
    next_neg: StreamNegotiation,
) {
    let prev_codec = {
        let mut guard = args
            .active_negotiated
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev = guard.selected_codec;
        *guard = next_neg.clone();
        prev
    };
    args.session.audio_enabled.store(
        next_neg.audio_enabled && args.session.enable_audio_playback,
        Ordering::Relaxed,
    );
    if next_neg.width > 0 && next_neg.height > 0 {
        args.session
            .actual_width
            .store(next_neg.width, Ordering::Relaxed);
        args.session
            .actual_height
            .store(next_neg.height, Ordering::Relaxed);
    }
    args.session.sync_profile_from_negotiated(&next_neg);
    let _ = args
        .session
        .orchestrator
        .update_negotiated(args.generation, next_neg.clone());
    args.session.notify_all_session_windows();

    let prefer_hw = args.session.prefer_hardware_decoder();
    let hw_pref_changed = args
        .last_applied_prefer_hw
        .swap(prefer_hw, Ordering::AcqRel)
        != prefer_hw;
    let actual_codec = args
        .runner_arc
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|runner| {
            let stats = runner.stats();
            stats.decoder_codec.or(stats.active_codec)
        });
    let active_codec = actual_codec.unwrap_or(prev_codec);
    if next_neg.selected_codec == active_codec && !hw_pref_changed {
        return;
    }

    rebuild_viewer_decoder(args, next_neg.selected_codec, prefer_hw).await;
    if hw_pref_changed {
        rebuild_secondary_decoders(args, prefer_hw).await;
    }
    info!(
        from = ?active_codec,
        to = ?next_neg.selected_codec,
        is_hw = args.hw_decoder.load(Ordering::Relaxed),
        "The controller rebuilt the decoder smoothly with the hot negotiation"
    );
}

pub(crate) async fn rebuild_secondary_decoders(args: &ViewerControlRxArgs, prefer_hw: bool) {
    let fallback_codec = args
        .active_negotiated
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .selected_codec;
    let targets: Vec<(u16, ghostdesk_domain::VideoCodecKind)> = args
        .secondary_decoders
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|(&display_id, runner)| {
            let stats = runner.stats();
            (
                display_id,
                stats
                    .decoder_codec
                    .or(stats.active_codec)
                    .unwrap_or(fallback_codec),
            )
        })
        .collect();
    for (display_id, codec) in targets {
        if args.cancel.is_cancelled() {
            return;
        }
        let (_, mut new_runner) = match spawn_decoder_runner_blocking(codec, prefer_hw).await {
            Ok(rebuilt) => rebuilt,
            Err(err) => {
                warn!(
                    display_id,
                    ?codec,
                    "Rebuilding the secondary display decoder with the new hardware decoding preference failed; keeping the old runner: {err}"
                );
                continue;
            }
        };
        if args.cancel.is_cancelled() {
            let stop_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
            let _ = tokio::task::spawn_blocking(move || {
                let _ = new_runner.shutdown(stop_deadline);
            })
            .await;
            return;
        }
        let new_slot = new_runner.latest_frame_slot();
        bind_decoder_idr_callback(&new_runner, &args.idr_dispatcher, Some(display_id));
        let (old_runner, orphan_runner) = {
            let mut map = args
                .secondary_decoders
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(slot) = map.get_mut(&display_id) {
                (Some(std::mem::replace(slot, new_runner)), None)
            } else {
                (None, Some(new_runner))
            }
        };
        if let Some(mut old_runner) = old_runner {
            let stop_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
            let _ = tokio::task::spawn_blocking(move || {
                let _ = old_runner.shutdown(stop_deadline);
            })
            .await;
            args.session.bind_display_slot(display_id, new_slot);
            args.idr_dispatcher
                .request(Some(display_id), IdrReason::DecoderReset);
        } else if let Some(mut orphan_runner) = orphan_runner {
            let stop_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
            let _ = tokio::task::spawn_blocking(move || {
                let _ = orphan_runner.shutdown(stop_deadline);
            })
            .await;
        }
    }
}

pub(super) async fn rebuild_viewer_decoder(
    args: &ViewerControlRxArgs,
    codec: ghostdesk_domain::VideoCodecKind,
    prefer_hw: bool,
) {
    let rebuilt = tokio::task::spawn_blocking(move || {
        let pool = FrameBufferPool::new(4, DEFAULT_FRAME_POOL_MAX_BYTES);
        match DecoderFactory::create(codec, prefer_hw) {
            Ok((backend, decoder)) => {
                let runner =
                    ViewerMediaRunner::spawn(decoder, VIEWER_DECODE_QUEUE_DEPTH, Some(pool))?;
                Ok::<_, AppError>((backend.is_hardware(), runner))
            }
            Err(err) => {
                warn!(?codec, "Controller hot decoder rebuild failed; switching to lazy start on the first packet: {err}");
                let runner = ViewerMediaRunner::spawn_lazy(
                    prefer_hw,
                    VIEWER_DECODE_QUEUE_DEPTH,
                    Some(pool),
                )?;
                Ok::<_, AppError>((false, runner))
            }
        }
    })
    .await;

    match rebuilt {
        Ok(Ok((is_hw, mut new_runner))) => {
            if args.cancel.is_cancelled() {
                let stop_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = new_runner.shutdown(stop_deadline);
                })
                .await;
                return;
            }
            let new_slot = new_runner.latest_frame_slot();
            bind_decoder_idr_callback(&new_runner, &args.idr_dispatcher, None);
            args.session.bind_latest_slot(new_slot);
            let old_runner = args
                .runner_arc
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .replace(new_runner);
            if let Some(mut old_runner) = old_runner {
                let stop_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = old_runner.shutdown(stop_deadline);
                })
                .await;
            }
            args.hw_decoder.store(is_hw, Ordering::Relaxed);
            args.reset_recovery_gate.store(true, Ordering::Release);
            args.idr_dispatcher.request(None, IdrReason::DecoderReset);
            for did in args.session.detached_display_ids() {
                args.idr_dispatcher
                    .request(Some(did), IdrReason::DecoderReset);
            }
        }
        Ok(Err(err)) => warn!(?codec, "Controller hot decoder rebuild failed: {err}"),
        Err(err) => warn!(
            ?codec,
            "The controller hot decoder rebuild task failed: {err}"
        ),
    }
}
