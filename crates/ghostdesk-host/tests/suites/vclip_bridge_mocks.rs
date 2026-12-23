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
use ghostdesk_domain::EndpointIdentity;
use ghostdesk_host::bulk_handler::dispatch_file_transfer_with_shelf;
use ghostdesk_protocol::{BulkFrame, DatagramPacket, FileTransferFrame, VideoFrameHeader};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;

pub(super) struct DuplexBulkEnd {
    tx: mpsc::UnboundedSender<BulkFrame>,
    rx: AsyncMutex<mpsc::UnboundedReceiver<BulkFrame>>,
    closed: AtomicBool,
}

impl DuplexBulkEnd {
    pub(super) fn pair() -> (Self, Self) {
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
impl BulkStream for DuplexBulkEnd {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.tx
            .send(frame.clone())
            .map_err(|_| AppError::Transport("peer closed in-memory bulk stream".to_owned()))
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        Ok(self.rx.lock().await.recv().await)
    }

    async fn close(&self) -> Result<(), AppError> {
        self.closed.store(true, Ordering::Release);
        Ok(())
    }
}

pub(super) struct LoopbackShelfTransport {
    pub(super) file_transfer: Arc<FileTransferService>,
    pub(super) shelf: Arc<VirtualClipboardShelf>,
    pub(super) download_dir: PathBuf,
}

#[async_trait::async_trait]
impl PeerTransport for LoopbackShelfTransport {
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
        let (client_end, server_end) = DuplexBulkEnd::pair();
        let ft = Arc::clone(&self.file_transfer);
        let shelf = Arc::clone(&self.shelf);
        let dl = self.download_dir.clone();
        tokio::spawn(async move {
            let _ = dispatch_file_transfer_with_shelf(
                &server_end,
                &dl,
                None,
                &ft,
                &shelf,
                CancellationToken::new(),
            )
            .await;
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

struct StallingWindowBulkStream {
    entered_stall_tx: Mutex<Option<std_mpsc::SyncSender<()>>>,
    cancel_observed: Arc<Notify>,
    sent_frames: Arc<Mutex<Vec<BulkFrame>>>,
    closed: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl BulkStream for StallingWindowBulkStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.sent_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(frame.clone());
        if matches!(
            frame,
            BulkFrame::FileTransfer(FileTransferFrame::Cancel { .. })
        ) {
            self.cancel_observed.notify_waiters();
        }
        Ok(())
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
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
        self.cancel_observed.notify_waiters();
        Ok(())
    }
}

pub(super) struct StallingWindowTransport {
    pub(super) entered_stall_tx: Mutex<Option<std_mpsc::SyncSender<()>>>,
    pub(super) cancel_observed: Arc<Notify>,
    pub(super) sent_frames: Arc<Mutex<Vec<BulkFrame>>>,
    pub(super) closed: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl PeerTransport for StallingWindowTransport {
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
        kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        assert_eq!(kind, BulkChannelKind::FileTransfer);
        let tx = self
            .entered_stall_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        Ok(Box::new(StallingWindowBulkStream {
            entered_stall_tx: Mutex::new(tx),
            cancel_observed: Arc::clone(&self.cancel_observed),
            sent_frames: Arc::clone(&self.sent_frames),
            closed: Arc::clone(&self.closed),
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
