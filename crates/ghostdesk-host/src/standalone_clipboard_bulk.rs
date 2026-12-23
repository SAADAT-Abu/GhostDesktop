//! @author kongweiguang

use ghostdesk_application::{
    BulkChannelKind, FileTransferService, ports::transport::PeerTransport,
    tools::VirtualClipboardShelf,
};
use ghostdesk_protocol::{BulkFrame, FileTransferFrame};
use ghostdesk_transport::IrohPeerTransport;
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(crate) struct ClipGate(Mutex<Option<CancellationToken>>);

impl ClipGate {
    pub(crate) fn new(enabled: bool) -> Self {
        Self(Mutex::new(enabled.then(CancellationToken::new)))
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        let mut current = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        if enabled == current.is_some() {
            return;
        }
        if let Some(token) = current.take() {
            token.cancel();
        }
        if enabled {
            *current = Some(CancellationToken::new());
        }
    }

    pub(crate) fn with_epoch<T>(
        &self,
        token: &CancellationToken,
        operation: impl FnOnce() -> T,
    ) -> Option<T> {
        let current = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        if current.is_none() || token.is_cancelled() {
            return None;
        }
        Some(operation())
    }
    pub(crate) fn token(&self) -> Option<CancellationToken> {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

pub(crate) fn spawn_clipboard_bulk(
    peer: Arc<IrohPeerTransport>,
    transfer: Arc<FileTransferService>,
    shelf: Arc<VirtualClipboardShelf>,
    gate: Arc<ClipGate>,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = cancel.cancelled() => break,
                result = peer.accept_bulk_stream() => match result { Ok(Some(value)) => value, _ => break },
            };
            let (kind, stream) = accepted;
            let Some(epoch) = gate
                .token()
                .filter(|_| kind == BulkChannelKind::FileTransfer)
            else {
                if let Err(error) = stream.close().await {
                    tracing::debug!(%error, "Failed to close the unauthorized clipboard stream");
                }
                continue;
            };
            let transfer = transfer.clone();
            let shelf = shelf.clone();
            let session = cancel.clone();
            tokio::spawn(async move {
                handle_clipboard_stream(&*stream, &transfer, &shelf, epoch, session).await;
                if let Err(error) = stream.close().await {
                    tracing::debug!(%error, "Failed to close the clipboard file stream");
                }
            });
        }
    })
}

pub(crate) async fn handle_clipboard_stream(
    stream: &dyn ghostdesk_application::ports::transport::BulkStream,
    transfer: &FileTransferService,
    shelf: &VirtualClipboardShelf,
    epoch: CancellationToken,
    session: CancellationToken,
) {
    let result = tokio::select! {
        biased;
        _ = session.cancelled() => None,
        _ = epoch.cancelled() => None,
        frame = stream.recv_frame() => Some(frame),
    };
    if let Some(Ok(Some(BulkFrame::FileTransfer(FileTransferFrame::StreamRangeRequest {
        transfer_id,
        remote_path,
        offset,
        max_bytes,
    })))) = result
    {
        let result = tokio::select! {
            biased;
            _ = session.cancelled() => None,
            _ = epoch.cancelled() => None,
            result = transfer.serve_shelf_stream_range_request(shelf, stream, transfer_id, remote_path, (offset, max_bytes), None) => Some(result),
        };
        if let Some(Err(error)) = result {
            tracing::debug!(%error, "Reading the clipboard file was rejected or terminated");
        }
    }
}
