//! @author kongweiguang

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ghostdesk_application::{AppError, CursorCaptureMode, CursorMode};
use ghostdesk_media::CursorMailbox;
use tokio_util::sync::CancellationToken;

use super::shared_contract::host_cursor::{
    CursorModeController, HostCursorRegistry, ProvisionalCursorGuard,
    run_capture_reconciliation_worker,
};
use super::shared_contract::{next_generation, registry, snapshot};

#[derive(Clone)]
struct TrackingMode {
    state: Arc<Mutex<(u64, CursorCaptureMode)>>,
    commands: Arc<Mutex<Vec<CursorCaptureMode>>>,
}

impl TrackingMode {
    fn new(mode: CursorCaptureMode) -> Self {
        Self {
            state: Arc::new(Mutex::new((0, mode))),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn mode(&self) -> CursorCaptureMode {
        self.state.lock().unwrap().1
    }
}

impl CursorModeController for TrackingMode {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.commands.lock().unwrap().push(mode);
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
    .expect("wave13 condition timed out");
}

#[tokio::test]
async fn provisional_display_cleanup_keeps_primary_convergence_live() {
    let registry: HostCursorRegistry = registry("SCK", true);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let mailbox = Arc::new(CursorMailbox::new());
    let (primary_snapshot, _) = snapshot(&mailbox, CursorCaptureMode::Embedded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, primary_snapshot.clone(),));
    let controller = TrackingMode::new(CursorCaptureMode::Embedded);
    let privacy = Arc::new(AtomicBool::new(false));
    let cancel = CancellationToken::new();
    let worker = {
        let registry = registry.clone();
        let controller = controller.clone();
        let privacy = Arc::clone(&privacy);
        tokio::spawn(run_capture_reconciliation_worker(
            registry.clone(),
            move || privacy.load(Ordering::SeqCst),
            move || {
                let _ = registry.reconcile_primary_capture_with(
                    1,
                    generation,
                    primary_snapshot.identity,
                    &controller,
                );
            },
            cancel.clone(),
            Duration::from_millis(10),
        ))
    };

    let rollback = ProvisionalCursorGuard::new(registry.clone(), 3);
    let _ = registry.prepare_display(3, CursorMode::RemoteRendered, "SCK");
    drop(rollback);
    let _ = registry.prepare_display(4, CursorMode::RemoteRendered, "SCK");
    let mut committed = ProvisionalCursorGuard::new(registry.clone(), 4);
    committed.commit();
    drop(committed);
    registry.remove_display(4);

    wait_until(|| !registry.has_pending_capture_reconcile()).await;
    assert_eq!(controller.mode(), CursorCaptureMode::Embedded);

    let _ = registry.prepare_display(5, CursorMode::RemoteRendered, "SCK");
    registry.prune_displays_not_in(&HashSet::from([1]));
    assert!(!registry.has_pending_capture_reconcile());

    privacy.store(true, Ordering::SeqCst);
    let _ = registry.set_privacy_active(true);
    wait_until(|| {
        controller.mode() == CursorCaptureMode::Excluded
            && !registry.has_pending_capture_reconcile()
    })
    .await;
    cancel.cancel();
    worker.await.expect("wave13 worker exits");
}
