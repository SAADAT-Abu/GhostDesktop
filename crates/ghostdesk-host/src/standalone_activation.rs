//! @author kongweiguang

use ghostdesk_application::host::standalone_app::WindowSession;
use ghostdesk_protocol::AppWindowPauseReason as Pause;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const ACTIVATION_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);

static NEXT_ACTIVATION_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_request_id() -> u64 {
    NEXT_ACTIVATION_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivationCommand {
    Focus,
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivationWindowInstance {
    pub handle: u64,
    pub pid: u32,
    pub process_create_time_100ns: u64,
}

impl ActivationWindowInstance {
    pub(crate) fn from_token(token: &ghostdesk_application::WindowInstanceToken) -> Option<Self> {
        (token.handle.0 != 0 && token.pid != 0 && token.process_create_time_100ns != 0).then_some(
            Self {
                handle: token.handle.0,
                pid: token.pid,
                process_create_time_100ns: token.process_create_time_100ns,
            },
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivationRequest {
    pub request_id: u64,
    pub window_id: u64,
    pub generation: u64,
    pub handle: u64,
    pub window_instance: ActivationWindowInstance,
    pub command: ActivationCommand,
}

pub(crate) struct ActivationHooks<'a> {
    pub is_foreground: Box<dyn Fn(u64) -> bool + 'a>,
    pub is_iconic: Box<dyn Fn(u64) -> bool + 'a>,
    pub show_restore: Box<dyn Fn(u64) + 'a>,
    pub set_foreground: Box<dyn Fn(ActivationRequest, Instant) -> bool + 'a>,
    pub occluded: Box<dyn Fn(u64) -> bool + 'a>,
}

pub(crate) fn current_generation(session: &WindowSession, window_id: u64) -> Option<u64> {
    session
        .catalog()
        .find(|item| item.window_id == window_id)
        .map(|item| item.generation)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivationEffect {
    Confirmed {
        window_id: u64,
        generation: u64,
    },
    Failed {
        window_id: u64,
        generation: u64,
        reason: Pause,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivationOutcome {
    pub succeeded: bool,
    pub reason: Pause,
}

impl ActivationOutcome {
    pub(crate) const fn succeeded() -> Self {
        Self {
            succeeded: true,
            reason: Pause::FocusLost,
        }
    }

    pub(crate) const fn failed(reason: Pause) -> Self {
        Self {
            succeeded: false,
            reason,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingActivation {
    request_id: u64,
    window_id: u64,
    generation: u64,
    handle: u64,
    window_instance: ActivationWindowInstance,
    command: ActivationCommand,
    started_at: Instant,
    foreground_issued: bool,
}

impl PendingActivation {
    fn request(&self) -> ActivationRequest {
        ActivationRequest {
            request_id: self.request_id,
            window_id: self.window_id,
            generation: self.generation,
            handle: self.handle,
            window_instance: self.window_instance,
            command: self.command,
        }
    }

    fn deadline(&self) -> Instant {
        self.started_at + ACTIVATION_CONFIRM_TIMEOUT
    }
}

#[derive(Default)]
pub(crate) struct ActivationController {
    pending: Option<PendingActivation>,
}

impl ActivationController {
    pub(crate) fn pending_request(&self) -> Option<ActivationRequest> {
        self.pending.map(|pending| pending.request())
    }

    pub(crate) fn pending_deadline(&self) -> Option<Instant> {
        self.pending.map(|pending| pending.deadline())
    }

    pub(crate) fn awaiting_restore(&self) -> bool {
        self.pending
            .is_some_and(|pending| !pending.foreground_issued)
    }

    pub(crate) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(crate) fn cancel_window(&mut self, window_id: u64) {
        if self
            .pending
            .is_some_and(|pending| pending.window_id == window_id)
        {
            self.pending = None;
        }
    }

    pub(crate) fn begin_async(
        &mut self,
        request: ActivationRequest,
        hooks: &ActivationHooks<'_>,
        now: Instant,
    ) -> Vec<ActivationEffect> {
        if let Some(pending) = self.pending {
            if pending.window_id == request.window_id
                && pending.generation == request.generation
                && pending.handle == request.handle
            {
                return Vec::new();
            }
            self.pending = None;
        }
        if (hooks.is_foreground)(request.handle) {
            return vec![ActivationEffect::Confirmed {
                window_id: request.window_id,
                generation: request.generation,
            }];
        }
        let pending = PendingActivation {
            request_id: request.request_id,
            window_id: request.window_id,
            generation: request.generation,
            handle: request.handle,
            window_instance: request.window_instance,
            command: request.command,
            started_at: now,
            foreground_issued: false,
        };
        if request.command == ActivationCommand::Restore && (hooks.is_iconic)(request.handle) {
            (hooks.show_restore)(request.handle);
            self.pending = Some(pending);
            return Vec::new();
        }
        self.attempt_foreground_async(pending, hooks)
    }

    fn attempt_foreground_async(
        &mut self,
        mut pending: PendingActivation,
        hooks: &ActivationHooks<'_>,
    ) -> Vec<ActivationEffect> {
        if !(hooks.set_foreground)(pending.request(), pending.deadline()) {
            self.pending = None;
            return vec![ActivationEffect::Failed {
                window_id: pending.window_id,
                generation: pending.generation,
                reason: Pause::FocusLost,
            }];
        }
        if (hooks.is_foreground)(pending.handle) {
            self.pending = None;
            return vec![ActivationEffect::Confirmed {
                window_id: pending.window_id,
                generation: pending.generation,
            }];
        }
        pending.foreground_issued = true;
        self.pending = Some(pending);
        Vec::new()
    }

    pub(crate) fn poll_async(
        &mut self,
        now: Instant,
        hooks: &ActivationHooks<'_>,
        result: Option<ActivationOutcome>,
    ) -> Vec<ActivationEffect> {
        let Some(pending) = self.pending else {
            return Vec::new();
        };
        if !pending.foreground_issued {
            if (hooks.is_iconic)(pending.handle) {
                if now >= pending.deadline() {
                    self.pending = None;
                    return vec![ActivationEffect::Failed {
                        window_id: pending.window_id,
                        generation: pending.generation,
                        reason: Pause::FocusLost,
                    }];
                }
                return Vec::new();
            }
            return self.attempt_foreground_async(pending, hooks);
        }
        if (hooks.is_foreground)(pending.handle) {
            self.pending = None;
            return vec![ActivationEffect::Confirmed {
                window_id: pending.window_id,
                generation: pending.generation,
            }];
        }
        if let Some(outcome) = result
            && !outcome.succeeded
        {
            self.pending = None;
            return vec![ActivationEffect::Failed {
                window_id: pending.window_id,
                generation: pending.generation,
                reason: outcome.reason,
            }];
        }
        if now >= pending.deadline() {
            self.pending = None;
            return vec![ActivationEffect::Failed {
                window_id: pending.window_id,
                generation: pending.generation,
                reason: result.map_or(Pause::FocusLost, |outcome| outcome.reason),
            }];
        }
        Vec::new()
    }
}

fn failure_reason(handle: u64, hooks: &ActivationHooks<'_>) -> Pause {
    if (hooks.occluded)(handle) {
        Pause::Occluded
    } else {
        Pause::FocusLost
    }
}

struct ThreadInputAttach {
    current: u32,
    other: u32,
    detach: Option<Box<dyn FnOnce(u32, u32)>>,
}

impl ThreadInputAttach {
    fn attach_with(
        current: u32,
        other: u32,
        attach: impl FnOnce(u32, u32) -> bool,
        detach: impl FnOnce(u32, u32) + 'static,
    ) -> Option<Self> {
        attach(current, other).then(|| Self {
            current,
            other,
            detach: Some(Box::new(detach)),
        })
    }
}

impl Drop for ThreadInputAttach {
    fn drop(&mut self) {
        if let Some(detach) = self.detach.take() {
            detach(self.current, self.other);
        }
    }
}

trait ZOrderBackend {
    fn set_topmost(&mut self, handle: u64, topmost: bool, async_window_pos: bool) -> bool;
    fn is_topmost(&self, handle: u64) -> bool;
    fn window_alive_and_same_instance(&self, instance: ActivationWindowInstance) -> bool;
    fn defer_cleanup(&mut self, instance: ActivationWindowInstance, original_topmost: bool);
    fn cleanup_pending(&self, instance: ActivationWindowInstance) -> bool;
    fn confirm_cleanup(&mut self, instance: ActivationWindowInstance) -> bool;
}

const TOPMOST_RECOVERY_BACKOFFS: [Duration; 4] = [
    Duration::from_millis(25),
    Duration::from_millis(75),
    Duration::from_millis(200),
    Duration::from_millis(500),
];

trait TopmostRecoveryOps: Send + Sync + 'static {
    fn is_same_alive_instance(&self, instance: ActivationWindowInstance) -> bool;
    fn is_topmost(&self, handle: u64) -> bool;
    fn try_clear_topmost(&self, handle: u64) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TopmostResidueEntry {
    instance: ActivationWindowInstance,
    attempts: usize,
    next_retry_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopmostCleanupStep {
    Cleared,
    StillTopmost,
    WindowGoneOrChanged,
}

struct TopmostRecoveryShared {
    entries: Mutex<BTreeMap<u64, TopmostResidueEntry>>,
    wake: Condvar,
    worker_running: AtomicBool,
    backoffs: Vec<Duration>,
    ops: Arc<dyn TopmostRecoveryOps>,
}

struct TopmostRecoveryCoordinator {
    shared: Arc<TopmostRecoveryShared>,
}

impl TopmostRecoveryCoordinator {
    fn new(ops: Arc<dyn TopmostRecoveryOps>) -> Self {
        Self::with_backoffs(ops, TOPMOST_RECOVERY_BACKOFFS.to_vec())
    }

    fn with_backoffs(ops: Arc<dyn TopmostRecoveryOps>, backoffs: Vec<Duration>) -> Self {
        Self {
            shared: Arc::new(TopmostRecoveryShared {
                entries: Mutex::new(BTreeMap::new()),
                wake: Condvar::new(),
                worker_running: AtomicBool::new(false),
                backoffs,
                ops,
            }),
        }
    }

    fn defer_cleanup(&self, instance: ActivationWindowInstance, original_topmost: bool) {
        if original_topmost
            || instance.handle == 0
            || instance.pid == 0
            || instance.process_create_time_100ns == 0
        {
            return;
        }
        let first_delay = self
            .shared
            .backoffs
            .first()
            .copied()
            .unwrap_or(Duration::from_millis(25));
        let next_retry_at = Instant::now() + first_delay;
        {
            let mut entries = self
                .shared
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            match entries.get_mut(&instance.handle) {
                Some(existing) if existing.instance == instance => {
                    existing.attempts = 0;
                    existing.next_retry_at = next_retry_at;
                }
                _ => {
                    entries.insert(
                        instance.handle,
                        TopmostResidueEntry {
                            instance,
                            attempts: 0,
                            next_retry_at,
                        },
                    );
                }
            }
        }
        self.shared.wake.notify_all();
        if self
            .shared
            .worker_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let shared = Arc::clone(&self.shared);
            if thread::Builder::new()
                .name("topmost-recovery".into())
                .spawn(move || Self::worker_loop(shared))
                .is_err()
            {
                self.shared.worker_running.store(false, Ordering::Release);
            }
        }
    }

    fn cleanup_pending(&self, instance: ActivationWindowInstance) -> bool {
        self.shared
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&instance.handle)
            .is_some_and(|entry| entry.instance == instance)
    }

    fn confirm_cleanup(&self, instance: ActivationWindowInstance) -> bool {
        let tracked = {
            let mut entries = self
                .shared
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let Some(existing) = entries.get(&instance.handle).copied() else {
                return true;
            };
            if existing.instance != instance {
                if !self.shared.ops.is_same_alive_instance(existing.instance) {
                    entries.remove(&instance.handle);
                    self.shared.wake.notify_all();
                }
                return true;
            }
            existing
        };
        match Self::attempt_cleanup(self.shared.ops.as_ref(), tracked.instance) {
            TopmostCleanupStep::Cleared | TopmostCleanupStep::WindowGoneOrChanged => {
                let mut entries = self
                    .shared
                    .entries
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if entries
                    .get(&tracked.instance.handle)
                    .is_some_and(|entry| entry.instance == tracked.instance)
                {
                    entries.remove(&tracked.instance.handle);
                    self.shared.wake.notify_all();
                }
                true
            }
            TopmostCleanupStep::StillTopmost => false,
        }
    }

    fn cleanup_window_token(&self, token: &ghostdesk_application::WindowInstanceToken) -> bool {
        if let Some(instance) = ActivationWindowInstance::from_token(token) {
            return self.confirm_cleanup(instance);
        }
        let handle = token.handle.0;
        if handle == 0 {
            return true;
        }
        let tracked = self
            .shared
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&handle)
            .copied();
        if let Some(entry) = tracked {
            return self.confirm_cleanup(entry.instance);
        }
        true
    }

    fn attempt_cleanup(
        ops: &dyn TopmostRecoveryOps,
        instance: ActivationWindowInstance,
    ) -> TopmostCleanupStep {
        if !ops.is_same_alive_instance(instance) {
            return TopmostCleanupStep::WindowGoneOrChanged;
        }
        if !ops.is_topmost(instance.handle) {
            return TopmostCleanupStep::Cleared;
        }
        let _ = ops.try_clear_topmost(instance.handle);
        if !ops.is_same_alive_instance(instance) {
            return TopmostCleanupStep::WindowGoneOrChanged;
        }
        if !ops.is_topmost(instance.handle) {
            TopmostCleanupStep::Cleared
        } else {
            TopmostCleanupStep::StillTopmost
        }
    }

    fn worker_loop(shared: Arc<TopmostRecoveryShared>) {
        loop {
            let due_instances: Vec<ActivationWindowInstance> = {
                let mut entries = shared
                    .entries
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                loop {
                    let now = Instant::now();
                    let next_due = entries
                        .values()
                        .filter(|entry| entry.attempts < shared.backoffs.len())
                        .map(|entry| entry.next_retry_at)
                        .min();
                    let Some(next_due) = next_due else {
                        shared.worker_running.store(false, Ordering::Release);
                        return;
                    };
                    if next_due <= now {
                        break entries
                            .values()
                            .filter(|entry| {
                                entry.attempts < shared.backoffs.len() && entry.next_retry_at <= now
                            })
                            .map(|entry| entry.instance)
                            .collect();
                    }
                    let (guard, _) = shared
                        .wake
                        .wait_timeout(entries, next_due.saturating_duration_since(now))
                        .unwrap_or_else(|poison| poison.into_inner());
                    entries = guard;
                }
            };

            let mut outcomes = Vec::with_capacity(due_instances.len());
            for instance in due_instances {
                outcomes.push((
                    instance,
                    Self::attempt_cleanup(shared.ops.as_ref(), instance),
                ));
            }

            let mut entries = shared
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let now = Instant::now();
            for (instance, step) in outcomes {
                let Some(existing) = entries.get_mut(&instance.handle) else {
                    continue;
                };
                if existing.instance != instance {
                    continue;
                }
                match step {
                    TopmostCleanupStep::Cleared | TopmostCleanupStep::WindowGoneOrChanged => {
                        tracing::debug!(
                            handle = instance.handle,
                            pid = instance.pid,
                            ?step,
                            "Background proactive recovery cleaned up or evicted the topmost leftover"
                        );
                        entries.remove(&instance.handle);
                    }
                    TopmostCleanupStep::StillTopmost => {
                        existing.attempts += 1;
                        if let Some(delay) = shared.backoffs.get(existing.attempts).copied() {
                            existing.next_retry_at = now + delay;
                        } else {
                            tracing::warn!(
                                handle = instance.handle,
                                pid = instance.pid,
                                attempts = existing.attempts,
                                "The bounded background retries for the topmost leftover reached the limit; keeping it registered for confirmed cleanup"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZOrderOutcome {
    SkippedAlreadyTopmost,
    Restored,
    Failed,
    CleanupRequired,
}

struct TopmostRollback<'a, B: ZOrderBackend> {
    instance: ActivationWindowInstance,
    backend: &'a mut B,
    armed: bool,
    original_topmost: bool,
}

impl<B: ZOrderBackend> TopmostRollback<'_, B> {
    fn restore(&mut self) -> bool {
        if !self.armed {
            return true;
        }
        self.armed = false;
        restore_non_topmost(self.instance, self.backend, self.original_topmost)
    }
}

impl<B: ZOrderBackend> Drop for TopmostRollback<'_, B> {
    fn drop(&mut self) {
        if self.armed && !restore_non_topmost(self.instance, self.backend, self.original_topmost) {
            tracing::error!(
                handle = self.instance.handle,
                pid = self.instance.pid,
                "Rolling back the window Z order failed; the target still has a topmost leftover state"
            );
        }
    }
}

fn restore_non_topmost<B: ZOrderBackend>(
    instance: ActivationWindowInstance,
    backend: &mut B,
    original_topmost: bool,
) -> bool {
    let _ = backend.set_topmost(instance.handle, false, false);
    if !backend.is_topmost(instance.handle) {
        return true;
    }
    let _ = backend.set_topmost(instance.handle, false, true);
    if !backend.is_topmost(instance.handle) {
        return true;
    }
    backend.defer_cleanup(instance, original_topmost);
    false
}

fn z_order_round_trip<B: ZOrderBackend>(
    instance: ActivationWindowInstance,
    backend: &mut B,
) -> ZOrderOutcome {
    if backend.cleanup_pending(instance) && !backend.confirm_cleanup(instance) {
        return ZOrderOutcome::CleanupRequired;
    }
    if !backend.window_alive_and_same_instance(instance) {
        return ZOrderOutcome::Failed;
    }
    let original_topmost = backend.is_topmost(instance.handle);
    if original_topmost {
        return ZOrderOutcome::SkippedAlreadyTopmost;
    }
    if !backend.set_topmost(instance.handle, true, false) {
        if backend.is_topmost(instance.handle) {
            let mut guard = TopmostRollback {
                instance,
                backend,
                armed: true,
                original_topmost,
            };
            if !guard.restore() {
                tracing::error!(
                    handle = instance.handle,
                    pid = instance.pid,
                    "Rolling back the topmost state after the window raise failed also failed"
                );
            }
        }
        return ZOrderOutcome::Failed;
    }
    let mut guard = TopmostRollback {
        instance,
        backend,
        armed: true,
        original_topmost,
    };
    if guard.restore() {
        ZOrderOutcome::Restored
    } else {
        ZOrderOutcome::Failed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SampleRect {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

fn intersect_sample_rect(window: SampleRect, desktop: SampleRect) -> Option<SampleRect> {
    let left = i64::from(window.left).max(i64::from(desktop.left));
    let top = i64::from(window.top).max(i64::from(desktop.top));
    let right = (i64::from(window.left) + i64::from(window.width))
        .min(i64::from(desktop.left) + i64::from(desktop.width));
    let bottom = (i64::from(window.top) + i64::from(window.height))
        .min(i64::from(desktop.top) + i64::from(desktop.height));
    if right <= left || bottom <= top {
        return None;
    }
    Some(SampleRect {
        left: left as i32,
        top: top as i32,
        width: (right - left) as i32,
        height: (bottom - top) as i32,
    })
}

fn occlusion_sample_points(rect: SampleRect) -> [(i32, i32); 5] {
    let x0 = i64::from(rect.left) + i64::from(rect.width) / 4;
    let x1 = i64::from(rect.left) + (i64::from(rect.width) * 3) / 4;
    let y0 = i64::from(rect.top) + i64::from(rect.height) / 4;
    let y1 = i64::from(rect.top) + (i64::from(rect.height) * 3) / 4;
    let cx = i64::from(rect.left) + i64::from(rect.width) / 2;
    let cy = i64::from(rect.top) + i64::from(rect.height) / 2;
    [
        (cx as i32, cy as i32),
        (x0 as i32, y0 as i32),
        (x1 as i32, y0 as i32),
        (x0 as i32, y1 as i32),
        (x1 as i32, y1 as i32),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OcclusionHit {
    TargetOrOwned,
    Foreign,
    Ambiguous,
}

fn is_occluded_from_hits(hits: &[OcclusionHit]) -> bool {
    !hits.is_empty() && hits.iter().all(|hit| *hit == OcclusionHit::Foreign)
}

fn is_verified_owned_transient(
    class_name: &str,
    owner_disabled: bool,
    popup_style: bool,
    tool_or_no_activate: bool,
) -> bool {
    ghostdesk_application::classify_window_relation(ghostdesk_application::WindowRelationFacts {
        class_name,
        has_owner: true,
        owner_disabled,
        popup_style,
        tool_or_no_activate,
        visual_overlay_hint: false,
    }) == ghostdesk_application::WindowRelationRole::VerifiedTransient
}

pub(crate) const MAX_ACTIVATION_TARGETS: usize = 8;
const MAX_ACTIVATION_RESULTS: usize = 256;
const ACTIVATION_WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) type ActivationValidator = Arc<dyn Fn() -> bool + Send + Sync>;
pub(crate) type ActivationExecute = Arc<dyn Fn(ActivationTask) -> ActivationOutcome + Send + Sync>;

#[derive(Clone)]
pub(crate) struct ActivationTask {
    request: ActivationRequest,
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    validate: ActivationValidator,
}

impl ActivationTask {
    pub(crate) fn request(&self) -> ActivationRequest {
        self.request
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub(crate) fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    fn valid(&self, now: Instant) -> bool {
        !self.is_cancelled() && !self.expired(now) && (self.validate)()
    }
}

#[derive(Clone, Copy)]
struct ActivationResult {
    deadline: Instant,
    outcome: ActivationOutcome,
}

struct TargetWorker {
    id: u64,
    sender: mpsc::SyncSender<ActivationTask>,
    current_cancel: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
}

struct ExecutorShared {
    execute: ActivationExecute,
    workers: Mutex<HashMap<u64, TargetWorker>>,
    cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    results: Mutex<BTreeMap<u64, ActivationResult>>,
    idle_timeout: Duration,
    next_worker_id: AtomicU64,
}

pub(crate) struct ActivationExecutor {
    shared: Arc<ExecutorShared>,
}

impl ActivationExecutor {
    pub(crate) fn new(execute: ActivationExecute) -> Self {
        Self::with_idle_timeout(execute, ACTIVATION_WORKER_IDLE_TIMEOUT)
    }

    pub(crate) fn with_idle_timeout(execute: ActivationExecute, idle_timeout: Duration) -> Self {
        Self {
            shared: Arc::new(ExecutorShared {
                execute,
                workers: Mutex::new(HashMap::new()),
                cancels: Mutex::new(HashMap::new()),
                results: Mutex::new(BTreeMap::new()),
                idle_timeout,
                next_worker_id: AtomicU64::new(1),
            }),
        }
    }

    pub(crate) fn submit(
        &self,
        request: ActivationRequest,
        deadline: Instant,
        validate: ActivationValidator,
    ) -> bool {
        if request.request_id == 0
            || request.handle == 0
            || request.window_instance.handle != request.handle
            || deadline <= Instant::now()
        {
            return false;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let task = ActivationTask {
            request,
            deadline,
            cancel: cancel.clone(),
            validate,
        };
        let handle = request.handle;
        let mut workers = self
            .shared
            .workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(worker) = workers.get_mut(&handle) {
            worker.pending.fetch_add(1, Ordering::AcqRel);
            if worker.sender.try_send(task).is_err() {
                worker.pending.fetch_sub(1, Ordering::AcqRel);
                let dead = !worker.alive.load(Ordering::Acquire);
                if dead {
                    workers.remove(&handle);
                }
                return false;
            }
            let previous = std::mem::replace(&mut worker.current_cancel, cancel.clone());
            previous.store(true, Ordering::Release);
        } else {
            if workers.len() >= MAX_ACTIVATION_TARGETS {
                workers.retain(|_, worker| {
                    worker.alive.load(Ordering::Acquire)
                        && worker.pending.load(Ordering::Acquire) != 0
                });
            }
            if workers.len() >= MAX_ACTIVATION_TARGETS {
                return false;
            }
            let worker_id = self.shared.next_worker_id.fetch_add(1, Ordering::Relaxed);
            let (sender, receiver) = mpsc::sync_channel(1);
            let pending = Arc::new(AtomicUsize::new(1));
            let alive = Arc::new(AtomicBool::new(true));
            let shared = Arc::clone(&self.shared);
            let worker_pending = Arc::clone(&pending);
            let worker_alive = Arc::clone(&alive);
            if thread::Builder::new()
                .name(format!("activation-{handle}"))
                .spawn(move || {
                    Self::run_worker(
                        receiver,
                        shared,
                        handle,
                        worker_id,
                        worker_pending,
                        worker_alive,
                    )
                })
                .is_err()
            {
                return false;
            }
            if sender.try_send(task).is_err() {
                return false;
            }
            workers.insert(
                handle,
                TargetWorker {
                    id: worker_id,
                    sender,
                    current_cancel: cancel.clone(),
                    pending,
                    alive,
                },
            );
        }
        drop(workers);
        self.shared
            .cancels
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(request.request_id, cancel);
        true
    }

    fn run_worker(
        receiver: mpsc::Receiver<ActivationTask>,
        shared: Arc<ExecutorShared>,
        handle: u64,
        worker_id: u64,
        pending: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
    ) {
        Self::worker_loop(&receiver, &shared, handle, worker_id, &pending);
        alive.store(false, Ordering::Release);
        let mut workers = shared
            .workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if workers
            .get(&handle)
            .is_some_and(|worker| worker.id == worker_id)
        {
            workers.remove(&handle);
        }
    }

    fn worker_loop(
        receiver: &mpsc::Receiver<ActivationTask>,
        shared: &ExecutorShared,
        handle: u64,
        worker_id: u64,
        pending: &AtomicUsize,
    ) {
        loop {
            let task = match receiver.recv_timeout(shared.idle_timeout) {
                Ok(task) => task,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let mut workers = shared
                        .workers
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    if !workers
                        .get(&handle)
                        .is_some_and(|worker| worker.id == worker_id)
                    {
                        return;
                    }
                    match receiver.try_recv() {
                        Ok(task) => {
                            drop(workers);
                            Self::process_task(shared, task, pending);
                            continue;
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            workers.remove(&handle);
                            return;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            workers.remove(&handle);
                            return;
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            Self::process_task(shared, task, pending);
        }
    }

    fn process_task(shared: &ExecutorShared, task: ActivationTask, pending: &AtomicUsize) {
        let request_id = task.request.request_id;
        let deadline = task.deadline;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Self::execute_task(shared, &task)
        }))
        .unwrap_or_else(|_| ActivationOutcome::failed(Pause::CaptureError));
        pending.fetch_sub(1, Ordering::AcqRel);
        let mut results = shared
            .results
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if results.len() >= MAX_ACTIVATION_RESULTS
            && let Some(oldest) = results.keys().next().copied()
        {
            results.remove(&oldest);
        }
        results.insert(request_id, ActivationResult { deadline, outcome });
    }

    fn execute_task(shared: &ExecutorShared, task: &ActivationTask) -> ActivationOutcome {
        if !task.valid(Instant::now()) {
            return ActivationOutcome::failed(Pause::FocusLost);
        }
        let outcome = (shared.execute)(task.clone());
        if task.is_cancelled() || task.expired(Instant::now()) {
            ActivationOutcome::failed(Pause::FocusLost)
        } else {
            outcome
        }
    }

    pub(crate) fn take_result(&self, request_id: u64) -> Option<ActivationOutcome> {
        let mut results = self.shared.results.try_lock().ok()?;
        let now = Instant::now();
        let expired: Vec<u64> = results
            .iter()
            .filter(|(_, result)| {
                now.saturating_duration_since(result.deadline) > Duration::from_secs(1)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            results.remove(&id);
            self.shared
                .cancels
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove(&id);
        }
        let result = results.remove(&request_id).map(|result| result.outcome);
        if result.is_some() {
            self.shared
                .cancels
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove(&request_id);
        }
        result
    }

    pub(crate) fn cancel(&self, request_id: u64) {
        let flag = self
            .shared
            .cancels
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&request_id);
        if let Some(flag) = flag {
            flag.store(true, Ordering::Release);
        }
    }

    pub(crate) fn cancel_window(&self, handle: u64) {
        let worker = self
            .shared
            .workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&handle)
            .map(|worker| worker.current_cancel.clone());
        if let Some(worker) = worker {
            worker.store(true, Ordering::Release);
        }
    }
}

#[cfg(windows)]
mod system {
    use super::{
        ActivationExecutor, ActivationHooks, ActivationOutcome, ActivationTask,
        ActivationValidator, ActivationWindowInstance, OcclusionHit, SampleRect, ThreadInputAttach,
        TopmostRecoveryCoordinator, TopmostRecoveryOps, ZOrderBackend, ZOrderOutcome,
        failure_reason, intersect_sample_rect, is_occluded_from_hits, is_verified_owned_transient,
        occlusion_sample_points, z_order_round_trip,
    };
    use ghostdesk_application::{ForegroundFacts, is_owned_effective_foreground};
    use std::{
        ffi::c_void,
        mem::size_of,
        sync::{Arc, OnceLock},
        time::Instant,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, HWND, POINT, RECT},
        System::Threading::{
            AttachThreadInput, GetCurrentThreadId, GetProcessTimes, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{
            BringWindowToTop, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor,
            GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindow, GetWindowLongW,
            GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsHungAppWindow,
            IsIconic, IsWindow, IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow, SetWindowPos, ShowWindowAsync,
            WS_EX_TOPMOST, WindowFromPoint,
        },
    };

    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut c_void, len: u32) -> i32;
    }

    fn hwnd(handle: u64) -> HWND {
        handle as usize as HWND
    }

    struct RawForeground {
        owner: Option<u64>,
        pid: u32,
        visible: bool,
        minimized: bool,
        owner_disabled: bool,
        class_name: String,
        popup_style: bool,
        tool_or_no_activate: bool,
    }

    fn foreground_facts(fg: HWND) -> Option<RawForeground> {
        if fg.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(fg, &mut pid);
        }
        let owner = unsafe { GetWindow(fg, GW_OWNER) };
        let style = unsafe { GetWindowLongW(fg, GWL_STYLE) } as u32;
        let extended = unsafe { GetWindowLongW(fg, GWL_EXSTYLE) } as u32;
        let mut class = [0u16; 256];
        let len = unsafe { GetClassNameW(fg, class.as_mut_ptr(), class.len() as i32) };
        let class_name = if len > 0 {
            String::from_utf16_lossy(&class[..len as usize])
        } else {
            String::new()
        };
        Some(RawForeground {
            owner: (!owner.is_null()).then_some(owner as usize as u64),
            pid,
            visible: unsafe { IsWindowVisible(fg) } != 0,
            minimized: unsafe { IsIconic(fg) } != 0,
            owner_disabled: !owner.is_null() && unsafe { IsWindowEnabled(owner) } == 0,
            class_name,
            popup_style: style & 0x8000_0000 != 0,
            tool_or_no_activate: extended & (0x0800_0000 | 0x0000_0080) != 0,
        })
    }

    fn is_foreground(handle: u64) -> bool {
        let window = hwnd(handle);
        if window.is_null() {
            return false;
        }
        let fg = unsafe { GetForegroundWindow() };
        let Some(raw) = foreground_facts(fg) else {
            return false;
        };
        let mut target_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(window, &mut target_pid);
        }
        let facts = ForegroundFacts {
            handle: fg as usize as u64,
            owner: raw.owner,
            pid: raw.pid,
            visible: raw.visible,
            minimized: raw.minimized,
            owner_disabled: raw.owner_disabled,
            class_name: &raw.class_name,
            popup_style: raw.popup_style,
            tool_or_no_activate: raw.tool_or_no_activate,
        };
        is_owned_effective_foreground(handle, target_pid, &facts)
    }

    fn is_iconic(handle: u64) -> bool {
        unsafe { IsIconic(hwnd(handle)) != 0 }
    }

    fn show_restore(handle: u64) {
        unsafe {
            let _ = ShowWindowAsync(hwnd(handle), SW_RESTORE);
        }
    }

    fn transient_popup_style(style: u32, extended: u32) -> (bool, bool) {
        (
            style & 0x8000_0000 != 0,
            extended & (0x0800_0000 | 0x0000_0080) != 0,
        )
    }

    fn is_owned_transient_popup(window: HWND, target_pid: u32, candidate: HWND) -> bool {
        if candidate.is_null() || target_pid == 0 {
            return false;
        }
        let owner = unsafe { GetWindow(candidate, GW_OWNER) };
        if owner != window {
            return false;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(candidate, &mut pid);
        }
        if pid != target_pid
            || unsafe { IsWindowVisible(candidate) } == 0
            || unsafe { IsIconic(candidate) } != 0
        {
            return false;
        }
        let style = unsafe { GetWindowLongW(candidate, GWL_STYLE) } as u32;
        let extended = unsafe { GetWindowLongW(candidate, GWL_EXSTYLE) } as u32;
        let mut class = [0u16; 256];
        let len = unsafe { GetClassNameW(candidate, class.as_mut_ptr(), class.len() as i32) };
        let class_name = if len > 0 {
            String::from_utf16_lossy(&class[..len as usize])
        } else {
            String::new()
        };
        let (popup_style, tool_or_no_activate) = transient_popup_style(style, extended);
        let owner_disabled = unsafe { IsWindowEnabled(window) } == 0;
        is_verified_owned_transient(
            &class_name,
            owner_disabled,
            popup_style,
            tool_or_no_activate,
        )
    }

    fn query_window_instance(handle: u64) -> Option<ActivationWindowInstance> {
        let window = hwnd(handle);
        if window.is_null() || unsafe { IsWindow(window) } == 0 {
            return None;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
        }
        if pid == 0 {
            return None;
        }
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok =
            unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
                != 0;
        unsafe {
            CloseHandle(process);
        }
        if !ok {
            return None;
        }
        let process_create_time_100ns =
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        (process_create_time_100ns != 0).then_some(ActivationWindowInstance {
            handle,
            pid,
            process_create_time_100ns,
        })
    }

    pub(super) const CLEAR_TOPMOST_SWP_FLAGS: u32 =
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;

    struct Win32TopmostOps;

    impl TopmostRecoveryOps for Win32TopmostOps {
        fn is_same_alive_instance(&self, instance: ActivationWindowInstance) -> bool {
            query_window_instance(instance.handle) == Some(instance)
        }

        fn is_topmost(&self, handle: u64) -> bool {
            let extended = unsafe { GetWindowLongW(hwnd(handle), GWL_EXSTYLE) } as u32;
            extended & WS_EX_TOPMOST != 0
        }

        fn try_clear_topmost(&self, handle: u64) -> bool {
            unsafe {
                SetWindowPos(
                    hwnd(handle),
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    CLEAR_TOPMOST_SWP_FLAGS,
                ) != 0
            }
        }
    }

    pub(super) fn topmost_recovery() -> &'static TopmostRecoveryCoordinator {
        static RECOVERY: OnceLock<TopmostRecoveryCoordinator> = OnceLock::new();
        RECOVERY.get_or_init(|| TopmostRecoveryCoordinator::new(Arc::new(Win32TopmostOps)))
    }

    struct WindowsZOrder;

    impl ZOrderBackend for WindowsZOrder {
        fn set_topmost(&mut self, handle: u64, topmost: bool, async_window_pos: bool) -> bool {
            const FLAGS: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let flags = if async_window_pos {
                FLAGS | SWP_ASYNCWINDOWPOS
            } else {
                FLAGS
            };
            let after = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            unsafe { SetWindowPos(hwnd(handle), after, 0, 0, 0, 0, flags) != 0 }
        }

        fn is_topmost(&self, handle: u64) -> bool {
            Win32TopmostOps.is_topmost(handle)
        }

        fn window_alive_and_same_instance(&self, instance: ActivationWindowInstance) -> bool {
            Win32TopmostOps.is_same_alive_instance(instance)
        }

        fn defer_cleanup(&mut self, instance: ActivationWindowInstance, original_topmost: bool) {
            topmost_recovery().defer_cleanup(instance, original_topmost);
        }

        fn cleanup_pending(&self, instance: ActivationWindowInstance) -> bool {
            topmost_recovery().cleanup_pending(instance)
        }

        fn confirm_cleanup(&mut self, instance: ActivationWindowInstance) -> bool {
            topmost_recovery().confirm_cleanup(instance)
        }
    }

    pub(super) fn global() -> &'static ActivationExecutor {
        static EXECUTOR: OnceLock<ActivationExecutor> = OnceLock::new();
        EXECUTOR.get_or_init(|| ActivationExecutor::new(Arc::new(execute_activation)))
    }

    fn execute_activation(task: ActivationTask) -> ActivationOutcome {
        if set_foreground_inner(&task) {
            return ActivationOutcome::succeeded();
        }
        let hooks = hooks(Arc::new(|| true));
        ActivationOutcome::failed(failure_reason(task.request().handle, &hooks))
    }

    fn set_foreground_inner(task: &ActivationTask) -> bool {
        let handle = task.request().handle;
        let window = hwnd(handle);
        if window.is_null() || !task.valid(Instant::now()) {
            return false;
        }
        let mut result = unsafe {
            let _ = BringWindowToTop(window);
            SetForegroundWindow(window)
        };
        if is_foreground(handle) {
            return task.valid(Instant::now());
        }
        if !task.valid(Instant::now()) {
            return false;
        }
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_null() && unsafe { IsHungAppWindow(fg) } == 0 {
            let current = unsafe { GetCurrentThreadId() };
            let fg_tid = unsafe { GetWindowThreadProcessId(fg, std::ptr::null_mut()) };
            if fg_tid != 0 && fg_tid != current && task.valid(Instant::now()) {
                let attachment = ThreadInputAttach::attach_with(
                    current,
                    fg_tid,
                    |current, other| unsafe { AttachThreadInput(current, other, 1) } != 0,
                    |current, other| {
                        let _ = unsafe { AttachThreadInput(current, other, 0) };
                    },
                );
                if task.valid(Instant::now()) {
                    result = unsafe {
                        let _ = BringWindowToTop(window);
                        SetForegroundWindow(window)
                    };
                }
                drop(attachment);
                if is_foreground(handle) {
                    return task.valid(Instant::now());
                }
            }
        }
        if !is_foreground(handle) {
            if !task.valid(Instant::now()) {
                return false;
            }
            let mut backend = WindowsZOrder;
            match z_order_round_trip(task.request().window_instance, &mut backend) {
                ZOrderOutcome::Failed | ZOrderOutcome::CleanupRequired => return false,
                ZOrderOutcome::Restored => {
                    if !task.valid(Instant::now()) {
                        return false;
                    }
                    result = unsafe { SetForegroundWindow(window) };
                }
                ZOrderOutcome::SkippedAlreadyTopmost => {}
            }
        }
        task.valid(Instant::now()) && (is_foreground(handle) || result != 0)
    }

    fn occluded(handle: u64) -> bool {
        let window = hwnd(handle);
        if window.is_null() {
            return false;
        }
        let mut area = RECT::default();
        let dwm_ok = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut area).cast(),
                size_of::<RECT>() as u32,
            )
        } >= 0;
        if !dwm_ok && unsafe { GetWindowRect(window, &mut area) } == 0 {
            return false;
        }
        let Some(width) = area.right.checked_sub(area.left) else {
            return false;
        };
        let Some(height) = area.bottom.checked_sub(area.top) else {
            return false;
        };
        if width <= 0 || height <= 0 {
            return false;
        }
        let window_rect = SampleRect {
            left: area.left,
            top: area.top,
            width,
            height,
        };
        let desktop = SampleRect {
            left: unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) },
            top: unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) },
            width: unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) },
            height: unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) },
        };
        let Some(clipped) = intersect_sample_rect(window_rect, desktop) else {
            return false;
        };
        let mut target_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(window, &mut target_pid);
        }
        let hits: Vec<_> = occlusion_sample_points(clipped)
            .into_iter()
            .map(|(x, y)| {
                let hit = unsafe { WindowFromPoint(POINT { x, y }) };
                if hit.is_null() {
                    return OcclusionHit::Ambiguous;
                }
                let root = unsafe { GetAncestor(hit, GA_ROOT) };
                let root = if root.is_null() { hit } else { root };
                if root == window || is_owned_transient_popup(window, target_pid, root) {
                    OcclusionHit::TargetOrOwned
                } else {
                    OcclusionHit::Foreign
                }
            })
            .collect();
        is_occluded_from_hits(&hits)
    }

    pub(super) fn hooks(validate: ActivationValidator) -> ActivationHooks<'static> {
        ActivationHooks {
            is_foreground: Box::new(is_foreground),
            is_iconic: Box::new(is_iconic),
            show_restore: Box::new(show_restore),
            set_foreground: Box::new(move |request, deadline| {
                global().submit(request, deadline, validate.clone())
            }),
            occluded: Box::new(occluded),
        }
    }
}

#[cfg(windows)]
pub(crate) fn system_hooks(validate: ActivationValidator) -> ActivationHooks<'static> {
    system::hooks(validate)
}

#[cfg(not(windows))]
pub(crate) fn system_hooks(_validate: ActivationValidator) -> ActivationHooks<'static> {
    ActivationHooks {
        is_foreground: Box::new(|_| false),
        is_iconic: Box::new(|_| false),
        show_restore: Box::new(|_| {}),
        set_foreground: Box::new(|_, _| false),
        occluded: Box::new(|_| false),
    }
}

#[cfg(windows)]
pub(crate) fn take_activation_result(request_id: u64) -> Option<ActivationOutcome> {
    system::global().take_result(request_id)
}

#[cfg(not(windows))]
pub(crate) fn take_activation_result(_request_id: u64) -> Option<ActivationOutcome> {
    None
}

#[cfg(windows)]
pub(crate) fn cancel_activation(request_id: u64) {
    system::global().cancel(request_id);
}

#[cfg(not(windows))]
pub(crate) fn cancel_activation(_request_id: u64) {}

#[cfg(windows)]
pub(crate) fn cancel_activation_window(handle: u64) {
    system::global().cancel_window(handle);
}

#[cfg(not(windows))]
pub(crate) fn cancel_activation_window(_handle: u64) {}

#[cfg(windows)]
pub(crate) fn cleanup_activation_window(token: &ghostdesk_application::WindowInstanceToken) {
    let _ = system::topmost_recovery().cleanup_window_token(token);
}

#[cfg(not(windows))]
pub(crate) fn cleanup_activation_window(_token: &ghostdesk_application::WindowInstanceToken) {}

#[cfg(test)]
#[path = "../tests/suites/standalone_activation.rs"]
mod tests;
