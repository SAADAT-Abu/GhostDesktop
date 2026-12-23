//! @author kongweiguang

use super::*;

struct MockRejectTransferStream {
    reject_reason: String,
    response: Mutex<Option<BulkFrame>>,
}

#[async_trait::async_trait]
impl BulkStream for MockRejectTransferStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        let reply = match frame {
            BulkFrame::FileTransfer(FileTransferFrame::DownloadRequest { transfer_id, .. })
            | BulkFrame::FileTransfer(FileTransferFrame::Offer { transfer_id, .. }) => {
                Some(BulkFrame::FileTransfer(FileTransferFrame::Reject {
                    transfer_id: *transfer_id,
                    reason: self.reject_reason.clone(),
                }))
            }
            _ => None,
        };
        *self.response.lock().unwrap_or_else(|p| p.into_inner()) = reply;
        Ok(())
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        Ok(self
            .response
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take())
    }

    async fn close(&self) -> Result<(), AppError> {
        Ok(())
    }
}

struct MockRejectTransferTransport {
    endpoint_id: EndpointIdentity,
    reject_reason: String,
}

#[async_trait::async_trait]
impl PeerTransport for MockRejectTransferTransport {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        self.endpoint_id.clone()
    }

    fn stats(&self) -> PeerConnectionStats {
        PeerConnectionStats {
            path_kind: TransportPathKind::DirectLan,
            rtt_ms: 1,
            packet_loss_pct: 0.0,
            tx_bitrate_kbps: 0,
            rx_bitrate_kbps: 0,
            remote_addr: None,
            p2p_upgrade_phase: Default::default(),
            p2p_diagnostics: String::new(),
        }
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

    async fn send_video_frame(
        &self,
        _header: &VideoFrameHeader,
        _payload: &[u8],
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        Ok(None)
    }

    async fn open_bulk_stream(
        &self,
        kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        match kind {
            BulkChannelKind::FileTransfer => Ok(Box::new(MockRejectTransferStream {
                reject_reason: self.reject_reason.clone(),
                response: Mutex::new(None),
            })),
            BulkChannelKind::FileBrowser => {
                Err(AppError::Transport("not a remote directory".to_owned()))
            }
            _ => Err(AppError::Transport("unsupported".to_owned())),
        }
    }

    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        Ok(None)
    }

    async fn close(&self, _reason: &str, _deadline: Instant) -> Result<(), AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn pre_handshake_reject_transitions_queued_task_to_failed_and_dir_upload_returns_count() {
    let tmp = TempDir::new().expect("temp dir");
    let ep = EndpointIdentity::parse("wave5_reject_peer_0123456789abcdef").expect("ep");
    let dev_id = DeviceId::new();
    let handle = tokio::runtime::Handle::current();

    let mgr_dl = TransferManager::new(Arc::new(FileTransferService::new()));
    let transport_dl = Arc::new(MockRejectTransferTransport {
        endpoint_id: ep.clone(),
        reject_reason: "Remote denied reading protected file".to_owned(),
    });
    let dl_items = mgr_dl.spawn_downloads_to_dir(
        &handle,
        Arc::clone(&transport_dl) as Arc<dyn PeerTransport>,
        Some(dev_id),
        ep.as_str().to_owned(),
        vec!["/protected/secret.dat".to_owned()],
        tmp.path().join("dl_out").to_string_lossy().into_owned(),
    );
    assert_eq!(dl_items.len(), 1);
    assert_eq!(dl_items[0].task.state, TransferState::Queued);
    let dl_id = dl_items[0].task.id;

    let dl_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let task = mgr_dl
            .list_progress_items()
            .into_iter()
            .find(|item| item.task.id == dl_id)
            .expect("download task must remain tracked")
            .task;
        if task.state != TransferState::Queued {
            assert_eq!(
                task.state,
                TransferState::Failed,
                "pre-handshake Reject must transition download task to Failed instead of staying Queued"
            );
            assert!(
                task.error_message
                    .as_deref()
                    .is_some_and(|msg| msg.contains("Remote denied reading protected file")),
                "failed task must carry a readable error reason, got: {:?}",
                task.error_message
            );
            break;
        }
        assert!(
            Instant::now() < dl_deadline,
            "pre-registered download task stayed permanently Queued after Reject"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        !mgr_dl.has_active_transfers_for_device(dev_id),
        "after task reaches terminal Failed state, device should no longer be reported as having active transfers"
    );

    let upload_file = tmp.path().join("payload.bin");
    std::fs::write(&upload_file, b"wave5-upload-body").expect("write upload file");
    let mgr_ul = TransferManager::new(Arc::new(FileTransferService::new()));
    let transport_ul = Arc::new(MockRejectTransferTransport {
        endpoint_id: ep.clone(),
        reject_reason: "Insufficient remote disk space".to_owned(),
    });
    let ul_items = mgr_ul.spawn_uploads_to_dir(
        &handle,
        Arc::clone(&transport_ul) as Arc<dyn PeerTransport>,
        Some(dev_id),
        ep.as_str().to_owned(),
        vec![upload_file.to_string_lossy().into_owned()],
        "/remote/inbox".to_owned(),
    );
    assert_eq!(ul_items.len(), 1);
    let ul_id = ul_items[0].task.id;

    let ul_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let task = mgr_ul
            .list_progress_items()
            .into_iter()
            .find(|item| item.task.id == ul_id)
            .expect("upload task must remain tracked")
            .task;
        if task.state != TransferState::Queued {
            assert_eq!(task.state, TransferState::Failed);
            assert!(
                task.error_message
                    .as_deref()
                    .is_some_and(|msg| msg.contains("Insufficient remote disk space")),
                "upload Reject failure reason missing: {:?}",
                task.error_message
            );
            break;
        }
        assert!(
            Instant::now() < ul_deadline,
            "pre-registered upload task stayed permanently Queued after Reject"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let folder = tmp.path().join("selected_folder");
    std::fs::create_dir_all(&folder).expect("mkdir folder");
    let mgr_dir = TransferManager::new(Arc::new(FileTransferService::new()));
    let dir_items = mgr_dir.spawn_uploads_to_dir(
        &handle,
        Arc::clone(&transport_ul) as Arc<dyn PeerTransport>,
        Some(dev_id),
        ep.as_str().to_owned(),
        vec![folder.to_string_lossy().into_owned()],
        "/remote/inbox".to_owned(),
    );
    assert_eq!(
        dir_items.len(),
        1,
        "selecting 1 folder to upload must return 1 initial enqueued record to avoid showing '0 upload tasks queued'"
    );
    assert_eq!(dir_items[0].task.file_name, "selected_folder");
}

#[tokio::test]
async fn viewer_session_clear_generation_caches_drops_stale_modes_and_acks() {
    let tmp = TempDir::new().expect("temp dir");
    let endpoint = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind loopback"),
    );
    let target_ep = EndpointIdentity::parse("wave5_reconnect_peer_0123456789abcdef").expect("ep");
    let req = ViewerConnectRequest {
        target: PeerAddress::from_endpoint(target_ep),
        device_id: None,
        access_mode: AccessMode::FullControl,
        profile: StreamProfile::balanced(),
        auth_method: AuthMethod::TemporaryPin,
        credential: b"123456".to_vec(),
        capabilities: CodecCapabilities::baseline(),
        client_name: "wave5-viewer".to_owned(),
        client_os: DeviceOs::Windows,
    };
    let session = LiveViewerSession::create(ViewerSessionInit {
        device_name: "reconnect-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: endpoint.clone() as Arc<dyn TransportEndpoint>,
        request: req,
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: tmp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create session");

    session.update_display_modes(
        0,
        vec![DisplayModeDescriptor {
            width: 3840,
            height: 2160,
            refresh_hz: 60,
        }],
    );
    session.push_system_control_ack(SystemControlAck {
        action: ghostdesk_application::SystemControlKind::DisplayScale,
        accepted: true,
        detail: Some("stale".to_owned()),
    });
    assert!(!session.available_display_modes(0).is_empty());
    assert!(session.has_pending_system_control_acks());

    session.clear_generation_caches();
    assert!(session.available_display_modes(0).is_empty());
    assert!(!session.has_pending_system_control_acks());

    let _ = endpoint
        .shutdown(Instant::now() + Duration::from_secs(2))
        .await;
}
