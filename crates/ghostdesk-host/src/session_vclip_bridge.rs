//! @author kongweiguang

#[path = "session_vclip_sta.rs"]
mod sta;

pub use sta::{HostVirtualClipboardMount, is_windows_interactive_desktop_session};

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError, FileTransferService,
    ports::transport::{BulkStream, PeerTransport},
    tools::{VirtualClipboardShelf, VirtualStreamCancelHandle, WindowedVirtualStreamReader},
};
use ghostdesk_domain::TransferId;
use ghostdesk_infrastructure::{
    HostFileAccessGuard, SystemClipboardPort,
    platform::virtual_file_source::{
        DEFAULT_VIRTUAL_FILE_CHUNK_BYTES, VirtualFileChunkSource, VirtualFileDescriptor,
        VirtualFileError,
    },
};
use ghostdesk_protocol::{ControlMessage, PeerCapabilitiesExtInfo, VirtualClipboardTreeEntry};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

const WINDOW_CHUNK_PULL_TIMEOUT: Duration = Duration::from_secs(15);

pub type HostTransportProviderFn = Arc<dyn Fn() -> Option<Arc<dyn PeerTransport>> + Send + Sync>;

pub fn build_tree_virtual_descriptors(
    entries: Vec<VirtualClipboardTreeEntry>,
) -> (Vec<VirtualFileDescriptor>, Vec<VirtualClipboardTreeEntry>) {
    let mut descriptors = Vec::with_capacity(entries.len());
    let mut valid_entries = Vec::with_capacity(entries.len());
    for entry in entries {
        let built = if entry.is_dir {
            VirtualFileDescriptor::new_directory(&entry.relative_path)
        } else {
            VirtualFileDescriptor::new_relative_file(&entry.relative_path, entry.size_bytes)
        };
        if let Ok(mut desc) = built {
            if let Some(ts) = entry.modified_unix_secs {
                desc = desc.with_modified_unix_secs(ts);
            }
            descriptors.push(desc);
            valid_entries.push(entry);
        }
    }
    (descriptors, valid_entries)
}

pub enum VirtualClipboardCollectOutcome {
    Offer(ControlMessage),
    Empty,
    RetryLater,
    Cancelled,
}

pub struct VirtualClipboardCollectContext<'a> {
    pub clipboard: &'a SystemClipboardPort,
    pub file_guard: &'a HostFileAccessGuard,
    pub shelf: &'a VirtualClipboardShelf,
    pub peer_caps: &'a PeerCapabilitiesExtInfo,
    pub expected_seq: Option<u64>,
}

pub fn commit_file_offer_sent(
    last_files_seq: &mut Option<u64>,
    last_polled_seq: &mut Option<u64>,
    last_sent: &mut Option<(u64, blake3::Hash)>,
    candidate_files_seq: Option<u64>,
    seq_before: Option<u64>,
) {
    *last_files_seq = candidate_files_seq;
    *last_polled_seq = seq_before;
    *last_sent = None;
}

pub fn collect_virtual_clipboard_tree_offer_since_with_rollback(
    ctx: &VirtualClipboardCollectContext<'_>,
    cursor: &mut Option<u64>,
    can_commit: impl FnOnce() -> bool,
    in_commit_lock: impl FnOnce(
        &mut dyn FnMut() -> VirtualClipboardCollectOutcome,
    ) -> Option<VirtualClipboardCollectOutcome>,
) -> (
    VirtualClipboardCollectOutcome,
    Option<u64>,
    Option<ghostdesk_infrastructure::ClipboardOfferRollback>,
) {
    let prev_cursor = *cursor;
    let seq_before = ctx.expected_seq.or_else(|| ctx.clipboard.change_sequence());
    let raw_paths: Vec<PathBuf> = match ctx.clipboard.poll_changed_files_since(cursor) {
        Ok(Some(paths)) if !paths.is_empty() => paths,
        Ok(_) => {
            if !can_commit() {
                *cursor = prev_cursor;
                return (VirtualClipboardCollectOutcome::Cancelled, None, None);
            }
            if ctx.clipboard.change_sequence() != seq_before {
                *cursor = prev_cursor;
                return (VirtualClipboardCollectOutcome::RetryLater, None, None);
            }
            return (VirtualClipboardCollectOutcome::Empty, None, None);
        }
        Err(err) => {
            *cursor = prev_cursor;
            tracing::warn!(%err, "The headless host could not read the clipboard file list; trying again on the next tick");
            return (VirtualClipboardCollectOutcome::RetryLater, None, None);
        }
    };

    let prepared_paths = ctx.file_guard.prepare_clipboard_offered_files(&raw_paths);
    let prepared_offer =
        (!prepared_paths.is_empty()).then(|| ctx.shelf.prepare_offer_paths(&prepared_paths));

    if !can_commit() {
        *cursor = prev_cursor;
        return (VirtualClipboardCollectOutcome::Cancelled, None, None);
    }
    if ctx.clipboard.change_sequence() != seq_before {
        *cursor = prev_cursor;
        return (VirtualClipboardCollectOutcome::RetryLater, None, None);
    }
    if ctx.file_guard.verify_console_identity().is_err() {
        *cursor = prev_cursor;
        let mut clear_only = || {
            ctx.file_guard.commit_clipboard_offered_files(&[]);
            VirtualClipboardCollectOutcome::Cancelled
        };
        let _ = in_commit_lock(&mut clear_only);
        return (VirtualClipboardCollectOutcome::Cancelled, None, None);
    }

    let raw_count = raw_paths.len();
    let mut pending_paths = Some(prepared_paths);
    let mut pending_offer = Some(prepared_offer);
    let mut captured_offer_id = None;
    let mut captured_rollback = None;
    let mut commit_fn = || {
        let Some(safe_paths) = pending_paths.take() else {
            return VirtualClipboardCollectOutcome::Cancelled;
        };
        let offer_opt = pending_offer.take().flatten();
        if safe_paths.is_empty() {
            ctx.file_guard.commit_clipboard_offered_files(&[]);
            tracing::warn!(
                raw_count,
                "All clipboard files on the headless host were filtered by the security policy or could not be resolved"
            );
            return VirtualClipboardCollectOutcome::Empty;
        }
        let rollback = ctx
            .file_guard
            .commit_clipboard_offered_files_with_rollback(&safe_paths);
        let Some(prepared) = offer_opt else {
            if let Some(rollback) = rollback {
                ctx.file_guard.rollback_clipboard_offered_files(rollback);
            }
            return VirtualClipboardCollectOutcome::Empty;
        };
        let snapshot = ctx.shelf.commit_prepared_offer(prepared);
        let offer_id = snapshot.offer_id;
        match snapshot.to_control_message_for_peer(ctx.peer_caps, true) {
            Some(msg) => {
                captured_offer_id = Some(offer_id);
                captured_rollback = rollback;
                VirtualClipboardCollectOutcome::Offer(msg)
            }
            None => {
                ctx.shelf.revoke_offer(offer_id);
                if let Some(rollback) = rollback {
                    ctx.file_guard.rollback_clipboard_offered_files(rollback);
                }
                VirtualClipboardCollectOutcome::Empty
            }
        }
    };
    match in_commit_lock(&mut commit_fn) {
        Some(outcome) => (outcome, captured_offer_id, captured_rollback),
        None => {
            *cursor = prev_cursor;
            (VirtualClipboardCollectOutcome::Cancelled, None, None)
        }
    }
}

pub fn collect_virtual_clipboard_tree_offer_since(
    ctx: &VirtualClipboardCollectContext<'_>,
    cursor: &mut Option<u64>,
    can_commit: impl FnOnce() -> bool,
    in_commit_lock: impl FnOnce(
        &mut dyn FnMut() -> VirtualClipboardCollectOutcome,
    ) -> Option<VirtualClipboardCollectOutcome>,
) -> VirtualClipboardCollectOutcome {
    let (outcome, offer_id, _) = collect_virtual_clipboard_tree_offer_since_with_rollback(
        ctx,
        cursor,
        can_commit,
        in_commit_lock,
    );
    if matches!(outcome, VirtualClipboardCollectOutcome::Offer(_))
        && let Some(offer_id) = offer_id
    {
        let _ = ctx.shelf.confirm_offer(offer_id);
    }
    outcome
}

pub fn collect_virtual_clipboard_tree_offer_outcome(
    clipboard: &SystemClipboardPort,
    file_guard: &HostFileAccessGuard,
    shelf: &VirtualClipboardShelf,
    peer_caps: &PeerCapabilitiesExtInfo,
) -> VirtualClipboardCollectOutcome {
    let ctx = VirtualClipboardCollectContext {
        clipboard,
        file_guard,
        shelf,
        peer_caps,
        expected_seq: None,
    };
    let mut cursor = None;
    collect_virtual_clipboard_tree_offer_since(&ctx, &mut cursor, || true, |op| Some(op()))
}

pub fn collect_virtual_clipboard_tree_offer(
    clipboard: &SystemClipboardPort,
    file_guard: &HostFileAccessGuard,
    shelf: &VirtualClipboardShelf,
    peer_caps: &PeerCapabilitiesExtInfo,
) -> Option<ControlMessage> {
    match collect_virtual_clipboard_tree_offer_outcome(clipboard, file_guard, shelf, peer_caps) {
        VirtualClipboardCollectOutcome::Offer(msg) => Some(msg),
        VirtualClipboardCollectOutcome::Empty
        | VirtualClipboardCollectOutcome::RetryLater
        | VirtualClipboardCollectOutcome::Cancelled => None,
    }
}

pub async fn serve_stream_range_request_with_cancel(
    file_transfer: &FileTransferService,
    shelf: &VirtualClipboardShelf,
    stream: &dyn BulkStream,
    transfer_id: TransferId,
    remote_path: String,
    range: (u64, u64),
    cancel: CancellationToken,
) -> Result<PathBuf, AppError> {
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(cancel.is_cancelled());
    let cancel_for_watch = cancel.clone();
    let watcher = tokio::spawn(async move {
        cancel_for_watch.cancelled().await;
        let _ = cancel_tx.send_replace(true);
    });
    let res = file_transfer
        .serve_shelf_stream_range_request(
            shelf,
            stream,
            transfer_id,
            remote_path.clone(),
            range,
            Some(cancel_rx),
        )
        .await;
    watcher.abort();
    res.map(|_| PathBuf::from(remote_path))
}

struct FileWindowSlot {
    reader: Arc<AsyncMutex<Option<WindowedVirtualStreamReader>>>,
    cancel_handle: Arc<StdMutex<Option<VirtualStreamCancelHandle>>>,
    cancelled: Arc<AtomicBool>,
    cancel_token: CancellationToken,
}

impl FileWindowSlot {
    fn new() -> Self {
        Self {
            reader: Arc::new(AsyncMutex::new(None)),
            cancel_handle: Arc::new(StdMutex::new(None)),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_token: CancellationToken::new(),
        }
    }

    fn trigger_cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(cancel_handle) = self
            .cancel_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            cancel_handle.cancel();
        }
        self.cancel_token.cancel();
    }
}

pub struct WindowedBulkVirtualFileSource {
    runtime: tokio::runtime::Handle,
    transport_provider: HostTransportProviderFn,
    entries: Vec<VirtualClipboardTreeEntry>,
    slots: Vec<FileWindowSlot>,
}

impl WindowedBulkVirtualFileSource {
    pub fn new(
        runtime: tokio::runtime::Handle,
        transport_provider: HostTransportProviderFn,
        entries: Vec<VirtualClipboardTreeEntry>,
    ) -> Self {
        let slots = (0..entries.len()).map(|_| FileWindowSlot::new()).collect();
        Self {
            runtime,
            transport_provider,
            entries,
            slots,
        }
    }

    pub fn for_transport(
        runtime: tokio::runtime::Handle,
        transport: Arc<dyn PeerTransport>,
        entries: Vec<VirtualClipboardTreeEntry>,
    ) -> Self {
        let provider: HostTransportProviderFn = Arc::new(move || Some(Arc::clone(&transport)));
        Self::new(runtime, provider, entries)
    }

    pub fn cancel_all(&self) {
        for idx in 0..self.slots.len() {
            self.cancel(idx);
        }
    }

    fn run_blocking_pull<T, Fut>(&self, file_index: usize, fut: Fut) -> Result<T, VirtualFileError>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = Result<T, VirtualFileError>> + Send + 'static,
    {
        let (tx, rx) = std_mpsc::sync_channel(1);
        let cancel_tok = self.slots[file_index].cancel_token.clone();
        let join = self.runtime.spawn(async move {
            let res = tokio::select! {
                biased;
                _ = cancel_tok.cancelled() => Err(VirtualFileError::Cancelled { file_index }),
                out = fut => out,
            };
            let _ = tx.send(res);
        });
        match rx.recv_timeout(WINDOW_CHUNK_PULL_TIMEOUT) {
            Ok(res) => res,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                join.abort();
                if let Some(cancel_handle) = self.slots[file_index]
                    .cancel_handle
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
                {
                    cancel_handle.cancel();
                }
                Err(VirtualFileError::TimedOut {
                    file_index,
                    reason:
                        "Waiting for the peer Plane 3 window file chunk took more than 15 seconds"
                            .to_owned(),
                })
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                join.abort();
                Err(VirtualFileError::Disconnected {
                    file_index,
                    reason: "The local async runtime has exited".to_owned(),
                })
            }
        }
    }
}

fn map_reader_error(file_index: usize, err: AppError) -> VirtualFileError {
    match err {
        AppError::Cancelled(_) => VirtualFileError::Cancelled { file_index },
        AppError::Timeout(reason) => VirtualFileError::TimedOut { file_index, reason },
        AppError::Transport(reason) => VirtualFileError::Disconnected { file_index, reason },
        other => VirtualFileError::RemoteIo {
            file_index,
            reason: other.to_string(),
        },
    }
}

impl VirtualFileChunkSource for WindowedBulkVirtualFileSource {
    fn read_chunk(
        &self,
        file_index: usize,
        offset: u64,
        max_len: usize,
    ) -> Result<Vec<u8>, VirtualFileError> {
        let total_files = self.entries.len();
        let Some(entry) = self.entries.get(file_index) else {
            return Err(VirtualFileError::InvalidFileIndex {
                file_index,
                total_files,
            });
        };
        let slot = &self.slots[file_index];
        if slot.cancelled.load(Ordering::Acquire) {
            return Err(VirtualFileError::Cancelled { file_index });
        }
        if entry.is_dir || max_len == 0 || offset >= entry.size_bytes {
            return Ok(Vec::new());
        }

        let cap_len = max_len.min(DEFAULT_VIRTUAL_FILE_CHUNK_BYTES);
        let reader_arc = Arc::clone(&slot.reader);
        let cancel_handle_slot = Arc::clone(&slot.cancel_handle);
        let cancelled = Arc::clone(&slot.cancelled);
        let transport_provider = Arc::clone(&self.transport_provider);
        let remote_path = entry.remote_path.clone();
        let size_bytes = entry.size_bytes;
        let runtime = self.runtime.clone();

        self.run_blocking_pull(file_index, async move {
            let mut guard = reader_arc.lock().await;
            if cancelled.load(Ordering::Acquire) {
                return Err(VirtualFileError::Cancelled { file_index });
            }
            if guard.is_none() {
                let transport =
                    (transport_provider)().ok_or_else(|| VirtualFileError::Disconnected {
                        file_index,
                        reason: "The remote control session disconnected".to_owned(),
                    })?;
                let (reader, cancel_handle) = WindowedVirtualStreamReader::for_transport(
                    transport,
                    remote_path,
                    size_bytes,
                    Some(runtime),
                );
                if cancelled.load(Ordering::Acquire) {
                    cancel_handle.cancel();
                    return Err(VirtualFileError::Cancelled { file_index });
                }
                *cancel_handle_slot.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(cancel_handle.clone());
                if cancelled.load(Ordering::Acquire) {
                    if let Some(taken) = cancel_handle_slot
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take()
                    {
                        taken.cancel();
                    }
                    return Err(VirtualFileError::Cancelled { file_index });
                }
                *guard = Some(reader);
            }
            let reader = guard.as_mut().expect("reader initialized");
            reader
                .read_chunk_at(offset, cap_len)
                .await
                .map_err(|err| map_reader_error(file_index, err))
        })
    }

    fn cancel(&self, file_index: usize) {
        if let Some(slot) = self.slots.get(file_index) {
            slot.trigger_cancel();
        }
    }
}
