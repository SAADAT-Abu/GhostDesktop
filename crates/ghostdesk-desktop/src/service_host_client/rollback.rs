//! @author kongweiguang

use ghostdesk_infrastructure::{HostServiceConfigPatch, PatchValue};

use super::{
    ServiceHostClient, lock_unpoison,
    state::{ConvergenceState, DesiredConfigState, normalize_secret_patch},
};
use crate::runtime::WindowCommand;

impl ServiceHostClient {
    pub(super) fn rollback_unattended_config(
        &self,
        revision: u64,
        patch: &HostServiceConfigPatch,
        checkpoint: DesiredConfigState,
        rollback_secret_patch: Option<PatchValue<String>>,
    ) {
        let explicit_secret_rollback = rollback_secret_patch
            .map(normalize_secret_patch)
            .filter(|p| !p.is_unchanged());
        {
            let mut connection = lock_unpoison(&self.connected_online);
            let mut restored = false;
            let current_desired = connection.desired.desired_config_revision;
            if current_desired == revision {
                connection.desired.config = checkpoint.config;
                if let Some(secret_patch) = explicit_secret_rollback {
                    connection.desired.config.unattended_secret_b64 = secret_patch;
                }
                restored = true;
            } else {
                if connection.desired.config.unattended_secret_b64 == patch.unattended_secret_b64 {
                    connection.desired.config.unattended_secret_b64 = explicit_secret_rollback
                        .unwrap_or_else(|| checkpoint.config.unattended_secret_b64.clone());
                    restored = true;
                }
                if patch.assist_auth_mode.is_some()
                    && connection.desired.config.assist_auth_mode == patch.assist_auth_mode
                {
                    connection.desired.config.assist_auth_mode = checkpoint.config.assist_auth_mode;
                    restored = true;
                }
            }
            if restored {
                connection.desired.desired_config_revision =
                    current_desired.max(revision).saturating_add(1);
                connection.desired.synced_config_revision = connection
                    .desired
                    .synced_config_revision
                    .min(revision.saturating_sub(1));
                if matches!(
                    connection.state,
                    ConvergenceState::Ready | ConvergenceState::ConfigSynchronized
                ) {
                    connection.state = ConvergenceState::IdentityVerified;
                }
                connection.retry = Default::default();
            }
        }
        let _ = self
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
    }
}
