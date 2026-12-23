//! @author kongweiguang

use ghostdesk_infrastructure::{
    HostServiceConfigPatch, HostServiceRequest, HostServiceResponse, HostServiceSnapshot,
};
use tracing::debug;

use super::{
    ConnectionTransition, SNAPSHOT_ORDERING, ServiceHostClient, ipc, lock_unpoison,
    revision::RevisionProgress,
    state::{ConnectionState, ConvergenceState, SnapshotStamp, observable_config_matches},
};
use crate::runtime::WindowCommand;

pub(super) enum SnapshotApply {
    Applied,
    DeferredAdopt(Box<HostServiceSnapshot>),
    Stale,
    EndpointMismatch,
}

enum UpdateConfigSendError {
    ServiceRejected(String),
    Failed(String),
}

impl ServiceHostClient {
    pub fn transition_connected_online(&self, online: bool) -> ConnectionTransition {
        let transition = self.transition_connected_online_locked(online);
        if transition.changed {
            let _ = self
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
        transition
    }

    fn transition_connected_online_locked(&self, online: bool) -> ConnectionTransition {
        let _snapshot_guard = lock_unpoison(&self.snapshot);
        let mut connection = lock_unpoison(&self.connected_online);
        let transition = transition_connection(&mut connection, online);
        if transition.changed {
            self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
        }
        transition
    }

    pub(super) fn mark_offline_if_stamp_fresh(&self, start_stamp: SnapshotStamp) -> bool {
        let transition = {
            let _snapshot_guard = lock_unpoison(&self.snapshot);
            let mut connection = lock_unpoison(&self.connected_online);
            if self.snapshot_epoch.load(SNAPSHOT_ORDERING) != start_stamp.epoch
                || connection.connection_gen != start_stamp.generation
                || connection.restart_pending
            {
                return false;
            }
            let transition = transition_connection(&mut connection, false);
            if transition.changed {
                self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
            }
            transition
        };
        if transition.changed {
            let _ = self
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
        transition.changed
    }

    pub(super) fn mark_mutation_roundtrip_online(&self) -> ConnectionTransition {
        let transition = {
            let _snapshot_guard = lock_unpoison(&self.snapshot);
            self.snapshot_epoch.fetch_add(1, SNAPSHOT_ORDERING);
            let mut connection = lock_unpoison(&self.connected_online);
            transition_connection(&mut connection, true)
        };
        if transition.changed {
            let _ = self
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
        transition
    }

    pub(super) fn record_desired_patch(&self, patch: HostServiceConfigPatch) -> u64 {
        let revision = {
            let mut connection = lock_unpoison(&self.connected_online);
            connection.apply_desired_patch(patch)
        };
        let _ = self
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
        revision
    }

    pub(super) async fn converge_entry(
        &self,
        fresh: Option<HostServiceSnapshot>,
        force: bool,
        timeout: std::time::Duration,
        fetch_first: bool,
    ) -> Result<HostServiceSnapshot, String> {
        let _guard = self.mutation_lock.lock().await;
        self.converge_locked(fresh, force, timeout, fetch_first)
            .await
    }

    pub(super) async fn converge_locked(
        &self,
        fresh: Option<HostServiceSnapshot>,
        force: bool,
        timeout: std::time::Duration,
        fetch_first: bool,
    ) -> Result<HostServiceSnapshot, String> {
        let has_fresh_snapshot = fresh.is_some();
        let mut current = match fresh {
            Some(snapshot) => {
                let rejected = snapshot.clone();
                match self.apply_snapshot_and_notify(snapshot, None, None, true) {
                    SnapshotApply::EndpointMismatch => {
                        return Err(self.endpoint_mismatch_error(&rejected));
                    }
                    SnapshotApply::DeferredAdopt(snapshot) => *snapshot,
                    SnapshotApply::Applied | SnapshotApply::Stale => self.snapshot(),
                }
            }
            None => self.snapshot(),
        };
        if !has_fresh_snapshot
            && (fetch_first
                || !self.is_transport_connected()
                || self.needs_fresh_identity_snapshot())
        {
            current = self.fetch_snapshot_and_apply_authoritative(timeout).await?;
        }
        self.ensure_identity_converged(&mut current).await?;

        for _ in 0..4 {
            let (revision, synced, mut revisioned, patch, generation, state) = {
                let connection = lock_unpoison(&self.connected_online);
                (
                    connection.desired.desired_config_revision,
                    connection.desired.synced_config_revision,
                    connection.desired.revisioned,
                    connection.desired.full_patch(),
                    connection.connection_gen,
                    connection.state,
                )
            };
            let revision_receipt_matches = if revisioned {
                match current.config_revision {
                    Some(actual) if actual > revision => {
                        self.bump_desired_revision_floor(actual.saturating_add(1));
                        current = self.snapshot();
                        continue;
                    }
                    Some(actual) if actual < revision => {
                        self.mark_revision_unconfirmed(generation, actual, false);
                        false
                    }
                    Some(_) => true,
                    None if revision == synced => {
                        self.mark_revision_unconfirmed(generation, 0, self.allow_legacy_fallback);
                        if self.allow_legacy_fallback {
                            current = self.snapshot();
                            continue;
                        }
                        return Err("The service returned no config revision receipt; refusing to restore Ready".to_owned());
                    }
                    None => false,
                }
            } else {
                true
            };
            if revision == synced && revision_receipt_matches {
                if observable_config_matches(&current, &patch, false) {
                    if state != ConvergenceState::Ready {
                        self.mark_ready(generation);
                    }
                    if self.is_online() {
                        return Ok(self.snapshot());
                    }
                    return Err("The config revision was recorded but the identity or connection has not reached Ready yet".to_owned());
                }
                self.mark_revision_unconfirmed(generation, revision.saturating_sub(1), false);
            }

            if !force && !revisioned && observable_config_matches(&current, &patch, true) {
                match self.complete_revision(generation, revision) {
                    RevisionProgress::Ready => return Ok(self.snapshot()),
                    RevisionProgress::Pending => {
                        current = self.snapshot();
                        continue;
                    }
                    RevisionProgress::Stale => {
                        return Err(
                            "The connection generation changed. Please retry config convergence"
                                .to_owned(),
                        );
                    }
                }
            }
            if !force && !self.retry_allowed(generation, revision) {
                return Err(
                    "Config sync is backing off; the latest revision is not confirmed yet"
                        .to_owned(),
                );
            }
            self.mark_syncing(generation);
            let wire_patch = if current.config_revision.is_none() && self.allow_legacy_fallback {
                patch.clone().into_legacy_clear_compatible()
            } else {
                patch.clone()
            };
            let send_res = match self.send_update_config_once(wire_patch, timeout).await {
                Err(UpdateConfigSendError::ServiceRejected(message))
                    if self.allow_legacy_fallback
                        && (patch.unattended_secret_b64.is_unchanged()
                            || patch.account_session_json.is_unchanged())
                        && (message
                            .contains("a versioned sync must carry the full config snapshot")
                            || message
                                .contains("Versioned sync must carry a full config snapshot")) =>
                {
                    lock_unpoison(&self.connected_online).desired.revisioned = false;
                    revisioned = false;
                    let mut legacy_patch = patch.clone().into_legacy_clear_compatible();
                    legacy_patch.config_revision = None;
                    self.send_update_config_once(legacy_patch, timeout).await
                }
                other => other,
            };
            if let Err(
                UpdateConfigSendError::ServiceRejected(message)
                | UpdateConfigSendError::Failed(message),
            ) = send_res
            {
                self.record_failure(generation, revision);
                return Err(message);
            }

            current = self
                .fetch_snapshot_and_apply_authoritative(ipc::IPC_CALL_TIMEOUT)
                .await?;
            self.ensure_identity_converged(&mut current).await?;
            let service_revision = current.config_revision;
            if revisioned {
                match service_revision {
                    Some(actual) if actual == revision => {}
                    Some(actual) if actual > revision => {
                        self.bump_desired_revision_floor(actual.saturating_add(1));
                        continue;
                    }
                    Some(actual) => {
                        self.record_failure(generation, revision);
                        return Err(format!(
                            "The revision #{actual} the service confirmed is lower than the expected #{revision}; the config has not converged"
                        ));
                    }
                    None if self.allow_legacy_fallback => {
                        lock_unpoison(&self.connected_online).desired.revisioned = false;
                    }
                    None => {
                        self.record_failure(generation, revision);
                        return Err("The service returned no config revision receipt; refusing to enter Ready".to_owned());
                    }
                }
            }
            if !observable_config_matches(&current, &patch, false) {
                self.record_failure(generation, revision);
                return Err("The config the service read back does not match the full expected snapshot; refusing to enter Ready".to_owned());
            }
            match self.complete_revision(generation, revision) {
                RevisionProgress::Ready => return Ok(self.snapshot()),
                RevisionProgress::Pending => current = self.snapshot(),
                RevisionProgress::Stale => {
                    return Err(
                        "The connection generation changed. Please retry config convergence"
                            .to_owned(),
                    );
                }
            }
        }
        Err("The config could not converge under concurrent changes. Please retry later".to_owned())
    }

    pub(super) async fn refresh_snapshot_once(&self) -> bool {
        let start_stamp = self.capture_snapshot_stamp();
        let fresh =
            match ipc::get_snapshot(&self.pipe_name, std::time::Duration::from_millis(900)).await {
                Ok(snapshot) => snapshot,
                Err(_) => {
                    self.mark_offline_if_stamp_fresh(start_stamp);
                    return false;
                }
            };
        let Ok(_guard) = self.mutation_lock.clone().try_lock_owned() else {
            return match self.apply_snapshot_and_notify(
                fresh,
                Some(start_stamp.epoch),
                Some(start_stamp.generation),
                true,
            ) {
                SnapshotApply::EndpointMismatch => false,
                SnapshotApply::Stale => !lock_unpoison(&self.connected_online).endpoint_rejected,
                SnapshotApply::Applied | SnapshotApply::DeferredAdopt(_) => true,
            };
        };
        let mut deferred_adopt = None;
        match self.apply_snapshot_and_notify(
            fresh,
            Some(start_stamp.epoch),
            Some(start_stamp.generation),
            true,
        ) {
            SnapshotApply::Stale => {
                return !lock_unpoison(&self.connected_online).endpoint_rejected;
            }
            SnapshotApply::EndpointMismatch => return false,
            SnapshotApply::DeferredAdopt(snapshot) => deferred_adopt = Some(*snapshot),
            SnapshotApply::Applied => {}
        }
        match self
            .converge_locked(deferred_adopt, false, ipc::IPC_CALL_TIMEOUT, false)
            .await
        {
            Ok(_) => true,
            Err(err) => {
                debug!("Background config convergence has not finished yet: {err}");
                !lock_unpoison(&self.connected_online).endpoint_rejected
            }
        }
    }

    pub(super) fn spawn_background_poller(self: &std::sync::Arc<Self>) {
        let client = std::sync::Arc::clone(self);
        let cancel = self.poll_cancel.clone();
        self.runtime_handle.spawn(async move {
            let mut interval = tokio::time::interval(ipc::SNAPSHOT_POLL_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = interval.tick() => {
                        let _ = client.refresh_snapshot_once().await;
                    }
                }
            }
        });
    }

    fn mark_syncing(&self, generation: u64) {
        let mut connection = lock_unpoison(&self.connected_online);
        if connection.connection_gen == generation
            && connection.state != ConvergenceState::Disconnected
            && !connection.restart_pending
        {
            connection.state = ConvergenceState::IdentityVerified;
            connection.connection_failed = false;
        }
    }

    fn mark_revision_unconfirmed(
        &self,
        generation: u64,
        confirmed_floor: u64,
        legacy_fallback: bool,
    ) {
        let changed = {
            let mut connection = lock_unpoison(&self.connected_online);
            if connection.connection_gen != generation {
                false
            } else {
                let before = connection.snapshot();
                connection.desired.synced_config_revision = connection
                    .desired
                    .synced_config_revision
                    .min(confirmed_floor);
                if legacy_fallback {
                    connection.desired.revisioned = false;
                }
                if connection.state != ConvergenceState::Disconnected && !connection.restart_pending
                {
                    connection.state = ConvergenceState::IdentityVerified;
                }
                before != connection.snapshot()
            }
        };
        if changed {
            let _ = self
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
    }

    fn needs_fresh_identity_snapshot(&self) -> bool {
        lock_unpoison(&self.connected_online).needs_fresh_identity_snapshot()
    }

    fn bump_desired_revision_floor(&self, floor: u64) {
        let mut connection = lock_unpoison(&self.connected_online);
        if connection.state != ConvergenceState::Disconnected
            && !connection.restart_pending
            && !connection.endpoint_rejected
            && connection.desired.desired_config_revision < floor
        {
            connection.desired.desired_config_revision = floor;
            connection.state = ConvergenceState::IdentityVerified;
            connection.retry = Default::default();
        }
    }

    fn retry_allowed(&self, generation: u64, revision: u64) -> bool {
        lock_unpoison(&self.connected_online).retry_allowed(generation, revision)
    }

    fn record_failure(&self, generation: u64, revision: u64) {
        lock_unpoison(&self.connected_online).record_failure(generation, revision);
    }

    async fn send_update_config_once(
        &self,
        wire_patch: HostServiceConfigPatch,
        timeout: std::time::Duration,
    ) -> Result<(), UpdateConfigSendError> {
        let start_stamp = self.capture_snapshot_stamp();
        match ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::UpdateConfig(wire_patch),
            timeout,
        )
        .await
        {
            Ok(HostServiceResponse::Ok) => {
                self.mark_mutation_roundtrip_online();
                Ok(())
            }
            Ok(HostServiceResponse::Error { message }) => {
                Err(UpdateConfigSendError::ServiceRejected(message))
            }
            Ok(other) => Err(UpdateConfigSendError::Failed(format!(
                "Syncing the config to the system service returned an abnormal response: {other:?}"
            ))),
            Err(err) => {
                self.mark_offline_if_stamp_fresh(start_stamp);
                Err(UpdateConfigSendError::Failed(format!(
                    "Failed to sync the config to the system service: {err}"
                )))
            }
        }
    }
}

fn transition_connection(connection: &mut ConnectionState, online: bool) -> ConnectionTransition {
    let before = connection.state;
    let prev_online = before == ConvergenceState::Ready;
    if !online && connection.restart_pending {
        return ConnectionTransition {
            prev_online,
            changed: false,
        };
    }
    if online {
        connection.mark_transport_connected();
    } else {
        connection.mark_disconnected();
    }
    ConnectionTransition {
        prev_online,
        changed: before != connection.state,
    }
}

#[cfg(test)]
#[path = "../../tests/units/service_convergence_floor.rs"]
mod floor_tests;
