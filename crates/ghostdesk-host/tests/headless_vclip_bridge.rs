//! @author kongweiguang

#[path = "suites/vclip_bridge_mocks.rs"]
mod mocks;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, AuthMethod, ControlMessage, FileTransferService,
    ports::transport::{BulkStream, PeerTransport},
    tools::VirtualClipboardShelf,
};
use ghostdesk_domain::TransferId;
use ghostdesk_host::{
    bulk_handler::dispatch_file_transfer_with_shelf,
    host_file_security::build_headless_file_access_guard,
    host_net_diag::HOST_EXT_FEATURE_BITS,
    session_vclip_bridge::{
        VirtualClipboardCollectContext, VirtualClipboardCollectOutcome,
        WindowedBulkVirtualFileSource, build_tree_virtual_descriptors,
        collect_virtual_clipboard_tree_offer, collect_virtual_clipboard_tree_offer_since,
        collect_virtual_clipboard_tree_offer_since_with_rollback, commit_file_offer_sent,
    },
};
use ghostdesk_infrastructure::{
    ClipboardBackend, ClipboardOutboundGuard, FileAccessOperation, InfraError, SystemClipboardPort,
    platform::{
        clipboard_files::MemoryClipboardBackend,
        virtual_file_source::{VirtualFileChunkSource, VirtualFileError},
    },
};
use ghostdesk_protocol::{
    BulkFrame, FEAT_BIDIR_VIRTUAL_FILE_TREE, FileTransferFrame, PeerCapabilitiesExtInfo,
    VirtualClipboardTreeEntry,
};
use mocks::{DuplexBulkEnd, LoopbackShelfTransport, StallingWindowTransport};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[test]
fn tree_entries_map_to_aligned_descriptors_and_filter_unsafe_paths() {
    assert_ne!(HOST_EXT_FEATURE_BITS & FEAT_BIDIR_VIRTUAL_FILE_TREE, 0);

    let (descs, valid) = build_tree_virtual_descriptors(vec![
        VirtualClipboardTreeEntry {
            relative_path: "project/empty_dir".to_owned(),
            remote_path: String::new(),
            is_dir: true,
            size_bytes: 0,
            modified_unix_secs: Some(1_730_000_111),
        },
        VirtualClipboardTreeEntry {
            relative_path: "project/src/main.rs".to_owned(),
            remote_path: "/remote/project/src/main.rs".to_owned(),
            is_dir: false,
            size_bytes: 2048,
            modified_unix_secs: Some(1_730_000_222),
        },
        VirtualClipboardTreeEntry {
            relative_path: "../escape.txt".to_owned(),
            remote_path: "/remote/escape.txt".to_owned(),
            is_dir: false,
            size_bytes: 16,
            modified_unix_secs: None,
        },
        VirtualClipboardTreeEntry {
            relative_path: "/abs/root.txt".to_owned(),
            remote_path: "/abs/root.txt".to_owned(),
            is_dir: false,
            size_bytes: 16,
            modified_unix_secs: None,
        },
        VirtualClipboardTreeEntry {
            relative_path: "C:/drive/secret.bin".to_owned(),
            remote_path: "C:/drive/secret.bin".to_owned(),
            is_dir: false,
            size_bytes: 16,
            modified_unix_secs: None,
        },
    ]);

    assert_eq!(descs.len(), 2);
    assert_eq!(valid.len(), 2);
    assert!(descs[0].is_directory());
    assert_eq!(descs[0].name, r"project\empty_dir");
    assert_eq!(descs[0].size, 0);
    assert_eq!(descs[0].modified_unix_secs, Some(1_730_000_111));
    assert!(!descs[1].is_directory());
    assert_eq!(descs[1].name, r"project\src\main.rs");
    assert_eq!(descs[1].size, 2048);
    assert_eq!(valid[1].remote_path, "/remote/project/src/main.rs");
}

#[test]
fn windowed_bridge_reads_across_offsets_eof_and_shelf_rejects_unoffered_paths() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let temp = tempfile::tempdir().expect("tempdir");
    let offered_file = temp.path().join("payload.bin");
    let secret_file = temp.path().join("not_offered.txt");
    let payload: Vec<u8> = (0..(150 * 1024)).map(|i| ((i * 31) % 251) as u8).collect();
    std::fs::write(&offered_file, &payload).expect("write payload");
    std::fs::write(&secret_file, b"top-secret").expect("write secret");

    let shelf = Arc::new(VirtualClipboardShelf::new());
    let snapshot = shelf.offer_paths(std::slice::from_ref(&offered_file));
    assert_eq!(snapshot.entries.len(), 1);
    let file_transfer = Arc::new(FileTransferService::new());

    let transport: Arc<dyn PeerTransport> = Arc::new(LoopbackShelfTransport {
        file_transfer: Arc::clone(&file_transfer),
        shelf: Arc::clone(&shelf),
        download_dir: temp.path().to_path_buf(),
    });
    let entries = vec![
        VirtualClipboardTreeEntry {
            relative_path: "folder".to_owned(),
            remote_path: String::new(),
            is_dir: true,
            size_bytes: 0,
            modified_unix_secs: None,
        },
        snapshot.entries[0].clone(),
    ];
    let source =
        WindowedBulkVirtualFileSource::for_transport(rt.handle().clone(), transport, entries);

    assert_eq!(source.read_chunk(0, 0, 4096), Ok(Vec::new()));

    let mut full = Vec::new();
    let mut offset = 0_u64;
    loop {
        let chunk = source.read_chunk(1, offset, 32 * 1024).expect("read chunk");
        if chunk.is_empty() {
            break;
        }
        offset += chunk.len() as u64;
        full.extend_from_slice(&chunk);
    }
    assert_eq!(full, payload);
    assert_eq!(
        source.read_chunk(1, payload.len() as u64, 4096),
        Ok(Vec::new())
    );

    let mid = source.read_chunk(1, 70_000, 16 * 1024).expect("seek mid");
    assert_eq!(mid, payload[70_000..70_000 + 16 * 1024]);
    let head_again = source.read_chunk(1, 0, 8 * 1024).expect("re-read from 0");
    assert_eq!(head_again, payload[..8 * 1024]);

    rt.block_on(async {
        let (client_end, server_end) = DuplexBulkEnd::pair();
        let req_id = TransferId::new();
        client_end
            .send_frame(&BulkFrame::FileTransfer(
                FileTransferFrame::StreamRangeRequest {
                    transfer_id: req_id,
                    remote_path: secret_file.to_string_lossy().into_owned(),
                    offset: 0,
                    max_bytes: 4096,
                },
            ))
            .await
            .expect("send unoffered range request");
        let err = dispatch_file_transfer_with_shelf(
            &server_end,
            temp.path(),
            None,
            &file_transfer,
            &shelf,
            CancellationToken::new(),
        )
        .await
        .expect_err("unoffered path must be rejected");
        assert!(matches!(err, AppError::PermissionDenied(_)));
        let reply = client_end.recv_frame().await.expect("recv reject");
        assert!(matches!(
            reply,
            Some(BulkFrame::FileTransfer(FileTransferFrame::Reject { transfer_id, .. }))
                if transfer_id == req_id
        ));
    });
}

#[test]
fn cancel_during_blocking_window_pull_returns_immediately_and_dispatches_cancel_frame() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let (stall_tx, stall_rx) = std_mpsc::sync_channel(1);
    let cancel_observed = Arc::new(Notify::new());
    let sent_frames = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let transport: Arc<dyn PeerTransport> = Arc::new(StallingWindowTransport {
        entered_stall_tx: Mutex::new(Some(stall_tx)),
        cancel_observed: Arc::clone(&cancel_observed),
        sent_frames: Arc::clone(&sent_frames),
        closed: Arc::clone(&closed),
    });

    let source = Arc::new(WindowedBulkVirtualFileSource::for_transport(
        rt.handle().clone(),
        transport,
        vec![VirtualClipboardTreeEntry {
            relative_path: "archive.tar".to_owned(),
            remote_path: "/client/archive.tar".to_owned(),
            is_dir: false,
            size_bytes: 32 * 1024 * 1024,
            modified_unix_secs: None,
        }],
    ));

    let reader_src = Arc::clone(&source);
    let worker = std::thread::spawn(move || reader_src.read_chunk(0, 0, 64 * 1024));

    stall_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("worker must enter blocking recv_frame");

    let started = Instant::now();
    source.cancel(0);
    source.cancel(0);

    let res = worker.join().expect("worker join");
    assert_eq!(res, Err(VirtualFileError::Cancelled { file_index: 0 }));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "concurrent cancel during blocking pull must return immediately without waiting for 15s timeout"
    );

    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let notified = cancel_observed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if closed.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
            }
        })
        .await
        .expect("cancel must close the stream");
    });

    let frames = sent_frames.lock().unwrap_or_else(|p| p.into_inner());
    let req_id = frames
        .iter()
        .find_map(|f| match f {
            BulkFrame::FileTransfer(FileTransferFrame::StreamRangeRequest {
                transfer_id, ..
            }) => Some(*transfer_id),
            _ => None,
        })
        .expect("StreamRangeRequest sent");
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
        "concurrent cancel must send exactly one matching Cancel frame"
    );
    assert!(closed.load(Ordering::Acquire));
}

#[test]
fn collect_virtual_clipboard_tree_offer_filters_vault_and_populates_legacy_whitelist() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg_root = temp.path().join("cfg");
    let downloads = cfg_root.join("downloads");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&downloads).expect("mkdir downloads");
    std::fs::create_dir_all(&work).expect("mkdir work");
    let vault = cfg_root.join("vault.toml");
    let shared = work.join("notes.md");
    std::fs::write(&vault, b"secret").expect("write vault");
    std::fs::write(&shared, b"hello-tree").expect("write shared");

    let backend = Arc::new(MemoryClipboardBackend::new());
    backend
        .simulate_local_file_copy(vec![vault.clone(), shared.clone()])
        .expect("copy files");
    backend.simulate_change_sequence(10);
    let clipboard = SystemClipboardPort::with_backend(backend);
    let file_guard = build_headless_file_access_guard(
        Some(&cfg_root),
        &downloads,
        false,
        AuthMethod::TemporaryPin,
        false,
    );
    let shelf = VirtualClipboardShelf::new();
    let peer_caps = PeerCapabilitiesExtInfo {
        feature_bits: FEAT_BIDIR_VIRTUAL_FILE_TREE,
        hw_encode: false,
        capture_backend: String::new(),
    };

    let msg = collect_virtual_clipboard_tree_offer(&clipboard, &file_guard, &shelf, &peer_caps)
        .expect("must produce tree offer");
    match msg {
        ControlMessage::ClipboardVirtualFilesOffer {
            withdrawn, entries, ..
        } => {
            assert!(!withdrawn);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].relative_path, "notes.md");
        }
        other => panic!("expected ClipboardVirtualFilesOffer, got {other:?}"),
    }
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_ok(),
        "simultaneously registered top-level regular file must remain compatible with legacy DownloadRequest whitelist"
    );
    assert!(
        file_guard
            .authorize(&vault, FileAccessOperation::ReadDownload)
            .is_err(),
        "sensitive vault.toml must be excluded from tree offer and whitelist"
    );
}

struct ConfigurableFilesBackend {
    seq: Mutex<u64>,
    files: Mutex<Vec<std::path::PathBuf>>,
    fail_files: AtomicBool,
    bump_seq_on_read: Mutex<Option<u64>>,
}

impl ConfigurableFilesBackend {
    fn new(seq: u64, files: Vec<std::path::PathBuf>) -> Self {
        Self {
            seq: Mutex::new(seq),
            files: Mutex::new(files),
            fail_files: AtomicBool::new(false),
            bump_seq_on_read: Mutex::new(None),
        }
    }

    fn set_seq(&self, seq: u64) {
        *self.seq.lock().unwrap_or_else(|p| p.into_inner()) = seq;
    }

    fn set_files(&self, files: Vec<std::path::PathBuf>) {
        *self.files.lock().unwrap_or_else(|p| p.into_inner()) = files;
    }
}

impl ClipboardBackend for ConfigurableFilesBackend {
    fn read_raw(&self) -> Result<Option<ghostdesk_application::ClipboardPayload>, InfraError> {
        Ok(None)
    }

    fn write_raw(
        &self,
        _payload: &ghostdesk_application::ClipboardPayload,
    ) -> Result<(), InfraError> {
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(*self.seq.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn read_files_raw(&self) -> Result<Vec<std::path::PathBuf>, InfraError> {
        if self.fail_files.load(Ordering::Acquire) {
            return Err(InfraError::Clipboard {
                reason: "simulated briefly busy system clipboard".to_owned(),
            });
        }
        let files = self.files.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(next_seq) = self
            .bump_seq_on_read
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            *self.seq.lock().unwrap_or_else(|p| p.into_inner()) = next_seq;
        }
        Ok(files)
    }
}

#[test]
fn collect_virtual_clipboard_tree_offer_since_covers_outcomes_and_dedup_reset() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg_root = temp.path().join("cfg");
    let downloads = cfg_root.join("downloads");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&downloads).expect("mkdir downloads");
    std::fs::create_dir_all(&work).expect("mkdir work");
    let shared = work.join("doc.txt");
    let vault = cfg_root.join("vault.toml");
    std::fs::write(&shared, b"payload").expect("write shared");
    std::fs::write(&vault, b"secret").expect("write vault");

    let backend = Arc::new(ConfigurableFilesBackend::new(1, vec![shared.clone()]));
    let clipboard = SystemClipboardPort::with_backend(backend.clone());
    let file_guard = build_headless_file_access_guard(
        Some(&cfg_root),
        &downloads,
        false,
        AuthMethod::TemporaryPin,
        false,
    );
    let shelf = VirtualClipboardShelf::new();
    let peer_caps = PeerCapabilitiesExtInfo {
        feature_bits: FEAT_BIDIR_VIRTUAL_FILE_TREE,
        hw_encode: false,
        capture_backend: String::new(),
    };
    let mut cursor = None;

    backend.fail_files.store(true, Ordering::Release);
    let ctx = VirtualClipboardCollectContext {
        clipboard: &clipboard,
        file_guard: &file_guard,
        shelf: &shelf,
        peer_caps: &peer_caps,
        expected_seq: Some(1),
    };
    assert!(matches!(
        collect_virtual_clipboard_tree_offer_since(&ctx, &mut cursor, || true, |op| Some(op())),
        VirtualClipboardCollectOutcome::RetryLater
    ));
    assert_eq!(cursor, None);
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_err()
    );
    assert!(
        shelf
            .authorize_stream_source(&shared.to_string_lossy())
            .is_err()
    );

    backend.fail_files.store(false, Ordering::Release);
    assert!(matches!(
        collect_virtual_clipboard_tree_offer_since(&ctx, &mut cursor, || false, |op| Some(op())),
        VirtualClipboardCollectOutcome::Cancelled
    ));
    assert_eq!(cursor, None);
    assert!(matches!(
        collect_virtual_clipboard_tree_offer_since(&ctx, &mut cursor, || true, |_| None),
        VirtualClipboardCollectOutcome::Cancelled
    ));
    assert_eq!(cursor, None);
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_err()
    );

    *backend
        .bump_seq_on_read
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(2);
    assert!(matches!(
        collect_virtual_clipboard_tree_offer_since(&ctx, &mut cursor, || true, |op| Some(op())),
        VirtualClipboardCollectOutcome::RetryLater
    ));
    assert_eq!(cursor, None);
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_err()
    );

    let ctx_seq2 = VirtualClipboardCollectContext {
        expected_seq: Some(2),
        ..ctx
    };
    let outcome = collect_virtual_clipboard_tree_offer_since(
        &ctx_seq2,
        &mut cursor,
        || true,
        |op| Some(op()),
    );
    assert!(matches!(outcome, VirtualClipboardCollectOutcome::Offer(_)));
    assert_eq!(cursor, Some(2));
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_ok()
    );

    let outbound = ClipboardOutboundGuard::new();
    let text_a = blake3::hash(b"T:alpha");
    let mut last_files_seq = None;
    let mut last_polled_seq = Some(1);
    let mut last_sent = Some((outbound.generation(), text_a));
    assert!(outbound.is_duplicate(last_sent, text_a));
    commit_file_offer_sent(
        &mut last_files_seq,
        &mut last_polled_seq,
        &mut last_sent,
        cursor,
        Some(2),
    );
    assert_eq!(last_files_seq, Some(2));
    assert_eq!(last_polled_seq, Some(2));
    assert!(last_sent.is_none());
    assert!(
        !outbound.is_duplicate(last_sent, text_a),
        "a sent file offer must reset text deduplication, so the text A that follows is delivered again"
    );

    backend.set_files(vec![vault]);
    backend.set_seq(3);
    let ctx_seq3 = VirtualClipboardCollectContext {
        expected_seq: Some(3),
        ..ctx
    };
    assert!(matches!(
        collect_virtual_clipboard_tree_offer_since(
            &ctx_seq3,
            &mut cursor,
            || true,
            |op| Some(op())
        ),
        VirtualClipboardCollectOutcome::Empty
    ));
    assert_eq!(cursor, Some(3));
    assert!(
        file_guard
            .authorize(&shared, FileAccessOperation::ReadDownload)
            .is_err(),
        "a batch of sensitive files must clear the old allowlist once a valid generation commits"
    );

    backend.set_files(Vec::new());
    backend.set_seq(4);
    let ctx_seq4 = VirtualClipboardCollectContext {
        expected_seq: Some(4),
        ..ctx
    };
    assert!(matches!(
        collect_virtual_clipboard_tree_offer_since(
            &ctx_seq4,
            &mut cursor,
            || true,
            |op| Some(op())
        ),
        VirtualClipboardCollectOutcome::Empty
    ));
    assert_eq!(cursor, Some(4));
}

#[test]
fn vclip_collect_drift_and_send_failure_revoke_only_candidate_b() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg_root = temp.path().join("cfg");
    let downloads = cfg_root.join("downloads");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&downloads).expect("mkdir downloads");
    std::fs::create_dir_all(&work).expect("mkdir work");
    let file_a = work.join("a.txt");
    let file_b = work.join("b.txt");
    std::fs::write(&file_a, b"alpha").expect("write a");
    std::fs::write(&file_b, b"bravo").expect("write b");
    let canonical_a = std::fs::canonicalize(&file_a).expect("canonical a");
    let canonical_b = std::fs::canonicalize(&file_b).expect("canonical b");

    let backend = Arc::new(ConfigurableFilesBackend::new(1, vec![file_a.clone()]));
    let clipboard = SystemClipboardPort::with_backend(backend.clone());
    let file_guard = build_headless_file_access_guard(
        Some(&cfg_root),
        &downloads,
        false,
        AuthMethod::TemporaryPin,
        false,
    );
    let shelf = VirtualClipboardShelf::new();
    let peer_caps = PeerCapabilitiesExtInfo {
        feature_bits: FEAT_BIDIR_VIRTUAL_FILE_TREE,
        hw_encode: false,
        capture_backend: String::new(),
    };
    let mut cursor = None;

    let ctx_a = VirtualClipboardCollectContext {
        clipboard: &clipboard,
        file_guard: &file_guard,
        shelf: &shelf,
        peer_caps: &peer_caps,
        expected_seq: Some(1),
    };
    let (outcome_a, offer_a, _rb_a) = collect_virtual_clipboard_tree_offer_since_with_rollback(
        &ctx_a,
        &mut cursor,
        || true,
        |op| Some(op()),
    );
    assert!(matches!(
        outcome_a,
        VirtualClipboardCollectOutcome::Offer(_)
    ));
    assert!(offer_a.is_some());
    assert!(
        file_guard
            .authorize(&file_a, FileAccessOperation::ReadDownload)
            .is_ok()
    );

    backend.set_files(vec![file_b.clone()]);
    for round in 2..8_u64 {
        backend.set_seq(round);
        let mut candidate_cursor = cursor;
        let ctx_b = VirtualClipboardCollectContext {
            clipboard: &clipboard,
            file_guard: &file_guard,
            shelf: &shelf,
            peer_caps: &peer_caps,
            expected_seq: Some(round),
        };
        let (outcome_b, offer_b, rb_b) = collect_virtual_clipboard_tree_offer_since_with_rollback(
            &ctx_b,
            &mut candidate_cursor,
            || true,
            |op| Some(op()),
        );
        assert!(matches!(
            outcome_b,
            VirtualClipboardCollectOutcome::Offer(_)
        ));
        let offer_id_b = offer_b.expect("offer id for B");
        let rollback_b = rb_b.expect("rollback token for B");
        assert!(shelf.revoke_offer(offer_id_b));
        assert!(file_guard.rollback_clipboard_offered_files(rollback_b));
        assert!(
            file_guard
                .authorize(&file_b, FileAccessOperation::ReadDownload)
                .is_err()
        );
        assert!(
            shelf
                .authorize_stream_source(&canonical_b.to_string_lossy())
                .is_err()
        );
        assert!(
            file_guard
                .authorize(&file_a, FileAccessOperation::ReadDownload)
                .is_ok()
        );
        assert!(
            shelf
                .authorize_stream_source(&canonical_a.to_string_lossy())
                .is_ok()
        );
    }
}

#[test]
fn host_four_slot_shelf_keeps_a_when_candidate_e_fails_or_drifts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg_root = temp.path().join("cfg");
    let downloads = cfg_root.join("downloads");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&downloads).expect("mkdir downloads");
    std::fs::create_dir_all(&work).expect("mkdir work");
    let make_file = |name: &str| {
        let p = work.join(name);
        std::fs::write(&p, format!("host-{name}")).expect("write host file");
        p
    };
    let files = [
        make_file("slot_a.bin"),
        make_file("slot_b.bin"),
        make_file("slot_c.bin"),
        make_file("slot_d.bin"),
        make_file("slot_e.bin"),
    ];
    let canonical: Vec<std::path::PathBuf> = files
        .iter()
        .map(|p| std::fs::canonicalize(p).expect("canonical file"))
        .collect();
    let backend = Arc::new(ConfigurableFilesBackend::new(1, vec![files[0].clone()]));
    let clipboard = SystemClipboardPort::with_backend(backend.clone());
    let file_guard = build_headless_file_access_guard(
        Some(&cfg_root),
        &downloads,
        false,
        AuthMethod::TemporaryPin,
        false,
    );
    let shelf = VirtualClipboardShelf::new();
    let peer_caps = PeerCapabilitiesExtInfo {
        feature_bits: FEAT_BIDIR_VIRTUAL_FILE_TREE,
        hw_encode: false,
        capture_backend: String::new(),
    };

    let mut cursor = None;
    for (idx, file) in files[..4].iter().enumerate() {
        let seq = (idx + 1) as u64;
        backend.set_files(vec![file.clone()]);
        backend.set_seq(seq);
        let ctx = VirtualClipboardCollectContext {
            clipboard: &clipboard,
            file_guard: &file_guard,
            shelf: &shelf,
            peer_caps: &peer_caps,
            expected_seq: Some(seq),
        };
        let (outcome, offer_id, _rb) = collect_virtual_clipboard_tree_offer_since_with_rollback(
            &ctx,
            &mut cursor,
            || true,
            |op| Some(op()),
        );
        assert!(matches!(outcome, VirtualClipboardCollectOutcome::Offer(_)));
        let id = offer_id.expect("offer id");
        assert!(shelf.confirm_offer(id));
    }

    backend.set_files(vec![files[4].clone()]);
    for round in 5..8_u64 {
        backend.set_seq(round);
        let mut candidate_cursor = cursor;
        let ctx_e = VirtualClipboardCollectContext {
            clipboard: &clipboard,
            file_guard: &file_guard,
            shelf: &shelf,
            peer_caps: &peer_caps,
            expected_seq: Some(round),
        };
        let (outcome_e, offer_e, rb_e) = collect_virtual_clipboard_tree_offer_since_with_rollback(
            &ctx_e,
            &mut candidate_cursor,
            || true,
            |op| Some(op()),
        );
        assert!(matches!(
            outcome_e,
            VirtualClipboardCollectOutcome::Offer(_)
        ));
        let offer_id_e = offer_e.expect("offer id for E");
        let rollback_e = rb_e.expect("rollback token for E");
        if round == 7 {
            let _guard = shelf.guard_pending_offer(offer_id_e);
        } else {
            assert!(shelf.revoke_offer(offer_id_e));
        }
        assert!(file_guard.rollback_clipboard_offered_files(rollback_e));
        assert!(
            shelf
                .authorize_stream_source(&canonical[4].to_string_lossy())
                .is_err(),
            "the failed candidate E must not stay on the shelf"
        );
        for (slot_idx, path) in canonical[..4].iter().enumerate() {
            assert!(
                shelf
                    .authorize_stream_source(&path.to_string_lossy())
                    .is_ok(),
                "failed candidate E in round {round} must not push out the confirmed slot {slot_idx}"
            );
        }
    }

    backend.set_seq(8);
    let ctx_e_ok = VirtualClipboardCollectContext {
        clipboard: &clipboard,
        file_guard: &file_guard,
        shelf: &shelf,
        peer_caps: &peer_caps,
        expected_seq: Some(8),
    };
    let (outcome_e_ok, offer_e_ok, _rb_ok) =
        collect_virtual_clipboard_tree_offer_since_with_rollback(
            &ctx_e_ok,
            &mut cursor,
            || true,
            |op| Some(op()),
        );
    assert!(matches!(
        outcome_e_ok,
        VirtualClipboardCollectOutcome::Offer(_)
    ));
    let id_ok = offer_e_ok.expect("offer id for confirmed E");
    assert!(shelf.confirm_offer(id_ok));
    assert!(
        shelf
            .authorize_stream_source(&canonical[0].to_string_lossy())
            .is_err(),
        "the oldest slot A must be evicted after candidate E is confirmed"
    );
    for path in &canonical[1..5] {
        assert!(
            shelf
                .authorize_stream_source(&path.to_string_lossy())
                .is_ok()
        );
    }
}
