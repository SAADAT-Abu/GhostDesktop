//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_infrastructure::{HostServiceConfigPatch, HostServiceSnapshot, PatchValue};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SnapshotStamp {
    pub(super) epoch: u64,
    pub(super) generation: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ConvergenceState {
    #[default]
    Disconnected,
    Connected,
    IdentityVerified,
    ConfigSynchronized,
    Ready,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigConvergenceSnapshot {
    pub state: ConvergenceState,
    pub desired_config_revision: u64,
    pub synced_config_revision: u64,
    pub restart_pending: bool,
    pub config_revisioned: bool,
}

#[derive(Clone, Debug)]
pub(super) struct DesiredConfigState {
    pub(super) config: HostServiceConfigPatch,
    pub(super) desired_config_revision: u64,
    pub(super) synced_config_revision: u64,
    pub(super) revisioned: bool,
}

impl DesiredConfigState {
    fn new(mut config: HostServiceConfigPatch, revisioned: bool) -> Self {
        config.unattended_secret_b64 = normalize_secret_patch(config.unattended_secret_b64);
        let has_config = config != HostServiceConfigPatch::default();
        let desired_config_revision = u64::from(revisioned || has_config);
        Self {
            config,
            desired_config_revision,
            synced_config_revision: 0,
            revisioned,
        }
    }

    pub(super) fn merge_patch(&mut self, patch: HostServiceConfigPatch) -> u64 {
        merge_config_patch(&mut self.config, patch);
        self.desired_config_revision = self.desired_config_revision.saturating_add(1);
        self.desired_config_revision
    }

    pub(super) fn full_patch(&self) -> HostServiceConfigPatch {
        let mut patch = self.config.clone();
        patch.config_revision = self.revisioned.then_some(self.desired_config_revision);
        patch
    }
}

pub(super) struct ConnectionState {
    pub(super) state: ConvergenceState,
    pub(super) connection_gen: u64,
    pub(super) snapshot_verified_gen: Option<u64>,
    pub(super) identity_verified_gen: Option<u64>,
    pub(super) connection_failed: bool,
    pub(super) restart_pending: bool,
    pub(super) endpoint_rejected: bool,
    pub(super) desired: DesiredConfigState,
    pub(super) retry: RetryState,
}

#[derive(Default)]
pub(super) struct RetryState {
    pub(super) key: Option<(u64, u64)>,
    pub(super) consecutive_failures: u32,
    pub(super) next_attempt_at: Option<Instant>,
}

impl ConnectionState {
    pub(super) fn new(
        transport_connected: bool,
        connection_failed: bool,
        initial_config: HostServiceConfigPatch,
        revisioned: bool,
        assume_ready: bool,
        initial_identity_verified: bool,
    ) -> Self {
        let desired = DesiredConfigState::new(initial_config, revisioned);
        let state = if assume_ready && desired.desired_config_revision == 0 {
            ConvergenceState::Ready
        } else if transport_connected {
            ConvergenceState::Connected
        } else {
            ConvergenceState::Disconnected
        };
        let synced_config_revision = if state == ConvergenceState::Ready {
            desired.desired_config_revision
        } else {
            0
        };
        let connection_gen = u64::from(transport_connected);
        let identity_verified_gen = (state == ConvergenceState::Ready || initial_identity_verified)
            .then_some(connection_gen);
        let snapshot_verified_gen = identity_verified_gen;
        Self {
            state,
            connection_gen,
            snapshot_verified_gen,
            identity_verified_gen,
            connection_failed,
            restart_pending: false,
            endpoint_rejected: false,
            desired: DesiredConfigState {
                synced_config_revision,
                ..desired
            },
            retry: RetryState::default(),
        }
    }

    pub(super) fn snapshot(&self) -> ConfigConvergenceSnapshot {
        ConfigConvergenceSnapshot {
            state: self.state,
            desired_config_revision: self.desired.desired_config_revision,
            synced_config_revision: self.desired.synced_config_revision,
            restart_pending: self.restart_pending,
            config_revisioned: self.desired.revisioned,
        }
    }

    pub(super) fn mark_transport_connected(&mut self) {
        if self.state == ConvergenceState::Disconnected {
            self.state = ConvergenceState::Connected;
            self.connection_gen = self.connection_gen.saturating_add(1);
            self.snapshot_verified_gen = None;
            self.identity_verified_gen = None;
            self.desired.synced_config_revision = 0;
        }
        self.connection_failed = false;
    }

    pub(super) fn mark_disconnected(&mut self) {
        self.state = ConvergenceState::Disconnected;
        self.connection_failed = true;
        self.restart_pending = false;
        self.snapshot_verified_gen = None;
        self.identity_verified_gen = None;
        self.desired.synced_config_revision = 0;
    }

    pub(super) fn mark_identity_verified(&mut self) {
        if self.state == ConvergenceState::Connected
            && !self.restart_pending
            && !self.endpoint_rejected
        {
            self.state = ConvergenceState::IdentityVerified;
            self.connection_failed = false;
            self.snapshot_verified_gen = Some(self.connection_gen);
            self.identity_verified_gen = Some(self.connection_gen);
        }
    }

    pub(super) fn mark_endpoint_rejected(&mut self) {
        self.connection_gen = self.connection_gen.saturating_add(1);
        self.state = ConvergenceState::Connected;
        self.connection_failed = true;
        self.restart_pending = false;
        self.endpoint_rejected = true;
        self.snapshot_verified_gen = None;
        self.identity_verified_gen = None;
        self.desired.synced_config_revision = 0;
    }

    pub(super) fn needs_fresh_identity_snapshot(&self) -> bool {
        self.endpoint_rejected || self.snapshot_verified_gen != Some(self.connection_gen)
    }

    pub(super) fn mark_restarting(&mut self) {
        self.state = ConvergenceState::Connected;
        self.restart_pending = true;
        self.snapshot_verified_gen = None;
        self.identity_verified_gen = None;
        self.connection_failed = false;
        self.desired.synced_config_revision = 0;
    }

    pub(super) fn record_failure(&mut self, generation: u64, revision: u64) {
        let key = (generation, revision);
        if self.retry.key != Some(key) {
            self.retry = RetryState {
                key: Some(key),
                ..RetryState::default()
            };
        }
        self.retry.consecutive_failures = self.retry.consecutive_failures.saturating_add(1);
        let exponent = self.retry.consecutive_failures.saturating_sub(1).min(4);
        let seconds = 2u64.saturating_mul(1u64 << exponent).min(30);
        self.retry.next_attempt_at = Some(Instant::now() + Duration::from_secs(seconds));
    }

    pub(super) fn retry_allowed(&mut self, generation: u64, revision: u64) -> bool {
        let key = (generation, revision);
        if self.retry.key != Some(key) {
            self.retry = RetryState {
                key: Some(key),
                ..RetryState::default()
            };
            return true;
        }
        self.retry
            .next_attempt_at
            .is_none_or(|next| Instant::now() >= next)
    }

    pub(super) fn record_success(&mut self, generation: u64, revision: u64) {
        if self.retry.key == Some((generation, revision)) {
            self.retry = RetryState {
                key: Some((generation, revision)),
                ..RetryState::default()
            };
        }
    }

    pub(super) fn apply_desired_patch(&mut self, patch: HostServiceConfigPatch) -> u64 {
        let revision = self.desired.merge_patch(patch);
        if matches!(
            self.state,
            ConvergenceState::Ready | ConvergenceState::ConfigSynchronized
        ) {
            self.state = ConvergenceState::IdentityVerified;
        }
        self.retry = RetryState::default();
        revision
    }
}

pub(super) fn normalize_secret_patch(patch: PatchValue<String>) -> PatchValue<String> {
    match patch {
        PatchValue::Set(s) if s.trim().is_empty() => PatchValue::Clear,
        other => other,
    }
}

fn merge_config_patch(base: &mut HostServiceConfigPatch, patch: HostServiceConfigPatch) {
    let HostServiceConfigPatch {
        device_name,
        relay_policy,
        access_policy,
        enable_lan_discovery,
        assist_auth_mode,
        allow_file_transfer,
        allow_same_account,
        unattended_secret_b64,
        account_session_json,
        preferred_virtual_display,
        preferred_virtual_audio,
        hardware_codec_enabled,
        keep_virtual_displays_on_disconnect,
        config_revision: _,
    } = patch;
    if device_name.is_some() {
        base.device_name = device_name;
    }
    if relay_policy.is_some() {
        base.relay_policy = relay_policy;
    }
    if access_policy.is_some() {
        base.access_policy = access_policy;
    }
    if enable_lan_discovery.is_some() {
        base.enable_lan_discovery = enable_lan_discovery;
    }
    if assist_auth_mode.is_some() {
        base.assist_auth_mode = assist_auth_mode;
    }
    if allow_file_transfer.is_some() {
        base.allow_file_transfer = allow_file_transfer;
    }
    if allow_same_account.is_some() {
        base.allow_same_account = allow_same_account;
    }
    merge_patch_value(
        &mut base.unattended_secret_b64,
        normalize_secret_patch(unattended_secret_b64),
    );
    merge_patch_value(&mut base.account_session_json, account_session_json);
    merge_patch_value(
        &mut base.preferred_virtual_display,
        preferred_virtual_display,
    );
    merge_patch_value(&mut base.preferred_virtual_audio, preferred_virtual_audio);
    if hardware_codec_enabled.is_some() {
        base.hardware_codec_enabled = hardware_codec_enabled;
    }
    if keep_virtual_displays_on_disconnect.is_some() {
        base.keep_virtual_displays_on_disconnect = keep_virtual_displays_on_disconnect;
    }
}

fn merge_patch_value<T>(base: &mut PatchValue<T>, patch: PatchValue<T>) {
    if !patch.is_unchanged() {
        *base = patch;
    }
}

pub(super) fn observable_config_matches(
    snapshot: &HostServiceSnapshot,
    desired: &HostServiceConfigPatch,
    skip_write_check: bool,
) -> bool {
    if skip_write_check
        && (desired.relay_policy.is_some()
            || desired.enable_lan_discovery.is_some()
            || desired.assist_auth_mode.is_some()
            || desired.allow_same_account.is_some()
            || !desired.unattended_secret_b64.is_unchanged()
            || !desired.account_session_json.is_unchanged()
            || !desired.preferred_virtual_display.is_unchanged()
            || !desired.preferred_virtual_audio.is_unchanged()
            || desired.keep_virtual_displays_on_disconnect.is_some())
    {
        return false;
    }
    if let Some(name) = desired.device_name.as_deref()
        && snapshot.host_name != name
    {
        return false;
    }
    if let Some(policy) = desired.access_policy.as_ref()
        && snapshot.allow_incoming != policy.allow_incoming
    {
        return false;
    }
    if let Some(allow) = desired.allow_file_transfer
        && snapshot.allow_file_transfer != allow
    {
        return false;
    }
    if let Some(enabled) = desired.hardware_codec_enabled {
        match snapshot.hardware_codec.as_ref() {
            Some(hardware) if hardware.user_enabled == enabled => {}
            Some(_) => return false,
            None if skip_write_check => return false,
            None => {}
        }
    }
    if let (Some(actual_mode), Some(want_mode)) =
        (snapshot.assist_auth_mode, desired.assist_auth_mode)
        && actual_mode != want_mode
    {
        return false;
    }
    if let (Some(actual_same), Some(want_same)) =
        (snapshot.allow_same_account, desired.allow_same_account)
        && actual_same != want_same
    {
        return false;
    }
    if let Some(actual_cfg) = snapshot.unattended_password_configured {
        match &desired.unattended_secret_b64 {
            PatchValue::Set(s) if !s.trim().is_empty() => {
                if !actual_cfg {
                    return false;
                }
            }
            PatchValue::Set(_) | PatchValue::Clear => {
                if actual_cfg {
                    return false;
                }
            }
            PatchValue::Unchanged => {}
        }
    }
    true
}
