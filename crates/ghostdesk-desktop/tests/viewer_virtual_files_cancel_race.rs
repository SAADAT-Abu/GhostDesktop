//! @author kongweiguang

use std::{
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, BulkChannelKind, ControlMessage,
    ports::transport::{BulkStream, IncomingVideoFrame, PeerConnectionStats, PeerTransport},
};
use ghostdesk_desktop::viewer_virtual_files::Plane3VirtualFileChunkSource;
use ghostdesk_domain::{EndpointIdentity, TransferId};
use ghostdesk_infrastructure::platform::virtual_file_source::{
    DEFAULT_VIRTUAL_FILE_CHUNK_BYTES, VirtualFileChunkSource, VirtualFileError,
};
use ghostdesk_protocol::{
    BulkFrame, DatagramPacket, FileTransferFrame, OfferedRemoteFile, VideoFrameHeader,
};
use tokio::sync::Notify;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StallStage {
    WaitingOffer,
    WaitingChunk,
}

struct StallingBulkStream {
    stage: StallStage,
    offer_transfer_id: TransferId,
    entered_stall_tx: Mutex<Option<std_mpsc::SyncSender<()>>>,
    close_observed: Arc<Notify>,
    sent_frames: Arc<Mutex<Vec<BulkFrame>>>,
    closed: Arc<AtomicBool>,
    offer_delivered: AtomicBool,
}

#[async_trait::async_trait]
impl BulkStream for StallingBulkStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.sent_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(frame.clone());
        Ok(())
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        if self.stage == StallStage::WaitingChunk
            && !self.offer_delivered.swap(true, Ordering::AcqRel)
        {
            return Ok(Some(BulkFrame::FileTransfer(FileTransferFrame::Offer {
                transfer_id: self.offer_transfer_id,
                file_name: "large.iso".to_owned(),
                remote_path: "C:/remote/large.iso".to_owned(),
                total_bytes: 64 * 1024 * 1024,
                chunk_size: DEFAULT_VIRTUAL_FILE_CHUNK_BYTES as u32,
                blake3_hash: [0u8; 32],
            })));
        }

        if let Some(tx) = self
            .entered_stall_tx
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
        self.closed.store(true, Ordering::Release);
        self.close_observed.notify_one();
        Ok(())
    }
}

struct StallingTransport {
    stage: StallStage,
    offer_transfer_id: TransferId,
    entered_stall_tx: Mutex<Option<std_mpsc::SyncSender<()>>>,
    close_observed: Arc<Notify>,
    sent_frames: Arc<Mutex<Vec<BulkFrame>>>,
    closed: Arc<AtomicBool>,
    opened_streams: AtomicUsize,
}

#[async_trait::async_trait]
impl PeerTransport for StallingTransport {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        EndpointIdentity::parse("b".repeat(64)).expect("valid endpoint")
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
        self.opened_streams.fetch_add(1, Ordering::Relaxed);
        let tx = self
            .entered_stall_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        Ok(Box::new(StallingBulkStream {
            stage: self.stage,
            offer_transfer_id: self.offer_transfer_id,
            entered_stall_tx: Mutex::new(tx),
            close_observed: Arc::clone(&self.close_observed),
            sent_frames: Arc::clone(&self.sent_frames),
            closed: Arc::clone(&self.closed),
            offer_delivered: AtomicBool::new(false),
        }))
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

#[test]
fn cancel_during_in_flight_chunk_pull_immediately_sends_cancel_frame_and_closes_stream() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let expected_offer_id = TransferId::new();
    let (stall_tx, stall_rx) = std_mpsc::sync_channel(1);
    let close_observed = Arc::new(Notify::new());
    let sent_frames = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let transport: Arc<dyn PeerTransport> = Arc::new(StallingTransport {
        stage: StallStage::WaitingChunk,
        offer_transfer_id: expected_offer_id,
        entered_stall_tx: Mutex::new(Some(stall_tx)),
        close_observed: Arc::clone(&close_observed),
        sent_frames: Arc::clone(&sent_frames),
        closed: Arc::clone(&closed),
        opened_streams: AtomicUsize::new(0),
    });

    let source = Arc::new(Plane3VirtualFileChunkSource::new(
        rt.handle().clone(),
        Arc::new(move || Some(Arc::clone(&transport))),
        vec![OfferedRemoteFile {
            file_name: "large.iso".to_owned(),
            remote_path: "C:/remote/large.iso".to_owned(),
            size_bytes: 64 * 1024 * 1024,
        }],
    ));

    let reader_source = Arc::clone(&source);
    let reader_thread = std::thread::spawn(move || reader_source.read_chunk(0, 0, 64 * 1024));

    stall_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("reader must enter blocking recv_frame");

    let cancel_started = Instant::now();
    source.cancel(0);
    source.cancel(0);

    let read_res = reader_thread.join().expect("reader thread join");
    assert_eq!(read_res, Err(VirtualFileError::Cancelled { file_index: 0 }));
    assert!(
        cancel_started.elapsed() < Duration::from_secs(1),
        "cancel(0) must immediately wake blocked read_chunk instead of stalling for the 15s timeout"
    );

    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(1), close_observed.notified())
            .await
            .expect("cancel must close the stream");
    });

    let cancel_ids: Vec<TransferId> = sent_frames
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter_map(|frame| match frame {
            BulkFrame::FileTransfer(FileTransferFrame::Cancel { transfer_id, .. }) => {
                Some(*transfer_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        cancel_ids,
        vec![expected_offer_id],
        "concurrent cancellation must send exactly 1 FileTransferFrame::Cancel carrying the peer Offer's transfer_id"
    );
    assert!(
        closed.load(Ordering::Acquire),
        "concurrent cancellation must close the Plane 3 substream after sending Cancel"
    );
}

#[test]
fn cancel_during_initial_offer_handshake_sends_cancel_and_closes_stream() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let (stall_tx, stall_rx) = std_mpsc::sync_channel(1);
    let close_observed = Arc::new(Notify::new());
    let sent_frames = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let transport: Arc<dyn PeerTransport> = Arc::new(StallingTransport {
        stage: StallStage::WaitingOffer,
        offer_transfer_id: TransferId::new(),
        entered_stall_tx: Mutex::new(Some(stall_tx)),
        close_observed: Arc::clone(&close_observed),
        sent_frames: Arc::clone(&sent_frames),
        closed: Arc::clone(&closed),
        opened_streams: AtomicUsize::new(0),
    });

    let source = Arc::new(Plane3VirtualFileChunkSource::new(
        rt.handle().clone(),
        Arc::new(move || Some(Arc::clone(&transport))),
        vec![OfferedRemoteFile {
            file_name: "large.iso".to_owned(),
            remote_path: "C:/remote/large.iso".to_owned(),
            size_bytes: 64 * 1024 * 1024,
        }],
    ));

    let reader_source = Arc::clone(&source);
    let reader_thread = std::thread::spawn(move || reader_source.read_chunk(0, 0, 64 * 1024));

    stall_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("reader must stall waiting for Offer");

    source.cancel(0);

    let read_res = reader_thread.join().expect("reader thread join");
    assert_eq!(read_res, Err(VirtualFileError::Cancelled { file_index: 0 }));

    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(1), close_observed.notified())
            .await
            .expect("cancel must close the stream");
    });

    let frames = sent_frames.lock().unwrap_or_else(|p| p.into_inner());
    let req_id = frames
        .iter()
        .find_map(|f| match f {
            BulkFrame::FileTransfer(FileTransferFrame::DownloadRequest { transfer_id, .. }) => {
                Some(*transfer_id)
            }
            _ => None,
        })
        .expect("DownloadRequest sent");
    let cancel_count = frames
        .iter()
        .filter(|f| {
            matches!(
                f,
                BulkFrame::FileTransfer(FileTransferFrame::Cancel { transfer_id, .. })
                    if *transfer_id == req_id
            )
        })
        .count();
    assert_eq!(
        cancel_count, 1,
        "cancellation during handshake must send a single Cancel frame with the requested transfer_id"
    );
    assert!(closed.load(Ordering::Acquire));
}
