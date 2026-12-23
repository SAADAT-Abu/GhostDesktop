//! @author kongweiguang

#[path = "viewer_virtual_files_pull.rs"]
mod pull;
#[path = "viewer_virtual_files_sta.rs"]
mod sta_worker;

pub use sta_worker::build_virtual_descriptors;
pub(crate) use sta_worker::{
    alloc_virtual_clipboard_owner_token, clear_virtual_clipboard_files_for_owner,
    submit_virtual_clipboard_files_for_owner,
};

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};

use ghostdesk_application::ports::transport::PeerTransport;
use ghostdesk_infrastructure::platform::virtual_file_source::{
    DEFAULT_VIRTUAL_FILE_CHUNK_BYTES, VirtualFileChunkSource, VirtualFileError,
};
use ghostdesk_protocol::{BulkFrame, FileTransferFrame, OfferedRemoteFile};
use tokio_util::sync::CancellationToken;

use crate::viewer_session::LiveViewerSession;
use pull::{
    ActiveFilePullCursor, ActiveStreamCancelHandle, FileCancelSlot, open_pull_cursor_at,
    pull_from_cursor,
};

const CHUNK_PULL_TIMEOUT: Duration = Duration::from_secs(15);

pub type TransportProviderFn = Arc<dyn Fn() -> Option<Arc<dyn PeerTransport>> + Send + Sync>;

pub struct Plane3VirtualFileChunkSource {
    runtime: tokio::runtime::Handle,
    transport_provider: TransportProviderFn,
    files: Vec<OfferedRemoteFile>,
    cursors: Vec<Mutex<Option<ActiveFilePullCursor>>>,
    cancel_slots: Vec<Arc<FileCancelSlot>>,
    cancelled: Vec<AtomicBool>,
    cancel_tokens: Vec<CancellationToken>,
}

impl Plane3VirtualFileChunkSource {
    pub fn new(
        runtime: tokio::runtime::Handle,
        transport_provider: TransportProviderFn,
        files: Vec<OfferedRemoteFile>,
    ) -> Self {
        let count = files.len();
        let mut cursors = Vec::with_capacity(count);
        let mut cancel_slots = Vec::with_capacity(count);
        let mut cancelled = Vec::with_capacity(count);
        let mut cancel_tokens = Vec::with_capacity(count);
        for _ in 0..count {
            cursors.push(Mutex::new(None));
            cancel_slots.push(Arc::new(FileCancelSlot::new()));
            cancelled.push(AtomicBool::new(false));
            cancel_tokens.push(CancellationToken::new());
        }
        Self {
            runtime,
            transport_provider,
            files,
            cursors,
            cancel_slots,
            cancelled,
            cancel_tokens,
        }
    }

    pub fn for_session(session: &Arc<LiveViewerSession>, files: Vec<OfferedRemoteFile>) -> Self {
        let weak = Arc::downgrade(session);
        let provider: TransportProviderFn =
            Arc::new(move || weak.upgrade().and_then(|s| s.active_transport()));
        Self::new(session.runtime.clone(), provider, files)
    }

    pub fn cancel_all(&self) {
        for idx in 0..self.files.len() {
            self.cancel(idx);
        }
    }

    fn dispatch_stream_cancel(&self, handle: ActiveStreamCancelHandle, reason: &'static str) {
        self.runtime.spawn(async move {
            let _ = handle
                .stream
                .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Cancel {
                    transfer_id: handle.transfer_id,
                    reason: reason.to_owned(),
                }))
                .await;
            let _ = handle.stream.close().await;
        });
    }

    fn run_blocking_pull<T, Fut>(&self, file_index: usize, fut: Fut) -> Result<T, VirtualFileError>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = Result<T, VirtualFileError>> + Send + 'static,
    {
        let (tx, rx) = std_mpsc::sync_channel(1);
        let cancel_tok = self.cancel_tokens[file_index].clone();
        let handle = self.runtime.spawn(async move {
            let res = tokio::select! {
                _ = cancel_tok.cancelled() => Err(VirtualFileError::Cancelled { file_index }),
                out = fut => out,
            };
            let _ = tx.send(res);
        });
        match rx.recv_timeout(CHUNK_PULL_TIMEOUT) {
            Ok(res) => res,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                handle.abort();
                if let Some(active) = self.cancel_slots[file_index].take_active_for_abort() {
                    self.dispatch_stream_cancel(
                        active,
                        "Waited more than 15 seconds for a remote Plane 3 file chunk; aborted the substream",
                    );
                }
                Err(VirtualFileError::TimedOut {
                    file_index,
                    reason: "Waited more than 15 seconds for a remote Plane 3 file chunk"
                        .to_owned(),
                })
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                handle.abort();
                Err(VirtualFileError::Disconnected {
                    file_index,
                    reason: "The local async runtime has exited".to_owned(),
                })
            }
        }
    }
}

impl VirtualFileChunkSource for Plane3VirtualFileChunkSource {
    fn read_chunk(
        &self,
        file_index: usize,
        offset: u64,
        max_len: usize,
    ) -> Result<Vec<u8>, VirtualFileError> {
        let total_files = self.files.len();
        let Some(meta) = self.files.get(file_index) else {
            return Err(VirtualFileError::InvalidFileIndex {
                file_index,
                total_files,
            });
        };
        if self.cancelled[file_index].load(Ordering::Acquire) {
            return Err(VirtualFileError::Cancelled { file_index });
        }
        if max_len == 0 || offset >= meta.size_bytes {
            return Ok(Vec::new());
        }
        let cap_len = max_len.min(DEFAULT_VIRTUAL_FILE_CHUNK_BYTES);
        let existing = self.cursors[file_index]
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let cancel_slot = Arc::clone(&self.cancel_slots[file_index]);
        let remote_path = meta.remote_path.clone();
        let expected_size_bytes = meta.size_bytes;
        let transport_provider = Arc::clone(&self.transport_provider);

        let (bytes, next_cursor) = self.run_blocking_pull(file_index, async move {
            let cursor = match existing {
                Some(c) if c.next_offset == offset => c,
                Some(stale) => {
                    cancel_slot.retire_stream_epoch(stale.stream_epoch);
                    let _ = stale.stream.close().await;
                    let transport =
                        (transport_provider)().ok_or_else(|| VirtualFileError::Disconnected {
                            file_index,
                            reason: "The remote control session disconnected".to_owned(),
                        })?;
                    open_pull_cursor_at(
                        transport,
                        &cancel_slot,
                        file_index,
                        remote_path,
                        expected_size_bytes,
                        offset,
                    )
                    .await?
                }
                None => {
                    let transport =
                        (transport_provider)().ok_or_else(|| VirtualFileError::Disconnected {
                            file_index,
                            reason: "The remote control session disconnected".to_owned(),
                        })?;
                    open_pull_cursor_at(
                        transport,
                        &cancel_slot,
                        file_index,
                        remote_path,
                        expected_size_bytes,
                        offset,
                    )
                    .await?
                }
            };
            pull_from_cursor(cursor, &cancel_slot, file_index, cap_len).await
        })?;

        if !self.cancelled[file_index].load(Ordering::Acquire) {
            let mut slot = self.cursors[file_index]
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !self.cancelled[file_index].load(Ordering::Acquire) {
                *slot = next_cursor;
                return Ok(bytes);
            }
        }
        if let Some(handle) = self.cancel_slots[file_index].mark_cancelled_and_take() {
            self.dispatch_stream_cancel(
                handle,
                "Locally cancelled the virtual file streaming pull",
            );
        } else if let Some(c) = next_cursor {
            self.runtime.spawn(async move {
                let _ = c.stream.close().await;
            });
        }
        Err(VirtualFileError::Cancelled { file_index })
    }

    fn cancel(&self, file_index: usize) {
        let Some(flag) = self.cancelled.get(file_index) else {
            return;
        };
        flag.store(true, Ordering::Release);
        if let Some(handle) = self
            .cancel_slots
            .get(file_index)
            .and_then(|slot| slot.mark_cancelled_and_take())
        {
            self.dispatch_stream_cancel(
                handle,
                "Locally cancelled the virtual file streaming pull",
            );
        }
        if let Some(tok) = self.cancel_tokens.get(file_index) {
            tok.cancel();
        }
        if let Some(cursor_mutex) = self.cursors.get(file_index) {
            let _ = cursor_mutex
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
        }
    }
}

struct ViewerClipMountSlot {
    owner_token: u64,
    active_source: Option<(Arc<dyn VirtualFileChunkSource>, usize)>,
}

#[cfg(test)]
#[path = "../tests/suites/clipboard_shutdown.rs"]
mod shutdown_tests;

static VIEWER_CLIP_MOUNTS: OnceLock<Mutex<HashMap<usize, ViewerClipMountSlot>>> = OnceLock::new();

fn viewer_clip_mounts() -> &'static Mutex<HashMap<usize, ViewerClipMountSlot>> {
    VIEWER_CLIP_MOUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cancel_all_source_files(source: &dyn VirtualFileChunkSource, count: usize) {
    for idx in 0..count {
        source.cancel(idx);
    }
}

fn register_viewer_clip_source(
    session: &Arc<LiveViewerSession>,
    source: Arc<dyn VirtualFileChunkSource>,
    file_count: usize,
) -> u64 {
    let key = Arc::as_ptr(session) as usize;
    let (owner_token, prev) = {
        let mut map = viewer_clip_mounts()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(key).or_insert_with(|| ViewerClipMountSlot {
            owner_token: alloc_virtual_clipboard_owner_token(),
            active_source: None,
        });
        let prev = entry.active_source.replace((source, file_count));
        (entry.owner_token, prev)
    };
    if let Some((old_src, old_count)) = prev {
        cancel_all_source_files(old_src.as_ref(), old_count);
    }
    owner_token
}

pub fn clear_offered_remote_files(session: &LiveViewerSession) {
    *session
        .offered_remote_files
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = None;
    let prev_drag = session
        .active_drag_out
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    if let Some(handle) = prev_drag {
        handle.cancel();
    }
    let key = std::ptr::from_ref(session) as usize;
    let removed = viewer_clip_mounts()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&key);
    if let Some(entry) = removed {
        if let Some((src, count)) = entry.active_source {
            cancel_all_source_files(src.as_ref(), count);
        }
        clear_virtual_clipboard_files_for_owner(entry.owner_token);
    }
}

pub fn mount_offered_remote_files(
    session: &Arc<LiveViewerSession>,
    offer_id: u64,
    files: Vec<OfferedRemoteFile>,
) {
    let (descriptors, valid_offers) = build_virtual_descriptors(files);
    if descriptors.is_empty() {
        clear_offered_remote_files(session);
        return;
    }
    *session
        .offered_remote_files
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some((offer_id, valid_offers.clone()));
    let count = descriptors.len();
    let source: Arc<dyn VirtualFileChunkSource> = Arc::new(
        Plane3VirtualFileChunkSource::for_session(session, valid_offers),
    );
    let owner_token = register_viewer_clip_source(session, Arc::clone(&source), count);
    let sys_clip = session.system_clipboard();
    submit_virtual_clipboard_files_for_owner(
        owner_token,
        descriptors,
        source,
        Box::new(move |seq| {
            if let Some(ref clip) = sys_clip {
                clip.note_external_clipboard_write(seq);
            }
        }),
    );
}

pub fn mount_offered_virtual_tree(
    session: &Arc<LiveViewerSession>,
    offer_id: u64,
    entries: Vec<ghostdesk_protocol::VirtualClipboardTreeEntry>,
) {
    if entries.is_empty() {
        clear_offered_remote_files(session);
        return;
    }
    let top_offers = crate::virtual_clip_bridge::top_level_offered_files(&entries);
    *session
        .offered_remote_files
        .lock()
        .unwrap_or_else(|p| p.into_inner()) =
        (!top_offers.is_empty()).then_some((offer_id, top_offers));
    let weak = Arc::downgrade(session);
    let provider: TransportProviderFn =
        Arc::new(move || weak.upgrade().and_then(|s| s.active_transport()));
    let key = Arc::as_ptr(session) as usize;
    let owner_token = {
        let mut map = viewer_clip_mounts()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.entry(key)
            .or_insert_with(|| ViewerClipMountSlot {
                owner_token: alloc_virtual_clipboard_owner_token(),
                active_source: None,
            })
            .owner_token
    };
    match crate::virtual_clip_bridge::submit_virtual_tree_for_owner(
        owner_token,
        session.runtime.clone(),
        provider,
        &entries,
        session.system_clipboard(),
    ) {
        Some(source) => {
            let file_count = source.file_count();
            let _ = register_viewer_clip_source(session, source, file_count);
        }
        None => {
            clear_offered_remote_files(session);
        }
    }
}
