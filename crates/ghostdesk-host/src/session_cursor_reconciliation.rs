// @author kongweiguang

const SCK_CURSOR_CONFIG_INDETERMINATE_MARKER: &str =
    "The ScreenCaptureKit cursor config result is uncertain";

pub(crate) fn is_retryable_cursor_capture_error(error: &AppError) -> bool {
    match error {
        AppError::Timeout(_) | AppError::Media(_) => true,
        AppError::InvalidState(message) => message.contains(SCK_CURSOR_CONFIG_INDETERMINATE_MARKER),
        _ => false,
    }
}

impl CursorModeController for HostCursorCommandHandle {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.set_cursor_capture_mode(mode)
    }

    fn applied_state(&self) -> (u64, CursorCaptureMode) {
        self.applied_cursor_capture_state()
    }
}

fn refresh_pending_capture_reconcile_locked(state: &mut CursorRegistryState) {
    let desired = state.desired_policy_revision;
    let live = |stream: &CursorStreamState| {
        stream.runner_identity != 0 && stream.reconciled_policy_revision < desired
    };
    let primary_live = state
        .primary
        .as_ref()
        .filter(|stream| stream.runner_identity != 0);
    let converged = primary_live.is_none_or(|stream| stream.reconciled_policy_revision >= desired)
        && !state.displays.values().any(live);
    if converged && state.pending_display_switch.is_none() {
        state.pending_capture_reconcile = false;
    }
}

pub(crate) struct ProvisionalCursorGuard {
    registry: HostCursorRegistry,
    display_id: u16,
    committed: bool,
}

impl ProvisionalCursorGuard {
    pub(crate) fn new(registry: HostCursorRegistry, display_id: u16) -> Self {
        Self {
            registry,
            display_id,
            committed: false,
        }
    }

    pub(crate) fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for ProvisionalCursorGuard {
    fn drop(&mut self) {
        if !self.committed {
            self.registry.remove_provisional_display(self.display_id);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureReconcileOutcome {
    Applied { policy_revision: u64 },
    Deferred,
    Failed,
}

impl CursorModeController for HostMediaRunner {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError> {
        self.set_cursor_capture_mode(mode)
    }

    fn applied_state(&self) -> (u64, CursorCaptureMode) {
        self.applied_cursor_capture_state()
    }
}

impl HostCursorRegistry {
    pub(crate) fn privacy_active(&self) -> bool {
        self.lock().privacy_active
    }

    pub(crate) fn has_pending_capture_reconcile(&self) -> bool {
        self.lock().pending_capture_reconcile
    }

    pub(crate) fn remove_provisional_display(&self, display_id: u16) {
        let mut state = self.lock();
        let removable = state
            .displays
            .get(&display_id)
            .is_some_and(|stream| stream.runner_identity == 0);
        if removable {
            state.displays.remove(&display_id);
            refresh_pending_capture_reconcile_locked(&mut state);
            drop(state);
            self.changed.notify_one();
        }
    }

    pub(crate) fn prune_displays_not_in(&self, active_ids: &HashSet<u16>) {
        let mut state = self.lock();
        let before = state.displays.len();
        state
            .displays
            .retain(|display_id, _| active_ids.contains(display_id));
        if state.displays.len() != before {
            refresh_pending_capture_reconcile_locked(&mut state);
            drop(state);
            self.changed.notify_one();
        }
    }

    pub(crate) fn reconcile_primary_capture_with(
        &self,
        display_id: u16,
        generation: u64,
        runner_identity: u64,
        runner: &dyn CursorModeController,
    ) -> bool {
        if !self.has_pending_capture_reconcile()
            || !self.runner_binding_matches(display_id, generation, runner_identity)
        {
            return false;
        }
        let (_, outcome) = self.apply_runner_cursor_mode(display_id, generation, runner);
        self.clear_pending_capture_reconcile_after(display_id, generation, runner_identity, outcome)
    }

    pub(crate) fn clear_pending_capture_reconcile_after(
        &self,
        display_id: u16,
        generation: u64,
        runner_identity: u64,
        outcome: CaptureReconcileOutcome,
    ) -> bool {
        let CaptureReconcileOutcome::Applied { policy_revision } = outcome else {
            return false;
        };
        let mut state = self.lock();
        if !state.pending_capture_reconcile
            || state.pending_display_switch.is_some()
            || state.desired_policy_revision != policy_revision
        {
            return false;
        }
        let matches = Self::stream_mut(&mut state, display_id).is_some_and(|stream| {
            if stream.runner_generation != generation || stream.runner_identity != runner_identity {
                return false;
            }
            stream.reconciled_policy_revision =
                stream.reconciled_policy_revision.max(policy_revision);
            true
        });
        if matches {
            refresh_pending_capture_reconcile_locked(&mut state);
        }
        matches
    }
}

impl HostCursorRegistry {
    pub(crate) fn apply_runner_cursor_mode(
        &self,
        display_id: u16,
        generation: u64,
        runner: &dyn CursorModeController,
    ) -> (Vec<ControlMessage>, CaptureReconcileOutcome) {
        let mut outcome = CaptureReconcileOutcome::Failed;
        for _ in 0..8 {
            let (decision, policy_revision) = {
                let mut state = self.lock();
                let policy_revision = state.desired_policy_revision;
                let decision = Self::begin_capture_command(
                    &mut state,
                    display_id,
                    generation,
                    runner.applied_state(),
                );
                (decision, policy_revision)
            };
            match decision {
                CaptureDecision::Wait => {
                    outcome = CaptureReconcileOutcome::Deferred;
                    break;
                }
                CaptureDecision::Reconcile => {
                    outcome = CaptureReconcileOutcome::Applied { policy_revision };
                    break;
                }
                CaptureDecision::Send(mode) => match runner.set_mode(mode) {
                    Ok(actual) => {
                        let (observed_revision, observed_mode) = runner.applied_state();
                        let applied = if observed_mode == actual {
                            (observed_revision, actual)
                        } else {
                            (observed_revision.saturating_add(1), actual)
                        };
                        let current_revision = {
                            let mut state = self.lock();
                            Self::complete_capture_command(
                                &mut state, display_id, generation, applied, true,
                            );
                            state.desired_policy_revision
                        };
                        self.changed.notify_one();
                        if current_revision == policy_revision {
                            outcome = CaptureReconcileOutcome::Applied { policy_revision };
                            break;
                        }
                    }
                    Err(error) if is_retryable_cursor_capture_error(&error) => {
                        let applied = runner.applied_state();
                        let mut state = self.lock();
                        Self::complete_capture_command(
                            &mut state, display_id, generation, applied, false,
                        );
                        drop(state);
                        self.changed.notify_one();
                        outcome = CaptureReconcileOutcome::Failed;
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(
                            display_id,
                            error = %error,
                            "The cursor capture backend permanently refuses runtime hot switching; keeping the current presentation and settling the policy generation"
                        );
                        let applied = runner.applied_state();
                        let mut state = self.lock();
                        Self::complete_capture_command(
                            &mut state, display_id, generation, applied, true,
                        );
                        drop(state);
                        self.changed.notify_one();
                        outcome = CaptureReconcileOutcome::Applied { policy_revision };
                        break;
                    }
                },
            }
        }
        (Vec::new(), outcome)
    }
}

pub(crate) async fn run_capture_reconciliation_worker<P, R>(
    cursor: HostCursorRegistry,
    privacy_active: P,
    reconcile: R,
    cancel: CancellationToken,
    initial_backoff: Duration,
) where
    P: Fn() -> bool + Send + 'static,
    R: Fn() + Send + Sync + 'static,
{
    let initial = initial_backoff.max(Duration::from_millis(1));
    let reconcile = Arc::new(reconcile);
    let max_backoff = Duration::from_secs(1);
    let mut backoff = initial;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let observed = privacy_active();
        if observed != cursor.privacy_active() {
            let _ = cursor.set_privacy_active(observed);
        }
        if cursor.has_pending_capture_reconcile() {
            let action = Arc::clone(&reconcile);
            let blocking = tokio::task::spawn_blocking(move || action());
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = blocking => {},
            }
        }
        let wait = if cursor.has_pending_capture_reconcile() {
            let current = backoff;
            backoff = backoff.saturating_mul(2).min(max_backoff);
            current
        } else {
            backoff = initial;
            initial
        };
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = cursor.reconcile_notify.notified() => {},
            _ = tokio::time::sleep(wait) => {},
        }
    }
}
