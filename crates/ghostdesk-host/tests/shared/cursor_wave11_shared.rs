//! @author kongweiguang

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ghostdesk_application::{AppError, CursorCaptureMode, CursorMode};
use ghostdesk_media::CursorMailbox;
use tokio_util::sync::CancellationToken;

use super::shared_contract::host_cursor::{
    CursorModeController, HostCursorRegistry, run_capture_reconciliation_worker,
};
use super::shared_contract::{next_generation, registry, snapshot};

#[derive(Clone)]
struct RecoveryMode {
    state: Arc<Mutex<(u64, CursorCaptureMode)>>,
    failures: Arc<AtomicU32>,
    commands: Arc<Mutex<Vec<CursorCaptureMode>>>,
}

impl RecoveryMode {
    fn new(mode: CursorCaptureMode) -> Self {
        Self {
            state: Arc::new(Mutex::new((0, mode))),
            failures: Arc::new(AtomicU32::new(0)),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn fail_next_n(&self, count: u32) {
        self.failures.store(count, Ordering::SeqCst);
    }

    fn mode(&self) -> CursorCaptureMode {
        self.state.lock().unwrap().1
    }

    fn commands(&self) -> Vec<CursorCaptureMode> {
        self.commands.lock().unwrap().clone()
    }
}

impl CursorModeController for RecoveryMode {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.commands.lock().unwrap().push(mode);
        let failed = self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                if remaining > 0 {
                    Some(remaining - 1)
                } else {
                    None
                }
            })
            .is_ok();
        if failed {
            return Err(AppError::Media(
                "injected transient capture command failure".to_owned(),
            ));
        }
        let mut state = self.state.lock().unwrap();
        state.0 = state.0.saturating_add(1);
        state.1 = mode;
        Ok(mode)
    }

    fn applied_state(&self) -> (u64, CursorCaptureMode) {
        *self.state.lock().unwrap()
    }
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if predicate() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("reconciliation worker condition timed out");
}

#[tokio::test]
async fn unified_worker_retries_failed_policy_without_new_events() {
    let registry: HostCursorRegistry = registry("SCK", true);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _feed) = snapshot(&mailbox, CursorCaptureMode::Embedded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone(),));
    let controller = RecoveryMode::new(CursorCaptureMode::Embedded);
    let privacy = Arc::new(AtomicBool::new(false));
    let cancel = CancellationToken::new();
    let worker_registry = registry.clone();
    let worker_controller = controller.clone();
    let worker_privacy = Arc::clone(&privacy);
    let worker_cancel = cancel.clone();
    let identity = initial_snapshot.identity;
    let worker = tokio::spawn(run_capture_reconciliation_worker(
        worker_registry.clone(),
        move || worker_privacy.load(Ordering::SeqCst),
        move || {
            let _ = worker_registry.reconcile_primary_capture_with(
                1,
                generation,
                identity,
                &worker_controller,
            );
        },
        worker_cancel,
        Duration::from_millis(10),
    ));
    wait_until(|| !registry.has_pending_capture_reconcile()).await;
    assert!(controller.commands().is_empty());

    controller.fail_next_n(1);
    privacy.store(true, Ordering::SeqCst);
    let _ = registry.set_privacy_active(true);
    wait_until(|| {
        controller.mode() == CursorCaptureMode::Excluded
            && !registry.has_pending_capture_reconcile()
    })
    .await;
    assert_eq!(
        controller.commands(),
        vec![CursorCaptureMode::Excluded, CursorCaptureMode::Excluded]
    );
    cancel.cancel();
    worker.await.expect("reconciliation worker exits");
}

#[tokio::test]
async fn unified_worker_syncs_startup_privacy_before_first_reconcile() {
    let registry: HostCursorRegistry = registry("SCK", true);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _feed) = snapshot(&mailbox, CursorCaptureMode::Embedded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone(),));
    let controller = RecoveryMode::new(CursorCaptureMode::Embedded);
    let privacy = Arc::new(AtomicBool::new(true));
    let cancel = CancellationToken::new();
    let worker_registry = registry.clone();
    let worker_controller = controller.clone();
    let worker_privacy = Arc::clone(&privacy);
    let worker_cancel = cancel.clone();
    let identity = initial_snapshot.identity;
    let worker = tokio::spawn(run_capture_reconciliation_worker(
        worker_registry.clone(),
        move || worker_privacy.load(Ordering::SeqCst),
        move || {
            let _ = worker_registry.reconcile_primary_capture_with(
                1,
                generation,
                identity,
                &worker_controller,
            );
        },
        worker_cancel,
        Duration::from_millis(10),
    ));
    wait_until(|| {
        registry.privacy_active()
            && controller.mode() == CursorCaptureMode::Excluded
            && !registry.has_pending_capture_reconcile()
    })
    .await;
    assert_eq!(controller.commands(), vec![CursorCaptureMode::Excluded]);
    cancel.cancel();
    worker.await.expect("reconciliation worker exits");
}
