//! @author kongweiguang

use super::{
    ViewportLedger,
    backend::WindowFitBackend,
    model::{IMMEDIATE_RESTORE_GRACE_MS, MAX_DISCONNECT_GRACE_MS},
    restore::{RestoreOutcome, restore_record},
};
use crate::error::InfraError;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub entries: Vec<(u64, RestoreOutcome)>,
}

impl RestoreReport {
    pub fn count(&self, predicate: impl Fn(&RestoreOutcome) -> bool) -> usize {
        self.entries.iter().filter(|(_, o)| predicate(o)).count()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisconnectOutcome {
    Nothing,
    Scheduled { deadline_ms: u64 },
    RestoredNow(RestoreReport),
}

impl ViewportLedger {
    pub fn set_active_target(&mut self, target: Option<u64>, defer_restore: bool, now_ms: u64) {
        self.active_target = target;
        self.grace_deadline_ms = None;
        if let Some(id) = target {
            self.pending_switch.remove(&id);
        }
        let others: Vec<u64> = self
            .records
            .keys()
            .copied()
            .filter(|id| Some(*id) != target)
            .collect();
        for id in others {
            if defer_restore {
                self.pending_switch.remove(&id);
            } else {
                let deadline = now_ms.saturating_add(self.config.switch_debounce_ms);
                self.pending_switch.entry(id).or_insert(deadline);
            }
        }
    }

    pub fn on_disconnect(
        &mut self,
        backend: &dyn WindowFitBackend,
        now_ms: u64,
        grace_ms: Option<u64>,
    ) -> Result<DisconnectOutcome, InfraError> {
        self.guard_mutation()?;
        if self.active_target.is_none() && self.records.is_empty() {
            return Ok(DisconnectOutcome::Nothing);
        }
        let grace = grace_ms
            .unwrap_or(self.config.default_grace_ms)
            .min(MAX_DISCONNECT_GRACE_MS);
        if grace <= IMMEDIATE_RESTORE_GRACE_MS {
            self.grace_deadline_ms = None;
            return self
                .restore_all(backend, now_ms)
                .map(DisconnectOutcome::RestoredNow);
        }
        let deadline_ms = now_ms.saturating_add(grace);
        self.grace_deadline_ms = Some(deadline_ms);
        Ok(DisconnectOutcome::Scheduled { deadline_ms })
    }

    pub fn on_reconnect(&mut self) {
        self.grace_deadline_ms = None;
        self.app_restore = None;
        self.app_restore_exhausted = false;
    }

    pub fn schedule_app_restore(&mut self, now_ms: u64) {
        self.active_target = None;
        self.pending_switch.clear();
        self.grace_deadline_ms = None;
        self.app_restore = Some((now_ms, now_ms.saturating_add(MAX_DISCONNECT_GRACE_MS)));
        self.app_restore_exhausted = false;
    }

    pub fn grace_deadline_ms(&self) -> Option<u64> {
        self.grace_deadline_ms
    }

    pub fn poll(
        &mut self,
        backend: &dyn WindowFitBackend,
        now_ms: u64,
    ) -> Result<RestoreReport, InfraError> {
        if self.handoff.is_some() {
            return Ok(RestoreReport::default());
        }
        if let Some((next, deadline)) = self.app_restore {
            if now_ms >= deadline {
                self.app_restore = None;
                self.app_restore_exhausted = true;
                return Ok(RestoreReport::default());
            }
            if now_ms >= next {
                let report = self.restore_all(backend, now_ms)?;
                self.app_restore = (!self.is_empty())
                    .then_some((now_ms.saturating_add(300).min(deadline), deadline));
                return Ok(report);
            }
            return Ok(RestoreReport::default());
        }
        if self.grace_deadline_ms.is_some_and(|d| now_ms >= d) {
            self.grace_deadline_ms = None;
            return self.restore_all(backend, now_ms);
        }
        let due: Vec<u64> = self
            .pending_switch
            .iter()
            .filter(|(_, deadline)| now_ms >= **deadline)
            .map(|(id, _)| *id)
            .collect();
        let mut report = RestoreReport::default();
        for id in due {
            self.pending_switch.remove(&id);
            if self.active_target == Some(id) {
                continue;
            }
            if let Some(outcome) = self.restore_window(backend, id, now_ms)? {
                report.entries.push((id, outcome));
            }
        }
        Ok(report)
    }

    pub fn restore_window(
        &mut self,
        backend: &dyn WindowFitBackend,
        window_id: u64,
        now_ms: u64,
    ) -> Result<Option<RestoreOutcome>, InfraError> {
        self.guard_mutation()?;
        self.ensure_current_owner()?;
        self.pending_switch.remove(&window_id);
        let Some(mut record) = self.records.get(&window_id).cloned() else {
            return Ok(None);
        };
        let outcome = restore_record(backend, &mut record, self.config.drift_threshold);
        if outcome.is_settled() {
            self.records.remove(&window_id);
        } else {
            self.records.insert(window_id, record);
        }
        self.persist(now_ms)?;
        Ok(Some(outcome))
    }

    pub fn restore_all(
        &mut self,
        backend: &dyn WindowFitBackend,
        now_ms: u64,
    ) -> Result<RestoreReport, InfraError> {
        self.guard_mutation()?;
        self.ensure_current_owner()?;
        self.active_target = None;
        self.grace_deadline_ms = None;
        self.pending_switch.clear();
        let ids: Vec<u64> = self.records.keys().copied().collect();
        let mut report = RestoreReport::default();
        for id in ids {
            let Some(mut record) = self.records.get(&id).cloned() else {
                continue;
            };
            let outcome = restore_record(backend, &mut record, self.config.drift_threshold);
            if outcome.is_settled() {
                self.records.remove(&id);
            } else {
                self.records.insert(id, record);
            }
            report.entries.push((id, outcome));
        }
        self.persist(now_ms)?;
        Ok(report)
    }
}
