//! @author kongweiguang

use super::*;
use std::sync::atomic::AtomicUsize;

struct ScriptedBackend {
    fail: bool,
    delay: Duration,
    writes: Arc<AtomicUsize>,
    slot: Mutex<Option<ClipboardPayload>>,
}

impl ghostdesk_infrastructure::ClipboardBackend for ScriptedBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, ghostdesk_infrastructure::InfraError> {
        Ok(self.slot.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn write_raw(
        &self,
        payload: &ClipboardPayload,
    ) -> Result<(), ghostdesk_infrastructure::InfraError> {
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err(ghostdesk_infrastructure::InfraError::Clipboard {
                reason: "simulated host clipboard write failure".to_owned(),
            });
        }
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        Ok(())
    }
}

fn port(fail: bool, delay: Duration, writes: Arc<AtomicUsize>) -> Arc<SystemClipboardPort> {
    Arc::new(SystemClipboardPort::with_backend(Arc::new(
        ScriptedBackend {
            fail,
            delay,
            writes,
            slot: Mutex::new(None),
        },
    )))
}

#[tokio::test]
async fn cancelled_guard_returns_immediately() {
    let writes = Arc::new(AtomicUsize::new(0));
    let writer = HostLatestClipboardWriter::default();
    let cancel = CancellationToken::new();
    let _handle = writer.spawn_worker(
        port(false, Duration::from_secs(5), Arc::clone(&writes)),
        cancel.clone(),
    );
    writer.submit(ClipboardPayload::Text("pending".into()));
    cancel.cancel();
    let started = std::time::Instant::now();
    assert_eq!(
        writer.wait_idle(&cancel).await,
        HostClipboardWriteOutcome::Cancelled
    );
    assert!(
        started.elapsed() < Duration::from_millis(150),
        "cancelled barrier must exit immediately, elapsed {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn failed_guard_reports_failed() {
    let writes = Arc::new(AtomicUsize::new(0));
    let writer = HostLatestClipboardWriter::default();
    let cancel = CancellationToken::new();
    let _handle = writer.spawn_worker(
        port(true, Duration::ZERO, Arc::clone(&writes)),
        cancel.clone(),
    );
    writer.submit(ClipboardPayload::Text("boom".into()));
    assert_eq!(
        writer.wait_idle(&cancel).await,
        HostClipboardWriteOutcome::Failed
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn applied_guard_reports_applied() {
    let writes = Arc::new(AtomicUsize::new(0));
    let writer = HostLatestClipboardWriter::default();
    let cancel = CancellationToken::new();
    let _handle = writer.spawn_worker(
        port(false, Duration::ZERO, Arc::clone(&writes)),
        cancel.clone(),
    );
    assert_eq!(
        writer.wait_idle(&cancel).await,
        HostClipboardWriteOutcome::Applied
    );
    writer.submit(ClipboardPayload::Text("ok".into()));
    assert_eq!(
        writer.wait_idle(&cancel).await,
        HostClipboardWriteOutcome::Applied
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}
