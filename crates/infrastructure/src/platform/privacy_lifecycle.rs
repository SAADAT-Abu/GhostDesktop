//! @author kongweiguang

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_domain::PrivacyScreenMode;

pub type PrivacyStatePushCallback = Arc<dyn Fn() + Send + Sync>;

static PRIVACY_STATE_PUSH_CALLBACKS: OnceLock<Mutex<Vec<(u64, PrivacyStatePushCallback)>>> =
    OnceLock::new();
static NEXT_PUSH_CALLBACK_ID: AtomicU64 = AtomicU64::new(1);

pub fn register_privacy_state_push_callback(callback: PrivacyStatePushCallback) -> u64 {
    let id = NEXT_PUSH_CALLBACK_ID.fetch_add(1, Ordering::AcqRel);
    PRIVACY_STATE_PUSH_CALLBACKS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push((id, callback));
    id
}

pub fn unregister_privacy_state_push_callback(id: u64) {
    if let Some(slot) = PRIVACY_STATE_PUSH_CALLBACKS.get() {
        slot.lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(cb_id, _)| *cb_id != id);
    }
}

#[derive(Debug)]
pub struct PrivacyStatePushRegistration {
    id: u64,
}

impl PrivacyStatePushRegistration {
    pub fn new(callback: PrivacyStatePushCallback) -> Self {
        Self {
            id: register_privacy_state_push_callback(callback),
        }
    }
}

impl Drop for PrivacyStatePushRegistration {
    fn drop(&mut self) {
        unregister_privacy_state_push_callback(self.id);
    }
}

pub fn notify_privacy_state_push_callbacks() {
    let callbacks: Vec<_> = PRIVACY_STATE_PUSH_CALLBACKS
        .get()
        .map(|slot| {
            slot.lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|(_, cb)| Arc::clone(cb))
                .collect()
        })
        .unwrap_or_default();
    for callback in callbacks {
        callback();
    }
}

pub const PRIVACY_TRANSITION_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PrivacyLifecyclePhase {
    #[default]
    Off,
    Enabling,
    Active,
    Disabling,
    RecoveryPending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum PrivacyResource {
    CurtainWindows,
    PhysicalDisplayTakeover,
    VirtualDisplaySlot,
    CursorHidden,
    InputLockReference,
    CcdWatchdog,
    CursorWatchdog,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PrivacyResourceLedger {
    active: BTreeSet<PrivacyResource>,
    recovery: BTreeSet<PrivacyResource>,
}

impl PrivacyResourceLedger {
    pub const fn empty() -> Self {
        Self {
            active: BTreeSet::new(),
            recovery: BTreeSet::new(),
        }
    }

    pub fn activate(&mut self, resource: PrivacyResource) {
        self.recovery.remove(&resource);
        self.active.insert(resource);
    }

    pub fn begin_recovery(&mut self, resource: PrivacyResource) {
        self.active.remove(&resource);
        self.recovery.insert(resource);
    }

    pub fn begin_all_recovery(&mut self) {
        self.recovery.append(&mut self.active);
    }

    pub fn confirm_recovered(&mut self, resource: PrivacyResource) {
        self.active.remove(&resource);
        self.recovery.remove(&resource);
    }

    pub fn has_active_resource(&self, resource: PrivacyResource) -> bool {
        self.active.contains(&resource)
    }

    pub fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    pub fn has_recovery(&self) -> bool {
        !self.recovery.is_empty()
    }

    pub fn needs_cleanup_on_exit(&self) -> bool {
        self.has_active() || self.has_recovery()
    }

    pub fn active_resources(&self) -> Vec<PrivacyResource> {
        self.active.iter().copied().collect()
    }

    pub fn pending_recovery_resources(&self) -> Vec<PrivacyResource> {
        self.recovery.iter().copied().collect()
    }

    pub fn clear_confirmed(&mut self) {
        self.active.clear();
        self.recovery.clear();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrivacyTransitionToken {
    pub generation: u64,
    pub requested: PrivacyScreenMode,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrivacyCompletionDecision {
    Applied {
        phase: PrivacyLifecyclePhase,
        effective: PrivacyScreenMode,
    },
    CompensateOff {
        generation: u64,
        reason: String,
    },
    Failed {
        phase: PrivacyLifecyclePhase,
        error: String,
    },
}

#[derive(Clone, Debug)]
pub struct PrivacyLifecycleController {
    phase: PrivacyLifecyclePhase,
    generation: u64,
    target: PrivacyScreenMode,
    effective: PrivacyScreenMode,
    ledger: PrivacyResourceLedger,
    last_error: Option<String>,
    last_activity: Option<Instant>,
}

impl Default for PrivacyLifecycleController {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivacyLifecycleController {
    pub const fn new() -> Self {
        Self {
            phase: PrivacyLifecyclePhase::Off,
            generation: 0,
            target: PrivacyScreenMode::Off,
            effective: PrivacyScreenMode::Off,
            ledger: PrivacyResourceLedger::empty(),
            last_error: None,
            last_activity: None,
        }
    }

    pub const fn phase(&self) -> PrivacyLifecyclePhase {
        self.phase
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn target(&self) -> PrivacyScreenMode {
        self.target
    }

    pub const fn effective_mode(&self) -> PrivacyScreenMode {
        self.effective
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub const fn last_activity(&self) -> Option<Instant> {
        self.last_activity
    }

    pub const fn ledger(&self) -> &PrivacyResourceLedger {
        &self.ledger
    }

    pub fn has_active_resources(&self) -> bool {
        self.ledger.has_active()
    }

    pub fn recovery_pending(&self) -> bool {
        self.phase == PrivacyLifecyclePhase::RecoveryPending || self.ledger.has_recovery()
    }

    pub fn needs_cleanup_on_exit(&self) -> bool {
        self.phase != PrivacyLifecyclePhase::Off
            || self.target != PrivacyScreenMode::Off
            || self.ledger.needs_cleanup_on_exit()
    }

    pub fn begin(&mut self, requested: PrivacyScreenMode, now: Instant) -> PrivacyTransitionToken {
        self.generation = self.generation.saturating_add(1);
        self.target = requested;
        self.last_error = None;
        self.last_activity = Some(now);
        self.phase = if requested == PrivacyScreenMode::Off {
            PrivacyLifecyclePhase::Disabling
        } else {
            PrivacyLifecyclePhase::Enabling
        };
        PrivacyTransitionToken {
            generation: self.generation,
            requested,
        }
    }

    pub fn activate_resource(&mut self, resource: PrivacyResource) {
        self.ledger.activate(resource);
    }

    pub fn begin_resource_recovery(&mut self, resource: PrivacyResource) {
        self.ledger.begin_recovery(resource);
    }

    pub fn begin_all_recovery(&mut self) {
        self.ledger.begin_all_recovery();
    }

    pub fn confirm_resource_recovered(&mut self, resource: PrivacyResource) {
        self.ledger.confirm_recovered(resource);
    }

    pub fn has_active_resource(&self, resource: PrivacyResource) -> bool {
        self.ledger.has_active_resource(resource)
    }

    pub fn abort_uncommitted(&mut self, token: PrivacyTransitionToken) {
        if token.generation != self.generation
            || !matches!(
                self.phase,
                PrivacyLifecyclePhase::Enabling | PrivacyLifecyclePhase::Disabling
            )
        {
            return;
        }
        self.last_error = None;
        if self.ledger.has_recovery() {
            self.target = PrivacyScreenMode::Off;
            self.phase = PrivacyLifecyclePhase::RecoveryPending;
        } else {
            self.target = self.effective;
            self.phase = if self.effective == PrivacyScreenMode::Off {
                PrivacyLifecyclePhase::Off
            } else {
                PrivacyLifecyclePhase::Active
            };
        }
    }

    pub fn complete(
        &mut self,
        token: PrivacyTransitionToken,
        result: Result<PrivacyScreenMode, String>,
        now: Instant,
    ) -> PrivacyCompletionDecision {
        self.last_activity = Some(now);
        let stale_generation = token.generation != self.generation;
        let target_revoked =
            token.requested != PrivacyScreenMode::Off && self.target == PrivacyScreenMode::Off;
        if stale_generation || target_revoked {
            self.target = PrivacyScreenMode::Off;
            self.generation = self.generation.saturating_add(1);
            self.ledger.begin_all_recovery();
            self.phase = PrivacyLifecyclePhase::RecoveryPending;
            let reason = if stale_generation {
                "The privacy screen command generation has expired; closing immediately as compensation"
            } else {
                "The privacy screen target switched to Off; closing immediately as compensation"
            };
            self.last_error = Some(reason.to_owned());
            return PrivacyCompletionDecision::CompensateOff {
                generation: self.generation,
                reason: reason.to_owned(),
            };
        }
        match result {
            Ok(actual) => {
                if token.requested == PrivacyScreenMode::Off {
                    if actual == PrivacyScreenMode::Off && !self.ledger.needs_cleanup_on_exit() {
                        self.phase = PrivacyLifecyclePhase::Off;
                        self.effective = PrivacyScreenMode::Off;
                        self.target = PrivacyScreenMode::Off;
                        self.last_error = None;
                    } else {
                        self.target = PrivacyScreenMode::Off;
                        self.ledger.begin_all_recovery();
                        self.phase = PrivacyLifecyclePhase::RecoveryPending;
                        if actual == PrivacyScreenMode::Off {
                            self.effective = PrivacyScreenMode::Off;
                        }
                    }
                    PrivacyCompletionDecision::Applied {
                        phase: self.phase,
                        effective: self.effective,
                    }
                } else if actual == PrivacyScreenMode::Off {
                    self.target = PrivacyScreenMode::Off;
                    self.ledger.begin_all_recovery();
                    self.effective = PrivacyScreenMode::Off;
                    self.phase = PrivacyLifecyclePhase::RecoveryPending;
                    PrivacyCompletionDecision::Applied {
                        phase: self.phase,
                        effective: self.effective,
                    }
                } else {
                    self.effective = actual;
                    self.phase = PrivacyLifecyclePhase::Active;
                    self.last_error = None;
                    PrivacyCompletionDecision::Applied {
                        phase: self.phase,
                        effective: self.effective,
                    }
                }
            }
            Err(error) => {
                self.target = PrivacyScreenMode::Off;
                self.last_error = Some(error.clone());
                self.ledger.begin_all_recovery();
                self.phase = PrivacyLifecyclePhase::RecoveryPending;
                PrivacyCompletionDecision::Failed {
                    phase: self.phase,
                    error,
                }
            }
        }
    }

    pub fn force_target_off(&mut self, reason: &str, now: Instant) -> PrivacyTransitionToken {
        self.generation = self.generation.saturating_add(1);
        self.target = PrivacyScreenMode::Off;
        self.last_error = Some(reason.to_owned());
        self.last_activity = Some(now);
        self.ledger.begin_all_recovery();
        self.phase = PrivacyLifecyclePhase::RecoveryPending;
        PrivacyTransitionToken {
            generation: self.generation,
            requested: PrivacyScreenMode::Off,
        }
    }

    pub fn note_emergency_exit(
        &mut self,
        cleanup_result: Result<(), String>,
        now: Instant,
    ) -> PrivacyLifecyclePhase {
        self.generation = self.generation.saturating_add(1);
        self.target = PrivacyScreenMode::Off;
        self.last_activity = Some(now);
        match cleanup_result {
            Ok(()) if !self.ledger.needs_cleanup_on_exit() => {
                self.phase = PrivacyLifecyclePhase::Off;
                self.effective = PrivacyScreenMode::Off;
                self.last_error = None;
            }
            Ok(()) => {
                self.phase = PrivacyLifecyclePhase::RecoveryPending;
                self.last_error = Some(
                    "Some privacy screen resources have not been confirmed as restored".to_owned(),
                );
            }
            Err(error) => {
                self.phase = PrivacyLifecyclePhase::RecoveryPending;
                self.last_error = Some(error);
            }
        }
        self.phase
    }

    pub fn note_recovery_attempt(
        &mut self,
        result: Result<(), String>,
        now: Instant,
    ) -> PrivacyLifecyclePhase {
        self.last_activity = Some(now);
        if self.target == PrivacyScreenMode::Off
            && result.is_ok()
            && !self.ledger.needs_cleanup_on_exit()
        {
            self.phase = PrivacyLifecyclePhase::Off;
            self.effective = PrivacyScreenMode::Off;
            self.last_error = None;
        } else {
            self.phase = PrivacyLifecyclePhase::RecoveryPending;
            if let Err(error) = result {
                self.last_error = Some(error);
            }
        }
        self.phase
    }

    pub fn can_apply(&self, token: PrivacyTransitionToken) -> bool {
        token.generation == self.generation && self.target == token.requested
    }

    pub fn note_layout_committed(&mut self, actual: PrivacyScreenMode, now: Instant) {
        if self.target == PrivacyScreenMode::Off || actual == PrivacyScreenMode::Off {
            return;
        }
        self.last_activity = Some(now);
        self.effective = actual;
        self.phase = PrivacyLifecyclePhase::Active;
        self.last_error = None;
        self.ledger.activate(PrivacyResource::CurtainWindows);
    }

    pub fn note_mode_downgraded(&mut self, actual: PrivacyScreenMode, now: Instant) {
        if self.target == PrivacyScreenMode::Off || actual == PrivacyScreenMode::Off {
            return;
        }
        self.last_activity = Some(now);
        self.effective = actual;
        if actual != PrivacyScreenMode::MonitorPowerOff {
            self.ledger
                .confirm_recovered(PrivacyResource::PhysicalDisplayTakeover);
            self.ledger.confirm_recovered(PrivacyResource::CcdWatchdog);
        }
    }

    pub fn note_layout_failure(&mut self, reason: impl Into<String>, now: Instant) {
        self.last_activity = Some(now);
        self.last_error = Some(reason.into());
        self.ledger.begin_recovery(PrivacyResource::CurtainWindows);
        self.phase = PrivacyLifecyclePhase::RecoveryPending;
    }

    pub fn layout_commit_allowed(&self) -> bool {
        self.target != PrivacyScreenMode::Off
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct DisplayCoverageBounds {
    pub display_id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl DisplayCoverageBounds {
    pub const fn by_display_id(display_id: u32) -> Self {
        Self {
            display_id,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }
    }

    pub const fn new(display_id: u32, x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            display_id,
            x,
            y,
            width,
            height,
        }
    }

    pub fn covers(&self, target: &Self) -> bool {
        let id_matches =
            self.display_id == 0 || target.display_id == 0 || self.display_id == target.display_id;
        if !id_matches {
            return false;
        }
        if (self.width == 0 && self.height == 0) || (target.width == 0 && target.height == 0) {
            return true;
        }
        let self_left = i64::from(self.x);
        let self_top = i64::from(self.y);
        let self_right = self_left + i64::from(self.width);
        let self_bottom = self_top + i64::from(self.height);
        let target_left = i64::from(target.x);
        let target_top = i64::from(target.y);
        let target_right = target_left + i64::from(target.width);
        let target_bottom = target_top + i64::from(target.height);
        self_left <= target_left
            && self_top <= target_top
            && self_right >= target_right
            && self_bottom >= target_bottom
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutSyncFailureAction {
    RollbackToPreviousWindows,
    PreserveFullCoverageAndResync,
}

pub fn current_screens_covered_by(
    current_screens: &[DisplayCoverageBounds],
    covered_windows: &[DisplayCoverageBounds],
) -> bool {
    if current_screens.is_empty() || covered_windows.is_empty() {
        return false;
    }
    current_screens
        .iter()
        .all(|screen| covered_windows.iter().any(|window| window.covers(screen)))
}

pub fn decide_layout_sync_failure_action(
    old_covered: &[DisplayCoverageBounds],
    current_screens: &[DisplayCoverageBounds],
) -> LayoutSyncFailureAction {
    if current_screens_covered_by(current_screens, old_covered) {
        LayoutSyncFailureAction::RollbackToPreviousWindows
    } else {
        LayoutSyncFailureAction::PreserveFullCoverageAndResync
    }
}

pub const MAC_PRIVACY_LAYOUT_RESYNC_MAX_ATTEMPTS: u32 = 6;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacLayoutResyncStateMachine {
    pending: bool,
    target_epoch: u64,
    window_ids: Vec<u32>,
    attempts: u32,
    max_attempts: u32,
    base_backoff: Duration,
    max_backoff: Duration,
    last_error: Option<String>,
}

impl Default for MacLayoutResyncStateMachine {
    fn default() -> Self {
        Self::new(
            MAC_PRIVACY_LAYOUT_RESYNC_MAX_ATTEMPTS,
            Duration::from_millis(50),
            Duration::from_secs(1),
        )
    }
}

impl MacLayoutResyncStateMachine {
    pub fn new(max_attempts: u32, base_backoff: Duration, max_backoff: Duration) -> Self {
        Self {
            pending: false,
            target_epoch: 0,
            window_ids: Vec::new(),
            attempts: 0,
            max_attempts: max_attempts.max(1),
            base_backoff,
            max_backoff: max_backoff.max(base_backoff),
            last_error: None,
        }
    }

    pub fn schedule(&mut self, epoch: u64, window_ids: Vec<u32>, reason: Option<String>) {
        if epoch == 0 {
            return;
        }
        self.pending = true;
        self.target_epoch = epoch;
        self.window_ids = window_ids;
        self.attempts = 0;
        self.last_error = reason;
    }

    pub const fn is_pending(&self) -> bool {
        self.pending && self.attempts < self.max_attempts
    }

    pub const fn target_epoch(&self) -> u64 {
        self.target_epoch
    }

    pub const fn attempts(&self) -> u32 {
        self.attempts
    }

    pub const fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn window_ids(&self) -> &[u32] {
        &self.window_ids
    }

    pub fn next_backoff(&self) -> Duration {
        let shift = self.attempts.min(16);
        let factor = 1u32 << shift;
        self.base_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }

    pub fn mark_succeeded(&mut self, epoch: u64) -> bool {
        if !self.pending || epoch != self.target_epoch {
            return false;
        }
        self.pending = false;
        self.attempts = 0;
        self.window_ids.clear();
        self.last_error = None;
        true
    }

    pub fn mark_failed(&mut self, epoch: u64, error: impl Into<String>) -> bool {
        if !self.pending || epoch != self.target_epoch {
            return false;
        }
        self.attempts = self.attempts.saturating_add(1);
        self.last_error = Some(error.into());
        if self.attempts >= self.max_attempts {
            self.pending = false;
            return false;
        }
        true
    }

    pub fn cancel(&mut self) {
        self.pending = false;
        self.target_epoch = 0;
        self.attempts = 0;
        self.window_ids.clear();
        self.last_error = None;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurtainSlotInitialVisibility {
    DeferredHidden,
    ImmediateOpaque,
}

impl CurtainSlotInitialVisibility {
    pub const fn alpha_value(self) -> f64 {
        match self {
            Self::DeferredHidden => 0.0,
            Self::ImmediateOpaque => 1.0,
        }
    }
}

pub fn decide_curtain_slot_initial_visibility(
    curtain_already_revealed: bool,
    previously_covered: &[DisplayCoverageBounds],
    screen: &DisplayCoverageBounds,
) -> CurtainSlotInitialVisibility {
    if !curtain_already_revealed {
        return CurtainSlotInitialVisibility::DeferredHidden;
    }
    if previously_covered.iter().any(|prev| prev.covers(screen)) {
        CurtainSlotInitialVisibility::DeferredHidden
    } else {
        CurtainSlotInitialVisibility::ImmediateOpaque
    }
}

pub fn plan_curtain_slot_initial_visibilities(
    curtain_already_revealed: bool,
    previously_covered: &[DisplayCoverageBounds],
    current_screens: &[DisplayCoverageBounds],
) -> Vec<(DisplayCoverageBounds, CurtainSlotInitialVisibility)> {
    current_screens
        .iter()
        .copied()
        .map(|screen| {
            let policy = decide_curtain_slot_initial_visibility(
                curtain_already_revealed,
                previously_covered,
                &screen,
            );
            (screen, policy)
        })
        .collect()
}
