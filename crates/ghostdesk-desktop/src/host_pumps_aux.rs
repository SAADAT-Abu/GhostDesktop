//! @author kongweiguang

#[path = "host_pumps_audio.rs"]
mod audio;

pub(crate) use audio::spawn_audio_tx_task;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::Receiver;
use ghostdesk_application::{
    AppError, ControlMessage, HostSessionOrchestrator, SessionTopologySyncState, SystemControlKind,
    ports::{
        media::{AudioFrame, AudioPlayer, DisplayInfo, EncodedFrame, EncoderConfig, InputInjector},
        system::ClipboardPort,
        transport::PeerTransport,
    },
};
use ghostdesk_domain::{AccessMode, SessionId};
use ghostdesk_media::{
    CaptureFactory, HostMediaRunner, STREAM_AUDIO_SAMPLE_RATE,
    capture::is_display_resolution_drifted,
};
use ghostdesk_protocol::DatagramPacket;
use ghostdesk_protocol::DisplayDescriptor;
use ghostdesk_transport::{AbrController, IrohPeerTransport};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::super::host_cursor::{CursorPublisher, CursorTransport};
use crate::{host_ext_handlers::WebRtcSessionSlot, shared_peer::now_unix_us};

pub(crate) fn spawn_cursor_publisher(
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

pub(crate) struct DatagramRxArgs {
    pub peer_dgram: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub webrtc_dgram_rx: mpsc::Receiver<DatagramPacket>,
    pub injector_dgram: Arc<Mutex<Box<dyn InputInjector>>>,
    pub runner_dgram: Arc<Mutex<Option<HostMediaRunner>>>,
    pub mic_enabled_dgram: Arc<AtomicBool>,
    pub intercom_enabled_dgram: Arc<AtomicBool>,
    pub mic_player_dgram: Arc<Mutex<Option<Box<dyn AudioPlayer>>>>,
    pub input_uipi_blocked: Arc<AtomicBool>,
    pub granted_mode: AccessMode,
    pub cancel_dgram: CancellationToken,
}

pub(crate) fn spawn_primary_video_bridge(
    peer: &Arc<IrohPeerTransport>,
    subordinate_runners: &super::SubordinateDisplayMap,
    encoded_rx_slot: &Arc<Mutex<(Receiver<EncodedFrame>, u64)>>,
    session_cancel: &CancellationToken,
    tasks: &mut Vec<JoinHandle<()>>,
) {
    let video_bridge_cancel = session_cancel.clone();
    let encoded_slot_bridge = Arc::clone(encoded_rx_slot);
    let peer_video = Arc::clone(peer);
    let seq_video = subordinate_runners.clone();
    tasks.push(tokio::task::spawn_blocking(move || {
        while !video_bridge_cancel.is_cancelled() {
            let (rx, runner_generation) = encoded_slot_bridge
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(frame) => {
                    if let Err(err) = seq_video.send_sequenced_video_frame_owned(
                        &peer_video,
                        frame.header,
                        frame.payload,
                        runner_generation,
                    ) {
                        debug!("The host finished sending video frames: {err}");
                        break;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }));
}

pub(crate) fn spawn_datagram_rx_task(mut args: DatagramRxArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let pkt = tokio::select! {
                _ = args.cancel_dgram.cancelled() => break,
                maybe_p2p = args.webrtc_dgram_rx.recv() => match maybe_p2p {
                    Some(pkt) => pkt,
                    None => match args.peer_dgram.recv_datagram().await {
                        Ok(Some(pkt)) => pkt,
                        Ok(None) | Err(_) => break,
                    },
                },
                received = args.peer_dgram.recv_datagram() => match received {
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
                        let mut inj = args
                            .injector_dgram
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        inj.inject_mouse_move(display_id, x_norm, y_norm)
                    };
                    sync_uipi_blocked_edge(
                        &args.peer_dgram,
                        &args.webrtc_slot,
                        &args.input_uipi_blocked,
                        res,
                    );
                }
                DatagramPacket::MouseRelative { dx, dy, .. }
                    if args.granted_mode == AccessMode::FullControl =>
                {
                    let res = {
                        let mut inj = args
                            .injector_dgram
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        inj.inject_mouse_relative(dx, dy)
                    };
                    sync_uipi_blocked_edge(
                        &args.peer_dgram,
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
                    && (args.mic_enabled_dgram.load(Ordering::Relaxed)
                        || args.intercom_enabled_dgram.load(Ordering::Relaxed)) =>
                {
                    let frame = AudioFrame {
                        seq,
                        timestamp_us,
                        sample_rate: STREAM_AUDIO_SAMPLE_RATE,
                        channels,
                        frame_ms,
                        payload,
                    };
                    let mut guard = args
                        .mic_player_dgram
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if let Some(player) = guard.as_mut() {
                        let _ = player.play(&frame);
                    }
                }
                DatagramPacket::TelemetryPing { seq, client_ts_us } => {
                    let host_encode_us = args
                        .runner_dgram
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
                        .send_datagram_prefer_p2p(&args.peer_dgram, &pong)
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

pub(crate) struct ClipboardTxArgs {
    pub clipboard: Arc<dyn ClipboardPort>,
    pub system_clipboard: Option<Arc<ghostdesk_infrastructure::SystemClipboardPort>>,
    pub file_guard: Arc<ghostdesk_infrastructure::HostFileAccessGuard>,
    pub local_clip_shelf: Arc<ghostdesk_application::tools::VirtualClipboardShelf>,
    pub orchestrator: Arc<ghostdesk_application::HostSessionOrchestrator>,
    pub session_id: ghostdesk_domain::SessionId,
    pub allow_file_transfer: Arc<AtomicBool>,
    pub peer_clip: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub clip_enabled: Arc<AtomicBool>,
    pub clip_gate: Option<Arc<crate::host_pumps::clip_bulk::ClipGate>>,
    pub clipboard_outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    pub cancel_clip: CancellationToken,
}

pub(crate) fn spawn_clipboard_tx_task(args: ClipboardTxArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let mut last_polled_seq: Option<u64> = None;
        let mut last_sent: Option<(u64, blake3::Hash)> = None;
        let mut next_offer_id = 1_u64;
        loop {
            tokio::select! {
                _ = args.cancel_clip.cancelled() => break,
                _ = interval.tick() => {
                    if !args.clip_enabled.load(Ordering::Relaxed) {
                        continue;
                    }
                    if !args.orchestrator.owns_clipboard_sync(args.session_id) {
                        continue;
                    }
                    let epoch = args.clip_gate.as_ref().and_then(|gate| gate.token());
                    if args.clip_gate.is_some() && epoch.is_none() { continue; }
                    let seq_before = args.clipboard.change_sequence();
                    if seq_before.is_some() && seq_before == last_polled_seq {
                        continue;
                    }
                    if let Some(ref sys_clip) = args.system_clipboard
                        && args.allow_file_transfer.load(Ordering::Relaxed)
                        && let Some(peer_ext) = args.orchestrator.peer_capabilities_ext(args.session_id)
                    {
                        if peer_ext.supports(ghostdesk_protocol::FEAT_BIDIR_VIRTUAL_FILE_TREE) {
                            let sc = Arc::clone(sys_clip);
                            let fg = Arc::clone(&args.file_guard);
                            let sh = Arc::clone(&args.local_clip_shelf);
                            let ext = peer_ext.clone();
                            let gate = args.clip_gate.clone();
                            let offer_epoch = epoch.clone();
                            let maybe_msg = tokio::task::spawn_blocking(move || {
                                let raw = sc.poll_changed_files().ok().flatten()?;
                                if raw.is_empty() {
                                    return None;
                                }
                                let offer = || {
                                    let allowed = fg.replace_clipboard_offered_files(&raw);
                                    if allowed.is_empty() { return None; }
                                    sh.offer_paths(&allowed).to_control_message_for_peer(&ext, true)
                                };
                                if let (Some(gate), Some(token)) = (gate, offer_epoch) {
                                    gate.with_epoch(&token, offer).flatten()
                                } else { offer() }
                            })
                            .await
                            .ok()
                            .flatten();
                            if let Some(msg) = maybe_msg {
                                if epoch.as_ref().is_some_and(|token| token.is_cancelled()) {
                                    args.local_clip_shelf.clear_and_withdraw();
                                    args.file_guard.clear_clipboard_offered_files();
                                    continue;
                                }
                                if args
                                    .webrtc_slot
                                    .send_control_prefer_p2p(&args.peer_clip, &msg)
                                    .await
                                    .is_err()
                                {
                                    tracing::warn!("Failed to send the clipboard file offer; keeping the poll to retry next tick");
                                    continue;
                                }
                                last_polled_seq = seq_before;
                                continue;
                            }
                        } else if peer_ext.supports(ghostdesk_protocol::FEAT_REMOTE_FILE_OFFER) {
                            let sc = Arc::clone(sys_clip);
                            let fg = Arc::clone(&args.file_guard);
                            if let Ok(Some(files)) = tokio::task::spawn_blocking(move || {
                                crate::host_net_diag::collect_offered_clipboard_files(&sc, Some(&fg))
                            })
                            .await
                            {
                                if epoch.as_ref().is_some_and(|token| token.is_cancelled()) { continue; }
                                let offer_id = next_offer_id;
                                next_offer_id = next_offer_id.saturating_add(1);
                                if args
                                    .webrtc_slot
                                    .send_control_prefer_p2p(
                                        &args.peer_clip,
                                        &ControlMessage::RemoteFilesOffered { offer_id, files },
                                    )
                                    .await
                                    .is_err()
                                {
                                    tracing::warn!("Failed to send the regular file offer; keeping the poll to retry next tick");
                                    continue;
                                }
                                last_polled_seq = seq_before;
                                continue;
                            }
                        }
                    }
                    match args.clipboard.read().await {
                        Ok(Some(payload)) => {
                            if epoch.as_ref().is_some_and(|token| token.is_cancelled()) { continue; }
                            args.file_guard.clear_clipboard_offered_files();
                            args.local_clip_shelf.clear_and_withdraw();
                            let mut hasher = blake3::Hasher::new();
                            match &payload {
                                ghostdesk_application::ports::system::ClipboardPayload::Text(text) => {
                                    hasher.update(b"T:");
                                    hasher.update(text.as_bytes());
                                }
                                ghostdesk_application::ports::system::ClipboardPayload::ImagePng(
                                    png,
                                ) => {
                                    hasher.update(b"I:");
                                    hasher.update(png);
                                }
                            }
                            let digest = Some(hasher.finalize());
                            if !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&payload)
                            {
                                tracing::warn!(
                                    bytes = ghostdesk_application::clipboard_payload_len(&payload),
                                    "The host clipboard payload exceeds the single frame budget; skipping sync this round"
                                );
                                last_polled_seq = seq_before;
                                continue;
                            }
                            if digest.is_some_and(|digest| args.clipboard_outbound.is_duplicate(last_sent, digest)) {
                                last_polled_seq = seq_before;
                                continue;
                            }
                            if args.webrtc_slot
                                .send_control_prefer_p2p(&args.peer_clip, &ControlMessage::ClipboardUpdate(payload))
                                .await
                                .is_err()
                            {
                                tracing::warn!("Failed to send the host clipboard update; keeping the poll to retry next tick");
                                continue;
                            }
                            if let Some(digest) = digest {
                                last_sent = Some((args.clipboard_outbound.generation(), digest));
                            }
                            last_polled_seq = seq_before;
                        }
                        Ok(None) => {
                            last_polled_seq = seq_before;
                        }
                        Err(_) => {
                            debug!("Failed to read the host clipboard; waiting for the next round to retry");
                        }
                    }
                }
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

pub(crate) struct AbrLoopArgs {
    pub peer_abr: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub streams: super::SubordinateDisplayMap,
    pub runner_abr: Arc<Mutex<Option<HostMediaRunner>>>,
    pub abr: Arc<Mutex<AbrController>>,
    pub cfg_abr: Arc<Mutex<EncoderConfig>>,
    pub session_id: SessionId,
    pub orchestrator: Arc<HostSessionOrchestrator>,
    pub injector: Arc<Mutex<Box<dyn InputInjector>>>,
    pub cancel_abr: CancellationToken,
}

pub(crate) fn spawn_abr_loop_task(args: AbrLoopArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let AbrLoopArgs {
            peer_abr,
            webrtc_slot,
            streams,
            runner_abr,
            abr,
            cfg_abr,
            session_id,
            orchestrator,
            injector,
            cancel_abr,
        } = args;
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let mut last_abr_idr_at: Option<Instant> = None;
        let mut sync_state = SessionTopologySyncState::for_startup();
        let mut last_active_display = orchestrator.active_display_id(session_id);
        streams.bind_peer(&peer_abr);
        let initial_primary_id = effective_primary_display_id(&runner_abr, || {
            orchestrator.active_display_id(session_id)
        });
        streams.rebalance_with_peer(initial_primary_id, &peer_abr);
        let mut pending_display_switch: Option<u16> = None;
        let mut display_switch_retries = 0u8;
        let mut last_runner_instance_id: Option<u64> = None;
        let mut request_primary_idr_next_tick = false;
        loop {
            tokio::select! {
                _ = cancel_abr.cancelled() => break,
                _ = interval.tick() => {
                    let is_keepalive = streams.all_idle();
                    let current_active = orchestrator.active_display_id(session_id);
                    if current_active != last_active_display {
                        last_active_display = current_active;
                        if pending_display_switch != current_active {
                            pending_display_switch = current_active;
                        }
                    }
                    let mut switch_to_confirm = None;
                    let (is_deferred_recovery, captured_dims, effective_primary_id) = {
                        let runner_guard = runner_abr.lock().unwrap_or_else(|p| p.into_inner());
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
                                        session_id = %session_id,
                                        display_id = target_display,
                                        actual_display_id = runner.active_display_id(),
                                        max_retries = MAX_DISPLAY_SWITCH_RETRIES,
                                        "The host display switch retries were exhausted without confirmation; keeping the actual primary display and stopping resends"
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
                        match streams.confirm_primary_display_switch(target_display, "").await {
                            Ok(_) => settle_display_switch(
                                DisplaySwitchAction::Confirmed,
                                &mut pending_display_switch,
                                &mut display_switch_retries,
                            ),
                            Err(err) => tracing::warn!(
                                session_id = %session_id,
                                display_id = target_display,
                                attempt = display_switch_retries,
                                max_retries = MAX_DISPLAY_SWITCH_RETRIES,
                                "The host failed to confirm the display switch; keeping the pending confirmation state: {err}"
                            ),
                        }
                    }
                    let resync_requested = injector
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take_topology_resync_requested();
                    let (base_gen, cached_displays) = orchestrator.displays_with_generation();
                    let drifted = captured_dims.and_then(|(cap_id, cap_w, cap_h)| {
                        cached_displays
                            .iter()
                            .find(|d| d.id == cap_id)
                            .filter(|d| is_display_resolution_drifted(d.width, d.height, cap_w, cap_h))
                            .map(|display| (display, cap_w, cap_h))
                    });
                    let now = Instant::now();
                    if sync_state.should_probe_drift(
                        now,
                        Duration::from_secs(1),
                        resync_requested,
                        drifted.is_some(),
                    ) {
                        sync_state.mark_probed(now);
                        let injected = orchestrator.display_enumerator();
                        let refreshed = tokio::task::spawn_blocking(move || match injected {
                            Some(enumerate) => enumerate(),
                            None => CaptureFactory::enumerate_displays().unwrap_or_default(),
                        })
                        .await
                        .unwrap_or_default();
                        let descriptors = SessionTopologySyncState::probe_descriptors(&refreshed);
                        if !cancel_abr.is_cancelled() && drifted.is_none_or(|(previous, cap_w, cap_h)| {
                            sync_state.accepts_drift_probe(previous, &descriptors, |display| {
                                !is_display_resolution_drifted(display.width, display.height, cap_w, cap_h)
                            })
                        }) {
                            let _ = sync_state.commit_probe(
                                &orchestrator,
                                session_id,
                                base_gen,
                                descriptors,
                            );
                        }
                    }
                    if let Some((cur_gen, need_inj_sync, descriptors)) =
                        sync_state.pending_delivery(&orchestrator, session_id)
                    {
                        if need_inj_sync {
                            let mut guard = injector.lock().unwrap_or_else(|p| p.into_inner());
                            if !cancel_abr.is_cancelled() && orchestrator.session_has_topology(session_id, cur_gen) {
                                guard.update_displays(descriptors_to_display_infos(&descriptors));
                                sync_state.mark_injector_synced(cur_gen);
                            }
                        }
                        if !cancel_abr.is_cancelled() && orchestrator.session_has_topology(session_id, cur_gen) && webrtc_slot
                            .send_control_prefer_p2p(
                                &peer_abr,
                                &ControlMessage::DisplayTopology(descriptors),
                            )
                            .await
                            .is_ok()
                        {
                            sync_state.mark_delivered(cur_gen);
                        }
                    }
                    if is_deferred_recovery {
                        streams.rebalance_with_peer(effective_primary_id, &peer_abr);
                        continue;
                    }
                    let (sample, activity) = webrtc_slot.sample_abr_inputs(&peer_abr, is_keepalive);
                    let decision = {
                        let mut guard = abr.lock().unwrap_or_else(|p| p.into_inner());
                        guard.observe_with_activity(&sample, activity)
                    };
                    {
                        let mut cfg = cfg_abr.lock().unwrap_or_else(|p| p.into_inner());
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
                    streams.rebalance_with_peer(effective_primary_id, &peer_abr);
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
