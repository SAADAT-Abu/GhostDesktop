//! @author kongweiguang

#[path = "viewer_pumps_audio.rs"]
mod audio;
#[path = "viewer_pumps_renegotiate.rs"]
mod renegotiate;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    ClipboardPayload, ControlMessage, ShutdownDeadline, StreamNegotiation, ViewerSessionSnapshot,
    ports::system::ClipboardPort,
};
use ghostdesk_media::ViewerMediaRunner;
use ghostdesk_protocol::{CursorStreamScope, FEAT_CURSOR_PRESENTATION};
use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::info;

pub use audio::ViewerAudioCommand;
pub(super) use renegotiate::rebuild_secondary_decoders;
pub(in crate::viewer_pumps) use renegotiate::spawn_service_takeover_auto_reconnect;
use renegotiate::{handle_hot_stream_renegotiation, rebuild_viewer_decoder};

use super::telemetry::IdrRequestDispatcher;
use crate::{
    shared_peer::now_unix_us, viewer_clock_sync::ClockSyncFilter, viewer_session::LiveViewerSession,
};

const VIEWER_CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipboardWriteOutcome {
    Applied,
    Failed,
    Cancelled,
}

#[derive(Clone, Default)]
pub(crate) struct LatestClipboardWriter {
    latest: Arc<Mutex<Option<(u64, ClipboardPayload)>>>,
    notify: Arc<Notify>,
    submitted_seq: Arc<AtomicU64>,
    applied_seq: Arc<AtomicU64>,
    settled: Arc<Mutex<Option<(u64, bool)>>>,
    idle: Arc<Notify>,
}

impl LatestClipboardWriter {
    pub(crate) fn submit(&self, payload: ClipboardPayload) {
        let seq = self.submitted_seq.fetch_add(1, Ordering::AcqRel) + 1;
        *self.latest.lock().unwrap_or_else(|p| p.into_inner()) = Some((seq, payload));
        self.notify.notify_one();
    }

    pub(crate) async fn wait_idle(&self, cancel: &CancellationToken) -> ClipboardWriteOutcome {
        let target = self.submitted_seq.load(Ordering::Acquire);
        loop {
            if cancel.is_cancelled() {
                return ClipboardWriteOutcome::Cancelled;
            }
            if self.applied_seq.load(Ordering::Acquire) >= target {
                return ClipboardWriteOutcome::Applied;
            }
            if self
                .settled
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some_and(|(seq, applied)| seq >= target && !applied)
            {
                return ClipboardWriteOutcome::Failed;
            }
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.applied_seq.load(Ordering::Acquire) >= target {
                return ClipboardWriteOutcome::Applied;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return ClipboardWriteOutcome::Cancelled,
                _ = notified => {}
            }
        }
    }

    pub(crate) fn spawn_worker(
        &self,
        clip: Arc<dyn ClipboardPort>,
        cancel: CancellationToken,
    ) -> JoinHandle<()> {
        let latest = Arc::clone(&self.latest);
        let notify = Arc::clone(&self.notify);
        let applied = Arc::clone(&self.applied_seq);
        let settled = Arc::clone(&self.settled);
        let idle = Arc::clone(&self.idle);
        let token = ghostdesk_infrastructure::ClipboardWriteToken::acquire();
        tokio::spawn(async move {
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let item = latest.lock().unwrap_or_else(|p| p.into_inner()).take();
                let Some((seq, payload)) = item else {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        _ = notified => continue,
                    }
                };
                if cancel.is_cancelled() {
                    break;
                }
                let outcome = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    result = tokio::time::timeout(
                        VIEWER_CLIPBOARD_WRITE_TIMEOUT,
                        clip.write_fenced(&payload, token.id()),
                    ) => result,
                };
                let applied_now = match outcome {
                    Ok(Ok(applied_now)) => applied_now,
                    Ok(Err(error)) => {
                        tracing::warn!(sequence = seq, %error, "Failed to write the system clipboard; paste will use the old content");
                        false
                    }
                    Err(_) => {
                        tracing::warn!(
                            sequence = seq,
                            timeout_ms = VIEWER_CLIPBOARD_WRITE_TIMEOUT.as_millis(),
                            "Writing the system clipboard timed out; paste will use the old content"
                        );
                        false
                    }
                };
                if applied_now {
                    applied.fetch_max(seq, Ordering::AcqRel);
                }
                *settled.lock().unwrap_or_else(|p| p.into_inner()) = Some((seq, applied_now));
                idle.notify_waiters();
                if !applied_now
                    && !ghostdesk_infrastructure::clipboard_write_token_is_active(token.id())
                {
                    break;
                }
            }
            idle.notify_waiters();
        })
    }
}

pub(crate) async fn barrier_clipboard_before_paste(
    writer: &LatestClipboardWriter,
    cancel: &CancellationToken,
    budget: Duration,
    session: &str,
) -> bool {
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => ClipboardWriteOutcome::Cancelled,
        outcome = writer.wait_idle(cancel) => outcome,
        _ = tokio::time::sleep(budget) => {
            tracing::warn!(
                session,
                budget_ms = budget.as_millis(),
                "Timed out waiting for the clipboard write to land; continuing to inject the paste keys"
            );
            ClipboardWriteOutcome::Failed
        }
    };
    match outcome {
        ClipboardWriteOutcome::Applied => !cancel.is_cancelled(),
        ClipboardWriteOutcome::Failed => {
            tracing::warn!(
                session,
                "The clipboard write before paste did not succeed; the target app may paste old content"
            );
            !cancel.is_cancelled()
        }
        ClipboardWriteOutcome::Cancelled => false,
    }
}

#[cfg(test)]
#[path = "../tests/suites/viewer_clipboard_barrier.rs"]
mod barrier_tests;

pub(super) struct ViewerControlRxArgs {
    pub(super) session: Arc<LiveViewerSession>,
    pub(super) transport: Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    pub(super) runner_arc: Arc<Mutex<Option<ViewerMediaRunner>>>,
    pub(super) active_negotiated: Arc<Mutex<StreamNegotiation>>,
    pub(super) hw_decoder: Arc<AtomicBool>,
    pub(super) last_applied_prefer_hw: Arc<AtomicBool>,
    pub(super) secondary_decoders: Arc<Mutex<HashMap<u16, ViewerMediaRunner>>>,
    pub(super) reset_recovery_gate: Arc<AtomicBool>,
    pub(super) clock_sync: Arc<ClockSyncFilter>,
    pub(super) idr_dispatcher: IdrRequestDispatcher,
    pub(super) generation: ghostdesk_domain::SessionGeneration,
    pub(super) cancel: CancellationToken,
    pub(super) termination: Arc<super::termination::ViewerTerminationCoordinator>,
}

fn spawn_serialized_voice_capture_start(
    session: Arc<LiveViewerSession>,
    action: ghostdesk_application::SystemControlKind,
    detail: Option<String>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let _guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            guard = session.voice_op_lock.lock() => guard,
        };
        if cancel.is_cancelled() {
            return;
        }
        session
            .confirm_and_start_voice_capture(action, detail, cancel)
            .await;
    });
}

pub fn should_activate_uac_warning_for_rejection(detail: Option<&str>) -> bool {
    match detail.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(text) => {
            let lower = text.to_lowercase();
            !lower.contains("view-only")
                && !lower.contains("system service")
                && (text.contains("UIPI") || text.contains("SendInput"))
        }
    }
}

pub fn should_auto_reconnect_for_service_takeover(detail: Option<&str>) -> bool {
    detail.is_some_and(|text| text.contains("switching to service hosting"))
}

pub(super) async fn teardown_viewer_pipelines(
    session: &Arc<LiveViewerSession>,
    generation: ghostdesk_domain::SessionGeneration,
    reason: &str,
    runner_arc: &Arc<Mutex<Option<ViewerMediaRunner>>>,
    secondary_decoders: &Arc<Mutex<HashMap<u16, ViewerMediaRunner>>>,
    cancel: &CancellationToken,
) -> Option<ViewerSessionSnapshot> {
    cancel.cancel();
    session.reset_voice_state();
    let cleanup_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
    let mut runners: Vec<ViewerMediaRunner> = secondary_decoders
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, runner)| runner)
        .collect();
    if let Some(primary) = runner_arc.lock().unwrap_or_else(|p| p.into_inner()).take() {
        runners.push(primary);
    }
    for mut runner in runners {
        let remaining = cleanup_deadline.remaining();
        let stop_task = tokio::task::spawn_blocking(move || {
            let _ = runner.shutdown(cleanup_deadline);
        });
        if !remaining.is_zero() {
            let _ = tokio::time::timeout(remaining, stop_task).await;
        }
    }
    if session.orchestrator.snapshot().generation == generation
        && let Ok(closed_snap) = session
            .orchestrator
            .disconnect(reason, cleanup_deadline)
            .await
    {
        session.uac_warning.store(false, Ordering::Relaxed);
        return Some(closed_snap);
    }
    None
}

pub(super) fn spawn_viewer_control_rx(args: ViewerControlRxArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let clip_writer = args.session.clipboard.clone().map(|clip| {
            let writer = LatestClipboardWriter::default();
            let handle = writer.spawn_worker(clip, args.cancel.clone());
            (writer, handle)
        });
        let mut remote_disconnect_reason: Option<String> = None;
        loop {
            let msg = tokio::select! {
                _ = args.cancel.cancelled() => break,
                res = args.transport.recv_control() => match res {
                    Ok(Some(msg)) => msg,
                    Ok(None) => {
                        remote_disconnect_reason = Some("The remote host closed the control channel".to_owned());
                        break;
                    }
                    Err(err) => {
                        remote_disconnect_reason = Some(format!("The remote control channel connection was interrupted: {err}"));
                        break;
                    }
                }
            };
            if args.session.diag_router.deliver_control_message(&msg) {
                continue;
            }
            if args.transport.route_p2p_control(&msg) {
                continue;
            }
            match msg {
                ControlMessage::PeerCapabilitiesExt {
                    feature_bits,
                    hw_encode,
                    capture_backend,
                } => {
                    args.session
                        .catalog
                        .capabilities
                        .send_replace(Some(feature_bits));
                    let supports_cursor_presentation =
                        feature_bits & FEAT_CURSOR_PRESENTATION == FEAT_CURSOR_PRESENTATION;
                    args.session.cursor_coordinator().set_peer_capabilities(
                        supports_cursor_presentation,
                        Some(capture_backend.as_str()),
                    );
                    let known_displays: Vec<u16> = args
                        .session
                        .orchestrator
                        .snapshot()
                        .displays
                        .iter()
                        .map(|d| d.id)
                        .collect();
                    for display_id in known_displays {
                        args.session.bump_cursor_revision(display_id);
                    }
                    let _ = args.session.orchestrator.update_remote_capabilities_ext(
                        args.generation,
                        ghostdesk_application::PeerCapabilitiesExtInfo {
                            feature_bits,
                            hw_encode,
                            capture_backend,
                        },
                    );
                    args.session.notify_all_session_windows();
                }
                ControlMessage::RemoteFilesOffered { offer_id, files } => {
                    if args.session.clipboard_sync.load(Ordering::Relaxed) {
                        crate::viewer_virtual_files::mount_offered_remote_files(
                            &args.session,
                            offer_id,
                            files,
                        );
                        args.session.notify_all_session_windows();
                    }
                }
                ControlMessage::ClipboardVirtualFilesOffer {
                    offer_id,
                    withdrawn,
                    entries,
                    ..
                } => {
                    tracing::debug!(
                        offer_id,
                        withdrawn,
                        entry_count = entries.len(),
                        "The viewer received a remote ClipboardVirtualFilesOffer"
                    );
                    if args.session.clipboard_sync.load(Ordering::Relaxed) {
                        if withdrawn || entries.is_empty() {
                            crate::viewer_virtual_files::clear_offered_remote_files(&args.session);
                        } else {
                            crate::viewer_virtual_files::mount_offered_virtual_tree(
                                &args.session,
                                offer_id,
                                entries,
                            );
                        }
                        args.session.notify_all_session_windows();
                    }
                }
                ControlMessage::AppIconsResponse { icons } => {
                    args.session.catalog.publish_icons(icons)
                }
                ControlMessage::AppsCatalogV2 { apps } => {
                    args.session.update_apps_catalog_v2(apps);
                }
                ControlMessage::StandaloneApps {
                    request_id,
                    apps,
                    error,
                } => {
                    args.session
                        .catalog
                        .publish_standalone(request_id, apps, error);
                }
                ControlMessage::ClipboardUpdate(payload) => {
                    crate::viewer_virtual_files::clear_offered_remote_files(&args.session);
                    args.session.notify_all_session_windows();
                    if args.session.clipboard_sync.load(Ordering::Relaxed)
                        && let Some((ref writer, _)) = clip_writer
                    {
                        args.session.clipboard_outbound.invalidate();
                        writer.submit(payload);
                    }
                }
                ControlMessage::HostInfo {
                    host_os,
                    host_name,
                    capabilities,
                } => {
                    let _ = args.session.orchestrator.update_remote_host_info(
                        args.generation,
                        host_os,
                        Some(host_name.clone()),
                        capabilities,
                    );
                    args.session
                        .notify_remote_host_name(Some(host_os), &host_name);
                    args.session.notify_all_session_windows();
                }
                ControlMessage::DisplayTopology(displays) => {
                    let _ = args
                        .session
                        .orchestrator
                        .update_displays(args.generation, displays);
                    args.session.notify_all_session_windows();
                }
                ControlMessage::CursorShape(shape) => {
                    let display_id = args
                        .session
                        .orchestrator
                        .snapshot()
                        .active_display_id
                        .unwrap_or(0);
                    let accepted = args
                        .session
                        .cursor_coordinator()
                        .on_legacy_cursor_shape(display_id, shape.clone());
                    if accepted {
                        args.session.bump_cursor_revision(display_id);
                        args.session.notify_display_window(display_id);
                    }
                    args.session.record_cursor_shape(shape);
                }
                ControlMessage::CursorPresentationChanged(update) => {
                    let _ = args.session.apply_cursor_presentation_update(update);
                }
                ControlMessage::CursorState(update) => {
                    let display_id = match &update.stream {
                        CursorStreamScope::Display { display_id, .. } => *display_id,
                        CursorStreamScope::AppWindow { stream_slot, .. } => *stream_slot,
                    };
                    let accepted = args.session.cursor_coordinator().on_cursor_state(update);
                    if accepted {
                        args.session.bump_cursor_revision(display_id);
                        args.session.notify_display_window(display_id);
                    }
                }
                ControlMessage::DisplayModesList { display_id, modes } => {
                    args.session.update_display_modes(display_id, modes);
                    args.session.notify_all_session_windows();
                }
                ControlMessage::InstalledAppsList { apps } => {
                    args.session.update_installed_apps(apps);
                }
                ControlMessage::AudioDevicesUpdated { .. } => {
                    args.session.notify_all_session_windows();
                }
                ControlMessage::SystemControlAck {
                    action,
                    accepted,
                    detail,
                } => {
                    match action {
                        ghostdesk_application::SystemControlKind::InputElevationRequired => {
                            if accepted {
                                args.session.uac_warning.store(false, Ordering::Relaxed);
                                if should_auto_reconnect_for_service_takeover(detail.as_deref()) {
                                    args.termination.mark_service_takeover_auto_reconnect();
                                }
                            } else if should_activate_uac_warning_for_rejection(detail.as_deref()) {
                                args.session.uac_warning.store(true, Ordering::Relaxed);
                            }
                        }
                        ghostdesk_application::SystemControlKind::EnableHostService if accepted => {
                            args.session.uac_warning.store(false, Ordering::Relaxed);
                        }
                        ghostdesk_application::SystemControlKind::HostServiceTakeover
                            if accepted =>
                        {
                            args.session.uac_warning.store(false, Ordering::Relaxed);
                            args.termination.mark_service_takeover_auto_reconnect();
                        }
                        _ => {}
                    }
                    if action == ghostdesk_application::SystemControlKind::MuteHostAudio {
                        args.session.apply_host_mute_ack(accepted);
                    }
                    if action == ghostdesk_application::SystemControlKind::MicPassthrough {
                        if accepted && args.session.is_mic_requested() {
                            spawn_serialized_voice_capture_start(
                                Arc::clone(&args.session),
                                ghostdesk_application::SystemControlKind::MicPassthrough,
                                detail,
                                args.cancel.clone(),
                            );
                            continue;
                        }
                        args.session.mic_passthrough.store(false, Ordering::Release);
                        if !accepted {
                            args.session.set_mic_requested(false);
                        }
                        args.session.stop_mic_capture_if_idle();
                    }
                    if action == ghostdesk_application::SystemControlKind::VoiceIntercom {
                        if accepted && args.session.is_voice_intercom_requested() {
                            spawn_serialized_voice_capture_start(
                                Arc::clone(&args.session),
                                ghostdesk_application::SystemControlKind::VoiceIntercom,
                                detail,
                                args.cancel.clone(),
                            );
                            continue;
                        }
                        args.session.voice_intercom.store(false, Ordering::Release);
                        if !accepted {
                            args.session.set_voice_intercom_requested(false);
                        }
                        args.session.stop_mic_capture_if_idle();
                    }
                    if action == ghostdesk_application::SystemControlKind::HardwareCodec && accepted
                    {
                        let prefer_hw = args.session.prefer_hardware_decoder();
                        if prefer_hw != args.last_applied_prefer_hw.load(Ordering::Acquire) {
                            let codec = args
                                .active_negotiated
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .selected_codec;
                            rebuild_viewer_decoder(&args, codec, prefer_hw).await;
                            rebuild_secondary_decoders(&args, prefer_hw).await;
                        }
                        args.last_applied_prefer_hw
                            .store(prefer_hw, Ordering::Release);
                    }
                    args.session
                        .push_system_control_ack(ghostdesk_ui::SystemControlAck {
                            action,
                            accepted,
                            detail,
                        });
                }
                ControlMessage::SystemControlAckTracked {
                    action,
                    request_seq,
                    accepted,
                    effective_privacy_mode,
                    input_locked,
                    recovery_pending,
                    detail,
                } => {
                    args.session.push_tracked_system_control_ack(
                        ghostdesk_ui::TrackedSystemControlAck {
                            action,
                            request_seq,
                            accepted,
                            effective_privacy_mode,
                            input_locked,
                            recovery_pending,
                            detail,
                        },
                    );
                }
                ControlMessage::NegotiateStream(next_neg) => {
                    handle_hot_stream_renegotiation(&args, next_neg).await;
                }
                ControlMessage::Pong {
                    client_ts_us,
                    host_rx_us,
                    ..
                } => {
                    args.clock_sync
                        .record_pong(client_ts_us, host_rx_us, now_unix_us());
                }
                ControlMessage::SessionClosing { reason } => {
                    info!("Received a remote session close notice: {reason}");
                    remote_disconnect_reason = Some(reason);
                    break;
                }
                _ => {}
            }
        }

        if let Some((_, handle)) = clip_writer {
            handle.abort();
        }
        crate::viewer_virtual_files::clear_offered_remote_files(&args.session);
        if let Some(reason) = remote_disconnect_reason {
            let _ = args.termination.handle_control_termination(reason).await;
        }
    })
}
