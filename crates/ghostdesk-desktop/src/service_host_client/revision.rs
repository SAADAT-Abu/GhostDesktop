//! @author kongweiguang

use super::{ServiceHostClient, lock_unpoison, state::ConvergenceState};
use crate::runtime::WindowCommand;

pub(super) enum RevisionProgress {
    Ready,
    Pending,
    Stale,
}

impl ServiceHostClient {
    pub(super) fn complete_revision(&self, generation: u64, revision: u64) -> RevisionProgress {
        let (progress, changed) = {
            let mut connection = lock_unpoison(&self.connected_online);
            if connection.connection_gen != generation {
                (RevisionProgress::Stale, false)
            } else {
                let before = connection.state;
                connection.desired.synced_config_revision =
                    connection.desired.synced_config_revision.max(revision);
                connection.record_success(generation, revision);
                if connection.desired.desired_config_revision == revision
                    && connection.desired.synced_config_revision >= revision
                    && matches!(
                        connection.state,
                        ConvergenceState::IdentityVerified | ConvergenceState::ConfigSynchronized
                    )
                    && !connection.restart_pending
                    && !connection.endpoint_rejected
                    && !connection.connection_failed
                {
                    connection.state = ConvergenceState::ConfigSynchronized;
                    connection.state = ConvergenceState::Ready;
                    connection.connection_failed = false;
                    (RevisionProgress::Ready, before != connection.state)
                } else {
                    if connection.state != ConvergenceState::Disconnected
                        && !connection.restart_pending
                        && !connection.endpoint_rejected
                    {
                        connection.state = ConvergenceState::IdentityVerified;
                    }
                    (RevisionProgress::Pending, before != connection.state)
                }
            }
        };
        if changed {
            let _ = self
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
        progress
    }

    pub(super) fn mark_ready(&self, generation: u64) {
        let changed = {
            let mut connection = lock_unpoison(&self.connected_online);
            if connection.connection_gen != generation
                || connection.restart_pending
                || connection.endpoint_rejected
                || connection.connection_failed
                || !matches!(
                    connection.state,
                    ConvergenceState::IdentityVerified | ConvergenceState::ConfigSynchronized
                )
            {
                false
            } else {
                let before = connection.state;
                connection.state = ConvergenceState::ConfigSynchronized;
                connection.state = ConvergenceState::Ready;
                before != connection.state
            }
        };
        if changed {
            let _ = self
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
    }
}
