//! @author kongweiguang

use super::*;

#[tokio::test]
async fn file_browser_explicit_upload_resume_and_download_e2e() -> TestResult {
    let tmp = TempDirGuard::new("files")?;
    let layout = DataDirLayout::from_root(tmp.path().join("host-data"))?;
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::create_dir_all(workspace.join("zeta_dir"))?;
    fs::create_dir_all(workspace.join("alpha_dir"))?;
    fs::write(workspace.join("b_file.txt"), b"hello-b")?;
    fs::write(workspace.join("a_file.txt"), b"hello-a-1234")?;

    let power = Arc::new(SlowMockPowerControl::new(Duration::from_millis(10)));
    let input_counter = Arc::new(AtomicUsize::new(0));
    let (host, viewer_ep, transport) =
        start_host_and_connect_viewer(layout.clone(), power, input_counter, true).await?;

    let fb_stream = transport
        .open_bulk_stream(BulkChannelKind::FileBrowser)
        .await?;
    fb_stream
        .send_frame(&BulkFrame::FileBrowser(FileBrowserFrame::ListRoots))
        .await?;
    match fb_stream.recv_frame().await? {
        Some(BulkFrame::FileBrowser(FileBrowserFrame::DirListing {
            path,
            parent,
            entries,
            error,
        })) => {
            assert!(path.is_empty());
            assert_eq!(parent, None);
            assert_eq!(error, None);
            assert!(
                entries.iter().any(|e| e.kind == RemoteFsEntryKind::Drive),
                "ListRoots must return at least one drive or root directory"
            );
        }
        other => return Err(format!("ListRoots returned unexpected frame: {other:?}").into()),
    }

    fb_stream
        .send_frame(&BulkFrame::FileBrowser(FileBrowserFrame::CreateDir {
            parent_path: workspace.to_string_lossy().into_owned(),
            name: "mid_created".to_owned(),
        }))
        .await?;
    match fb_stream.recv_frame().await? {
        Some(BulkFrame::FileBrowser(FileBrowserFrame::OpResult { ok, error, .. })) => {
            assert!(ok, "valid directory creation should succeed: {error:?}");
            assert!(workspace.join("mid_created").is_dir());
        }
        other => {
            return Err(
                format!("valid CreateDir request returned unexpected frame: {other:?}").into(),
            );
        }
    }

    for bad_name in ["../escape", "sub/dir", "CON", "", ".."] {
        fb_stream
            .send_frame(&BulkFrame::FileBrowser(FileBrowserFrame::CreateDir {
                parent_path: workspace.to_string_lossy().into_owned(),
                name: bad_name.to_owned(),
            }))
            .await?;
        match fb_stream.recv_frame().await? {
            Some(BulkFrame::FileBrowser(FileBrowserFrame::OpResult { ok, error, .. })) => {
                assert!(!ok, "invalid directory name {bad_name:?} must be rejected");
                assert!(error.is_some());
            }
            other => {
                return Err(
                    format!("invalid CreateDir name returned unexpected frame: {other:?}").into(),
                );
            }
        }
    }

    for traversal in [
        "..".to_owned(),
        "../escape".to_owned(),
        format!("{}/../escape", workspace.to_string_lossy()),
    ] {
        fb_stream
            .send_frame(&BulkFrame::FileBrowser(FileBrowserFrame::ListDir {
                path: traversal.clone(),
            }))
            .await?;
        match fb_stream.recv_frame().await? {
            Some(BulkFrame::FileBrowser(FileBrowserFrame::DirListing {
                entries,
                parent,
                error,
                ..
            })) => {
                assert!(
                    entries.is_empty(),
                    "ListDir with `..` traversal path {traversal:?} must not return entries"
                );
                assert_eq!(parent, None);
                assert!(
                    error.is_some(),
                    "ListDir with `..` traversal path {traversal:?} must return an explicit error"
                );
            }
            other => {
                return Err(
                    format!("ListDir path traversal returned unexpected frame: {other:?}").into(),
                );
            }
        }
    }

    fb_stream
        .send_frame(&BulkFrame::FileBrowser(FileBrowserFrame::ListDir {
            path: workspace.to_string_lossy().into_owned(),
        }))
        .await?;
    match fb_stream.recv_frame().await? {
        Some(BulkFrame::FileBrowser(FileBrowserFrame::DirListing {
            entries,
            parent,
            error,
            ..
        })) => {
            assert_eq!(error, None);
            assert_eq!(parent, Some(tmp.path().to_string_lossy().into_owned()));
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(
                names,
                vec![
                    "alpha_dir",
                    "mid_created",
                    "zeta_dir",
                    "a_file.txt",
                    "b_file.txt"
                ]
            );
            assert_eq!(entries[3].kind, RemoteFsEntryKind::File);
            assert_eq!(entries[3].size_bytes, 12);
        }
        other => return Err(format!("ListDir returned unexpected frame: {other:?}").into()),
    }
    let _ = fb_stream.close().await;

    #[cfg(windows)]
    let root_path = "C:\\";
    #[cfg(not(windows))]
    let root_path = "/";
    if let FileBrowserFrame::DirListing { parent, .. } = list_directory_blocking(root_path) {
        assert_eq!(parent, Some(String::new()));
    }

    let explicit_dir = tmp.path().join("explicit-target");
    fs::create_dir_all(&explicit_dir)?;
    let upload_data: Vec<u8> = (0..150_000usize)
        .map(|i| ((i.wrapping_mul(29) ^ 0x5A) & 0xFF) as u8)
        .collect();
    let upload_hash = compute_blake3(&upload_data);
    let upload_id = TransferId::new();

    let up_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    up_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Offer {
            transfer_id: upload_id,
            file_name: "placed-here.bin".to_owned(),
            remote_path: explicit_dir.to_string_lossy().into_owned(),
            total_bytes: upload_data.len() as u64,
            chunk_size: 65_536,
            blake3_hash: upload_hash,
        }))
        .await?;
    assert_eq!(
        up_stream.recv_frame().await?,
        Some(BulkFrame::FileTransfer(FileTransferFrame::Accept {
            transfer_id: upload_id,
            resume_offset: 0,
        }))
    );
    for (idx, chunk) in upload_data.chunks(65_536).enumerate() {
        up_stream
            .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Chunk {
                transfer_id: upload_id,
                offset: (idx * 65_536) as u64,
                data: chunk.to_vec(),
            }))
            .await?;
    }
    up_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Complete {
            transfer_id: upload_id,
            blake3_hash: upload_hash,
        }))
        .await?;
    assert_eq!(
        up_stream.recv_frame().await?,
        Some(BulkFrame::FileTransfer(FileTransferFrame::Ack {
            transfer_id: upload_id,
            next_offset: upload_data.len() as u64,
        }))
    );
    let _ = up_stream.close().await;

    assert_eq!(fs::read(explicit_dir.join("placed-here.bin"))?, upload_data);
    assert!(
        !layout
            .root()
            .join("downloads")
            .join("placed-here.bin")
            .exists()
    );

    let resume_id = TransferId::new();
    let part_file = explicit_dir.join(format!(".{}.ghostdesk.part", resume_id.0));
    fs::write(&part_file, &upload_data[..65_536])?;

    let resume_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    resume_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Offer {
            transfer_id: resume_id,
            file_name: "resumed.bin".to_owned(),
            remote_path: explicit_dir.to_string_lossy().into_owned(),
            total_bytes: upload_data.len() as u64,
            chunk_size: 65_536,
            blake3_hash: upload_hash,
        }))
        .await?;
    assert_eq!(
        resume_stream.recv_frame().await?,
        Some(BulkFrame::FileTransfer(FileTransferFrame::Accept {
            transfer_id: resume_id,
            resume_offset: 65_536,
        }))
    );
    let mut offset = 65_536usize;
    while offset < upload_data.len() {
        let end = (offset + 65_536).min(upload_data.len());
        resume_stream
            .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Chunk {
                transfer_id: resume_id,
                offset: offset as u64,
                data: upload_data[offset..end].to_vec(),
            }))
            .await?;
        offset = end;
    }
    resume_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Complete {
            transfer_id: resume_id,
            blake3_hash: upload_hash,
        }))
        .await?;
    assert_eq!(
        resume_stream.recv_frame().await?,
        Some(BulkFrame::FileTransfer(FileTransferFrame::Ack {
            transfer_id: resume_id,
            next_offset: upload_data.len() as u64,
        }))
    );
    let _ = resume_stream.close().await;
    assert_eq!(fs::read(explicit_dir.join("resumed.bin"))?, upload_data);
    assert!(!part_file.exists());

    let source_path = workspace.join("download-source.bin");
    let source_bytes: Vec<u8> = (0..200_000usize)
        .map(|i| ((i.wrapping_mul(73) + 17) & 0xFF) as u8)
        .collect();
    fs::write(&source_path, &source_bytes)?;
    let expected_dl_hash = compute_blake3(&source_bytes);
    let dl_id = TransferId::new();

    let dl_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    dl_stream
        .send_frame(&BulkFrame::FileTransfer(
            FileTransferFrame::DownloadRequest {
                transfer_id: dl_id,
                remote_path: source_path.to_string_lossy().into_owned(),
                resume_offset: 0,
            },
        ))
        .await?;

    match dl_stream.recv_frame().await? {
        Some(BulkFrame::FileTransfer(FileTransferFrame::Offer {
            transfer_id,
            file_name,
            total_bytes,
            chunk_size,
            blake3_hash,
            ..
        })) => {
            assert_eq!(transfer_id, dl_id);
            assert_eq!(file_name, "download-source.bin");
            assert_eq!(total_bytes, source_bytes.len() as u64);
            assert_eq!(chunk_size, 65_536);
            assert_eq!(blake3_hash, [0u8; 32]);
        }
        other => {
            return Err(
                format!("DownloadRequest did not receive expected Offer: {other:?}").into(),
            );
        }
    }

    dl_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Accept {
            transfer_id: dl_id,
            resume_offset: 0,
        }))
        .await?;

    let mut downloaded = Vec::with_capacity(source_bytes.len());
    loop {
        match dl_stream.recv_frame().await? {
            Some(BulkFrame::FileTransfer(FileTransferFrame::Chunk {
                transfer_id,
                offset,
                data,
            })) => {
                assert_eq!(transfer_id, dl_id);
                assert_eq!(offset, downloaded.len() as u64);
                downloaded.extend_from_slice(&data);
            }
            Some(BulkFrame::FileTransfer(FileTransferFrame::Complete {
                transfer_id,
                blake3_hash,
            })) => {
                assert_eq!(transfer_id, dl_id);
                assert_eq!(blake3_hash, expected_dl_hash);
                break;
            }
            other => {
                return Err(format!("download stream received unexpected frame: {other:?}").into());
            }
        }
    }
    assert_eq!(downloaded, source_bytes);
    assert_eq!(compute_blake3(&downloaded), expected_dl_hash);

    dl_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Ack {
            transfer_id: dl_id,
            next_offset: downloaded.len() as u64,
        }))
        .await?;
    let _ = dl_stream.close().await;

    let bad_dl_stream = transport
        .open_bulk_stream(BulkChannelKind::FileTransfer)
        .await?;
    bad_dl_stream
        .send_frame(&BulkFrame::FileTransfer(
            FileTransferFrame::DownloadRequest {
                transfer_id: TransferId::new(),
                remote_path: workspace.to_string_lossy().into_owned(),
                resume_offset: 0,
            },
        ))
        .await?;
    assert!(matches!(
        bad_dl_stream.recv_frame().await?,
        Some(BulkFrame::FileTransfer(FileTransferFrame::Reject { .. }))
    ));
    let _ = bad_dl_stream.close().await;

    let _ = transport
        .close("done", Instant::now() + Duration::from_secs(2))
        .await;
    let _ = viewer_ep
        .shutdown(Instant::now() + Duration::from_secs(2))
        .await;
    host.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await?;
    Ok(())
}
