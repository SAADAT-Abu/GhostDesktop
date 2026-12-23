//! @author kongweiguang

#[path = "virtual_clip_mount.rs"]
mod mount;

pub use mount::DesktopVirtualClipboardMount;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError, BulkChannelKind, FileTransferService,
    ports::transport::{BulkStream, PeerTransport},
    tools::{VirtualClipboardShelf, VirtualStreamCancelHandle, WindowedVirtualStreamReader},
};
use ghostdesk_infrastructure::platform::virtual_file_source::{
    DEFAULT_VIRTUAL_FILE_CHUNK_BYTES, VirtualFileChunkSource, VirtualFileDescriptor,
    VirtualFileError,
};
use ghostdesk_protocol::{
    BulkFrame, FileTransferFrame, OfferedRemoteFile, VirtualClipboardTreeEntry,
};
use tokio::{sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::viewer_virtual_files::TransportProviderFn;

const TREE_CHUNK_PULL_TIMEOUT: Duration = Duration::from_secs(15);

pub fn is_interactive_desktop_session() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
        }
        let mut session_id = 0u32;
        // SAFETY: `GetCurrentProcessId` and `ProcessIdToSessionId` are read-only queries without
        // side effects.
        let ok = unsafe {
            ProcessIdToSessionId(
                windows_sys::Win32::System::Threading::GetCurrentProcessId(),
                &mut session_id,
            )
        };
        ok != 0 && session_id != 0
    }
    #[cfg(not(windows))]
    {
        true
    }
}

pub(crate) fn bridge_cancel_token_to_watch(cancel: CancellationToken) -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(cancel.is_cancelled());
    if !cancel.is_cancelled() {
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = tx.send(true);
                }
                _ = tx.closed() => {}
            }
        });
    }
    rx
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeVirtualFile {
    pub remote_path: String,
    pub size_bytes: u64,
}

pub fn build_tree_virtual_descriptors(
    entries: &[VirtualClipboardTreeEntry],
) -> (Vec<VirtualFileDescriptor>, Vec<Option<TreeVirtualFile>>) {
    let mut descriptors = Vec::with_capacity(entries.len());
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.is_dir {
            if let Ok(desc) = VirtualFileDescriptor::new_directory(&entry.relative_path) {
                descriptors.push(desc);
                files.push(None);
            }
            continue;
        }
        let Ok(mut desc) =
            VirtualFileDescriptor::new_relative_file(&entry.relative_path, entry.size_bytes)
        else {
            continue;
        };
        if let Some(secs) = entry.modified_unix_secs {
            desc = desc.with_modified_unix_secs(secs);
        }
        descriptors.push(desc);
        files.push(Some(TreeVirtualFile {
            remote_path: entry.remote_path.clone(),
            size_bytes: entry.size_bytes,
        }));
    }
    (descriptors, files)
}

pub fn top_level_offered_files(entries: &[VirtualClipboardTreeEntry]) -> Vec<OfferedRemoteFile> {
    entries
        .iter()
        .filter(|e| !e.is_dir && !e.relative_path.contains('/'))
        .map(|e| OfferedRemoteFile {
            file_name: e.relative_path.clone(),
            remote_path: e.remote_path.clone(),
            size_bytes: e.size_bytes,
        })
        .collect()
}

fn map_app_error(file_index: usize, err: AppError) -> VirtualFileError {
    match err {
        AppError::Cancelled(_) => VirtualFileError::Cancelled { file_index },
        AppError::Transport(reason) => VirtualFileError::Disconnected { file_index, reason },
        other => VirtualFileError::RemoteIo {
            file_index,
            reason: other.to_string(),
        },
    }
}

pub struct WindowedVirtualFileChunkSource {
    runtime: tokio::runtime::Handle,
    transport_provider: TransportProviderFn,
    files: Vec<Option<TreeVirtualFile>>,
    readers: Vec<Mutex<Option<WindowedVirtualStreamReader>>>,
    cancel_handles: Vec<Mutex<Vec<VirtualStreamCancelHandle>>>,
    cancelled: Vec<AtomicBool>,
}

impl WindowedVirtualFileChunkSource {
    pub fn new(
        runtime: tokio::runtime::Handle,
        transport_provider: TransportProviderFn,
        files: Vec<Option<TreeVirtualFile>>,
    ) -> Self {
        let count = files.len();
        Self {
            runtime,
            transport_provider,
            files,
            readers: (0..count).map(|_| Mutex::new(None)).collect(),
            cancel_handles: (0..count).map(|_| Mutex::new(Vec::new())).collect(),
            cancelled: (0..count).map(|_| AtomicBool::new(false)).collect(),
        }
    }

    fn take_or_open_reader(
        &self,
        file_index: usize,
        file: &TreeVirtualFile,
    ) -> Result<WindowedVirtualStreamReader, VirtualFileError> {
        let cached = self.readers[file_index]
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(reader) = cached {
            return Ok(reader);
        }
        let transport =
            (self.transport_provider)().ok_or_else(|| VirtualFileError::Disconnected {
                file_index,
                reason: "The remote control session disconnected".to_owned(),
            })?;
        let (reader, handle) = WindowedVirtualStreamReader::for_transport(
            transport,
            file.remote_path.clone(),
            file.size_bytes,
            Some(self.runtime.clone()),
        );
        self.cancel_handles[file_index]
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(handle.clone());
        if self.cancelled[file_index].load(Ordering::Acquire) {
            handle.cancel();
            return Err(VirtualFileError::Cancelled { file_index });
        }
        Ok(reader)
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn cancel_all(&self) {
        for idx in 0..self.files.len() {
            self.cancel(idx);
        }
    }

    fn cancel_registered_readers(&self, file_index: usize) {
        let handles: Vec<VirtualStreamCancelHandle> = self.cancel_handles[file_index]
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        for handle in handles {
            handle.cancel();
        }
    }
}

impl VirtualFileChunkSource for WindowedVirtualFileChunkSource {
    fn read_chunk(
        &self,
        file_index: usize,
        offset: u64,
        max_len: usize,
    ) -> Result<Vec<u8>, VirtualFileError> {
        let total_files = self.files.len();
        let Some(slot) = self.files.get(file_index) else {
            return Err(VirtualFileError::InvalidFileIndex {
                file_index,
                total_files,
            });
        };
        let Some(file) = slot else {
            return Ok(Vec::new());
        };
        if self.cancelled[file_index].load(Ordering::Acquire) {
            return Err(VirtualFileError::Cancelled { file_index });
        }
        if max_len == 0 || offset >= file.size_bytes {
            return Ok(Vec::new());
        }
        let cap_len = max_len.min(DEFAULT_VIRTUAL_FILE_CHUNK_BYTES);
        let mut reader = self.take_or_open_reader(file_index, file)?;

        let (tx, rx) = std_mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let res = reader.read_chunk_at(offset, cap_len).await;
            let _ = tx.send((reader, res));
        });
        match rx.recv_timeout(TREE_CHUNK_PULL_TIMEOUT) {
            Ok((reader, Ok(bytes))) => {
                if self.cancelled[file_index].load(Ordering::Acquire) {
                    return Err(VirtualFileError::Cancelled { file_index });
                }
                let mut guard = self.readers[file_index]
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if guard.is_none() {
                    *guard = Some(reader);
                }
                Ok(bytes)
            }
            Ok((_reader, Err(err))) => {
                if self.cancelled[file_index].load(Ordering::Acquire) {
                    Err(VirtualFileError::Cancelled { file_index })
                } else {
                    Err(map_app_error(file_index, err))
                }
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                self.cancel_registered_readers(file_index);
                Err(VirtualFileError::TimedOut {
                    file_index,
                    reason: "Waited more than 15 seconds for a remote Plane 3 window stream chunk; aborted the substream".to_owned(),
                })
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => Err(VirtualFileError::Disconnected {
                file_index,
                reason: "The local async runtime has exited".to_owned(),
            }),
        }
    }

    fn cancel(&self, file_index: usize) {
        let Some(flag) = self.cancelled.get(file_index) else {
            return;
        };
        flag.store(true, Ordering::Release);
        let parked = self.readers[file_index]
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        drop(parked);
        self.cancel_registered_readers(file_index);
    }
}

pub fn submit_virtual_tree_for_owner(
    owner_token: u64,
    runtime: tokio::runtime::Handle,
    transport_provider: TransportProviderFn,
    entries: &[VirtualClipboardTreeEntry],
    system_clipboard: Option<Arc<ghostdesk_infrastructure::SystemClipboardPort>>,
) -> Option<Arc<WindowedVirtualFileChunkSource>> {
    if !is_interactive_desktop_session() {
        debug!(
            "This is a non-interactive Session 0 session; refused to mount the OLE virtual file clipboard"
        );
        return None;
    }
    let (descriptors, files) = build_tree_virtual_descriptors(entries);
    if descriptors.is_empty() {
        return None;
    }
    let concrete = Arc::new(WindowedVirtualFileChunkSource::new(
        runtime,
        transport_provider,
        files,
    ));
    let source: Arc<dyn VirtualFileChunkSource> = concrete.clone();
    crate::viewer_virtual_files::submit_virtual_clipboard_files_for_owner(
        owner_token,
        descriptors,
        source,
        Box::new(move |seq| {
            if let Some(ref clip) = system_clipboard {
                clip.note_external_clipboard_write(seq);
            }
        }),
    );
    Some(concrete)
}

pub async fn handle_viewer_virtual_file_stream(
    stream: &dyn BulkStream,
    file_transfer: &FileTransferService,
    shelf: &VirtualClipboardShelf,
    cancel: CancellationToken,
) -> Result<u64, AppError> {
    let first = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Cancelled("The controller session is closed".to_owned())),
        res = stream.recv_frame() => res?,
    };
    let Some(BulkFrame::FileTransfer(frame)) = first else {
        return Err(AppError::Transport(
            "The controller virtual file stream expected a FileTransferFrame".to_owned(),
        ));
    };
    let cancel_rx = bridge_cancel_token_to_watch(cancel);
    match frame {
        FileTransferFrame::StreamRangeRequest {
            transfer_id,
            remote_path,
            offset,
            max_bytes,
        } => {
            file_transfer
                .serve_shelf_stream_range_request(
                    shelf,
                    stream,
                    transfer_id,
                    remote_path,
                    (offset, max_bytes),
                    Some(cancel_rx),
                )
                .await
        }
        other => {
            let reason = format!(
                "The controller only responds to clipboard virtual file window pulls; refusing an unexpected frame: {other:?}"
            );
            let _ = stream.close().await;
            Err(AppError::PermissionDenied(reason))
        }
    }
}

pub(crate) fn spawn_viewer_virtual_file_bulk_rx_task(
    transport: Arc<dyn PeerTransport>,
    file_transfer: Arc<FileTransferService>,
    shelf: Arc<VirtualClipboardShelf>,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = cancel.cancelled() => break,
                res = transport.accept_bulk_stream() => match res {
                    Ok(Some(pair)) => pair,
                    Ok(None) | Err(_) => break,
                }
            };
            let (kind, stream) = accepted;
            if kind != BulkChannelKind::FileTransfer {
                let _ = stream.close().await;
                continue;
            }
            let ft = Arc::clone(&file_transfer);
            let sh = Arc::clone(&shelf);
            let c = cancel.child_token();
            tokio::spawn(async move {
                if let Err(err) = handle_viewer_virtual_file_stream(&*stream, &ft, &sh, c).await {
                    debug!("The controller response to the C→H virtual file pull ended: {err}");
                }
                if let Err(err) = stream.close().await {
                    warn!("Failed to close the controller C→H virtual file substream: {err}");
                }
            });
        }
    })
}
