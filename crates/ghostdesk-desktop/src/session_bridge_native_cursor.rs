//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio_util::sync::CancellationToken;

pub const DEFAULT_MAX_NATIVE_RESTORE_RETRY_TICKS: u32 = 20;
pub const DEFAULT_NATIVE_RESTORE_RETRY_INTERVAL: Duration = Duration::from_millis(100);

pub trait NativeCursorRestoreRuntime: Send + Sync {
    fn is_direct_thread(&self) -> bool;

    fn increment_owners(&self) -> usize;

    fn decrement_owners(&self) -> usize;

    fn owner_count(&self) -> usize;

    fn hide_failed(&self) -> bool;

    fn execute_sync_direct(&self) -> bool;

    fn dispatch_gui_sync(&self) -> bool;

    fn last_result(&self) -> Option<(bool, bool, u64)>;

    fn next_sequence(&self) -> u64;

    fn spawn_restore_retry(
        &self,
        coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
        generation: u64,
        cancel: CancellationToken,
        min_result_seq: u64,
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreRetryStep {
    Restored,
    Dispatched,
    Stop,
}

pub struct SharedNativeCursorRestoreCoordinator {
    runtime: Arc<dyn NativeCursorRestoreRuntime>,
    pending_native_cursor_restore: AtomicBool,
    retry_cancel_slot: Mutex<Option<(u64, CancellationToken)>>,
    retry_generation: AtomicU64,
    max_retry_ticks: u32,
}

impl SharedNativeCursorRestoreCoordinator {
    pub fn new(runtime: Arc<dyn NativeCursorRestoreRuntime>) -> Arc<Self> {
        Self::with_max_retry_ticks(runtime, DEFAULT_MAX_NATIVE_RESTORE_RETRY_TICKS)
    }

    pub fn with_max_retry_ticks(
        runtime: Arc<dyn NativeCursorRestoreRuntime>,
        max_retry_ticks: u32,
    ) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            pending_native_cursor_restore: AtomicBool::new(false),
            retry_cancel_slot: Mutex::new(None),
            retry_generation: AtomicU64::new(0),
            max_retry_ticks,
        })
    }

    pub fn has_pending_native_cursor_restore(&self) -> bool {
        self.pending_native_cursor_restore.load(Ordering::Acquire)
    }

    pub fn has_active_retry_slot(&self) -> bool {
        self.retry_cancel_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    pub fn max_retry_ticks(&self) -> u32 {
        self.max_retry_ticks
    }

    pub fn is_retry_generation_current(&self, generation: u64) -> bool {
        self.retry_cancel_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|(active_generation, cancel)| {
                *active_generation == generation && !cancel.is_cancelled()
            })
    }

    pub fn supersede_pending_restore(&self) {
        self.cancel_native_restore_retry();
        self.pending_native_cursor_restore
            .store(false, Ordering::Release);
    }

    pub fn clear_retry_slot_if_matches(&self, generation: u64) {
        let mut slot = self
            .retry_cancel_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if slot.as_ref().is_some_and(|(g, _)| *g == generation) {
            *slot = None;
        }
    }

    pub fn cancel_native_restore_retry(&self) {
        if let Some((_generation, cancel)) = self
            .retry_cancel_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            cancel.cancel();
        }
    }

    fn attempt_pending_restore(self: &Arc<Self>) -> bool {
        if self.runtime.is_direct_thread() {
            let confirmed = self.runtime.execute_sync_direct();
            if confirmed && self.runtime.owner_count() == 0 {
                self.pending_native_cursor_restore
                    .store(false, Ordering::Release);
                self.cancel_native_restore_retry();
                return true;
            }
        }
        self.schedule_native_restore_retry();
        false
    }

    fn execute_native_restore(self: &Arc<Self>) -> bool {
        if self.runtime.is_direct_thread() {
            let confirmed = self.runtime.execute_sync_direct();
            if confirmed && self.runtime.owner_count() == 0 {
                self.pending_native_cursor_restore
                    .store(false, Ordering::Release);
                self.cancel_native_restore_retry();
                return true;
            }
            self.pending_native_cursor_restore
                .store(true, Ordering::Release);
            self.schedule_native_restore_retry();
            return false;
        }
        let dispatched = self.runtime.dispatch_gui_sync();
        if dispatched {
            self.pending_native_cursor_restore
                .store(true, Ordering::Release);
            self.schedule_native_restore_retry();
            return false;
        }
        let confirmed = self.runtime.execute_sync_direct();
        if confirmed && self.runtime.owner_count() == 0 {
            self.pending_native_cursor_restore
                .store(false, Ordering::Release);
            return true;
        }
        self.pending_native_cursor_restore
            .store(true, Ordering::Release);
        self.schedule_native_restore_retry();
        false
    }

    pub fn schedule_native_restore_retry(self: &Arc<Self>) {
        let generation = self.retry_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let cancel = {
            let mut slot = self
                .retry_cancel_slot
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if slot.is_some() {
                return;
            }
            let cancel = CancellationToken::new();
            *slot = Some((generation, cancel.clone()));
            cancel
        };
        let min_result_seq = self.runtime.next_sequence();
        self.runtime
            .spawn_restore_retry(Arc::clone(self), generation, cancel, min_result_seq);
    }

    pub fn poll_restore_completion(&self, min_result_seq: u64) -> bool {
        if !self.pending_native_cursor_restore.load(Ordering::Acquire) {
            return false;
        }
        if self.runtime.owner_count() != 0 {
            return false;
        }
        let Some((should_hide, succeeded, sequence)) = self.runtime.last_result() else {
            return false;
        };
        if sequence > min_result_seq && !should_hide && succeeded {
            self.pending_native_cursor_restore
                .store(false, Ordering::Release);
            return true;
        }
        false
    }

    pub fn retry_step(
        &self,
        min_result_seq: u64,
        generation: u64,
        cancel: &CancellationToken,
        tick: u32,
    ) -> RestoreRetryStep {
        if cancel.is_cancelled() || tick >= self.max_retry_ticks {
            return RestoreRetryStep::Stop;
        }
        if !self.is_retry_generation_current(generation) {
            return RestoreRetryStep::Stop;
        }
        if !self.pending_native_cursor_restore.load(Ordering::Acquire) {
            return RestoreRetryStep::Stop;
        }
        if self.poll_restore_completion(min_result_seq) {
            return RestoreRetryStep::Restored;
        }
        if !self.runtime.dispatch_gui_sync() {
            return RestoreRetryStep::Stop;
        }
        RestoreRetryStep::Dispatched
    }
}

pub struct NativeCursorVisibilityState {
    runtime: Arc<dyn NativeCursorRestoreRuntime>,
    local_cursor_hidden: AtomicBool,
    coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
}

impl NativeCursorVisibilityState {
    pub fn new(runtime: Arc<dyn NativeCursorRestoreRuntime>) -> Arc<Self> {
        let coordinator = SharedNativeCursorRestoreCoordinator::new(Arc::clone(&runtime));
        Self::with_coordinator(runtime, coordinator)
    }

    pub fn with_coordinator(
        runtime: Arc<dyn NativeCursorRestoreRuntime>,
        coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
    ) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            local_cursor_hidden: AtomicBool::new(false),
            coordinator,
        })
    }

    pub fn coordinator(&self) -> &Arc<SharedNativeCursorRestoreCoordinator> {
        &self.coordinator
    }

    pub fn is_local_cursor_hidden(&self) -> bool {
        self.local_cursor_hidden.load(Ordering::Acquire)
    }

    pub fn has_pending_native_cursor_restore(&self) -> bool {
        self.coordinator.has_pending_native_cursor_restore()
    }

    pub fn max_retry_ticks(&self) -> u32 {
        self.coordinator.max_retry_ticks()
    }

    pub fn is_retry_generation_current(&self, generation: u64) -> bool {
        self.coordinator.is_retry_generation_current(generation)
    }

    pub fn has_active_retry_slot(&self) -> bool {
        self.coordinator.has_active_retry_slot()
    }

    pub fn poll_restore_completion(&self, min_result_seq: u64) -> bool {
        self.coordinator.poll_restore_completion(min_result_seq)
    }

    pub fn retry_step(
        &self,
        min_result_seq: u64,
        generation: u64,
        cancel: &CancellationToken,
        tick: u32,
    ) -> RestoreRetryStep {
        self.coordinator
            .retry_step(min_result_seq, generation, cancel, tick)
    }

    pub fn clear_retry_slot_if_matches(&self, generation: u64) {
        self.coordinator.clear_retry_slot_if_matches(generation);
    }

    pub fn cancel_native_restore_retry(&self) {
        self.coordinator.cancel_native_restore_retry();
    }

    pub fn schedule_native_restore_retry(self: &Arc<Self>) {
        self.coordinator.schedule_native_restore_retry();
    }

    pub fn supersede_pending_restore(&self) {
        self.coordinator.supersede_pending_restore();
    }

    pub fn set_local_cursor_hidden(self: &Arc<Self>, hidden: bool) -> bool {
        if hidden {
            self.coordinator.supersede_pending_restore();
            let already_hidden = self.local_cursor_hidden.swap(true, Ordering::AcqRel);
            if already_hidden {
                return !self.runtime.hide_failed();
            }
            let first_owner = self.runtime.increment_owners() == 0;
            let confirmed = if first_owner {
                self.apply_or_dispatch_cursor_visibility()
            } else {
                !self.runtime.hide_failed()
            };
            if !confirmed {
                self.local_cursor_hidden.store(false, Ordering::Release);
                let _ = self.runtime.decrement_owners();
                return false;
            }
            true
        } else {
            let held_claim = self.local_cursor_hidden.swap(false, Ordering::AcqRel);
            if held_claim {
                let _ = self.runtime.decrement_owners();
            }
            if self.coordinator.has_pending_native_cursor_restore() {
                return self.coordinator.attempt_pending_restore();
            }
            if !held_claim {
                return true;
            }
            if self.runtime.owner_count() == 0 {
                return self.coordinator.execute_native_restore();
            }
            !self.coordinator.has_pending_native_cursor_restore()
        }
    }

    pub fn release_hidden_cursor_owner(self: &Arc<Self>) -> bool {
        self.set_local_cursor_hidden(false)
    }

    pub fn release_hidden_cursor_owner_on_drop(self: &Arc<Self>) {
        if self.local_cursor_hidden.load(Ordering::Acquire) {
            let _ = self.set_local_cursor_hidden(false);
        }
    }

    fn apply_or_dispatch_cursor_visibility(&self) -> bool {
        if !self.runtime.is_direct_thread() && self.runtime.dispatch_gui_sync() {
            return true;
        }
        self.runtime.execute_sync_direct()
    }
}

pub struct NativeRestoreRetrySlotGuard {
    coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
    generation: u64,
}

impl NativeRestoreRetrySlotGuard {
    pub fn new(state: Arc<NativeCursorVisibilityState>, generation: u64) -> Self {
        Self {
            coordinator: Arc::clone(state.coordinator()),
            generation,
        }
    }

    pub fn from_coordinator(
        coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
        generation: u64,
    ) -> Self {
        Self {
            coordinator,
            generation,
        }
    }
}

impl Drop for NativeRestoreRetrySlotGuard {
    fn drop(&mut self) {
        self.coordinator
            .clear_retry_slot_if_matches(self.generation);
    }
}

pub async fn run_native_restore_retry_task(
    coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
    generation: u64,
    cancel: CancellationToken,
    min_result_seq: u64,
    interval: Duration,
) {
    let _guard =
        NativeRestoreRetrySlotGuard::from_coordinator(Arc::clone(&coordinator), generation);
    let max_ticks = coordinator.max_retry_ticks();
    let mut tick = 0u32;
    loop {
        if tick >= max_ticks {
            break;
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(interval) => {}
        }
        match coordinator.retry_step(min_result_seq, generation, &cancel, tick) {
            RestoreRetryStep::Restored => return,
            RestoreRetryStep::Stop => break,
            RestoreRetryStep::Dispatched => {}
        }
        tick += 1;
    }
    if coordinator.is_retry_generation_current(generation) {
        let _ = coordinator.poll_restore_completion(min_result_seq);
    }
}
