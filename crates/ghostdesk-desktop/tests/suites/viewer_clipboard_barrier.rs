//! @author kongweiguang

use super::*;
use async_trait::async_trait;
use ghostdesk_application::{AppError, ports::system::ClipboardPayload};
use ghostdesk_infrastructure::ClipboardBackend;
use std::sync::atomic::AtomicUsize;

struct ScriptedClipboard {
    fail: bool,
    delay: Duration,
    writes: Arc<AtomicUsize>,
}

#[async_trait]
impl ClipboardPort for ScriptedClipboard {
    async fn read(&self) -> Result<Option<ClipboardPayload>, AppError> {
        Ok(None)
    }

    async fn write(&self, _payload: &ClipboardPayload) -> Result<(), AppError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err(AppError::Media("simulated write failure".into()));
        }
        Ok(())
    }
}

fn writer(
    fail: bool,
    delay: Duration,
    writes: Arc<AtomicUsize>,
) -> (LatestClipboardWriter, CancellationToken) {
    let writer = LatestClipboardWriter::default();
    let cancel = CancellationToken::new();
    let clip: Arc<dyn ClipboardPort> = Arc::new(ScriptedClipboard {
        fail,
        delay,
        writes,
    });
    let _handle = writer.spawn_worker(clip, cancel.clone());
    std::mem::forget(_handle);
    (writer, cancel)
}

#[tokio::test]
async fn cancelled_barrier_returns_immediately() {
    let writes = Arc::new(AtomicUsize::new(0));
    let (writer, cancel) = writer(false, Duration::from_secs(5), Arc::clone(&writes));
    writer.submit(ClipboardPayload::Text("pending".into()));
    cancel.cancel();
    let started = std::time::Instant::now();
    let outcome = writer.wait_idle(&cancel).await;
    assert_eq!(outcome, ClipboardWriteOutcome::Cancelled);
    assert!(
        started.elapsed() < Duration::from_millis(150),
        "cancelled barrier must exit immediately, elapsed {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn failed_write_reports_failed() {
    let writes = Arc::new(AtomicUsize::new(0));
    let (writer, cancel) = writer(true, Duration::ZERO, Arc::clone(&writes));
    writer.submit(ClipboardPayload::Text("boom".into()));
    let outcome = writer.wait_idle(&cancel).await;
    assert_eq!(outcome, ClipboardWriteOutcome::Failed);
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn applied_write_reports_applied() {
    let writes = Arc::new(AtomicUsize::new(0));
    let (writer, cancel) = writer(false, Duration::from_millis(5), Arc::clone(&writes));
    assert_eq!(
        writer.wait_idle(&cancel).await,
        ClipboardWriteOutcome::Applied
    );
    writer.submit(ClipboardPayload::Text("ok".into()));
    assert_eq!(
        writer.wait_idle(&cancel).await,
        ClipboardWriteOutcome::Applied
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retired_write_token_is_fenced_out() {
    let writes = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(ghostdesk_infrastructure::MemoryClipboardBackend::new());
    let port = ghostdesk_infrastructure::SystemClipboardPort::with_backend(backend.clone());
    let token = ghostdesk_infrastructure::acquire_clipboard_write_token();
    assert!(
        port.write_fenced(&ClipboardPayload::Text("live".into()), token)
            .await
            .expect("write")
    );
    ghostdesk_infrastructure::retire_clipboard_write_token(token);
    assert!(
        !port
            .write_fenced(&ClipboardPayload::Text("late".into()), token)
            .await
            .expect("write fenced")
    );
    assert_eq!(
        backend.read_raw().expect("read"),
        Some(ClipboardPayload::Text("live".into())),
        "late write from a retired session must not overwrite clipboard"
    );
    let _ = writes;
}
