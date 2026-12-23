//! @author kongweiguang

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use ghostdesk_application::{
    AppError, ControlMessage, SystemControlKind,
    ports::{
        media::{AudioFrame, AudioPlayer, InputInjector},
        transport::PeerTransport,
    },
};
use ghostdesk_domain::AccessMode;
use ghostdesk_media::{HostMediaRunner, STREAM_AUDIO_SAMPLE_RATE};
use ghostdesk_protocol::DatagramPacket;
use ghostdesk_transport::IrohPeerTransport;
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{host_ext_handlers::WebRtcSessionSlot, shared_peer::now_unix_us};

pub(crate) struct DatagramRxArgs {
    pub peer: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub webrtc_dgram_rx: mpsc::Receiver<DatagramPacket>,
    pub injector: Arc<Mutex<Box<dyn InputInjector>>>,
    pub media_runner: Arc<Mutex<Option<HostMediaRunner>>>,
    pub mic_passthrough_enabled: Arc<AtomicBool>,
    pub voice_intercom_enabled: Arc<AtomicBool>,
    pub mic_player: Arc<Mutex<Option<Box<dyn AudioPlayer>>>>,
    pub input_uipi_blocked: Arc<AtomicBool>,
    pub granted_mode: AccessMode,
    pub orchestrator: Arc<ghostdesk_application::HostSessionOrchestrator>,
    pub session_id: ghostdesk_domain::SessionId,
    pub cancel: CancellationToken,
}

pub(crate) fn spawn_datagram_rx_task(mut args: DatagramRxArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut claimed = false;
        let mut moves_since_claim = 0_u32;
        loop {
            let pkt = tokio::select! {
                _ = args.cancel.cancelled() => break,
                maybe_p2p = args.webrtc_dgram_rx.recv() => match maybe_p2p {
                    Some(pkt) => pkt,
                    None => match args.peer.recv_datagram().await {
                        Ok(Some(pkt)) => pkt,
                        Ok(None) | Err(_) => break,
                    },
                },
                received = args.peer.recv_datagram() => match received {
                    Ok(Some(pkt)) => pkt,
                    Ok(None) | Err(_) => break,
                }
            };
            match pkt {
                DatagramPacket::MouseMove {
                    display_id,
                    x_norm,
                    y_norm,
                    ..
                } if args.granted_mode == AccessMode::FullControl => {
                    let res = {
                        let mut inj = args.injector.lock().unwrap_or_else(|p| p.into_inner());
                        inj.inject_mouse_move(display_id, x_norm, y_norm)
                    };
                    if res.is_ok() {
                        moves_since_claim = moves_since_claim.wrapping_add(1);
                        if !claimed || moves_since_claim >= 32 {
                            moves_since_claim = 0;
                            claimed = args.orchestrator.set_clipboard_owner(args.session_id);
                        }
                    }
                    sync_uipi_blocked_edge(
                        &args.peer,
                        &args.webrtc_slot,
                        &args.input_uipi_blocked,
                        res,
                    );
                }
                DatagramPacket::MouseRelative { dx, dy, .. }
                    if args.granted_mode == AccessMode::FullControl =>
                {
                    let res = {
                        let mut inj = args.injector.lock().unwrap_or_else(|p| p.into_inner());
                        inj.inject_mouse_relative(dx, dy)
                    };
                    if res.is_ok() {
                        moves_since_claim = moves_since_claim.wrapping_add(1);
                        if !claimed || moves_since_claim >= 32 {
                            moves_since_claim = 0;
                            claimed = args.orchestrator.set_clipboard_owner(args.session_id);
                        }
                    }
                    sync_uipi_blocked_edge(
                        &args.peer,
                        &args.webrtc_slot,
                        &args.input_uipi_blocked,
                        res,
                    );
                }
                DatagramPacket::MicAudio {
                    seq,
                    timestamp_us,
                    channels,
                    frame_ms,
                    payload,
                } if args.granted_mode == AccessMode::FullControl
                    && (args.mic_passthrough_enabled.load(Ordering::Relaxed)
                        || args.voice_intercom_enabled.load(Ordering::Relaxed)) =>
                {
                    let frame = AudioFrame {
                        seq,
                        timestamp_us,
                        sample_rate: STREAM_AUDIO_SAMPLE_RATE,
                        channels,
                        frame_ms,
                        payload,
                    };
                    let mut guard = args.mic_player.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(player) = guard.as_mut() {
                        let _ = player.play(&frame);
                    }
                }
                DatagramPacket::TelemetryPing { seq, client_ts_us } => {
                    let host_encode_us = args
                        .media_runner
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .as_ref()
                        .map_or(0, |r| r.stats().last_encode_time_us);
                    let pong = DatagramPacket::TelemetryPong {
                        seq,
                        client_ts_us,
                        host_rx_us: now_unix_us(),
                        host_encode_us,
                    };
                    let _ = args
                        .webrtc_slot
                        .send_datagram_prefer_p2p(&args.peer, &pong)
                        .await;
                }
                _ => {}
            }
        }
    })
}

fn sync_uipi_blocked_edge(
    peer: &IrohPeerTransport,
    webrtc_slot: &WebRtcSessionSlot,
    uipi_blocked: &AtomicBool,
    result: Result<(), AppError>,
) {
    match result {
        Ok(()) if uipi_blocked.swap(false, Ordering::AcqRel) => {
            let _ = webrtc_slot.try_enqueue_or_p2p(
                peer,
                ControlMessage::SystemControlAck {
                    action: SystemControlKind::InputElevationRequired,
                    accepted: true,
                    detail: None,
                },
            );
        }
        Err(AppError::PermissionDenied(reason)) if !uipi_blocked.swap(true, Ordering::AcqRel) => {
            let _ = webrtc_slot.try_enqueue_or_p2p(
                peer,
                ControlMessage::SystemControlAck {
                    action: SystemControlKind::InputElevationRequired,
                    accepted: false,
                    detail: Some(reason),
                },
            );
        }
        _ => {}
    }
}
