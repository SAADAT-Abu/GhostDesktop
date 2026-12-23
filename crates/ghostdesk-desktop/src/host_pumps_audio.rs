//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded};
use ghostdesk_application::ports::media::AudioFrame;
use ghostdesk_media::{AudioCapturerFactory, has_audio_capture_endpoint};
use ghostdesk_protocol::DatagramPacket;
use ghostdesk_transport::IrohPeerTransport;
use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::host_ext_handlers::WebRtcSessionSlot;

const MAX_QUEUED_AUDIO_FRAMES: usize = 8;
const SEND_ERROR_BACKOFF_THRESHOLD: u32 = 10;
const SEND_ERROR_BACKOFF_DURATION: Duration = Duration::from_millis(100);

fn push_frame_drop_oldest(
    tx: &Sender<AudioFrame>,
    rx_for_drop: &Receiver<AudioFrame>,
    frame: AudioFrame,
    dropped_frames: &AtomicU64,
    queue_notify: &Notify,
) -> bool {
    let mut pending = frame;
    for _ in 0..(MAX_QUEUED_AUDIO_FRAMES + 2) {
        match tx.try_send(pending) {
            Ok(()) => {
                queue_notify.notify_one();
                return true;
            }
            Err(TrySendError::Full(returned)) => {
                pending = returned;
                if rx_for_drop.try_recv().is_ok() {
                    dropped_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
    dropped_frames.fetch_add(1, Ordering::Relaxed);
    false
}

pub(crate) fn spawn_audio_tx_task(
    peer_audio: Arc<IrohPeerTransport>,
    webrtc_slot: WebRtcSessionSlot,
    audio_enabled: Arc<AtomicBool>,
    selected_output_device: Arc<Mutex<Option<String>>>,
    rebind_notify: Arc<Notify>,
    session_cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if !has_audio_capture_endpoint() {
            debug!(
                "No system loopback audio capture endpoint on this platform; skipping the audio send pump"
            );
            return;
        }
        let mut idle_tick = tokio::time::interval(Duration::from_millis(200));
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let send_errors = Arc::new(AtomicU64::new(0));
        loop {
            if session_cancel.is_cancelled() {
                break;
            }
            if !audio_enabled.load(Ordering::Relaxed) {
                tokio::select! {
                    _ = session_cancel.cancelled() => break,
                    _ = rebind_notify.notified() => continue,
                    _ = idle_tick.tick() => continue,
                }
            }

            let Ok(mut capturer) = AudioCapturerFactory::create_system_loopback() else {
                tokio::select! {
                    _ = session_cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                }
            };
            if let Some(ref dev) = *selected_output_device
                .lock()
                .unwrap_or_else(|p| p.into_inner())
            {
                let _ = capturer.select_device(Some(dev.as_str()));
            }
            let audio_stop = session_cancel.child_token();
            let (tx, rx) = bounded::<AudioFrame>(MAX_QUEUED_AUDIO_FRAMES);
            let rx_for_drop = rx.clone();
            let queue_notify = Arc::new(Notify::new());
            let c_audio = audio_stop.clone();
            let enabled_cap = Arc::clone(&audio_enabled);
            let dropped_cap = Arc::clone(&dropped_frames);
            let notify_cap = Arc::clone(&queue_notify);
            let cap_handle = tokio::task::spawn_blocking(move || {
                while !c_audio.is_cancelled() && enabled_cap.load(Ordering::Relaxed) {
                    match capturer.capture_next(20) {
                        Ok(Some(frame)) => {
                            if !push_frame_drop_oldest(
                                &tx,
                                &rx_for_drop,
                                frame,
                                &dropped_cap,
                                &notify_cap,
                            ) {
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
                notify_cap.notify_one();
                drop(tx);
                drop(rx_for_drop);
            });

            let mut consecutive_send_errors: u32 = 0;
            loop {
                if session_cancel.is_cancelled()
                    || audio_stop.is_cancelled()
                    || !audio_enabled.load(Ordering::Relaxed)
                {
                    break;
                }
                let frame = loop {
                    let notified = queue_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    tokio::select! {
                        biased;
                        _ = session_cancel.cancelled() => break None,
                        _ = audio_stop.cancelled() => break None,
                        _ = rebind_notify.notified() => break None,
                        _ = tokio::task::yield_now() => {}
                    }
                    if !audio_enabled.load(Ordering::Relaxed) {
                        break None;
                    }
                    match rx.try_recv() {
                        Ok(frame) => break Some(frame),
                        Err(TryRecvError::Disconnected) => break None,
                        Err(TryRecvError::Empty) => {}
                    }
                    tokio::select! {
                        _ = audio_stop.cancelled() => break None,
                        _ = rebind_notify.notified() => break None,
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
                    send_errors.fetch_add(1, Ordering::Relaxed);
                    consecutive_send_errors = consecutive_send_errors.saturating_add(1);
                    if consecutive_send_errors >= SEND_ERROR_BACKOFF_THRESHOLD {
                        consecutive_send_errors = 0;
                        tokio::select! {
                            _ = session_cancel.cancelled() => break,
                            _ = tokio::time::sleep(SEND_ERROR_BACKOFF_DURATION) => {}
                        }
                    }
                } else {
                    consecutive_send_errors = 0;
                }
            }
            audio_stop.cancel();
            drop(rx);
            let _ = tokio::time::timeout(Duration::from_millis(500), cap_handle).await;
            let dropped = dropped_frames.load(Ordering::Relaxed);
            let errors = send_errors.load(Ordering::Relaxed);
            if dropped > 0 || errors > 0 {
                debug!(
                    dropped_audio_frames = dropped,
                    audio_send_errors = errors,
                    "Desktop host audio send pump stats (old frames dropped when the queue is full / transient send error count)"
                );
            }
        }
    })
}

#[cfg(test)]
#[path = "../tests/suites/audio_frame_queue_desktop.rs"]
mod audio_frame_queue_tests;
