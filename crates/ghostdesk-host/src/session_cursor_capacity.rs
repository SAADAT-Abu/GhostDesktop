// @author kongweiguang

impl CursorPublisher {
    pub(crate) fn try_reserve(&self) -> Option<mpsc::Permit<'_, ControlMessage>> {
        self.tx.try_reserve().ok()
    }

    pub(crate) fn notify_capacity(&self) {
        let recovery = self
            .recovery_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(state) = recovery.and_then(|weak| weak.upgrade()) {
            HostCursorRegistry::flush_capacity_recovery(&state);
        }
        self.capacity_changed.notify_waiters();
        {
            let (generation, wakeup) = &*self.capacity_generation;
            let mut generation = generation.lock().unwrap_or_else(|p| p.into_inner());
            *generation = generation.wrapping_add(1);
            wakeup.notify_all();
        }
    }

    pub(crate) fn attach_recovery(&self, state: Weak<Mutex<CursorRegistryState>>) {
        *self
            .recovery_state
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(state);
    }

    pub(crate) fn capacity_epoch(&self) -> u64 {
        let (generation, _) = &*self.capacity_generation;
        *generation.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn wait_for_capacity_blocking(&self, timeout: Duration, observed: u64) -> bool {
        let deadline = Instant::now() + timeout;
        let (generation, wakeup) = &*self.capacity_generation;
        let mut generation = generation.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if *generation != observed {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, waited) = wakeup
                .wait_timeout_while(generation, remaining, |current| *current == observed)
                .unwrap_or_else(|p| p.into_inner());
            generation = next;
            if *generation != observed {
                return true;
            }
            if waited.timed_out() {
                return false;
            }
        }
    }
}
