//! @author kongweiguang

use ghostdesk_infrastructure::HostServiceSnapshot;

use super::{
    SNAPSHOT_ORDERING, ServiceHostClient, adopt::AdoptFlow, convergence::SnapshotApply, ipc,
    lock_unpoison, state::ConvergenceState,
};

impl ServiceHostClient {
    pub(super) async fn ensure_identity_converged(
        &self,
        current: &mut HostServiceSnapshot,
    ) -> Result<(), String> {
        if current.identity_adopted {
            self.validate_endpoint(current)?;
        } else {
            if !self.has_pending_adopt() {
                self.mark_identity_failed();
                return Err("The background system service has not confirmed this computer's identity handover yet".to_owned());
            }
            match self.adopt_pending_if_needed_locked(current).await {
                AdoptFlow::NotNeeded => {}
                AdoptFlow::Updated(updated) => {
                    *current = self.apply_identity_snapshot(*updated)?;
                }
                AdoptFlow::Restarting => {
                    self.mark_adopt_restarting();
                    let waited = ipc::wait_for_adopted_snapshot(
                        &self.pipe_name,
                        &self.expected_endpoint_id,
                        ipc::ADOPT_RESPAWN_WAIT_BUDGET,
                    )
                    .await;
                    let Some(waited) = waited else {
                        self.mark_restart_failed();
                        return Err("Timed out waiting for the system service identity handover restart; not in Ready yet".to_owned());
                    };
                    *current = self.apply_identity_snapshot(waited)?;
                }
                AdoptFlow::Failed(err) => {
                    self.mark_identity_failed();
                    return Err(err);
                }
            }
        }
        self.validate_endpoint(current)?;
        if !current.identity_adopted {
            self.mark_identity_failed();
            return Err("The background system service identity is still not confirmed; refusing to enter Ready".to_owned());
        }
        self.clear_pending_adopt();
        let mut connection = lock_unpoison(&self.connected_online);
        connection.restart_pending = false;
        connection.endpoint_rejected = false;
        connection.snapshot_verified_gen = Some(connection.connection_gen);
        connection.identity_verified_gen = Some(connection.connection_gen);
        connection.mark_identity_verified();
        Ok(())
    }

    fn apply_identity_snapshot(
        &self,
        snapshot: HostServiceSnapshot,
    ) -> Result<HostServiceSnapshot, String> {
        let rejected = snapshot.clone();
        match self.apply_snapshot_and_notify(snapshot, None, None, true) {
            SnapshotApply::EndpointMismatch => Err(self.endpoint_mismatch_error(&rejected)),
            SnapshotApply::DeferredAdopt(snapshot) => Ok(*snapshot),
            SnapshotApply::Applied | SnapshotApply::Stale => Ok(self.snapshot()),
        }
    }

    fn mark_adopt_restarting(&self) {
        let _snapshot_guard = lock_unpoison(&self.snapshot);
        let mut connection = lock_unpoison(&self.connected_online);
        connection.mark_restarting();
        self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
    }

    fn mark_restart_failed(&self) {
        let _snapshot_guard = lock_unpoison(&self.snapshot);
        let mut connection = lock_unpoison(&self.connected_online);
        connection.state = ConvergenceState::Connected;
        connection.restart_pending = false;
        connection.endpoint_rejected = false;
        connection.snapshot_verified_gen = None;
        connection.identity_verified_gen = None;
        connection.connection_failed = true;
        connection.desired.synced_config_revision = 0;
        self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
    }

    fn validate_endpoint(&self, snapshot: &HostServiceSnapshot) -> Result<(), String> {
        if snapshot.endpoint_id == self.expected_endpoint_id {
            return Ok(());
        }
        {
            let _snapshot_guard = lock_unpoison(&self.snapshot);
            lock_unpoison(&self.connected_online).mark_endpoint_rejected();
            self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
        }
        Err(self.endpoint_mismatch_error(snapshot))
    }

    pub(super) fn endpoint_mismatch_error(&self, snapshot: &HostServiceSnapshot) -> String {
        format!(
            "Service Endpoint {} does not match target {}; refusing to treat it as online",
            snapshot.endpoint_id.short_label(),
            self.expected_endpoint_id.short_label()
        )
    }

    fn mark_identity_failed(&self) {
        let _snapshot_guard = lock_unpoison(&self.snapshot);
        let mut connection = lock_unpoison(&self.connected_online);
        connection.state = ConvergenceState::Connected;
        connection.connection_failed = true;
        connection.endpoint_rejected = false;
        connection.snapshot_verified_gen = None;
        connection.identity_verified_gen = None;
        connection.desired.synced_config_revision = 0;
        self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
    }
}
