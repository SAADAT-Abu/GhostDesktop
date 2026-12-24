//! Wave 4 application-layer regression tests for two-way virtual file directory tree enumeration
//! (symlink escape prevention + 1.5s budget + path sanitization) and 8 MiB window stream
//! cancellation.
//!
//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, BulkFrame, FileTransferService,
    ports::transport::BulkStream,
    tools::{
        MAX_VIRTUAL_CLIP_SHELF_SLOTS, StreamRangeServeParams, VIRTUAL_STREAM_WINDOW_BYTES,
        VirtualClipboardShelf, VirtualStreamOpener, WindowedVirtualStreamReader,
        enumerate_virtual_clipboard_tree_until, sanitize_virtual_relative_path,
        serve_virtual_stream_range,
    },
};
use ghostdesk_domain::TransferId;
use ghostdesk_protocol::{
    ControlMessage, FEAT_BIDIR_VIRTUAL_FILE_TREE, FEAT_REMOTE_FILE_OFFER, FileTransferFrame,
    PeerCapabilitiesExtInfo,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use uuid::Uuid;

/// Temporary test directory guard with zero external dependencies, cleaned up recursively on drop.
struct ScopedTempDir(PathBuf);

impl ScopedTempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ghostdesk-vclip-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create scoped temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScopedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Capacity-limited backpressure `BulkStream` simulation (send queue capacity of only 1 frame per
/// direction),
/// used to precisely reproduce the concurrent case "the receiver sends `Cancel` while the sender is
/// blocked writing a `Chunk` into a full socket/flow control window".
struct BackpressuredBulkStream {
    tx: mpsc::Sender<BulkFrame>,
    rx: AsyncMutex<mpsc::Receiver<BulkFrame>>,
}

impl BackpressuredBulkStream {
    fn pair(capacity: usize) -> (Arc<Self>, Arc<Self>) {
        let (a_tx, b_rx) = mpsc::channel(capacity);
        let (b_tx, a_rx) = mpsc::channel(capacity);
        (
            Arc::new(Self {
                tx: a_tx,
                rx: AsyncMutex::new(a_rx),
            }),
            Arc::new(Self {
                tx: b_tx,
                rx: AsyncMutex::new(b_rx),
            }),
        )
    }
}

#[async_trait::async_trait]
impl BulkStream for BackpressuredBulkStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.tx
            .send(frame.clone())
            .await
            .map_err(|_| AppError::Transport("backpressured stream peer dropped".to_owned()))
    }

    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        let mut guard = self.rx.lock().await;
        Ok(guard.recv().await)
    }

    async fn close(&self) -> Result<(), AppError> {
        Ok(())
    }
}

#[test]
fn sanitize_virtual_relative_path_rejects_traversal_drives_and_windows_reserved_devices() {
    for bad in [
        "",
        ".",
        "..",
        "...",
        "../secret.txt",
        "dir/../escape.bin",
        "dir/./file.txt",
        "/etc/passwd",
        "\\Windows\\System32",
        "C:\\Windows\\notepad.exe",
        "D:/secret.key",
        "file.txt:Zone.Identifier",
        "dir//double.txt",
        "CON",
        "con.txt",
        "sub/PRN.log",
        "sub/NUL.tar.gz",
        "COM1",
        "dir/lpt9.dat",
        "bad?name.txt",
        "bad*name.txt",
        "bad\0name.txt",
    ] {
        assert!(
            matches!(
                sanitize_virtual_relative_path(bad),
                Err(AppError::PermissionDenied(_))
            ),
            "must strictly reject invalid or dangerous path: {bad:?}"
        );
    }

    assert_eq!(
        sanitize_virtual_relative_path("project\\src\\main.rs").expect("valid win sep"),
        "project/src/main.rs"
    );
    assert_eq!(
        sanitize_virtual_relative_path("café_docs/résumé (1).pdf").expect("valid unicode"),
        "café_docs/résumé (1).pdf"
    );
    // The leading segment "COMPUTER" is not the reserved device name COM1..9 and must be allowed
    assert_eq!(
        sanitize_virtual_relative_path("COMPUTER/config.toml").expect("valid prefix"),
        "COMPUTER/config.toml"
    );
}

#[test]
fn tree_enumerator_preserves_empty_dirs_skips_symlinks_enforces_budget_and_shelf_auth() {
    let tmp = ScopedTempDir::new("tree");
    let project = tmp.path().join("project");
    fs::create_dir_all(project.join("empty_sub")).expect("empty_sub");
    fs::create_dir_all(project.join("src")).expect("src");
    fs::write(project.join("src/lib.rs"), b"pub fn ok() {}").expect("lib.rs");
    let top_doc = tmp.path().join("notes.txt");
    fs::write(&top_doc, b"hello-bidir").expect("notes.txt");

    // Builds an out-of-bounds directory junction/symlink pointing outside the directory, verifying
    // recursive traversal strictly skips reparse points
    let outside = ScopedTempDir::new("outside");
    fs::write(outside.path().join(" leaked.key"), b"TOP_SECRET").expect("outside secret");
    let link_created = create_dir_link_or_junction(outside.path(), &project.join("escape_link"));

    let shelf = VirtualClipboardShelf::new();
    let snap = shelf.offer_paths(&[project.clone(), top_doc.clone()]);

    assert!(!snap.budget_exhausted);
    assert_eq!(snap.top_items.len(), 2);
    assert_eq!(snap.total_file_count, Some(2));
    assert_eq!(snap.total_bytes, Some(14 + 11));
    if link_created {
        assert!(
            snap.skipped_symlinks >= 1,
            "must skip symlinks/reparse points inside directories"
        );
    }

    let rels: Vec<(&str, bool)> = snap
        .entries
        .iter()
        .map(|e| (e.relative_path.as_str(), e.is_dir))
        .collect();
    assert_eq!(
        rels,
        vec![
            ("project", true),
            ("project/empty_sub", true),
            ("project/src", true),
            ("project/src/lib.rs", false),
            ("notes.txt", false),
        ]
    );

    // Verifies the control messages negotiated and exported for new and old peers
    let modern_msg = snap
        .to_control_message_for_peer(
            &PeerCapabilitiesExtInfo {
                feature_bits: FEAT_BIDIR_VIRTUAL_FILE_TREE | FEAT_REMOTE_FILE_OFFER,
                ..Default::default()
            },
            false,
        )
        .expect("modern offer");
    assert!(matches!(
        modern_msg,
        ControlMessage::ClipboardVirtualFilesOffer { .. }
    ));

    let legacy_msg = snap
        .to_control_message_for_peer(
            &PeerCapabilitiesExtInfo {
                feature_bits: FEAT_REMOTE_FILE_OFFER,
                ..Default::default()
            },
            true,
        )
        .expect("legacy downgrade");
    match legacy_msg {
        ControlMessage::RemoteFilesOffered { files, .. } => {
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].file_name, "notes.txt");
        }
        other => panic!("unexpected downgraded message: {other:?}"),
    }

    // Shelf authorization: offered files may be opened, while unoffered sensitive host files are
    // strictly refused
    assert!(
        shelf
            .authorize_stream_source(&top_doc.to_string_lossy())
            .is_ok()
    );
    let unoffered = outside.path().join(" leaked.key");
    assert!(matches!(
        shelf.authorize_stream_source(&unoffered.to_string_lossy()),
        Err(AppError::PermissionDenied(_))
    ));

    // After rotating more than MAX_VIRTUAL_CLIP_SHELF_SLOTS (4) times, the oldest batch is evicted
    // and invalidated automatically
    for _ in 0..MAX_VIRTUAL_CLIP_SHELF_SLOTS {
        shelf.offer_paths(std::slice::from_ref(&project));
    }
    assert!(
        shelf
            .authorize_stream_source(&top_doc.to_string_lossy())
            .is_err()
    );

    // Simulates the 1.5s time budget running out: the top-level summary is kept fully, and the
    // total count is honestly set to None without blocking the caller
    let mut step = 0usize;
    let partial = enumerate_virtual_clipboard_tree_until(99, &[project, top_doc], || {
        step += 1;
        step > 2
    });
    assert!(partial.budget_exhausted);
    assert_eq!(partial.top_items.len(), 2);
    assert_eq!(partial.total_file_count, None);
    assert_eq!(partial.total_bytes, None);
}

#[tokio::test]
async fn windowed_8mib_stream_reads_across_three_windows_with_per_window_blake3() {
    let tmp = ScopedTempDir::new("stream8m");
    let big_path = tmp.path().join("large_17mib.bin");
    // 17 MiB + 321 bytes -> spans three sliding windows of 8 MiB + 8 MiB + ~1 MiB
    let total_len = (VIRTUAL_STREAM_WINDOW_BYTES as usize) * 2 + (1024 * 1024) + 321;
    let expected: Vec<u8> = (0..total_len)
        .map(|i| ((i.wrapping_mul(17) ^ (i >> 9)) & 0xFF) as u8)
        .collect();
    fs::write(&big_path, &expected).expect("write 17 MiB file");

    let shelf = Arc::new(VirtualClipboardShelf::new());
    shelf.offer_paths(std::slice::from_ref(&big_path));
    let svc = Arc::new(FileTransferService::new());
    let window_opens = Arc::new(AtomicUsize::new(0));

    let shelf_for_opener = Arc::clone(&shelf);
    let svc_for_opener = Arc::clone(&svc);
    let opens_counter = Arc::clone(&window_opens);
    let opener: VirtualStreamOpener = Arc::new(move || {
        let shelf = Arc::clone(&shelf_for_opener);
        let svc = Arc::clone(&svc_for_opener);
        let opens = Arc::clone(&opens_counter);
        Box::pin(async move {
            opens.fetch_add(1, Ordering::AcqRel);
            let (client_half, server_half) = BackpressuredBulkStream::pair(256);
            tokio::spawn(async move {
                if let Ok(Some(BulkFrame::FileTransfer(FileTransferFrame::StreamRangeRequest {
                    transfer_id,
                    remote_path,
                    offset,
                    max_bytes,
                }))) = server_half.recv_frame().await
                {
                    assert!(
                        max_bytes <= VIRTUAL_STREAM_WINDOW_BYTES,
                        "single window request must not exceed 8 MiB"
                    );
                    let _ = svc
                        .serve_shelf_stream_range_request(
                            &shelf,
                            server_half.as_ref(),
                            transfer_id,
                            remote_path,
                            (offset, max_bytes),
                            None,
                        )
                        .await;
                }
            });
            let stream: Arc<dyn BulkStream> = client_half;
            Ok(stream)
        })
    });

    let (mut reader, _cancel) = WindowedVirtualStreamReader::new(
        opener,
        big_path.to_string_lossy().into_owned(),
        expected.len() as u64,
        VIRTUAL_STREAM_WINDOW_BYTES,
        Some(tokio::runtime::Handle::current()),
    );

    let mut received = Vec::with_capacity(expected.len());
    loop {
        let chunk = reader.read_chunk(128 * 1024).await.expect("read chunk");
        if chunk.is_empty() {
            break;
        }
        received.extend_from_slice(&chunk);
    }

    assert_eq!(window_opens.load(Ordering::Acquire), 3);
    assert_eq!(received.len(), expected.len());
    assert_eq!(received, expected);
}

#[tokio::test]
async fn blocked_sender_aborts_and_closes_file_handle_immediately_on_cancel_frame() {
    let tmp = ScopedTempDir::new("cancel0ms");
    let src_path = tmp.path().join("locked_during_send.bin");
    fs::write(&src_path, vec![0x5A_u8; 4 * 1024 * 1024]).expect("write 4 MiB");

    // Backpressure stream with capacity 1: after sending the Offer and the 1st Chunk, the sender
    // blocks inside send_frame waiting for the flow control window
    let (client_stream, server_stream) = BackpressuredBulkStream::pair(1);
    let src_for_server = src_path.clone();
    let tid = TransferId::new();

    let server_task = tokio::spawn(async move {
        serve_virtual_stream_range(
            server_stream.as_ref(),
            StreamRangeServeParams {
                transfer_id: tid,
                authorized_local_path: &src_for_server,
                remote_path_label: src_for_server.to_string_lossy().into_owned(),
                offset: 0,
                max_bytes: VIRTUAL_STREAM_WINDOW_BYTES,
            },
            None,
        )
        .await
    });

    // The receiver only takes the first Offer frame and deliberately consumes no further Chunks, so
    // the sender blocks in send_frame(Chunk)
    let first = client_stream
        .recv_frame()
        .await
        .expect("recv")
        .expect("offer");
    assert!(matches!(
        first,
        BulkFrame::FileTransfer(FileTransferFrame::Offer { .. })
    ));
    tokio::task::yield_now().await;

    // Now send Cancel through the separate reverse stream, verifying the sender's tokio::select!
    // wakes within milliseconds and releases the file handle immediately
    let cancel_sent_at = Instant::now();
    client_stream
        .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Cancel {
            transfer_id: tid,
            reason: "Explorer user clicked cancel".to_owned(),
        }))
        .await
        .expect("send cancel");

    let server_res = tokio::time::timeout(Duration::from_millis(500), server_task)
        .await
        .expect("sender must wake immediately on Cancel without waiting for blocked send")
        .expect("join sender");
    assert!(matches!(server_res, Err(AppError::Cancelled(_))));
    assert!(cancel_sent_at.elapsed() < Duration::from_millis(250));

    // On Windows, if the File handle were not released, remove_file or rename would be blocked by
    // the sharing lock; deleting immediately here verifies the handle closed within 0ms
    fs::remove_file(&src_path).expect("local source File handle must already be closed");
}

/// On a single-threaded runtime, once the Offer frees a queue slot the read task runs until it
/// pends; still holding the receive lock then shows it is already waiting for a Chunk.
/// With the reverse write queue occupied, cancel repeatedly from a synchronous thread; the local
/// side must return first, and once released the peer may receive only one frame.
#[tokio::test(flavor = "current_thread")]
async fn decoupled_cancel_handle_wakes_blocked_reader_without_waiting_for_read_mutex() {
    let (client_stream, server_stream) = BackpressuredBulkStream::pair(1);
    let client_for_opener: Arc<dyn BulkStream> = client_stream.clone();
    let opener: VirtualStreamOpener = Arc::new(move || {
        let s = Arc::clone(&client_for_opener);
        Box::pin(async move { Ok(s) })
    });

    let (mut reader, cancel_handle) = WindowedVirtualStreamReader::new(
        opener,
        "/remote/stalled.bin".to_owned(),
        1024 * 1024,
        VIRTUAL_STREAM_WINDOW_BYTES,
        None,
    );

    let read_task = tokio::spawn(async move { reader.read_chunk(65536).await });
    let transfer_id = tokio::time::timeout(Duration::from_secs(2), async {
        let req = server_stream
            .recv_frame()
            .await
            .expect("req")
            .expect("frame");
        let tid = match req {
            BulkFrame::FileTransfer(FileTransferFrame::StreamRangeRequest {
                transfer_id, ..
            }) => transfer_id,
            other => panic!("unexpected {other:?}"),
        };
        server_stream
            .send_frame(&BulkFrame::FileTransfer(FileTransferFrame::Offer {
                transfer_id: tid,
                file_name: "stalled.bin".to_owned(),
                remote_path: "/remote/stalled.bin".to_owned(),
                total_bytes: 1024 * 1024,
                chunk_size: 65536,
                blake3_hash: [0; 32],
            }))
            .await
            .expect("offer");
        let _slot = server_stream.tx.reserve().await.expect("client alive");
        assert!(client_stream.rx.try_lock().is_err(), "pending chunk recv");
        tid
    })
    .await
    .expect("reader must consume Offer and block on Chunk");

    let t0 = Instant::now();
    let blocked_write = client_stream
        .tx
        .reserve()
        .await
        .expect("hold write capacity");
    std::thread::spawn(move || {
        cancel_handle.cancel();
        cancel_handle.cancel();
    })
    .join()
    .expect("cancel thread");

    let read_res = tokio::time::timeout(Duration::from_millis(500), read_task)
        .await
        .expect("cancelled read must return even while Cancel cannot be written");
    assert!(matches!(
        read_res.expect("join read"),
        Err(AppError::Cancelled(_))
    ));
    assert!(t0.elapsed() < Duration::from_millis(500));

    drop(blocked_write);
    drop(client_stream);
    let peer_frame = tokio::time::timeout(Duration::from_millis(500), server_stream.recv_frame())
        .await
        .expect("Cancel must drain");
    assert!(matches!(
        peer_frame.expect("recv ok"),
        Some(BulkFrame::FileTransfer(FileTransferFrame::Cancel { transfer_id: id, .. })) if id == transfer_id
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), server_stream.recv_frame())
            .await
            .expect("sender must close")
            .expect("recv ok")
            .is_none()
    );
}

/// Cancel the read while the request write is blocked by backpressure; once released, the peer must
/// not receive a Cancel frame detached from a request.
#[tokio::test]
async fn cancelling_a_blocked_request_does_not_append_a_cancel_frame() {
    let (client, server) = BackpressuredBulkStream::pair(1);
    let permit = client
        .tx
        .clone()
        .reserve_owned()
        .await
        .expect("hold request");
    let opener: VirtualStreamOpener = Arc::new(move || {
        let stream: Arc<dyn BulkStream> = client.clone();
        Box::pin(async move { Ok(stream) })
    });
    let (mut reader, cancel) =
        WindowedVirtualStreamReader::new(opener, "stalled".into(), 1024, 1024, None);
    {
        let read = reader.read_chunk(1024);
        tokio::pin!(read);
        tokio::select! {
            biased;
            result = &mut read => panic!("request must be pending: {result:?}"),
            _ = std::future::ready(()) => {}
        }
        cancel.cancel();
        assert!(matches!(
            tokio::time::timeout(Duration::from_millis(500), read)
                .await
                .expect("local cancel"),
            Err(AppError::Cancelled(_))
        ));
    }
    drop(permit);
    drop(reader);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), server.recv_frame())
            .await
            .expect("peer EOF")
            .expect("recv ok")
            .is_none()
    );
}

#[test]
fn revoke_offer_removes_only_target_candidate_and_preserves_historical_offer() {
    let tmp = ScopedTempDir::new("revoke");
    let file_a = tmp.path().join("alpha.bin");
    let file_b = tmp.path().join("bravo.bin");
    fs::write(&file_a, b"alpha-data").expect("write alpha");
    fs::write(&file_b, b"bravo-data").expect("write bravo");

    let shelf = VirtualClipboardShelf::new();
    let snap_a = shelf.offer_paths(std::slice::from_ref(&file_a));
    assert!(
        shelf
            .authorize_stream_source(&file_a.to_string_lossy())
            .is_ok()
    );

    let snap_b = shelf.offer_paths(std::slice::from_ref(&file_b));
    assert_ne!(snap_a.offer_id, snap_b.offer_id);
    assert!(shelf.revoke_offer(snap_b.offer_id));
    assert!(!shelf.revoke_offer(snap_b.offer_id));
    assert!(!shelf.revoke_offer(0));
    assert!(
        shelf
            .authorize_stream_source(&file_b.to_string_lossy())
            .is_err(),
        "the withdrawn candidate B must no longer authorize streaming"
    );
    assert!(
        shelf
            .authorize_stream_source(&file_a.to_string_lossy())
            .is_ok(),
        "withdrawing candidate B must not clear the older snapshot A that is still being read"
    );

    for idx in 0..6 {
        let retry_path = tmp.path().join(format!("retry_{idx}.bin"));
        fs::write(&retry_path, format!("retry-{idx}")).expect("write retry");
        let candidate = shelf.offer_paths(std::slice::from_ref(&retry_path));
        assert!(shelf.revoke_offer(candidate.offer_id));
        assert!(
            shelf
                .authorize_stream_source(&retry_path.to_string_lossy())
                .is_err()
        );
        assert!(
            shelf
                .authorize_stream_source(&file_a.to_string_lossy())
                .is_ok(),
            "older snapshot A must stay on the shelf after withdrawal number {idx}"
        );
    }
}

#[test]
fn shelf_pending_zone_preserves_full_committed_slots_and_blocks_resurrection() {
    let tmp = ScopedTempDir::new("dual_zone");
    let make_file = |name: &str| {
        let path = tmp.path().join(name);
        fs::write(&path, format!("data-{name}")).expect("write test file");
        path
    };
    let [a, b, c, d, e, e2, f, g] = [
        make_file("a.bin"),
        make_file("b.bin"),
        make_file("c.bin"),
        make_file("d.bin"),
        make_file("e.bin"),
        make_file("e2.bin"),
        make_file("f.bin"),
        make_file("g.bin"),
    ];
    let shelf = VirtualClipboardShelf::new();
    for path in [&a, &b, &c, &d] {
        let _ = shelf.offer_paths(std::slice::from_ref(path));
    }
    let assert_all_ok = |paths: &[&Path], label: &str| {
        for p in paths {
            assert!(
                shelf.authorize_stream_source(&p.to_string_lossy()).is_ok(),
                "{label}: expected {} to still authorize streaming",
                p.display()
            );
        }
    };
    assert_all_ok(&[&a, &b, &c, &d], "all 4 slots filled at the start");

    let snap_e = shelf.commit_prepared_offer(shelf.prepare_offer_paths(std::slice::from_ref(&e)));
    assert!(shelf.revoke_offer(snap_e.offer_id));
    assert!(!shelf.confirm_offer(snap_e.offer_id));
    assert!(shelf.authorize_stream_source(&e.to_string_lossy()).is_err());
    assert_all_ok(&[&a, &b, &c, &d], "after withdrawing candidate E");

    let snap_g = shelf.commit_prepared_offer(shelf.prepare_offer_paths(std::slice::from_ref(&g)));
    {
        let _guard = shelf.guard_pending_offer(snap_g.offer_id);
        assert!(shelf.authorize_stream_source(&g.to_string_lossy()).is_ok());
    }
    assert!(shelf.authorize_stream_source(&g.to_string_lossy()).is_err());
    assert_all_ok(&[&a, &b, &c, &d], "after RAII drops candidate G");

    let snap_e2 = shelf.commit_prepared_offer(shelf.prepare_offer_paths(std::slice::from_ref(&e2)));
    assert!(
        shelf.authorize_stream_source(&e2.to_string_lossy()).is_ok(),
        "a very fast peer must be able to fetch E2 from the pending area before confirm_offer finishes"
    );
    assert_all_ok(&[&a, &b, &c, &d], "while E2 is still pending");
    assert!(shelf.confirm_offer(snap_e2.offer_id));
    assert!(
        shelf.authorize_stream_source(&a.to_string_lossy()).is_err(),
        "the oldest slot A must be evicted after E2 is confirmed"
    );
    assert_all_ok(&[&b, &c, &d, &e2], "after E2 is confirmed");

    let snap_f = shelf.commit_prepared_offer(shelf.prepare_offer_paths(std::slice::from_ref(&f)));
    let withdraw_id = shelf.clear_and_withdraw();
    assert!(withdraw_id > snap_f.offer_id);
    assert!(!shelf.confirm_offer(snap_f.offer_id));
    for p in [&a, &b, &c, &d, &e, &e2, &f, &g] {
        assert!(
            shelf.authorize_stream_source(&p.to_string_lossy()).is_err(),
            "{} must not come back after the shelf was cleared",
            p.display()
        );
    }
}

/// Builds a directory symlink (Unix) or an NTFS directory junction that needs no admin rights
/// (Windows `mklink /J`) under the test directory.
fn create_dir_link_or_junction(target_dir: &Path, link_path: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target_dir, link_path).is_ok()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link_path.to_string_lossy(),
                &target_dir.to_string_lossy(),
            ])
            .output()
            .is_ok_and(|out| out.status.success())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target_dir, link_path);
        false
    }
}
