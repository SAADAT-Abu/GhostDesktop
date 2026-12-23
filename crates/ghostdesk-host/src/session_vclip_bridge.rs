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

pub fn collect_virtual_clipboard_tree_offer(
    clipboard: &SystemClipboardPort,
    file_guard: &HostFileAccessGuard,
    shelf: &VirtualClipboardShelf,
    peer_caps: &PeerCapabilitiesExtInfo,
) -> Option<ControlMessage> {
    let raw_paths: Vec<PathBuf> = clipboard.poll_changed_files().ok().flatten()?;
    if raw_paths.is_empty() {
        return None;
    }
    let safe_paths = file_guard.replace_clipboard_offered_files(&raw_paths);
    if safe_paths.is_empty() {
        return None;
    }
    let snapshot = shelf.offer_paths(&safe_paths);
    snapshot.to_control_message_for_peer(peer_caps, true)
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
