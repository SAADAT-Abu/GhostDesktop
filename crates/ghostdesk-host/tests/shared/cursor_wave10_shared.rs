//! @author kongweiguang

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ghostdesk_application::{AppError, CursorCaptureMode, CursorMode};
use ghostdesk_media::CursorMailbox;

use super::shared_contract::host_cursor::{CursorModeController, HostCursorRegistry};
use super::shared_contract::{next_generation, registry, snapshot};

#[derive(Clone)]
struct ScriptedMode {
    state: Arc<Mutex<(u64, CursorCaptureMode)>>,
    fail_next: Arc<AtomicBool>,
    commands: Arc<Mutex<Vec<CursorCaptureMode>>>,
}

impl ScriptedMode {
    fn new(mode: CursorCaptureMode) -> Self {
        Self {
            state: Arc::new(Mutex::new((0, mode))),
            fail_next: Arc::new(AtomicBool::new(false)),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn fail_next(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    fn mode(&self) -> CursorCaptureMode {
        self.state.lock().unwrap().1
    }

    fn commands(&self) -> Vec<CursorCaptureMode> {
        self.commands.lock().unwrap().clone()
    }
}

impl CursorModeController for ScriptedMode {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.commands.lock().unwrap().push(mode);
        if self.fail_next.swap(false, Ordering::SeqCst) {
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

#[test]
fn replacement_installation_rearms_active_privacy_policy() {
    let registry: HostCursorRegistry = registry("SCK", true);
    let old_mailbox = Arc::new(CursorMailbox::new());
    let (old_snapshot, _feed) = snapshot(&old_mailbox, CursorCaptureMode::Embedded, 0, 1);
    let old_generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, old_generation, old_snapshot.clone(),));
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let old_runner = ScriptedMode::new(CursorCaptureMode::Embedded);
    assert!(registry.reconcile_primary_capture_with(
        1,
        old_generation,
        old_snapshot.identity,
        &old_runner,
    ));
    assert!(!registry.has_pending_capture_reconcile());
    registry.set_privacy_active(true);
    assert!(registry.reconcile_primary_capture_with(
        1,
        old_generation,
        old_snapshot.identity,
        &old_runner,
    ));
    assert_eq!(old_runner.commands(), vec![CursorCaptureMode::Excluded]);
    assert!(!registry.has_pending_capture_reconcile());

    let replacement_mailbox = Arc::new(CursorMailbox::new());
    let (replacement_snapshot, _replacement_feed) =
        snapshot(&replacement_mailbox, CursorCaptureMode::Embedded, 1, 2);
    let replacement_generation = next_generation();
    assert!(registry.attach_primary_runner_with_generation(
        1,
        replacement_generation,
        replacement_snapshot.clone(),
    ));
    assert!(registry.has_pending_capture_reconcile());
    let replacement = ScriptedMode::new(CursorCaptureMode::Embedded);
    assert!(registry.reconcile_primary_capture_with(
        1,
        replacement_generation,
        replacement_snapshot.identity,
        &replacement,
    ));
    assert_eq!(replacement.commands(), vec![CursorCaptureMode::Excluded]);
    assert_eq!(replacement.mode(), CursorCaptureMode::Excluded);
    assert!(!registry.has_pending_capture_reconcile());
}

#[test]
fn failed_policy_application_keeps_pending_until_retry_succeeds() {
    let registry: HostCursorRegistry = registry("SCK", true);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _feed) = snapshot(&mailbox, CursorCaptureMode::Embedded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone(),));
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let controller = ScriptedMode::new(CursorCaptureMode::Embedded);
    assert!(registry.reconcile_primary_capture_with(
        1,
        generation,
        initial_snapshot.identity,
        &controller,
    ));
    assert!(!registry.has_pending_capture_reconcile());

    controller.fail_next();
    registry.set_privacy_active(true);
    assert!(!registry.reconcile_primary_capture_with(
        1,
        generation,
        initial_snapshot.identity,
        &controller,
    ));
    assert!(registry.has_pending_capture_reconcile());
    assert_eq!(controller.mode(), CursorCaptureMode::Embedded);
    assert_eq!(controller.commands(), vec![CursorCaptureMode::Excluded]);

    assert!(registry.reconcile_primary_capture_with(
        1,
        generation,
        initial_snapshot.identity,
        &controller,
    ));
    assert_eq!(controller.mode(), CursorCaptureMode::Excluded);
    assert_eq!(
        controller.commands(),
        vec![CursorCaptureMode::Excluded, CursorCaptureMode::Excluded]
    );
    assert!(!registry.has_pending_capture_reconcile());
}

#[test]
fn newer_policy_revision_prevents_stale_acknowledgement_clear() {
    let registry: HostCursorRegistry = registry("SCK", true);
    let mailbox = Arc::new(CursorMailbox::new());
    let (initial_snapshot, _feed) = snapshot(&mailbox, CursorCaptureMode::Excluded, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, initial_snapshot.clone(),));
    let controller = ScriptedMode::new(CursorCaptureMode::Excluded);
    assert!(registry.reconcile_primary_capture_with(
        1,
        generation,
        initial_snapshot.identity,
        &controller,
    ));
    assert!(!registry.has_pending_capture_reconcile());

    registry.set_requested_mode(CursorMode::RemoteRendered);
    let (_, applied_r1) = registry.apply_runner_cursor_mode(1, generation, &controller);
    assert_eq!(controller.mode(), CursorCaptureMode::Embedded);
    assert!(registry.set_privacy_active(true));
    assert!(registry.has_pending_capture_reconcile());
    assert!(!registry.clear_pending_capture_reconcile_after(
        1,
        generation,
        initial_snapshot.identity,
        applied_r1,
    ));
    assert!(registry.has_pending_capture_reconcile());

    assert!(registry.reconcile_primary_capture_with(
        1,
        generation,
        initial_snapshot.identity,
        &controller,
    ));
    assert_eq!(controller.mode(), CursorCaptureMode::Excluded);
    assert_eq!(
        controller.commands(),
        vec![CursorCaptureMode::Embedded, CursorCaptureMode::Excluded]
    );
    assert!(!registry.has_pending_capture_reconcile());
}
