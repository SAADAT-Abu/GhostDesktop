//! @author kongweiguang

use crate::{
    runtime::DesktopRuntime, viewer_pumps::LatestClipboardWriter,
    virtual_clip_bridge::DesktopVirtualClipboardMount,
};
use ghostdesk_application::{
    ControlMessage,
    ports::{system::ClipboardPort, transport::PeerTransport},
    tools::VirtualClipboardShelf,
};
use ghostdesk_protocol::{FEAT_BIDIR_VIRTUAL_FILE_TREE, PeerCapabilitiesExtInfo};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

struct ActiveClipboard {
    cancel: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    writer: LatestClipboardWriter,
    shelf: Arc<VirtualClipboardShelf>,
    outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
}

pub(crate) struct StandaloneClipboard {
    runtime: Arc<DesktopRuntime>,
    transport: Arc<dyn PeerTransport>,
    enabled: AtomicBool,
    features: Arc<AtomicU64>,
    last_offered_file_seq: Arc<AtomicU64>,
    clipboard_send_arbiter: Arc<tokio::sync::Mutex<()>>,
    cancel: CancellationToken,
    active: Mutex<Option<ActiveClipboard>>,
    retired: Mutex<Vec<JoinHandle<()>>>,
    mount: DesktopVirtualClipboardMount,
}

impl StandaloneClipboard {
    pub(crate) fn start(
        runtime: Arc<DesktopRuntime>,
        transport: Arc<dyn PeerTransport>,
        enabled: bool,
        cancel: CancellationToken,
    ) -> Self {
        let this = Self {
            runtime,
            transport,
            enabled: AtomicBool::new(false),
            features: Arc::new(AtomicU64::new(0)),
            last_offered_file_seq: Arc::new(AtomicU64::new(0)),
            clipboard_send_arbiter: Arc::new(tokio::sync::Mutex::new(())),
            cancel,
            active: Mutex::new(None),
            retired: Mutex::new(Vec::new()),
            mount: DesktopVirtualClipboardMount::new(),
        };
        this.set_enabled(enabled);
        this
    }

    pub(crate) fn handle_control(&self, message: &ControlMessage) {
        if let ControlMessage::PeerCapabilitiesExt { feature_bits, .. } = message {
            self.features.store(*feature_bits, Ordering::Release);
            return;
        }
        let active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if !self.enabled.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return;
        }
        match message {
            ControlMessage::ClipboardUpdate(payload) => {
                self.mount.withdraw();
                if let Some(ActiveClipboard {
                    writer, outbound, ..
                }) = active.as_ref()
                {
                    outbound.invalidate();
                    writer.submit(payload.clone());
                }
            }
            ControlMessage::ClipboardVirtualFilesOffer {
                withdrawn, entries, ..
            } if self.features.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE != 0 => {
                if *withdrawn || entries.is_empty() {
                    self.mount.withdraw();
                } else {
                    let weak = Arc::downgrade(&self.transport);
                    self.mount.mount_tree(
                        self.runtime.runtime_handle.clone(),
                        Arc::new(move || weak.upgrade()),
                        entries,
                        Some(self.runtime.clipboard.clone()),
                    );
                }
            }
            _ => {}
        }
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.retired
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .retain(|task| !task.is_finished());
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if enabled == self.enabled.load(Ordering::Acquire) {
            return;
        }
        self.enabled.store(enabled, Ordering::Release);
        if let Some(ActiveClipboard {
            cancel,
            tasks,
            shelf,
            ..
        }) = active.take()
        {
            cancel.cancel();
            shelf.clear_and_withdraw();
            self.retired
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .extend(tasks);
        }
        self.last_offered_file_seq.store(0, Ordering::Release);
        self.mount.withdraw();
        if !enabled || self.cancel.is_cancelled() {
            return;
        }
        let token = self.cancel.child_token();
        let shelf = Arc::new(VirtualClipboardShelf::new());
        let _entered = self.runtime.runtime_handle.enter();
        let writer = LatestClipboardWriter::default();
        let clip: Arc<dyn ClipboardPort> = self.runtime.clipboard.clone();
        let write = writer.spawn_worker(clip, token.clone());
        let bulk = crate::virtual_clip_bridge::spawn_viewer_virtual_file_bulk_rx_task(
            self.transport.clone(),
            self.runtime.file_transfer.clone(),
            shelf.clone(),
            token.clone(),
        );
        let outbound = ghostdesk_infrastructure::ClipboardOutboundGuard::new();
        let poll = spawn_poll(ClipboardPollArgs {
            clipboard: self.runtime.clipboard.clone(),
            transport: self.transport.clone(),
            shelf: shelf.clone(),
            features: self.features.clone(),
            last_offered_file_seq: self.last_offered_file_seq.clone(),
            clipboard_send_arbiter: self.clipboard_send_arbiter.clone(),
            outbound: outbound.clone(),
            cancel: token.clone(),
        });
        *active = Some(ActiveClipboard {
            cancel: token,
            tasks: vec![write, bulk, poll],
            writer,
            shelf,
            outbound,
        });
    }

    pub(crate) async fn paste_sync(&self, cancel: &CancellationToken) {
        if !self.enabled.load(Ordering::Acquire)
            || self.cancel.is_cancelled()
            || cancel.is_cancelled()
        {
            return;
        }
        paste_sync_with_clipboard(
            &self.runtime.clipboard,
            &self.transport,
            &self.last_offered_file_seq,
            &self.clipboard_send_arbiter,
            cancel,
        )
        .await;
    }

    pub(crate) async fn shutdown(&mut self) {
        self.set_enabled(false);
        let tasks = std::mem::take(
            &mut *self
                .retired
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        for mut task in tasks {
            match tokio::time::timeout_at(deadline, &mut task).await {
                Ok(Err(error)) => tracing::warn!(%error, "The clipboard task exited abnormally"),
                Err(_) => {
                    task.abort();
                    tracing::warn!("The clipboard task timed out exiting and was cancelled");
                }
                Ok(Ok(())) => {}
            }
        }
    }
}

impl Drop for StandaloneClipboard {
    fn drop(&mut self) {
        self.set_enabled(false);
    }
}
async fn paste_sync_with_clipboard(
    clipboard: &Arc<ghostdesk_infrastructure::SystemClipboardPort>,
    transport: &Arc<dyn PeerTransport>,
    last_offered_file_seq: &AtomicU64,
    clipboard_send_arbiter: &tokio::sync::Mutex<()>,
    cancel: &CancellationToken,
) {
    use ghostdesk_infrastructure::platform::clipboard_privacy::PRE_PASTE_SYNC_BUDGET;

    let seq_before_read = clipboard.change_sequence();
    let offered_file_seq = last_offered_file_seq.load(Ordering::Acquire);
    if crate::host_net_diag::should_skip_pre_paste_for_offered_files(
        seq_before_read,
        offered_file_seq,
    ) {
        return;
    }
    let deadline = tokio::time::Instant::now() + PRE_PASTE_SYNC_BUDGET;
    let read = clipboard.sync_before_paste(None, PRE_PASTE_SYNC_BUDGET);
    let payload = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = read => result.ok().flatten(),
    };
    let Some(payload) = payload else {
        return;
    };
    if !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&payload) {
        tracing::warn!(
            bytes = ghostdesk_application::clipboard_payload_len(&payload),
            "The clipboard content before a single-app paste is larger than one frame allows; not syncing it this time"
        );
        return;
    }
    let _send_guard = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = tokio::time::timeout_at(deadline, clipboard_send_arbiter.lock()) => match result {
            Ok(guard) => guard,
            Err(_) => {
                tracing::warn!("The clipboard sync before a single-app paste timed out waiting to send; still forwarding the key press");
                return;
            }
        },
    };
    let current_seq = clipboard.change_sequence();
    let current_offered_file_seq = last_offered_file_seq.load(Ordering::Acquire);
    if current_seq != seq_before_read
        || crate::host_net_diag::should_skip_pre_paste_for_offered_files(
            current_seq,
            current_offered_file_seq,
        )
    {
        return;
    }
    let message = ControlMessage::ClipboardUpdate(payload);
    let sent = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = tokio::time::timeout_at(
            deadline,
            super::send_control(transport, &message),
        ) => result,
    };
    match sent {
        Ok(Ok(())) => {
            if let Some(seq) = current_seq
                && current_offered_file_seq != 0
                && current_offered_file_seq != seq
            {
                let _ = last_offered_file_seq.compare_exchange(
                    current_offered_file_seq,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        Ok(Err(error)) => {
            tracing::warn!(%error, "Could not send the clipboard before a single-app paste; still forwarding the key press");
        }
        Err(_) => tracing::warn!(
            "The clipboard sync before a single-app paste timed out; still forwarding the key press"
        ),
    }
}

struct ClipboardPollArgs {
    clipboard: Arc<ghostdesk_infrastructure::SystemClipboardPort>,
    transport: Arc<dyn PeerTransport>,
    shelf: Arc<VirtualClipboardShelf>,
    features: Arc<AtomicU64>,
    last_offered_file_seq: Arc<AtomicU64>,
    clipboard_send_arbiter: Arc<tokio::sync::Mutex<()>>,
    outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    cancel: CancellationToken,
}

fn spawn_poll(args: ClipboardPollArgs) -> JoinHandle<()> {
    let ClipboardPollArgs {
        clipboard,
        transport,
        shelf,
        features,
        last_offered_file_seq,
        clipboard_send_arbiter,
        outbound,
        cancel,
    } = args;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let mut files_cursor: Option<u64> = None;
        let mut last_polled_seq: Option<u64> = None;
        let mut last_sent: Option<(u64, blake3::Hash)> = None;
        loop {
            tokio::select! { biased; _ = cancel.cancelled() => break, _ = interval.tick() => {} }
            if features.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE != 0 {
                let clipboard_bg = clipboard.clone();
                let shelf_bg = shelf.clone();
                let cancelled = cancel.clone();
                let features_bg = features.clone();
                let bits = features.load(Ordering::Acquire);
                let seq_before = clipboard.change_sequence();
                let prev_cursor = files_cursor;
                let result = tokio::task::spawn_blocking(move || {
                    use crate::host_net_diag::{
                        ClipboardPostReadGate, evaluate_clipboard_slow_read_gate,
                    };
                    let mut cursor = prev_cursor;
                    let paths = match clipboard_bg.poll_changed_files_since(&mut cursor) {
                        Ok(paths) => paths,
                        Err(error) => {
                            tracing::warn!(%error, "Could not read the single-app clipboard files; trying again on the next tick");
                            return (prev_cursor, None, true);
                        }
                    };
                    let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
                        let live_ok = !cancelled.is_cancelled()
                            && features_bg.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE
                                != 0;
                        return if evaluate_clipboard_slow_read_gate(
                            live_ok,
                            seq_before,
                            clipboard_bg.change_sequence(),
                        ) == ClipboardPostReadGate::Proceed
                        {
                            (cursor, None, false)
                        } else {
                            (prev_cursor, None, true)
                        };
                    };
                    let prepared = shelf_bg.prepare_offer_paths(&paths);
                    let live_ok = !cancelled.is_cancelled()
                        && features_bg.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE != 0;
                    if evaluate_clipboard_slow_read_gate(
                        live_ok,
                        seq_before,
                        clipboard_bg.change_sequence(),
                    ) != ClipboardPostReadGate::Proceed
                    {
                        return (prev_cursor, None, true);
                    }
                    let snapshot = shelf_bg.commit_prepared_offer(prepared);
                    let offer_id = snapshot.offer_id;
                    let message = snapshot.to_control_message_for_peer(
                        &PeerCapabilitiesExtInfo {
                            feature_bits: bits,
                            ..Default::default()
                        },
                        false,
                    );
                    if message.is_none() {
                        shelf_bg.revoke_offer(offer_id);
                    }
                    (cursor, message.map(|msg| (offer_id, msg)), false)
                })
                .await;
                match result {
                    Ok((_, _, true)) => continue,
                    Ok((cursor, Some((offer_id, message)), false)) => {
                        let offer_guard = shelf.guard_pending_offer(offer_id);
                        let _send_guard = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                offer_guard.revoke();
                                break;
                            }
                            guard = clipboard_send_arbiter.lock() => guard,
                        };
                        if cancel.is_cancelled()
                            || features.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE == 0
                        {
                            offer_guard.disarm();
                            shelf.clear_and_withdraw();
                            last_offered_file_seq.store(0, Ordering::Release);
                            continue;
                        }
                        if clipboard.change_sequence() != seq_before {
                            offer_guard.revoke();
                            continue;
                        }
                        if !send_clipboard_control(&transport, &message, &cancel).await {
                            offer_guard.revoke();
                            continue;
                        }
                        if !offer_guard.confirm() {
                            continue;
                        }
                        files_cursor = cursor;
                        last_polled_seq = seq_before;
                        last_offered_file_seq.store(
                            seq_before.filter(|&seq| seq != 0).unwrap_or(0),
                            Ordering::Release,
                        );
                        last_sent = None;
                        continue;
                    }
                    Ok((cursor, None, false)) => {
                        if cancel.is_cancelled()
                            || features.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE == 0
                            || clipboard.change_sequence() != seq_before
                        {
                            continue;
                        }
                        files_cursor = cursor;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "The single-app clipboard file task ended abnormally; skipping this round");
                        continue;
                    }
                }
            }
            let text_seq_before = clipboard.change_sequence();
            if crate::host_net_diag::should_skip_poll_for_same_seq(text_seq_before, last_polled_seq)
            {
                continue;
            }
            // `poll_changed()` remembers the last text for every reader of this clipboard, so it
            // would hide the same text copied again after a file, or after a failed send.
            // This loop's own cursor and `last_sent` already prevent repeats.
            match clipboard.read().await {
                Ok(Some(payload)) => {
                    if cancel.is_cancelled() || clipboard.change_sequence() != text_seq_before {
                        continue;
                    }
                    shelf.clear_and_withdraw();
                    last_offered_file_seq.store(0, Ordering::Release);
                    if !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&payload) {
                        tracing::warn!(
                            bytes = ghostdesk_application::clipboard_payload_len(&payload),
                            "The single app clipboard payload exceeds the single frame budget; skipping sync this round"
                        );
                        if text_seq_before.is_some_and(|seq| seq != 0) {
                            last_polled_seq = text_seq_before;
                        }
                        continue;
                    }
                    let digest = fast_payload_hash(&payload);
                    if outbound.is_duplicate(last_sent, digest) {
                        if text_seq_before.is_some_and(|seq| seq != 0) {
                            last_polled_seq = text_seq_before;
                        }
                        continue;
                    }
                    let outcome = crate::clipboard_poll_send::send_polled_clipboard(
                        &clipboard_send_arbiter,
                        transport.as_ref(),
                        &cancel,
                        payload,
                        || clipboard.change_sequence() == text_seq_before,
                    )
                    .await;
                    if outcome != ghostdesk_application::ClipboardDelivery::Sent {
                        continue;
                    }
                    last_sent = Some((outbound.generation(), digest));
                    if text_seq_before.is_some_and(|seq| seq != 0) {
                        last_polled_seq = text_seq_before;
                    }
                }
                Ok(None) => {
                    if cancel.is_cancelled() || clipboard.change_sequence() != text_seq_before {
                        continue;
                    }
                    if let Some(seq) = text_seq_before.filter(|&seq| seq != 0) {
                        last_polled_seq = Some(seq);
                        let offered = last_offered_file_seq.load(Ordering::Acquire);
                        if offered != 0 && offered != seq {
                            let _ = last_offered_file_seq.compare_exchange(
                                offered,
                                0,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            );
                        }
                    }
                }
                Err(error) => tracing::warn!(%error, "Could not read the single-app clipboard"),
            }
        }
    })
}

fn fast_payload_hash(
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
    transport: &Arc<dyn PeerTransport>,
    message: &ControlMessage,
    cancel: &CancellationToken,
) -> bool {
    let (outcome, error) =
        ghostdesk_application::deliver_clipboard_control(transport.as_ref(), cancel, message).await;
    if let Some(error) = error {
        tracing::warn!(%error, "Failed to send the single app clipboard; keeping the poll to retry next tick");
    }
    outcome == ghostdesk_application::ClipboardDelivery::Sent
}

#[cfg(test)]
#[path = "../../tests/suites/standalone_clipboard.rs"]
mod tests;
