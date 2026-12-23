//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError, ControlMessage, SECURITY_RESOURCE_INPUT_LOCK, SECURITY_RESOURCE_PRIVACY_SCREEN,
    StreamNegotiation, clear_security_resource_ownership,
    ports::system::{ClipboardPort, HostPowerControlPort},
    revoke_security_commands_for_owner, security_resource_has_owner, security_resource_owned_by,
    security_resource_recovery_pending_for_owner,
    tools::VirtualClipboardShelf,
};
use ghostdesk_domain::{AccessMode, ChromaSubsampling, ColorDepth, VideoCodecKind};
use ghostdesk_infrastructure::SystemClipboardPort;
use ghostdesk_protocol::{ClipboardPayload, SystemControlKind};
use ghostdesk_transport::IrohPeerTransport;
use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::{ControlContext, enqueue_system_control_ack};
use crate::session_control_os::{
    OS_CONTROL_OP_TIMEOUT, spawn_attach_virtual_display_op, spawn_detach_virtual_display_op,
    spawn_restore_displays_op, spawn_virtual_display_op,
};

const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(250);
const CONTROL_CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(test)]
#[path = "../tests/units/clipboard_write_barrier.rs"]
mod barrier_tests;

pub(crate) struct SessionControlState {
    pub(crate) viewport_fit: Option<Arc<ghostdesk_infrastructure::HostViewportFitController>>,
    pub(crate) privacy_screen_active: Arc<AtomicBool>,
    pub(crate) host_muted_touched: Arc<AtomicBool>,
    pub(crate) host_audio_muted: Arc<AtomicBool>,
    pub(crate) restore_host_audio_on_disconnect: Arc<AtomicBool>,
    pub(crate) display_mode_modified: Arc<AtomicBool>,
    pub(crate) input_locked_active: Arc<AtomicBool>,
    pub(crate) viewport_fit_touched: Arc<AtomicBool>,
    pub(crate) prefer_hardware_codec: Arc<AtomicBool>,
    pub(crate) saved_hw_format: Mutex<Option<(VideoCodecKind, ChromaSubsampling, ColorDepth)>>,
    pub(crate) input_lock_owner: String,
}

impl SessionControlState {
    pub(crate) fn new(prefer_hardware_encoder: bool) -> Self {
        Self {
            viewport_fit: None,
            privacy_screen_active: Arc::new(AtomicBool::new(false)),
            host_muted_touched: Arc::new(AtomicBool::new(false)),
            host_audio_muted: Arc::new(AtomicBool::new(false)),
            restore_host_audio_on_disconnect: Arc::new(AtomicBool::new(true)),
            display_mode_modified: Arc::new(AtomicBool::new(false)),
            input_locked_active: Arc::new(AtomicBool::new(false)),
            viewport_fit_touched: Arc::new(AtomicBool::new(false)),
            prefer_hardware_codec: Arc::new(AtomicBool::new(prefer_hardware_encoder)),
            saved_hw_format: Mutex::new(None),
            input_lock_owner: "host-session".to_owned(),
        }
    }

    pub(crate) fn run_host_mute_operation(
        &self,
        control: &dyn HostPowerControlPort,
        muted: bool,
    ) -> Result<(), AppError> {
        self.host_muted_touched.store(true, Ordering::SeqCst);
        control.set_host_audio_muted(muted)
    }

    pub(crate) fn with_input_lock_owner(mut self, owner: impl Into<String>) -> Self {
        self.input_lock_owner = owner.into();
        self
    }

    pub(crate) fn with_viewport_fit(
        mut self,
        ctrl: Option<Arc<ghostdesk_infrastructure::HostViewportFitController>>,
    ) -> Self {
        self.viewport_fit = ctrl;
        self
    }
}

pub(crate) fn enforce_software_codec_clamp(clamped: &mut StreamNegotiation, prefer_hw: bool) {
    if prefer_hw {
        return;
    }
    if clamped.selected_codec != VideoCodecKind::H264 {
        clamped.selected_codec = VideoCodecKind::H264;
        push_unique_reason(
            &mut clamped.adjustment_reasons,
            "Hardware encoding is off, so software encoding mode switched to H.264 automatically",
        );
    }
    if clamped.chroma != ChromaSubsampling::Yuv420 {
        clamped.chroma = ChromaSubsampling::Yuv420;
        push_unique_reason(
            &mut clamped.adjustment_reasons,
            "Software codec mode only supports standard YUV 4:2:0 chroma; fell back automatically",
        );
    }
    if clamped.color_depth != ColorDepth::Bit8 {
        clamped.color_depth = ColorDepth::Bit8;
        push_unique_reason(
            &mut clamped.adjustment_reasons,
            "Software codec mode only supports SDR 8-bit depth; fell back automatically",
        );
    }
}

fn push_unique_reason(reasons: &mut Vec<String>, reason: &str) {
    if !reasons.iter().any(|existing| existing == reason) {
        reasons.push(reason.to_owned());
    }
}

pub(super) fn try_intercept_blocking_display_msg(
    ctx: &Arc<ControlContext>,
    msg: &ControlMessage,
) -> bool {
    match msg {
        ControlMessage::RequestVirtualDisplay {
            width,
            height,
            refresh_hz,
            make_primary,
        } => {
            if ctx.granted_mode == AccessMode::ViewOnly {
                enqueue_system_control_ack(
                    &ctx.peer,
                    &ctx.webrtc_slot,
                    SystemControlKind::VirtualDisplay,
                    false,
                    Some("View-only sessions cannot change the remote display topology".to_owned()),
                );
            } else {
                spawn_virtual_display_op(
                    Arc::clone(ctx),
                    *width,
                    *height,
                    *refresh_hz,
                    *make_primary,
                );
            }
            true
        }
        ControlMessage::AttachVirtualDisplay {
            slot,
            width,
            height,
            refresh_hz,
            mode,
        } => {
            if ctx.granted_mode == AccessMode::ViewOnly {
                enqueue_system_control_ack(
                    &ctx.peer,
                    &ctx.webrtc_slot,
                    SystemControlKind::VirtualDisplay,
                    false,
                    Some("View-only sessions cannot mount remote virtual displays".to_owned()),
                );
            } else {
                spawn_attach_virtual_display_op(
                    Arc::clone(ctx),
                    *slot,
                    *width,
                    *height,
                    *refresh_hz,
                    *mode,
                );
            }
            true
        }
        ControlMessage::DetachVirtualDisplay { display_id } => {
            if ctx.granted_mode == AccessMode::ViewOnly {
                enqueue_system_control_ack(
                    &ctx.peer,
                    &ctx.webrtc_slot,
                    SystemControlKind::DetachVirtualDisplay,
                    false,
                    Some("View-only sessions cannot unmount remote virtual displays".to_owned()),
                );
            } else {
                spawn_detach_virtual_display_op(Arc::clone(ctx), *display_id);
            }
            true
        }
        ControlMessage::RestoreDisplays => {
            if ctx.granted_mode == AccessMode::ViewOnly {
                enqueue_system_control_ack(
                    &ctx.peer,
                    &ctx.webrtc_slot,
                    SystemControlKind::RestoreDisplays,
                    false,
                    Some(
                        "View-only sessions cannot restore the remote display topology".to_owned(),
                    ),
                );
            } else {
                spawn_restore_displays_op(Arc::clone(ctx));
            }
            true
        }
        _ => false,
    }
}

pub(crate) struct ClipboardTxArgs {
    pub peer: Arc<IrohPeerTransport>,
    pub webrtc_slot: crate::host_ext_handlers::WebRtcSessionSlot,
    pub file_guard: Arc<ghostdesk_infrastructure::HostFileAccessGuard>,
    pub virtual_clip_shelf: Arc<VirtualClipboardShelf>,
    pub orchestrator: Arc<ghostdesk_application::HostSessionOrchestrator>,
    pub session_id: ghostdesk_domain::SessionId,
    pub allow_file_transfer: bool,
    pub clipboard: Arc<SystemClipboardPort>,
    pub clipboard_sync_enabled: Arc<AtomicBool>,
    pub clipboard_outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    pub clip_gate: Option<Arc<crate::session_pumps::clip_bulk::ClipGate>>,
    pub cancel: CancellationToken,
}

pub(crate) fn spawn_clipboard_tx_task(args: ClipboardTxArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(CLIPBOARD_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        let mut last_polled_seq: Option<u64> = None;
        let mut last_sent: Option<(u64, blake3::Hash)> = None;
        let mut next_offer_id = 1_u64;

        loop {
            tokio::select! {
                _ = args.cancel.cancelled() => break,
                _ = interval.tick() => {
                    if !args.clipboard_sync_enabled.load(Ordering::SeqCst) {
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
                    if args.allow_file_transfer
                        && let Some(peer_caps) = args.orchestrator.peer_capabilities_ext(args.session_id)
                    {
                        if peer_caps.supports(ghostdesk_protocol::FEAT_BIDIR_VIRTUAL_FILE_TREE) {
                            let sc = Arc::clone(&args.clipboard);
                            let fg = Arc::clone(&args.file_guard);
                            let shelf = Arc::clone(&args.virtual_clip_shelf);
                            let caps = peer_caps.clone();
                            let gate = args.clip_gate.clone();
                            let offer_epoch = epoch.clone();
                            if let Ok(Some(offer_msg)) = tokio::task::spawn_blocking(move || {
                                if let (Some(gate), Some(token)) = (gate, offer_epoch) {
                                    gate.with_epoch(&token, || crate::session_vclip_bridge::collect_virtual_clipboard_tree_offer(&sc, &fg, &shelf, &caps)).flatten()
                                } else {
                                    crate::session_vclip_bridge::collect_virtual_clipboard_tree_offer(&sc, &fg, &shelf, &caps)
                                }
                            })
                            .await
                            {
                                if epoch.as_ref().is_some_and(|token| token.is_cancelled()) {
                                    args.virtual_clip_shelf.clear_and_withdraw();
                                    args.file_guard.clear_clipboard_offered_files();
                                    continue;
                                }
                                if args
                                    .webrtc_slot
                                    .send_control_prefer_p2p(&args.peer, &offer_msg)
                                    .await
                                    .is_err()
                                {
                                    tracing::warn!("Sending the host clipboard file offer failed; keep polling and retry on the next tick");
                                }
                                last_polled_seq = seq_before;
                                continue;
                            }
                        } else if peer_caps.supports(ghostdesk_protocol::FEAT_REMOTE_FILE_OFFER) {
                            let sc = Arc::clone(&args.clipboard);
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
                                        &args.peer,
                                        &ControlMessage::RemoteFilesOffered { offer_id, files },
                                    )
                                    .await
                                    .is_err()
                                {
                                    tracing::warn!("Sending the host regular file offer failed; keep polling and retry on the next tick");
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
                            let _ = args.virtual_clip_shelf.clear_and_withdraw();
                            let mut hasher = blake3::Hasher::new();
                            match &payload {
                                ClipboardPayload::Text(text) => {
                                    hasher.update(b"T:");
                                    hasher.update(text.as_bytes());
                                }
                                ClipboardPayload::ImagePng(png) => {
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
                            if digest.is_some_and(|digest| {
                                args.clipboard_outbound.is_duplicate(last_sent, digest)
                            }) {
                                last_polled_seq = seq_before;
                                continue;
                            }
                            if args.webrtc_slot
                                .send_control_prefer_p2p(&args.peer, &ControlMessage::ClipboardUpdate(payload))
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
                        Err(_) => {}
                    }
                }
            }
        }
    })
}

#[derive(Clone, Default)]
pub(crate) struct HostLatestClipboardWriter {
    latest: Arc<Mutex<Option<(u64, ClipboardPayload)>>>,
    notify: Arc<Notify>,
    submitted_seq: Arc<AtomicU64>,
    applied_seq: Arc<AtomicU64>,
    settled: Arc<Mutex<Option<(u64, bool)>>>,
    idle: Arc<Notify>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostClipboardWriteOutcome {
    Applied,
    Failed,
    Cancelled,
}

impl HostLatestClipboardWriter {
    pub(crate) fn submit(&self, payload: ClipboardPayload) {
        let seq = self.submitted_seq.fetch_add(1, Ordering::AcqRel) + 1;
        *self.latest.lock().unwrap_or_else(|p| p.into_inner()) = Some((seq, payload));
        self.notify.notify_one();
    }

    pub(crate) async fn wait_idle(&self, cancel: &CancellationToken) -> HostClipboardWriteOutcome {
        let target = self.submitted_seq.load(Ordering::Acquire);
        loop {
            if cancel.is_cancelled() {
                return HostClipboardWriteOutcome::Cancelled;
            }
            if self.applied_seq.load(Ordering::Acquire) >= target {
                return HostClipboardWriteOutcome::Applied;
            }
            if self
                .settled
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some_and(|(seq, applied)| seq >= target && !applied)
            {
                return HostClipboardWriteOutcome::Failed;
            }
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.applied_seq.load(Ordering::Acquire) >= target {
                return HostClipboardWriteOutcome::Applied;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return HostClipboardWriteOutcome::Cancelled,
                _ = notified => {}
            }
        }
    }

    pub(crate) fn spawn_worker(
        &self,
        clip: Arc<SystemClipboardPort>,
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
                        OS_CONTROL_OP_TIMEOUT,
                        clip.write_fenced(&payload, token.id()),
                    ) => result,
                };
                let applied_now = match outcome {
                    Ok(Ok(applied_now)) => applied_now,
                    Ok(Err(error)) => {
                        warn!(sequence = seq, %error, "Writing the host system clipboard failed; paste will use the old content");
                        false
                    }
                    Err(_) => {
                        warn!(
                            sequence = seq,
                            timeout_ms = OS_CONTROL_OP_TIMEOUT.as_millis(),
                            "Writing the host system clipboard timed out; paste will use the old content"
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

pub(crate) async fn barrier_host_clipboard_before_paste(
    writer: &HostLatestClipboardWriter,
    cancel: &CancellationToken,
    budget: Duration,
) -> bool {
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => HostClipboardWriteOutcome::Cancelled,
        outcome = writer.wait_idle(cancel) => outcome,
        _ = tokio::time::sleep(budget) => {
            warn!(budget_ms = budget.as_millis(), "Timed out waiting for the clipboard write to land; continuing to inject the paste keys");
            HostClipboardWriteOutcome::Failed
        }
    };
    match outcome {
        HostClipboardWriteOutcome::Applied => !cancel.is_cancelled(),
        HostClipboardWriteOutcome::Failed => {
            warn!(
                "The clipboard write before paste did not succeed; the target app may paste old content"
            );
            !cancel.is_cancelled()
        }
        HostClipboardWriteOutcome::Cancelled => false,
    }
}

pub(crate) async fn restore_system_control_bounded(
    control: Arc<dyn HostPowerControlPort>,
    state: Arc<SessionControlState>,
    active_client_exit: bool,
) {
    let revoked = revoke_security_commands_for_owner(&state.input_lock_owner);
    if revoked > 0 {
        warn!(
            owner = %state.input_lock_owner,
            revoked,
            "Session disconnect revoked the pending privacy screen/physical input lock command tokens"
        );
    }
    let owner = state.input_lock_owner.clone();
    let privacy_owned_by_self =
        security_resource_owned_by(&owner, SECURITY_RESOURCE_PRIVACY_SCREEN);
    let privacy_owned_by_other =
        security_resource_has_owner(SECURITY_RESOURCE_PRIVACY_SCREEN) && !privacy_owned_by_self;
    if privacy_owned_by_other {
        state.privacy_screen_active.store(false, Ordering::SeqCst);
        clear_security_resource_ownership(&owner, SECURITY_RESOURCE_PRIVACY_SCREEN);
    }
    let restore_privacy = !privacy_owned_by_other
        && (state.privacy_screen_active.load(Ordering::SeqCst)
            || privacy_owned_by_self
            || security_resource_recovery_pending_for_owner(
                &owner,
                SECURITY_RESOURCE_PRIVACY_SCREEN,
            ));
    let restore_audio_enabled = state
        .restore_host_audio_on_disconnect
        .load(Ordering::SeqCst);
    let host_muted_touched = state.host_muted_touched.swap(false, Ordering::SeqCst);
    let restore_audio = host_muted_touched && restore_audio_enabled;
    let discard_audio = host_muted_touched && !restore_audio_enabled;
    let input_owned_by_self = security_resource_owned_by(&owner, SECURITY_RESOURCE_INPUT_LOCK);
    let input_owned_by_other =
        security_resource_has_owner(SECURITY_RESOURCE_INPUT_LOCK) && !input_owned_by_self;
    let still_owner_in_service = control.input_lock_held_for_owner(&owner);
    let input_recovery_self =
        security_resource_recovery_pending_for_owner(&owner, SECURITY_RESOURCE_INPUT_LOCK)
            || control.input_lock_recovery_pending_for_owner(&owner);
    let unlock_input = if input_owned_by_other && !still_owner_in_service && !input_recovery_self {
        state.input_locked_active.store(false, Ordering::SeqCst);
        false
    } else {
        state.input_locked_active.load(Ordering::SeqCst)
            || input_owned_by_self
            || input_recovery_self
            || still_owner_in_service
    };
    let restore_display = state.display_mode_modified.swap(false, Ordering::SeqCst);
    let restore_viewport = state.viewport_fit_touched.swap(false, Ordering::SeqCst);

    if !restore_privacy
        && !restore_audio
        && !discard_audio
        && !unlock_input
        && !restore_display
        && !restore_viewport
    {
        return;
    }

    let task = tokio::task::spawn_blocking(move || {
        if unlock_input {
            match control.set_input_locked_for_owner(false, &owner) {
                Ok(()) => {
                    if !control.input_lock_recovery_pending_for_owner(&owner) {
                        state.input_locked_active.store(false, Ordering::SeqCst);
                        clear_security_resource_ownership(&owner, SECURITY_RESOURCE_INPUT_LOCK);
                    }
                }
                Err(err) => {
                    state.input_locked_active.store(true, Ordering::SeqCst);
                    warn!(
                        "Failed to release the physical input lock on session exit; keeping the retry marker: {err}"
                    );
                }
            }
        }
        if restore_privacy {
            match control.release_privacy_for_owner(&owner) {
                Ok(()) => {
                    state.privacy_screen_active.store(false, Ordering::SeqCst);
                    clear_security_resource_ownership(&owner, SECURITY_RESOURCE_PRIVACY_SCREEN);
                }
                Err(err) => {
                    state.privacy_screen_active.store(true, Ordering::SeqCst);
                    warn!(
                        "Failed to restore privacy mode on session exit; keeping the retry marker: {err}"
                    );
                }
            }
        }
        if restore_audio {
            match control.restore_host_audio_state() {
                Ok(()) => {
                    if !state.host_muted_touched.load(Ordering::SeqCst) {
                        state.host_audio_muted.store(false, Ordering::SeqCst);
                    }
                }
                Err(err) => {
                    state.host_muted_touched.store(true, Ordering::SeqCst);
                    warn!(
                        "Failed to restore the host audio mute state on session exit; keeping the retry marker: {err}"
                    );
                }
            }
        }
        if discard_audio {
            match control.discard_saved_audio_state() {
                Ok(()) => {}
                Err(err) => {
                    state.host_muted_touched.store(true, Ordering::SeqCst);
                    warn!(
                        "Failed to discard the host audio restore baseline on session exit; keeping the retry marker: {err}"
                    );
                }
            }
        }
        if restore_display {
            let _ = control.restore_display_settings();
        }
        if restore_viewport {
            if let Some(ref vf) = state.viewport_fit {
                let _ = vf.on_session_disconnected(active_client_exit, None);
            } else if active_client_exit {
                let _ = control.apply_mobile_viewport_fit(
                    ghostdesk_protocol::MobileViewportFitParams {
                        force_restore_all: true,
                        ..Default::default()
                    },
                );
            }
        }
    });
    match tokio::time::timeout(CONTROL_CLEANUP_TIMEOUT, task).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            warn!("The task restoring system security controls on session exit failed: {err}")
        }
        Err(_) => warn!("Restoring system security controls on session exit timed out (3s)"),
    }
}
