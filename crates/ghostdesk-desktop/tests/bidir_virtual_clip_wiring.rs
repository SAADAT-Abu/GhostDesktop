//! @author kongweiguang

use std::{
    net::Ipv4Addr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, BulkChannelKind, ControlMessage, FileTransferService,
    ports::transport::{BulkStream, IncomingVideoFrame, PeerConnectionStats, PeerTransport},
    tools::VirtualClipboardShelf,
};
use ghostdesk_desktop::{
    host_net_diag::HOST_EXT_FEATURE_BITS,
    virtual_clip_bridge::{
        WindowedVirtualFileChunkSource, build_tree_virtual_descriptors,
        handle_viewer_virtual_file_stream, is_interactive_desktop_session, top_level_offered_files,
    },
};
use ghostdesk_domain::{EndpointIdentity, TransferId};
use ghostdesk_infrastructure::platform::virtual_file_source::{
    VirtualFileChunkSource, VirtualFileError,
};
use ghostdesk_protocol::{
    BulkFrame, DatagramPacket, FEAT_BIDIR_VIRTUAL_FILE_TREE, FileTransferFrame, VideoFrameHeader,
    VirtualClipboardTreeEntry,
};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;

struct MemoryDuplexBulkStream {
    tx: mpsc::UnboundedSender<Option<BulkFrame>>,
    rx: AsyncMutex<mpsc::UnboundedReceiver<Option<BulkFrame>>>,
    closed: AtomicBool,
}

impl MemoryDuplexBulkStream {
    fn pair() -> (Self, Self) {
        let (a_tx, b_rx) = mpsc::unbounded_channel();
        let (b_tx, a_rx) = mpsc::unbounded_channel();
        (
            Self {
                tx: a_tx,
                rx: AsyncMutex::new(a_rx),
                closed: AtomicBool::new(false),
            },
            Self {
                tx: b_tx,
                rx: AsyncMutex::new(b_rx),
                closed: AtomicBool::new(false),
            },
        )
    }
}

#[async_trait::async_trait]
impl BulkStream for MemoryDuplexBulkStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.tx
            .send(Some(frame.clone()))
            .map_err(|_| AppError::Transport("in-memory test stream peer closed".to_owned()))
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        let mut rx = self.rx.lock().await;
        Ok(rx.recv().await.flatten())
    }

    async fn close(&self) -> Result<(), AppError> {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.tx.send(None);
        }
        Ok(())
    }
}

struct ShelfLoopbackTransport {
    file_transfer: Arc<FileTransferService>,
    shelf: Arc<VirtualClipboardShelf>,
    cancel: CancellationToken,
}

#[async_trait::async_trait]
impl PeerTransport for ShelfLoopbackTransport {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        EndpointIdentity::parse("c".repeat(64)).expect("valid endpoint")
    }
    async fn send_control(&self, _message: &ControlMessage) -> Result<(), AppError> {
        Ok(())
    }
    async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
        Ok(None)
    }
    async fn send_datagram(&self, _packet: &DatagramPacket) -> Result<(), AppError> {
        Ok(())
    }
    async fn recv_datagram(&self) -> Result<Option<DatagramPacket>, AppError> {
        Ok(None)
    }
    async fn send_video_frame(&self, _h: &VideoFrameHeader, _p: &[u8]) -> Result<(), AppError> {
        Ok(())
    }
    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        Ok(None)
    }
    async fn open_bulk_stream(
        &self,
        kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        assert_eq!(kind, BulkChannelKind::FileTransfer);
        let (client_end, server_end) = MemoryDuplexBulkStream::pair();
        let ft = Arc::clone(&self.file_transfer);
        let sh = Arc::clone(&self.shelf);
        let c = self.cancel.child_token();
        tokio::spawn(async move {
            let _ = handle_viewer_virtual_file_stream(&server_end, &ft, &sh, c).await;
            let _ = server_end.close().await;
        });
        Ok(Box::new(client_end))
    }
    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        Ok(None)
    }
    fn stats(&self) -> PeerConnectionStats {
        PeerConnectionStats {
            remote_addr: Some(Ipv4Addr::LOCALHOST.to_string()),
            ..PeerConnectionStats::default()
        }
    }
    async fn close(&self, _reason: &str, _deadline: Instant) -> Result<(), AppError> {
        Ok(())
    }
}

struct HangingRangeStream {
    entered_tx: Mutex<Option<std_mpsc::SyncSender<()>>>,
    cancel_notify: Arc<Notify>,
    sent_frames: Arc<Mutex<Vec<BulkFrame>>>,
}

#[async_trait::async_trait]
impl BulkStream for HangingRangeStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.sent_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(frame.clone());
        if matches!(
            frame,
            BulkFrame::FileTransfer(FileTransferFrame::Cancel { .. })
        ) {
            self.cancel_notify.notify_waiters();
        }
        Ok(())
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        if let Some(tx) = self
            .entered_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(());
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(None)
    }

    async fn close(&self) -> Result<(), AppError> {
        Ok(())
    }
}

struct HangingRangeTransport {
    entered_tx: Mutex<Option<std_mpsc::SyncSender<()>>>,
    cancel_notify: Arc<Notify>,
    sent_frames: Arc<Mutex<Vec<BulkFrame>>>,
}

#[async_trait::async_trait]
impl PeerTransport for HangingRangeTransport {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        EndpointIdentity::parse("d".repeat(64)).expect("valid endpoint")
    }
    async fn send_control(&self, _message: &ControlMessage) -> Result<(), AppError> {
        Ok(())
    }
    async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
        Ok(None)
    }
    async fn send_datagram(&self, _packet: &DatagramPacket) -> Result<(), AppError> {
        Ok(())
    }
    async fn recv_datagram(&self) -> Result<Option<DatagramPacket>, AppError> {
        Ok(None)
    }
    async fn send_video_frame(&self, _h: &VideoFrameHeader, _p: &[u8]) -> Result<(), AppError> {
        Ok(())
    }
    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        Ok(None)
    }
    async fn open_bulk_stream(
        &self,
        _kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        let tx = self
            .entered_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        Ok(Box::new(HangingRangeStream {
            entered_tx: Mutex::new(tx),
            cancel_notify: Arc::clone(&self.cancel_notify),
            sent_frames: Arc::clone(&self.sent_frames),
        }))
    }
    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        Ok(None)
    }
    fn stats(&self) -> PeerConnectionStats {
        PeerConnectionStats::default()
    }
    async fn close(&self, _reason: &str, _deadline: Instant) -> Result<(), AppError> {
        Ok(())
    }
}

#[test]
fn tree_descriptor_mapping_preserves_empty_dirs_and_filters_traversal() {
    assert_ne!(HOST_EXT_FEATURE_BITS & FEAT_BIDIR_VIRTUAL_FILE_TREE, 0);
    let _ = is_interactive_desktop_session();

    let entries = vec![
        VirtualClipboardTreeEntry {
            relative_path: "project".to_owned(),
            remote_path: String::new(),
            is_dir: true,
            size_bytes: 0,
            modified_unix_secs: None,
        },
        VirtualClipboardTreeEntry {
            relative_path: "project/empty_dir".to_owned(),
            remote_path: String::new(),
            is_dir: true,
            size_bytes: 0,
            modified_unix_secs: None,
        },
        VirtualClipboardTreeEntry {
            relative_path: "../escape.txt".to_owned(),
            remote_path: "/etc/passwd".to_owned(),
            is_dir: false,
            size_bytes: 128,
            modified_unix_secs: None,
        },
        VirtualClipboardTreeEntry {
            relative_path: "project/src/main.rs".to_owned(),
            remote_path: "C:/work/project/src/main.rs".to_owned(),
            is_dir: false,
            size_bytes: 2048,
            modified_unix_secs: Some(1_735_000_000),
        },
        VirtualClipboardTreeEntry {
            relative_path: "readme.md".to_owned(),
            remote_path: "C:/work/readme.md".to_owned(),
            is_dir: false,
            size_bytes: 512,
            modified_unix_secs: None,
        },
    ];

    let (descs, files) = build_tree_virtual_descriptors(&entries);
    assert_eq!(descs.len(), 4);
    assert_eq!(files.len(), 4);
    assert!(descs[0].is_directory());
    assert!(files[0].is_none());
    assert!(descs[1].is_directory());
    assert!(files[1].is_none());
    assert!(!descs[2].is_directory());
    assert_eq!(descs[2].modified_unix_secs, Some(1_735_000_000));
    assert_eq!(
        files[2].as_ref().map(|f| f.remote_path.as_str()),
        Some("C:/work/project/src/main.rs")
    );
    assert_eq!(
        files[3].as_ref().map(|f| f.remote_path.as_str()),
        Some("C:/work/readme.md")
    );

    let top = top_level_offered_files(&entries);
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].file_name, "readme.md");
}

#[test]
fn viewer_shelf_serves_authorized_windowed_stream_and_rejects_unoffered_paths() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let temp = tempfile::tempdir().expect("tempdir");
    let shared_dir = temp.path().join("bundle");
    std::fs::create_dir_all(shared_dir.join("empty")).expect("create empty dir");
    let offered_file = shared_dir.join("payload.bin");
    let secret_file = temp.path().join("secret_vault.toml");
    let payload: Vec<u8> = (0..(180 * 1024)).map(|i| ((i * 31) % 251) as u8).collect();
    std::fs::write(&offered_file, &payload).expect("write payload");
    std::fs::write(&secret_file, b"top-secret-key").expect("write secret");

    let shelf = Arc::new(VirtualClipboardShelf::new());
    let snap = shelf.offer_paths(std::slice::from_ref(&shared_dir));
    let (descs, files) = build_tree_virtual_descriptors(&snap.entries);
    let file_idx = files
        .iter()
        .position(|slot| slot.is_some())
        .expect("offered file entry");
    assert!(descs.iter().any(|d| d.is_directory()));

    let cancel = CancellationToken::new();
    let ft = Arc::new(FileTransferService::new());
    let transport: Arc<dyn PeerTransport> = Arc::new(ShelfLoopbackTransport {
        file_transfer: Arc::clone(&ft),
        shelf: Arc::clone(&shelf),
        cancel: cancel.clone(),
    });
    let source = WindowedVirtualFileChunkSource::new(
        rt.handle().clone(),
        Arc::new(move || Some(Arc::clone(&transport))),
        files,
    );

    let mut got = Vec::new();
    let mut offset = 0u64;
    loop {
        let chunk = source
            .read_chunk(file_idx, offset, 32 * 1024)
            .expect("sequential read");
        if chunk.is_empty() {
            break;
        }
        offset += chunk.len() as u64;
        got.extend_from_slice(&chunk);
    }
    assert_eq!(got, payload);

    let reread = source.read_chunk(file_idx, 0, 4096).expect("reread at 0");
    assert_eq!(reread, payload[..4096]);
    let mid = source
        .read_chunk(file_idx, 100 * 1024, 4096)
        .expect("seek read");
    assert_eq!(mid, payload[100 * 1024..100 * 1024 + 4096]);

    rt.block_on(async {
        let (client_end, server_end) = MemoryDuplexBulkStream::pair();
        let req_id = TransferId::new();
        let secret_path: PathBuf = secret_file;
        client_end
            .send_frame(&BulkFrame::FileTransfer(
                FileTransferFrame::StreamRangeRequest {
                    transfer_id: req_id,
                    remote_path: secret_path.to_string_lossy().into_owned(),
                    offset: 0,
                    max_bytes: 1024,
                },
            ))
            .await
            .expect("send unauthorized request");
        let res = handle_viewer_virtual_file_stream(&server_end, &ft, &shelf, cancel.clone()).await;
        assert!(res.is_err(), "unoffered path must never be allowed to read");
        let reply = client_end.recv_frame().await.expect("recv reject");
        assert!(matches!(
            reply,
            Some(BulkFrame::FileTransfer(FileTransferFrame::Reject { transfer_id, .. }))
                if transfer_id == req_id
        ));
    });
}

#[test]
fn windowed_chunk_source_cancel_during_blocking_pull_returns_immediately() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let (entered_tx, entered_rx) = std_mpsc::sync_channel(1);
    let cancel_notify = Arc::new(Notify::new());
    let sent_frames = Arc::new(Mutex::new(Vec::new()));
    let transport: Arc<dyn PeerTransport> = Arc::new(HangingRangeTransport {
        entered_tx: Mutex::new(Some(entered_tx)),
        cancel_notify: Arc::clone(&cancel_notify),
        sent_frames: Arc::clone(&sent_frames),
    });
    let entries = vec![VirtualClipboardTreeEntry {
        relative_path: "big.bin".to_owned(),
        remote_path: "C:/remote/big.bin".to_owned(),
        is_dir: false,
        size_bytes: 16 * 1024 * 1024,
        modified_unix_secs: None,
    }];
    let (_descs, files) = build_tree_virtual_descriptors(&entries);
    let source = Arc::new(WindowedVirtualFileChunkSource::new(
        rt.handle().clone(),
        Arc::new(move || Some(Arc::clone(&transport))),
        files,
    ));

    let reader_source = Arc::clone(&source);
    let reader = std::thread::spawn(move || reader_source.read_chunk(0, 0, 64 * 1024));
    entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("enter blocking recv_frame");

    let started = Instant::now();
    let wait_cancel = cancel_notify.notified();
    source.cancel(0);
    assert_eq!(
        reader.join().expect("join"),
        Err(VirtualFileError::Cancelled { file_index: 0 })
    );
    assert!(started.elapsed() < Duration::from_secs(1));

    rt.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(1), wait_cancel).await;
    });
    assert!(
        sent_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|f| matches!(f, BulkFrame::FileTransfer(FileTransferFrame::Cancel { .. }))),
        "concurrent cancellation must send FileTransferFrame::Cancel to peer via independent cancel handle"
    );
}
