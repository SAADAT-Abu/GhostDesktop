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
struct RecordingMode {
    state: Arc<Mutex<(u64, CursorCaptureMode)>>,
    commands: Arc<Mutex<Vec<CursorCaptureMode>>>,
}

impl RecordingMode {
    fn new(mode: CursorCaptureMode) -> Self {
        Self {
            state: Arc::new(Mutex::new((0, mode))),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn mode(&self) -> CursorCaptureMode {
        self.state.lock().unwrap().1
    }

    fn commands(&self) -> Vec<CursorCaptureMode> {
        self.commands.lock().unwrap().clone()
    }
}

impl CursorModeController for RecordingMode {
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

#[derive(Clone)]
struct PermanentFallback {
    state: Arc<Mutex<(u64, CursorCaptureMode)>>,
    commands: Arc<Mutex<Vec<CursorCaptureMode>>>,
}

impl PermanentFallback {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new((0, CursorCaptureMode::Excluded))),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn command_count(&self) -> usize {
        self.commands.lock().unwrap().len()
    }
}

impl CursorModeController for PermanentFallback {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.commands.lock().unwrap().push(mode);
        let mut state = self.state.lock().unwrap();
        state.0 = state.0.saturating_add(1);
        state.1 = CursorCaptureMode::Excluded;
        Ok(CursorCaptureMode::Excluded)
    }

    fn applied_state(&self) -> (u64, CursorCaptureMode) {
        *self.state.lock().unwrap()
    }
}

#[derive(Clone)]
struct ScriptedErrorMode {
    state: Arc<Mutex<(u64, CursorCaptureMode)>>,
    commands: Arc<Mutex<Vec<CursorCaptureMode>>>,
    permanent_invalid_state: Arc<AtomicBool>,
    transient_failures: Arc<AtomicU32>,
}

impl ScriptedErrorMode {
    fn new(mode: CursorCaptureMode, permanent: bool, transient_failures: u32) -> Self {
        Self {
            state: Arc::new(Mutex::new((0, mode))),
            commands: Arc::new(Mutex::new(Vec::new())),
            permanent_invalid_state: Arc::new(AtomicBool::new(permanent)),
            transient_failures: Arc::new(AtomicU32::new(transient_failures)),
        }
    }

    fn mode_and_commands(&self) -> (CursorCaptureMode, usize) {
        (
            self.state.lock().unwrap().1,
            self.commands.lock().unwrap().len(),
        )
    }
}

impl CursorModeController for ScriptedErrorMode {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.commands.lock().unwrap().push(mode);
        if self.permanent_invalid_state.load(Ordering::SeqCst) {
            return Err(AppError::InvalidState(
                "Wayland Portal session requires rebuild".to_owned(),
            ));
        }
        let transient = self
            .transient_failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                if remaining > 0 {
                    Some(remaining - 1)
                } else {
                    None
                }
            })
            .is_ok();
        if transient {
            return Err(AppError::Media(
                "simulated transient media poll failure".to_owned(),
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
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if predicate() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("wave12 worker condition timed out");
}

#[tokio::test]
async fn unified_worker_reconciles_primary_and_subordinate_streams() {
    let registry: HostCursorRegistry = registry("SCK", true);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let primary_mailbox = Arc::new(CursorMailbox::new());
    let (primary_snapshot, _) = snapshot(&primary_mailbox, CursorCaptureMode::Embedded, 0, 1);
    let primary_generation = next_generation();
    assert!(registry.attach_runner_with_generation(
        1,
        primary_generation,
        primary_snapshot.clone(),
    ));
    let _ = registry.prepare_display(3, CursorMode::RemoteRendered, "SCK");
    let subordinate_mailbox = Arc::new(CursorMailbox::new());
    let (subordinate_snapshot, _) =
        snapshot(&subordinate_mailbox, CursorCaptureMode::Embedded, 0, 1);
    let subordinate_generation = next_generation();
    assert!(registry.attach_runner_with_generation(
        3,
        subordinate_generation,
        subordinate_snapshot.clone(),
    ));
    let primary = RecordingMode::new(CursorCaptureMode::Embedded);
    let subordinate = RecordingMode::new(CursorCaptureMode::Embedded);
    let privacy = Arc::new(AtomicBool::new(false));
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let worker = {
        let registry = registry.clone();
        let primary = primary.clone();
        let subordinate = subordinate.clone();
        let privacy = Arc::clone(&privacy);
        tokio::spawn(run_capture_reconciliation_worker(
            registry.clone(),
            move || privacy.load(Ordering::SeqCst),
            move || {
                let _ = registry.reconcile_primary_capture_with(
                    1,
                    primary_generation,
                    primary_snapshot.identity,
                    &primary,
                );
                let _ = registry.reconcile_primary_capture_with(
                    3,
                    subordinate_generation,
                    subordinate_snapshot.identity,
                    &subordinate,
                );
            },
            worker_cancel,
            Duration::from_millis(10),
        ))
    };
    wait_until(|| !registry.has_pending_capture_reconcile()).await;

    privacy.store(true, Ordering::SeqCst);
    wait_until(|| {
        primary.mode() == CursorCaptureMode::Excluded
            && subordinate.mode() == CursorCaptureMode::Excluded
            && !registry.has_pending_capture_reconcile()
    })
    .await;
    assert_eq!(primary.commands(), vec![CursorCaptureMode::Excluded]);
    assert_eq!(subordinate.commands(), vec![CursorCaptureMode::Excluded]);

    privacy.store(false, Ordering::SeqCst);
    wait_until(|| {
        primary.mode() == CursorCaptureMode::Embedded
            && subordinate.mode() == CursorCaptureMode::Embedded
            && !registry.has_pending_capture_reconcile()
    })
    .await;
    assert_eq!(
        primary.commands(),
        vec![CursorCaptureMode::Excluded, CursorCaptureMode::Embedded]
    );
    assert_eq!(
        subordinate.commands(),
        vec![CursorCaptureMode::Excluded, CursorCaptureMode::Embedded]
    );
    cancel.cancel();
    worker.await.expect("fanout worker exits");
}

#[tokio::test]
async fn permanent_fallback_settles_once_without_retry_loop() {
    let registry: HostCursorRegistry = registry("DXGI", true);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _) = snapshot(&mailbox, CursorCaptureMode::Excluded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone()));
    let controller = PermanentFallback::new();
    let cancel = CancellationToken::new();
    let worker_registry = registry.clone();
    let worker_controller = controller.clone();
    let identity = initial_snapshot.identity;
    let worker = tokio::spawn(run_capture_reconciliation_worker(
        worker_registry.clone(),
        || false,
        move || {
            let _ = worker_registry.reconcile_primary_capture_with(
                1,
                generation,
                identity,
                &worker_controller,
            );
        },
        cancel.clone(),
        Duration::from_millis(10),
    ));
    wait_until(|| !registry.has_pending_capture_reconcile()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(controller.command_count(), 1);
    assert_eq!(registry.actual_capture_mode(1), CursorCaptureMode::Excluded);
    cancel.cancel();
    worker.await.expect("fallback worker exits");
}

#[tokio::test]
async fn permanent_non_sck_invalid_state_settles_once() {
    let registry: HostCursorRegistry = registry("DXGI", true);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _) = snapshot(&mailbox, CursorCaptureMode::Excluded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone()));
    let controller = ScriptedErrorMode::new(CursorCaptureMode::Excluded, true, 0);
    let cancel = CancellationToken::new();
    let worker_registry = registry.clone();
    let worker_controller = controller.clone();
    let identity = initial_snapshot.identity;
    let worker = tokio::spawn(run_capture_reconciliation_worker(
        worker_registry.clone(),
        || false,
        move || {
            let _ = worker_registry.reconcile_primary_capture_with(
                1,
                generation,
                identity,
                &worker_controller,
            );
        },
        cancel.clone(),
        Duration::from_millis(10),
    ));
    wait_until(|| !registry.has_pending_capture_reconcile()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        controller.mode_and_commands(),
        (CursorCaptureMode::Excluded, 1)
    );
    cancel.cancel();
    worker.await.expect("permanent rejection worker exits");
}

#[tokio::test]
async fn transient_media_error_retries_and_converges() {
    let registry: HostCursorRegistry = registry("SCK", true);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _) = snapshot(&mailbox, CursorCaptureMode::Excluded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone()));
    let controller = ScriptedErrorMode::new(CursorCaptureMode::Excluded, false, 1);
    let cancel = CancellationToken::new();
    let worker_registry = registry.clone();
    let worker_controller = controller.clone();
    let identity = initial_snapshot.identity;
    let worker = tokio::spawn(run_capture_reconciliation_worker(
        worker_registry.clone(),
        || false,
        move || {
            let _ = worker_registry.reconcile_primary_capture_with(
                1,
                generation,
                identity,
                &worker_controller,
            );
        },
        cancel.clone(),
        Duration::from_millis(10),
    ));
    wait_until(|| {
        controller.mode_and_commands().0 == CursorCaptureMode::Embedded
            && !registry.has_pending_capture_reconcile()
    })
    .await;
    assert_eq!(
        controller.mode_and_commands(),
        (CursorCaptureMode::Embedded, 2)
    );
    cancel.cancel();
    worker.await.expect("transient retry worker exits");
}
