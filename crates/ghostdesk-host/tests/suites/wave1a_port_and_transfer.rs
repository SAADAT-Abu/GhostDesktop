//! @author kongweiguang

use super::*;
use ghostdesk_application::ports::transport::BulkStream;

async fn stage<Output, Failure: std::fmt::Display>(
    name: &str,
    operation: impl Future<Output = Result<Output, Failure>>,
) -> Result<Output, String> {
    tokio::time::timeout(Duration::from_secs(15), operation)
        .await
        .map_err(|_| format!("{name} timed out (15s)"))?
        .map_err(|err| format!("{name} failed: {err}"))
}

#[tokio::test]
async fn headless_host_real_tcp_port_forward_and_streaming_file_transfer() -> TestResult {
    let tmp = TempDirGuard::new("bulk")?;
    let layout = DataDirLayout::from_root(tmp.path().to_path_buf())?;
    let downloads = layout.root().join("downloads");
    fs::create_dir_all(&downloads)?;
    let master_key = Arc::new(MemoryMasterKeyProvider::with_key([0x22u8; 32]));
    let vdisp = Arc::new(MockVirtualDisplay::default());
    let injector_log = Arc::new(Mutex::new(Vec::new()));
    let sys_adapter =
        SystemControlAdapter::with_backend(Arc::new(ConfigurableSystemControlBackend::new(false)));

    let host = stage(
        "start loopback host",
        HeadlessHostRuntime::start(
            &tokio::runtime::Handle::current(),
            build_test_host_config(
                layout,
                master_key,
                vdisp,
                sys_adapter,
                injector_log,
                None,
                None,
            ),
        ),
    )
    .await?;
    let mut endpoint = None;
    let mut active = None;
    let result: TestResult = async {
        let viewer = Arc::new(
            stage(
                "bind loopback viewer",
                IrohTransportEndpoint::bind(EndpointConfig::loopback()),
            )
            .await?,
        );
        endpoint = Some(Arc::clone(&viewer));
        let (transport, granted) = connect_tools(&host, viewer).await?;
        active = Some(Arc::clone(&transport));
        tokio::spawn(async move {
            assert_eq!(
                granted,
                AccessMode::FullControl,
                "tools session access mode"
            );
            check_port_forward(&*transport).await?;
            stage(
                "300 KB chunked upload and disk persistence",
                check_upload(&*transport, &downloads),
            )
            .await?;
            stage(
                "tampered digest rejection",
                check_corruption(&*transport, &downloads),
            )
            .await?;
            stage(
                "path-traversal filename rejection",
                check_escape(&*transport),
            )
            .await
        })
        .await??;
        Ok(())
    }
    .await;

    let mut failures = Vec::new();
    if let Err(err) = result {
        failures.push(err.to_string());
    }
    if let Some(transport) = active
        && let Err(err) = stage(
            "close tools connection",
            transport.close("done", Instant::now() + Duration::from_secs(2)),
        )
        .await
    {
        failures.push(err);
    }
    if let Some(viewer) = endpoint
        && let Err(err) = stage(
            "shutdown viewer",
            viewer.shutdown(Instant::now() + Duration::from_secs(2)),
        )
        .await
    {
        failures.push(err);
    }
    if let Err(err) = stage(
        "shutdown host",
        host.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))),
    )
    .await
    {
        failures.push(err);
    }
    if !failures.is_empty() {
        return Err(failures.join("; ").into());
    }
    Ok(())
}

async fn connect_tools(
    host: &HeadlessHostRuntime,
    viewer: Arc<IrohTransportEndpoint>,
) -> Result<(Arc<dyn PeerTransport>, AccessMode), Box<dyn Error>> {
    let mut profile = StreamProfile::balanced();
    profile.audio_enabled = false;
    profile.clipboard_sync = false;
    let mut caps = CodecCapabilities::baseline();
    caps.supported_codecs.clear();

    let viewer_orch = ViewerSessionOrchestrator::new(
        viewer,
        host.local_endpoint_id(),
        None,
        AccessMode::FullControl,
        profile.clone(),
    )?;
    let session = stage(
        "temporary PIN tools session handshake",
        viewer_orch.connect(
            ViewerConnectRequest {
                target: host.endpoint().local_peer_address()?,
                device_id: None,
                access_mode: AccessMode::FullControl,
                profile,
                auth_method: AuthMethod::TemporaryPin,
                credential: host.initial_pin().as_bytes().to_vec(),
                capabilities: caps,
                client_name: "Bulk-Viewer".to_owned(),
                client_os: DeviceOs::Windows,
            },
            ShutdownDeadline::from_timeout(Duration::from_secs(10)),
        ),
    )
    .await?;
    let transport = viewer_orch
        .active_transport()
        .ok_or("active transport handle must be present after connecting")?;

    Ok((transport, session.access_mode))
}

async fn check_port_forward(transport: &dyn PeerTransport) -> Result<(), String> {
    let listener = stage("listen on TCP loopback", TcpListener::bind("127.0.0.1:0")).await?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("read loopback port: {err}"))?
        .port();
    let echo = async {
        let (mut socket, _) = listener.accept().await?;
        let mut buffer = [0u8; 4096];
        loop {
            let count = socket.read(&mut buffer).await?;
            if count == 0 {
                return Ok::<(), std::io::Error>(());
            }
            socket.write_all(&buffer[..count]).await?;
        }
    };
    let tunnel = check_tunnel(transport, port);
    tokio::pin!(echo, tunnel);
    tokio::select! {
        result = &mut tunnel => {
            result?;
            stage("wait for TCP echo EOF", echo).await
        }
        result = &mut echo => {
            result.map_err(|err| format!("TCP echo server failed: {err}"))?;
            tunnel.await
        }
    }
}

async fn check_tunnel(transport: &dyn PeerTransport, echo_port: u16) -> Result<(), String> {
    let pf_stream = stage(
        "open port-forward stream",
        transport.open_bulk_stream(BulkChannelKind::PortForward),
    )
    .await?;
    let stream_id = 42u64;
    stage(
        "send TCP Open",
        pf_stream.send_frame(&BulkFrame::PortForward(PortForwardFrame::Open {
            stream_id,
            rule_id: Uuid::new_v4(),
            protocol: PortProtocol::Tcp,
            target_host: "127.0.0.1".to_owned(),
            target_port: echo_port,
        })),
    )
    .await?;
    let ack = stage("receive TCP OpenAck", pf_stream.recv_frame()).await?;
    assert_eq!(
        ack,
        Some(BulkFrame::PortForward(PortForwardFrame::OpenAck {
            stream_id,
            accepted: true,
            reason: None,
        }))
    );

    stage(
        "TCP short message loopback",
        check_echo(&*pf_stream, stream_id, b"ghostdesk-real-tcp-tunnel-ping-1"),
    )
    .await?;
    stage(
        "TCP 20000-byte loopback",
        check_echo(&*pf_stream, stream_id, &[0xAB; 20_000]),
    )
    .await?;
    stage(
        "send TCP Close",
        pf_stream.send_frame(&BulkFrame::PortForward(PortForwardFrame::Close {
            stream_id,
            reason: Some("done".to_owned()),
        })),
    )
    .await?;
    stage("close port-forward stream", pf_stream.close()).await
}

async fn check_echo(
    stream: &dyn BulkStream,
    stream_id: u64,
    expected: &[u8],
) -> Result<(), AppError> {
    stream
        .send_frame(&BulkFrame::PortForward(PortForwardFrame::Data {
            stream_id,
            payload: expected.to_vec(),
        }))
        .await?;
    let mut received = Vec::with_capacity(expected.len());
    while received.len() < expected.len() {
        match stream.recv_frame().await? {
            Some(BulkFrame::PortForward(PortForwardFrame::Data {
                stream_id: id,
                payload,
            })) if id == stream_id && !payload.is_empty() => {
                received.extend_from_slice(&payload);
            }
            other => {
                return Err(AppError::Transport(format!(
                    "port-forward loopback received unexpected frame: {other:?}"
                )));
            }
        }
    }
    assert_eq!(received, expected, "TCP loopback {} bytes", expected.len());
    Ok(())
}

async fn check_upload(transport: &dyn PeerTransport, downloads: &Path) -> Result<(), AppError> {
    let payload: Vec<u8> = (0..300_000usize)
        .map(|i| ((i.wrapping_mul(37) + 11) & 0xFF) as u8)
        .collect();
    let ft_svc = FileTransferService::new();
    let ft_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    let completed = ft_svc
        .send_bytes(
            &*ft_stream,
            "streaming-300k.bin".to_owned(),
            "local.bin".to_owned(),
            "streaming-300k.bin".to_owned(),
            &payload,
            Some(64 * 1024),
        )
        .await?;
    assert_eq!(
        completed.transferred_bytes,
        payload.len() as u64,
        "uploaded byte count"
    );
    ft_stream.close().await?;

    let saved_path = downloads.join("streaming-300k.bin");
    let saved_bytes = tokio::fs::read(&saved_path)
        .await
        .map_err(|err| AppError::Storage(err.to_string()))?;
    assert_eq!(
        saved_bytes, payload,
        "persisted file content in downloads directory"
    );
    Ok(())
}

async fn check_corruption(transport: &dyn PeerTransport, downloads: &Path) -> Result<(), AppError> {
    let bad_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    let bad_id = ghostdesk_domain::TransferId::new();
    let bad_data = b"corrupted-payload".to_vec();
    let wrong_hash = [0xEEu8; 32];
    bad_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Offer {
            transfer_id: bad_id,
            file_name: "corrupted.bin".to_owned(),
            remote_path: "corrupted.bin".to_owned(),
            total_bytes: bad_data.len() as u64,
            chunk_size: 64 * 1024,
            blake3_hash: wrong_hash,
        }))
        .await?;
    let acceptance = bad_stream.recv_frame().await?;
    assert!(
        matches!(
            acceptance,
            Some(BulkFrame::FileTransfer(FileTransferFrame::Accept { transfer_id, .. })) if transfer_id == bad_id
        ),
        "tampered-digest case should initially accept the upload: {acceptance:?}"
    );
    bad_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Chunk {
            transfer_id: bad_id,
            offset: 0,
            data: bad_data,
        }))
        .await?;
    bad_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Complete {
            transfer_id: bad_id,
            blake3_hash: wrong_hash,
        }))
        .await?;
    let rejection = bad_stream.recv_frame().await?;
    assert!(
        matches!(
            rejection,
            Some(BulkFrame::FileTransfer(FileTransferFrame::Reject { transfer_id, .. })) if transfer_id == bad_id
        ),
        "wrong digest should be rejected after upload completion: {rejection:?}"
    );
    assert_eq!(
        bad_stream.recv_frame().await?,
        None,
        "server should clean up temp file and close stream after rejection"
    );
    assert!(!downloads.join("corrupted.bin").exists());
    bad_stream.close().await
}

async fn check_escape(transport: &dyn PeerTransport) -> Result<(), AppError> {
    let escape_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    let esc_id = ghostdesk_domain::TransferId::new();
    escape_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Offer {
            transfer_id: esc_id,
            file_name: "../evil.txt".to_owned(),
            remote_path: "../evil.txt".to_owned(),
            total_bytes: 4,
            chunk_size: 64 * 1024,
            blake3_hash: compute_blake3(b"evil"),
        }))
        .await?;
    let rejection = escape_stream.recv_frame().await?;
    assert!(
        matches!(
            rejection,
            Some(BulkFrame::FileTransfer(FileTransferFrame::Reject { transfer_id, .. })) if transfer_id == esc_id
        ),
        "path-traversal filename should be rejected before accept: {rejection:?}"
    );
    escape_stream.close().await
}
