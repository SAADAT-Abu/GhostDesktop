//! @author kongweiguang

use std::path::Path;

use super::{
    ViewportLedger,
    backend::WindowFitBackend,
    model::{HandoffMark, LedgerConfig, LedgerOwner, OwnerKind},
    schedule::RestoreReport,
    store,
};
use crate::error::InfraError;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub restored: RestoreReport,
    pub adopted: usize,
    pub corrupt_quarantined: bool,
}

#[derive(Debug)]
pub struct StartOutcome {
    pub ledger: ViewportLedger,
    pub report: RecoveryReport,
}

impl ViewportLedger {
    pub fn start(
        path: &Path,
        owner: LedgerOwner,
        config: LedgerConfig,
        backend: &dyn WindowFitBackend,
        now_ms: u64,
    ) -> Result<StartOutcome, InfraError> {
        let loaded = store::load(path)?;
        let mut report = RecoveryReport {
            corrupt_quarantined: loaded.corrupt_moved_to.is_some(),
            ..RecoveryReport::default()
        };
        let Some(file) = loaded.file else {
            return Ok(StartOutcome {
                ledger: Self::new_empty(path, owner, config, 1),
                report,
            });
        };

        let mut ledger = Self::new_empty(path, owner.clone(), config, file.epoch.saturating_add(1));
        for record in file.records {
            ledger.records.insert(record.window_id, record);
        }
        match file.handoff {
            Some(mark) if now_ms <= mark.deadline_ms => {
                if mark.to != owner.kind {
                    return Err(InfraError::Conflict {
                        reason: format!(
                            "The viewport ledger is being handed over to {:?}; the current launcher {:?} cannot take it over",
                            mark.to, owner.kind
                        ),
                    });
                }
                report.adopted = ledger.records.len();
                ledger.persist(now_ms)?;
            }
            _ => {
                report.restored = ledger.restore_all(backend, now_ms)?;
            }
        }
        Ok(StartOutcome { ledger, report })
    }

    pub fn begin_handoff(
        &mut self,
        to: OwnerKind,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<(), InfraError> {
        self.guard_mutation()?;
        self.ensure_current_owner()?;
        self.handoff = Some(HandoffMark {
            from: self.owner.clone(),
            to,
            deadline_ms: now_ms.saturating_add(ttl_ms),
        });
        self.pending_switch.clear();
        self.grace_deadline_ms = None;
        if let Err(error) = self.persist(now_ms) {
            self.handoff = None;
            return Err(error);
        }
        Ok(())
    }

    pub fn cancel_handoff(&mut self, now_ms: u64) -> Result<(), InfraError> {
        if self.handoff.is_none() {
            return Ok(());
        }
        self.ensure_current_owner()?;
        let previous = self.handoff.take();
        if let Err(error) = self.persist(now_ms) {
            self.handoff = previous;
            return Err(error);
        }
        Ok(())
    }
}
