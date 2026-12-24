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

enum LegacyOfferStep {
    Offered(
        Vec<ghostdesk_protocol::OfferedRemoteFile>,
        Option<ghostdesk_infrastructure::ClipboardOfferRollback>,
    ),
    Empty,
    RetryLater,
    Cancelled,
}

fn rollback_file_guard_if_live(
    file_guard: &ghostdesk_infrastructure::HostFileAccessGuard,
    gate: Option<&Arc<crate::session_pumps::clip_bulk::ClipGate>>,
    epoch: Option<&CancellationToken>,
    rollback: Option<ghostdesk_infrastructure::ClipboardOfferRollback>,
) {
    let Some(rollback) = rollback else {
        return;
    };
    match (gate, epoch) {
        (Some(gate), Some(token)) => {
            let _ = gate.with_epoch(token, || {
                file_guard.rollback_clipboard_offered_files(rollback)
            });
        }
        _ => {
            let _ = file_guard.rollback_clipboard_offered_files(rollback);
        }
    }
}

fn host_clipboard_live(
    args: &ClipboardTxArgs,
    epoch: Option<&CancellationToken>,
    require_file_transfer: bool,
) -> bool {
    !args.cancel.is_cancelled()
        && args.clipboard_sync_enabled.load(Ordering::SeqCst)
        && args.orchestrator.owns_clipboard_sync(args.session_id)
        && (!require_file_transfer || args.allow_file_transfer)
        && epoch.is_none_or(|token| !token.is_cancelled())
}

pub(crate) fn spawn_clipboard_tx_task(args: ClipboardTxArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(CLIPBOARD_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        let mut last_polled_seq: Option<u64> = None;
        let mut last_files_seq: Option<u64> = None;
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
                            let cancel_bg = args.cancel.clone();
                            let sync_bg = Arc::clone(&args.clipboard_sync_enabled);
                            let orch_bg = Arc::clone(&args.orchestrator);
                            let sid_bg = args.session_id;
                            let allow_ft_bg = args.allow_file_transfer;
                            let files_cursor = last_files_seq;
                            let join = tokio::task::spawn_blocking(move || {
                                use crate::session_vclip_bridge::{
                                    VirtualClipboardCollectContext,
                                    collect_virtual_clipboard_tree_offer_since_with_rollback,
                                };
                                let mut cursor = files_cursor;
                                let ctx = VirtualClipboardCollectContext {
                                    clipboard: &sc,
                                    file_guard: &fg,
                                    shelf: &shelf,
                                    peer_caps: &caps,
                                    expected_seq: seq_before,
                                };
                                let can_commit = || {
                                    !cancel_bg.is_cancelled()
                                        && sync_bg.load(Ordering::SeqCst)
                                        && orch_bg.owns_clipboard_sync(sid_bg)
                                        && allow_ft_bg
                                        && offer_epoch.as_ref().is_none_or(|t| !t.is_cancelled())
                                };
                                let (outcome, offer_id, rollback) =
                                    collect_virtual_clipboard_tree_offer_since_with_rollback(
                                        &ctx,
                                        &mut cursor,
                                        can_commit,
                                        |commit_op| match (&gate, &offer_epoch) {
                                            (Some(gate), Some(token)) => {
                                                gate.with_epoch(token, commit_op)
                                            }
                                            _ => Some(commit_op()),
                                        },
                                    );
                                (cursor, outcome, offer_id, rollback)
                            })
                            .await;
                            match join {
                                Ok((
                                    cursor,
                                    crate::session_vclip_bridge::VirtualClipboardCollectOutcome::Offer(
                                        offer_msg,
                                    ),
                                    offer_id,
                                    rollback,
                                )) => {
                                    let offer_guard = offer_id
                                        .map(|id| args.virtual_clip_shelf.guard_pending_offer(id));
                                    if !host_clipboard_live(&args, epoch.as_ref(), true) {
                                        if let Some(guard) = offer_guard {
                                            guard.disarm();
                                        }
                                        args.virtual_clip_shelf.clear_and_withdraw();
                                        args.file_guard.clear_clipboard_offered_files();
                                        continue;
                                    }
                                    if args.clipboard.change_sequence() != seq_before {
                                        if let Some(guard) = offer_guard {
                                            guard.revoke();
                                        }
                                        rollback_file_guard_if_live(
                                            &args.file_guard,
                                            args.clip_gate.as_ref(),
                                            epoch.as_ref(),
                                            rollback,
                                        );
                                        continue;
                                    }
                                    if args
                                        .webrtc_slot
                                        .send_control_prefer_p2p(&args.peer, &offer_msg)
                                        .await
                                        .is_err()
                                    {
                                        if let Some(guard) = offer_guard {
                                            guard.revoke();
                                        }
                                        rollback_file_guard_if_live(
                                            &args.file_guard,
                                            args.clip_gate.as_ref(),
                                            epoch.as_ref(),
                                            rollback,
                                        );
                                        tracing::warn!("Could not send the host's clipboard file offer; withdrew the candidate snapshot and will try again on the next tick");
                                        continue;
                                    }
                                    if !offer_guard.is_some_and(|guard| guard.confirm()) {
                                        rollback_file_guard_if_live(
                                            &args.file_guard,
                                            args.clip_gate.as_ref(),
                                            epoch.as_ref(),
                                            rollback,
                                        );
                                        continue;
                                    }
                                    crate::session_vclip_bridge::commit_file_offer_sent(
                                        &mut last_files_seq,
                                        &mut last_polled_seq,
                                        &mut last_sent,
                                        cursor,
                                        seq_before,
                                    );
                                    continue;
                                }
                                Ok((_, crate::session_vclip_bridge::VirtualClipboardCollectOutcome::RetryLater | crate::session_vclip_bridge::VirtualClipboardCollectOutcome::Cancelled, _, _)) => {
                                    continue;
                                }
                                Ok((cursor, crate::session_vclip_bridge::VirtualClipboardCollectOutcome::Empty, _, _)) => {
                                    if !host_clipboard_live(&args, epoch.as_ref(), true)
                                        || args.clipboard.change_sequence() != seq_before
                                    {
                                        continue;
                                    }
                                    last_files_seq = cursor;
                                }
                                Err(err) => {
                                    tracing::warn!(%err, "The headless host's clipboard file tree task ended abnormally; skipping this round");
                                    continue;
                                }
                            }
                        } else if peer_caps.supports(ghostdesk_protocol::FEAT_REMOTE_FILE_OFFER) {
                            let sc = Arc::clone(&args.clipboard);
                            let fg = Arc::clone(&args.file_guard);
                            let gate = args.clip_gate.clone();
                            let offer_epoch = epoch.clone();
                            let cancel_bg = args.cancel.clone();
                            let sync_bg = Arc::clone(&args.clipboard_sync_enabled);
                            let orch_bg = Arc::clone(&args.orchestrator);
                            let sid_bg = args.session_id;
                            let allow_ft_bg = args.allow_file_transfer;
                            let files_cursor = last_files_seq;
                            let join = tokio::task::spawn_blocking(move || {
                                use crate::host_net_diag::{
                                    PreparedLegacyClipboardFilesOutcome,
                                    prepare_offered_clipboard_files_since,
                                };
                                let mut cursor = files_cursor;
                                let prepared = prepare_offered_clipboard_files_since(
                                    &sc,
                                    &mut cursor,
                                    Some(&fg),
                                );
                                let live_ok = !cancel_bg.is_cancelled()
                                    && sync_bg.load(Ordering::SeqCst)
                                    && orch_bg.owns_clipboard_sync(sid_bg)
                                    && allow_ft_bg
                                    && offer_epoch.as_ref().is_none_or(|t| !t.is_cancelled());
                                if !live_ok {
                                    return (files_cursor, LegacyOfferStep::Cancelled);
                                }
                                if sc.change_sequence() != seq_before {
                                    return (files_cursor, LegacyOfferStep::RetryLater);
                                }
                                match prepared {
                                    PreparedLegacyClipboardFilesOutcome::Prepared(prep) => {
                                        if fg.verify_console_identity().is_err() {
                                            let clear_op = || fg.commit_clipboard_offered_files(&[]);
                                            match (&gate, &offer_epoch) {
                                                (Some(gate), Some(token)) => {
                                                    let _ = gate.with_epoch(token, clear_op);
                                                }
                                                _ => clear_op(),
                                            }
                                            return (files_cursor, LegacyOfferStep::Cancelled);
                                        }
                                        let commit_op = || {
                                            let rollback =
                                                prep.commit_whitelist_with_rollback(Some(&fg));
                                            (prep.into_files(), rollback)
                                        };
                                        let committed = match (&gate, &offer_epoch) {
                                            (Some(gate), Some(token)) => {
                                                gate.with_epoch(token, commit_op)
                                            }
                                            _ => Some(commit_op()),
                                        };
                                        match committed {
                                            Some((files, rollback)) => {
                                                (cursor, LegacyOfferStep::Offered(files, rollback))
                                            }
                                            None => (files_cursor, LegacyOfferStep::Cancelled),
                                        }
                                    }
                                    PreparedLegacyClipboardFilesOutcome::AllFiltered => {
                                        let clear_op = || fg.commit_clipboard_offered_files(&[]);
                                        let cleared = match (&gate, &offer_epoch) {
                                            (Some(gate), Some(token)) => {
                                                gate.with_epoch(token, clear_op)
                                            }
                                            _ => {
                                                clear_op();
                                                Some(())
                                            }
                                        };
                                        match cleared {
                                            Some(()) => (cursor, LegacyOfferStep::Empty),
                                            None => (files_cursor, LegacyOfferStep::Cancelled),
                                        }
                                    }
                                    PreparedLegacyClipboardFilesOutcome::Empty => {
                                        (cursor, LegacyOfferStep::Empty)
                                    }
                                    PreparedLegacyClipboardFilesOutcome::RetryLater => {
                                        (files_cursor, LegacyOfferStep::RetryLater)
                                    }
                                }
                            })
                            .await;
                            match join {
                                Ok((cursor, LegacyOfferStep::Offered(files, rollback))) => {
                                    if !host_clipboard_live(&args, epoch.as_ref(), true) {
                                        args.file_guard.clear_clipboard_offered_files();
                                        continue;
                                    }
                                    if args.clipboard.change_sequence() != seq_before {
                                        rollback_file_guard_if_live(
                                            &args.file_guard,
                                            args.clip_gate.as_ref(),
                                            epoch.as_ref(),
                                            rollback,
                                        );
                                        continue;
                                    }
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
                                        rollback_file_guard_if_live(
                                            &args.file_guard,
                                            args.clip_gate.as_ref(),
                                            epoch.as_ref(),
                                            rollback,
                                        );
                                        tracing::warn!("Could not send the host's plain file offer; rolled back the candidate allowlist and will try again on the next tick");
                                        continue;
                                    }
                                    crate::session_vclip_bridge::commit_file_offer_sent(
                                        &mut last_files_seq,
                                        &mut last_polled_seq,
                                        &mut last_sent,
                                        cursor,
                                        seq_before,
                                    );
                                    continue;
                                }
                                Ok((_, LegacyOfferStep::RetryLater | LegacyOfferStep::Cancelled)) => {
                                    continue;
                                }
                                Ok((cursor, LegacyOfferStep::Empty)) => {
                                    if !host_clipboard_live(&args, epoch.as_ref(), true)
                                        || args.clipboard.change_sequence() != seq_before
                                    {
                                        continue;
                                    }
                                    last_files_seq = cursor;
                                }
                                Err(err) => {
                                    tracing::warn!(%err, "The headless host's legacy clipboard file task ended abnormally; skipping this round");
                                    continue;
                                }
                            }
                        }
                    }
                    match args.clipboard.read().await {
                        Ok(Some(payload)) => {
                            if !host_clipboard_live(&args, epoch.as_ref(), false)
                                || args.clipboard.change_sequence() != seq_before
                            {
                                continue;
                            }
                            let clear_files = || {
                                args.file_guard.clear_clipboard_offered_files();
                                let _ = args.virtual_clip_shelf.clear_and_withdraw();
                            };
                            if let (Some(gate), Some(token)) = (&args.clip_gate, &epoch) {
                                if gate.with_epoch(token, clear_files).is_none() {
                                    continue;
                                }
                            } else {
                                clear_files();
                            }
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
                            if !host_clipboard_live(&args, epoch.as_ref(), false)
                                || args.clipboard.change_sequence() != seq_before
                            {
                                continue;
                            }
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
