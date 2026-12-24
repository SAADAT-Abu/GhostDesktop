//! @author kongweiguang

#[path = "../src/standalone_clipboard_bulk.rs"]
mod standalone_clipboard_bulk;

use standalone_clipboard_bulk::ClipGate;

#[test]
fn disabling_revokes_old_streams_and_reenable_creates_new_epoch() {
    let _receiver = standalone_clipboard_bulk::spawn_clipboard_bulk;
    let gate = ClipGate::new(true);
    let first = gate.token().expect("initial epoch");
    let second = gate.token().expect("same epoch");
    gate.set_enabled(false);
    assert!(first.is_cancelled());
    assert!(second.is_cancelled());
    assert!(gate.token().is_none());
    gate.set_enabled(true);
    let resumed = gate.token().expect("new epoch");
    assert!(!resumed.is_cancelled());
    assert!(first.is_cancelled());
    assert!(gate.with_epoch(&first, || 7).is_none());
    assert_eq!(gate.with_epoch(&resumed, || 9), Some(9));
    gate.set_enabled(false);
    assert!(resumed.is_cancelled());
}

#[test]
fn repeated_enable_preserves_active_epoch() {
    let gate = ClipGate::new(false);
    assert!(gate.token().is_none());
    gate.set_enabled(true);
    let current = gate.token().expect("enabled epoch");
    gate.set_enabled(true);
    assert!(!current.is_cancelled());
    gate.set_enabled(false);
    gate.set_enabled(false);
    assert!(current.is_cancelled());
}

use ghostdesk_application::{
    AppError, FileTransferService, ports::transport::BulkStream, tools::VirtualClipboardShelf,
};
use ghostdesk_domain::TransferId;
use ghostdesk_infrastructure::{
    FileAccessOperation, FileSessionTrust, HostFileAccessGuard, HostFileAccessPolicy,
};
use ghostdesk_protocol::{BulkFrame, FileTransferFrame};
use std::{
    path::PathBuf,
    sync::{Arc, Barrier, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

struct TestStream {
    incoming: Mutex<Option<BulkFrame>>,
    sent: Mutex<Vec<BulkFrame>>,
    wait: bool,
}

#[async_trait::async_trait]
impl BulkStream for TestStream {
    async fn send_frame(&self, frame: &BulkFrame) -> Result<(), AppError> {
        self.sent.lock().unwrap().push(frame.clone());
        Ok(())
    }
    async fn recv_frame(&self) -> Result<Option<BulkFrame>, AppError> {
        if self.wait {
            std::future::pending().await
        } else {
            Ok(self.incoming.lock().unwrap().take())
        }
    }
    async fn close(&self) -> Result<(), AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn standalone_stream_rejects_unoffered_path() {
    let stream = TestStream {
        incoming: Mutex::new(Some(BulkFrame::FileTransfer(
            FileTransferFrame::StreamRangeRequest {
                transfer_id: TransferId::new(),
                remote_path: "unoffered.txt".into(),
                offset: 0,
                max_bytes: 16,
            },
        ))),
        sent: Mutex::new(Vec::new()),
        wait: false,
    };
    standalone_clipboard_bulk::handle_clipboard_stream(
        &stream,
        &FileTransferService::new(),
        &VirtualClipboardShelf::new(),
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        stream.sent.lock().unwrap().as_slice(),
        [BulkFrame::FileTransfer(FileTransferFrame::Reject { .. })]
    ));
}

#[tokio::test]
async fn disabling_interrupts_pending_stream() {
    let stream = Arc::new(TestStream {
        incoming: Mutex::new(None),
        sent: Mutex::new(Vec::new()),
        wait: true,
    });
    let gate = ClipGate::new(true);
    let token = gate.token().unwrap();
    let clone = stream.clone();
    let task = tokio::spawn(async move {
        standalone_clipboard_bulk::handle_clipboard_stream(
            &*clone,
            &FileTransferService::new(),
            &VirtualClipboardShelf::new(),
            token,
            CancellationToken::new(),
        )
        .await;
    });
    gate.set_enabled(false);
    tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .expect("cancelled stream exits")
        .unwrap();
    assert!(stream.sent.lock().unwrap().is_empty());
}

#[test]
fn slow_prepare_does_not_block_disable_and_stale_epoch_commit_is_rejected() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg_root = temp.path().join("cfg");
    let old_file = temp.path().join("old.txt");
    let new_file = temp.path().join("new.txt");
    std::fs::create_dir_all(&cfg_root).expect("mkdir cfg");
    std::fs::write(&old_file, b"old-data").expect("write old");
    std::fs::write(&new_file, b"new-data").expect("write new");

    let file_guard = Arc::new(HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![cfg_root],
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: false,
    }));
    let accepted_old = file_guard.replace_clipboard_offered_files(std::slice::from_ref(&old_file));
    assert_eq!(accepted_old.len(), 1);
    let canonical_old = accepted_old[0].clone();

    let shelf = Arc::new(VirtualClipboardShelf::new());
    let gate = Arc::new(ClipGate::new(true));
    let old_epoch = gate.token().expect("active epoch");

    let entered_prepare = Arc::new(Barrier::new(2));
    let release_prepare = Arc::new(Barrier::new(2));

    let fg_bg = Arc::clone(&file_guard);
    let sh_bg = Arc::clone(&shelf);
    let gate_bg = Arc::clone(&gate);
    let entered_bg = Arc::clone(&entered_prepare);
    let release_bg = Arc::clone(&release_prepare);
    let new_file_bg = new_file.clone();
    let old_epoch_bg = old_epoch.clone();
    let worker = std::thread::spawn(move || {
        let prepared_paths =
            fg_bg.prepare_clipboard_offered_files(std::slice::from_ref(&new_file_bg));
        let prepared_offer = sh_bg.prepare_offer_paths(&prepared_paths);
        assert_eq!(prepared_paths.len(), 1);
        assert!(!prepared_offer.is_empty());

        entered_bg.wait();
        release_bg.wait();

        gate_bg.with_epoch(&old_epoch_bg, || {
            fg_bg.commit_clipboard_offered_files(&prepared_paths);
            sh_bg.commit_prepared_offer(prepared_offer)
        })
    });

    entered_prepare.wait();
    let disable_started = Instant::now();
    gate.set_enabled(false);
    let withdraw_id = shelf.clear_and_withdraw();
    assert!(
        disable_started.elapsed() < Duration::from_millis(200),
        "slow preparation outside the lock must not block set_enabled(false)"
    );
    assert!(old_epoch.is_cancelled());

    release_prepare.wait();
    let committed = worker.join().expect("worker join");
    assert!(
        committed.is_none(),
        "ClipGate must block a commit from an old generation"
    );
    assert!(
        file_guard
            .authorize(&new_file, FileAccessOperation::ReadDownload)
            .is_err(),
        "a blocked old generation must not add new files to the allowlist"
    );
    assert!(
        file_guard
            .authorize(&canonical_old, FileAccessOperation::ReadDownload)
            .is_ok(),
        "preparing and a blocked old generation must not change the existing allowlist"
    );
    assert!(
        shelf
            .authorize_stream_source(&new_file.to_string_lossy())
            .is_err(),
        "a blocked old generation must not put new files on the shelf"
    );

    gate.set_enabled(true);
    let new_epoch = gate.token().expect("new epoch");
    let fresh_paths: Vec<PathBuf> =
        file_guard.prepare_clipboard_offered_files(std::slice::from_ref(&new_file));
    let fresh_offer = shelf.prepare_offer_paths(&fresh_paths);
    let fresh_snapshot = gate
        .with_epoch(&new_epoch, || {
            file_guard.commit_clipboard_offered_files(&fresh_paths);
            shelf.commit_prepared_offer(fresh_offer)
        })
        .expect("new epoch commits");
    assert!(
        fresh_snapshot.offer_id > withdraw_id,
        "the commit number must be higher than the earlier withdrawal number and never go back"
    );
    assert!(
        file_guard
            .authorize(&new_file, FileAccessOperation::ReadDownload)
            .is_ok()
    );
}

#[test]
fn whitelist_rollback_preserves_offer_a_and_never_resurrects_after_clear() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file_a = temp.path().join("a.txt");
    let file_b = temp.path().join("b.txt");
    std::fs::write(&file_a, b"alpha").expect("write a");
    std::fs::write(&file_b, b"bravo").expect("write b");

    let guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: Vec::new(),
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: false,
    });
    let shelf = VirtualClipboardShelf::new();

    let paths_a = guard.prepare_clipboard_offered_files(std::slice::from_ref(&file_a));
    let canonical_a = paths_a[0].clone();
    let _rb_a = guard
        .commit_clipboard_offered_files_with_rollback(&paths_a)
        .expect("rollback token for A");
    let snap_a = shelf.offer_paths(&paths_a);

    let paths_b = guard.prepare_clipboard_offered_files(std::slice::from_ref(&file_b));
    let canonical_b = paths_b[0].clone();
    for _ in 0..6 {
        let rb_b = guard
            .commit_clipboard_offered_files_with_rollback(&paths_b)
            .expect("rollback token for B");
        let snap_b = shelf.offer_paths(&paths_b);
        assert_ne!(snap_a.offer_id, snap_b.offer_id);
        assert!(shelf.revoke_offer(snap_b.offer_id));
        assert!(guard.rollback_clipboard_offered_files(rb_b));
        assert!(
            guard
                .authorize(&file_a, FileAccessOperation::ReadDownload)
                .is_ok()
        );
        assert!(
            guard
                .authorize(&file_b, FileAccessOperation::ReadDownload)
                .is_err()
        );
        assert!(
            shelf
                .authorize_stream_source(&canonical_a.to_string_lossy())
                .is_ok()
        );
        assert!(
            shelf
                .authorize_stream_source(&canonical_b.to_string_lossy())
                .is_err()
        );
    }

    let rb_stale = guard
        .commit_clipboard_offered_files_with_rollback(&paths_b)
        .expect("rollback token before clear");
    guard.clear_clipboard_offered_files();
    assert!(!guard.rollback_clipboard_offered_files(rb_stale));
    assert!(
        guard
            .authorize(&file_a, FileAccessOperation::ReadDownload)
            .is_err()
    );
    assert!(
        guard
            .authorize(&file_b, FileAccessOperation::ReadDownload)
            .is_err()
    );
}
