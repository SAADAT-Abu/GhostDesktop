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
        let poll = spawn_poll(
            self.runtime.clone(),
            self.transport.clone(),
            shelf.clone(),
            self.features.clone(),
            outbound.clone(),
            token.clone(),
        );
        *active = Some(ActiveClipboard {
            cancel: token,
            tasks: vec![write, bulk, poll],
            writer,
            shelf,
            outbound,
        });
    }

    pub(crate) async fn paste_sync(&self, cancel: &CancellationToken) {
        use ghostdesk_infrastructure::platform::clipboard_privacy::PRE_PASTE_SYNC_BUDGET;

        if !self.enabled.load(Ordering::Acquire)
            || self.cancel.is_cancelled()
            || cancel.is_cancelled()
        {
            return;
        }
        let deadline = tokio::time::Instant::now() + PRE_PASTE_SYNC_BUDGET;
        let read = self
            .runtime
            .clipboard
            .sync_before_paste(None, PRE_PASTE_SYNC_BUDGET);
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
                "The clipboard payload before the single app paste exceeds the single frame budget; not syncing this round"
            );
            return;
        }
        let message = ControlMessage::ClipboardUpdate(payload);
        let sent = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            result = tokio::time::timeout_at(
                deadline,
                super::send_control(&self.transport, &message),
            ) => result,
        };
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "The clipboard sync before the single app paste failed to send; keys continue to be forwarded this round");
            }
            Err(_) => tracing::warn!(
                "The clipboard sync before the single app paste timed out; keys continue to be forwarded this round"
            ),
        }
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
fn spawn_poll(
    runtime: Arc<DesktopRuntime>,
    transport: Arc<dyn PeerTransport>,
    shelf: Arc<VirtualClipboardShelf>,
    features: Arc<AtomicU64>,
    outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let mut files_cursor: Option<u64> = None;
        let mut last_sent: Option<(u64, blake3::Hash)> = None;
        loop {
            tokio::select! { biased; _ = cancel.cancelled() => break, _ = interval.tick() => {} }
            if features.load(Ordering::Acquire) & FEAT_BIDIR_VIRTUAL_FILE_TREE != 0 {
                let clipboard = runtime.clipboard.clone();
                let shelf = shelf.clone();
                let cancelled = cancel.clone();
                let bits = features.load(Ordering::Acquire);
                let cursor = files_cursor;
                let result = tokio::task::spawn_blocking(move || {
                    let mut cursor = cursor;
                    let paths = match clipboard.poll_changed_files_since(&mut cursor) {
                        Ok(paths) => paths,
                        Err(error) => {
                            tracing::warn!(%error, "Failed to read the single app clipboard file");
                            return (cursor, None);
                        }
                    };
                    if cancelled.is_cancelled() {
                        return (cursor, None);
                    }
                    let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
                        return (cursor, None);
                    };
                    let snapshot = shelf.offer_paths(&paths);
                    if cancelled.is_cancelled() {
                        shelf.clear_and_withdraw();
                        return (cursor, None);
                    }
                    (
                        cursor,
                        snapshot.to_control_message_for_peer(
                            &PeerCapabilitiesExtInfo {
                                feature_bits: bits,
                                ..Default::default()
                            },
                            false,
                        ),
                    )
                })
                .await;
                match result {
                    Ok((cursor, Some(message))) => {
                        files_cursor = cursor;
                        if !send_clipboard_control(&transport, &message, &cancel).await {
                            continue;
                        }
                    }
                    Ok((cursor, None)) => files_cursor = cursor,
                    Err(error) => {
                        tracing::warn!(%error, "The single app clipboard file read task exited abnormally")
                    }
                }
            }
            match runtime.clipboard.poll_changed().await {
                Ok(Some(payload)) => {
                    shelf.clear_and_withdraw();
                    if !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&payload) {
                        tracing::warn!(
                            bytes = ghostdesk_application::clipboard_payload_len(&payload),
                            "The single app clipboard payload exceeds the single frame budget; skipping sync this round"
                        );
                        continue;
                    }
                    let digest = fast_payload_hash(&payload);
                    if outbound.is_duplicate(last_sent, digest) {
                        continue;
                    }
                    if !send_clipboard_control(
                        &transport,
                        &ControlMessage::ClipboardUpdate(payload),
                        &cancel,
                    )
                    .await
                    {
                        continue;
                    }
                    last_sent = Some((outbound.generation(), digest));
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "Failed to read the single app clipboard"),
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
