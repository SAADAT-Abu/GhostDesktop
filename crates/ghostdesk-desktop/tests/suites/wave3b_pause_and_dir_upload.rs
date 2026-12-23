//! @author kongweiguang

use super::*;

#[tokio::test]
async fn wait_if_paused_eliminates_lost_wakeup_on_resume_and_cancel_races() {
    {
        let mut task = make_in_progress_upload_task();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(true));
        let notify = Arc::new(Notify::new());
        let paused_cb = Arc::clone(&paused);
        let notify_cb = Arc::clone(&notify);
        let mut updates = Vec::new();
        let mut on_update = |t: TransferTask| {
            updates.push(t.state);
            if t.state == TransferState::Paused {
                paused_cb.store(false, Ordering::Release);
                notify_cb.notify_waiters();
            }
        };

        tokio::time::timeout(
            Duration::from_secs(1),
            wait_if_paused(&mut task, &cancel_flag, &paused, &notify, &mut on_update),
        )
        .await
        .expect("pause -> resume window race must never deadlock");
        assert_eq!(task.state, TransferState::InProgress);
        assert_eq!(
            updates,
            vec![TransferState::Paused, TransferState::InProgress]
        );
    }

    {
        let mut task = make_in_progress_upload_task();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(true));
        let notify = Arc::new(Notify::new());
        let cancel_cb = Arc::clone(&cancel_flag);
        let paused_cb = Arc::clone(&paused);
        let notify_cb = Arc::clone(&notify);
        let mut on_update = |t: TransferTask| {
            if t.state == TransferState::Paused {
                cancel_cb.store(true, Ordering::Release);
                paused_cb.store(false, Ordering::Release);
                notify_cb.notify_waiters();
            }
        };

        tokio::time::timeout(
            Duration::from_secs(1),
            wait_if_paused(&mut task, &cancel_flag, &paused, &notify, &mut on_update),
        )
        .await
        .expect("pause -> cancel window race must never deadlock");
        assert!(cancel_flag.load(Ordering::Acquire));
    }

    for round in 0..64u32 {
        let mut task = make_in_progress_upload_task();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(true));
        let notify = Arc::new(Notify::new());
        let cancel_waker = Arc::clone(&cancel_flag);
        let paused_waker = Arc::clone(&paused);
        let notify_waker = Arc::clone(&notify);
        let trigger_cancel = round % 2 == 1;

        let waker = tokio::spawn(async move {
            tokio::task::yield_now().await;
            if trigger_cancel {
                cancel_waker.store(true, Ordering::Release);
            }
            paused_waker.store(false, Ordering::Release);
            notify_waker.notify_waiters();
        });

        let mut on_update = |_t: TransferTask| {};
        tokio::time::timeout(
            Duration::from_secs(2),
            wait_if_paused(&mut task, &cancel_flag, &paused, &notify, &mut on_update),
        )
        .await
        .expect("concurrent pause -> resume/cancel must never hit a lost-wakeup deadlock");
        waker.await.expect("waker join");
    }
}

struct MockBrowserStream {
    response: Mutex<Option<FileBrowserFrame>>,
    create_dir_reply: FileBrowserFrame,
    list_dir_reply: FileBrowserFrame,
}

#[async_trait::async_trait]
impl BulkStream for MockBrowserStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        let reply = match frame {
            BulkFrame::FileBrowser(FileBrowserFrame::CreateDir { .. }) => {
                self.create_dir_reply.clone()
            }
            BulkFrame::FileBrowser(FileBrowserFrame::ListDir { .. }) => self.list_dir_reply.clone(),
            _ => FileBrowserFrame::OpResult {
                ok: false,
                path: String::new(),
                error: Some("unexpected frame".to_owned()),
            },
        };
        *self.response.lock().unwrap_or_else(|p| p.into_inner()) = Some(reply);
        Ok(())
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        Ok(self
            .response
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .map(BulkFrame::FileBrowser))
    }

    async fn close(&self) -> Result<(), AppError> {
        Ok(())
    }
}

struct MockUploadDirTransport {
    endpoint_id: EndpointIdentity,
    create_dir_reply: FileBrowserFrame,
    list_dir_reply: FileBrowserFrame,
    file_transfer_opens: AtomicUsize,
}

#[async_trait::async_trait]
impl PeerTransport for MockUploadDirTransport {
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
            BulkChannelKind::FileBrowser => Ok(Box::new(MockBrowserStream {
                response: Mutex::new(None),
                create_dir_reply: self.create_dir_reply.clone(),
                list_dir_reply: self.list_dir_reply.clone(),
            })),
            BulkChannelKind::FileTransfer => {
                self.file_transfer_opens.fetch_add(1, Ordering::SeqCst);
                Err(AppError::Transport("mock transfer stream stop".to_owned()))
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
async fn recursive_dir_upload_aborts_on_create_dir_failure_and_allows_verified_existing_dir() {
    let tmp = TempDir::new().expect("temp dir");
    let local_folder = tmp.path().join("project_docs");
    std::fs::create_dir_all(&local_folder).expect("mkdir local_folder");
    std::fs::write(local_folder.join("a.txt"), b"alpha").expect("write a.txt");
    std::fs::write(local_folder.join("b.txt"), b"beta").expect("write b.txt");
    let ep = EndpointIdentity::parse("wave4_dir_upload_peer_0123456789abcdef").expect("ep");

    let mgr_denied = TransferManager::new(Arc::new(FileTransferService::new()));
    let transport_denied = Arc::new(MockUploadDirTransport {
        endpoint_id: ep.clone(),
        create_dir_reply: FileBrowserFrame::OpResult {
            ok: false,
            path: "/remote/project_docs".to_owned(),
            error: Some("Permission denied: creating directory is forbidden".to_owned()),
        },
        list_dir_reply: FileBrowserFrame::DirListing {
            path: "/remote/project_docs".to_owned(),
            parent: Some("/remote".to_owned()),
            entries: Vec::new(),
            error: Some("Does not exist".to_owned()),
        },
        file_transfer_opens: AtomicUsize::new(0),
    });
    let res = mgr_denied
        .upload_directory_recursive(
            Arc::clone(&transport_denied) as Arc<dyn PeerTransport>,
            None,
            ep.as_str().to_owned(),
            local_folder.clone(),
            "/remote".to_owned(),
        )
        .await;
    assert!(
        res.is_err(),
        "CreateDir permission denial must propagate error"
    );
    assert_eq!(
        transport_denied.file_transfer_opens.load(Ordering::SeqCst),
        0,
        "must not continue uploading files and silently overwrite when CreateDir fails"
    );
    let items = mgr_denied.list_progress_items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].task.state, TransferState::Failed);

    let mgr_collision = TransferManager::new(Arc::new(FileTransferService::new()));
    let transport_collision = Arc::new(MockUploadDirTransport {
        endpoint_id: ep.clone(),
        create_dir_reply: FileBrowserFrame::OpResult {
            ok: false,
            path: "/remote/project_docs".to_owned(),
            error: Some("Failed to create folder: File exists (os error 17)".to_owned()),
        },
        list_dir_reply: FileBrowserFrame::DirListing {
            path: "/remote/project_docs".to_owned(),
            parent: Some("/remote".to_owned()),
            entries: Vec::new(),
            error: Some("Target is not a directory".to_owned()),
        },
        file_transfer_opens: AtomicUsize::new(0),
    });
    let res_collision = mgr_collision
        .upload_directory_recursive(
            Arc::clone(&transport_collision) as Arc<dyn PeerTransport>,
            None,
            ep.as_str().to_owned(),
            local_folder.clone(),
            "/remote".to_owned(),
        )
        .await;
    assert!(
        res_collision.is_err(),
        "must abort upload when colliding with an existing regular file of the same name"
    );
    assert_eq!(
        transport_collision
            .file_transfer_opens
            .load(Ordering::SeqCst),
        0
    );

    let mgr_existing = TransferManager::new(Arc::new(FileTransferService::new()));
    let transport_existing = Arc::new(MockUploadDirTransport {
        endpoint_id: ep.clone(),
        create_dir_reply: FileBrowserFrame::OpResult {
            ok: false,
            path: "/remote/project_docs".to_owned(),
            error: Some(
                "Failed to create folder: Cannot create a file when that file already exists. (os error 183)".to_owned(),
            ),
        },
        list_dir_reply: FileBrowserFrame::DirListing {
            path: "/remote/project_docs".to_owned(),
            parent: Some("/remote".to_owned()),
            entries: Vec::new(),
            error: None,
        },
        file_transfer_opens: AtomicUsize::new(0),
    });
    let res_existing = mgr_existing
        .upload_directory_recursive(
            Arc::clone(&transport_existing) as Arc<dyn PeerTransport>,
            None,
            ep.as_str().to_owned(),
            local_folder,
            "/remote".to_owned(),
        )
        .await;
    assert!(
        res_existing.is_ok(),
        "should continue uploading when remote directory already exists and is readable"
    );
    assert_eq!(
        transport_existing
            .file_transfer_opens
            .load(Ordering::SeqCst),
        2,
        "after verifying existing directory, should initiate uploads for both files inside it"
    );
}
