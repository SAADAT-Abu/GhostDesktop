//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_domain::{EndpointIdentity, SessionId};
use ghostdesk_infrastructure::{
    HostServiceAdoptPayload, HostServiceConfigPatch, HostServiceRequest, HostServiceResponse,
    HostServiceSnapshot, PatchValue, encode_host_secret_b64, endpoint_id_from_ed25519_seed,
};
use tracing::{debug, info, warn};

use super::{
    ServiceHostClient, ServiceHostClientInit, ipc, lock_unpoison, state::DesiredConfigState,
};
use crate::runtime::WindowCommand;

struct UnattendedRollbackGuard<'a> {
    client: &'a ServiceHostClient,
    revision: u64,
    patch: HostServiceConfigPatch,
    checkpoint: Option<DesiredConfigState>,
    rollback_secret_patch: Option<PatchValue<String>>,
}

impl UnattendedRollbackGuard<'_> {
    fn defuse(&mut self) {
        self.checkpoint = None;
    }
}

impl Drop for UnattendedRollbackGuard<'_> {
    fn drop(&mut self) {
        if let Some(checkpoint) = self.checkpoint.take() {
            self.client.rollback_unattended_config(
                self.revision,
                &self.patch,
                checkpoint,
                self.rollback_secret_patch.take(),
            );
        }
    }
}

impl ServiceHostClient {
    pub async fn connect_and_adopt(
        runtime_handle: tokio::runtime::Handle,
        host_seed: [u8; 32],
        initial_host_name: String,
        initial_patch: HostServiceConfigPatch,
        window_cmd_tx: crossbeam_channel::Sender<WindowCommand>,
    ) -> Arc<Self> {
        let pipe_name = ipc::default_pipe_name();
        let fallback_ep = endpoint_id_from_ed25519_seed(&host_seed)
            .unwrap_or_else(|_| EndpointIdentity::parse("0".repeat(64)).expect("zero hex ep"));
        let adopt_payload = HostServiceAdoptPayload {
            node_seed_b64: encode_host_secret_b64(&host_seed),
            config: initial_patch.clone(),
        };
        let initial_snapshot = HostServiceSnapshot {
            endpoint_id: fallback_ep.clone(),
            direct_addrs: Vec::new(),
            relay_url: None,
            relay_connected: false,
            observed_public_addrs: 0,
            relay_last_error: Some("Connecting to the background system service…".to_owned()),
            host_name: initial_host_name,
            current_pin: "------".to_owned(),
            allow_incoming: true,
            allow_file_transfer: true,
            identity_adopted: false,
            incoming_controllers: Vec::new(),
            hardware_codec: None,
            config_revision: None,
            assist_auth_mode: None,
            allow_same_account: None,
            unattended_password_configured: None,
        };
        let client = Self::assemble(ServiceHostClientInit {
            pipe_name: pipe_name.clone(),
            runtime_handle,
            initial_snapshot,
            transport_connected: false,
            connection_failed: true,
            pending_adopt: Some(adopt_payload),
            initial_config: initial_patch,
            config_revisioned: true,
            allow_legacy_fallback: true,
            expected_endpoint_id: fallback_ep,
            assume_ready: false,
            window_cmd_tx,
        });
        if let Some(snapshot) =
            ipc::wait_for_snapshot(&pipe_name, ipc::INITIAL_PIPE_WAIT_BUDGET).await
        {
            info!(
                "Detected the system service control pipe; starting unified identity and full config convergence"
            );
            if let Err(err) = client
                .converge_entry(Some(snapshot), true, ipc::IPC_CALL_TIMEOUT, false)
                .await
            {
                warn!(
                    "The first system service convergence has not finished yet; background polling continues: {err}"
                );
            }
        } else {
            warn!(
                "The system service control pipe was not reachable within {} seconds; the desktop starts in zero split-brain delegated mode and reconnects automatically in the background",
                ipc::INITIAL_PIPE_WAIT_BUDGET.as_secs()
            );
        }
        client.spawn_background_poller();
        client
    }

    pub async fn rotate_pin(&self) -> Result<String, String> {
        match ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::RotatePin,
            ipc::IPC_CALL_TIMEOUT,
        )
        .await
        {
            Ok(HostServiceResponse::PinRotated { pin }) => {
                {
                    let mut guard = lock_unpoison(&self.snapshot);
                    guard.current_pin = pin.clone();
                    self.snapshot_epoch.fetch_add(1, super::SNAPSHOT_ORDERING);
                }
                self.mark_mutation_roundtrip_online();
                let _ = self
                    .window_cmd_tx
                    .send(WindowCommand::RefreshConsoleSnapshots);
                Ok(pin)
            }
            Ok(HostServiceResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!(
                "Refreshing the system service temporary PIN returned an abnormal response: {other:?}"
            )),
            Err(err) => Err(format!(
                "Failed to refresh the system service temporary PIN: {err}"
            )),
        }
    }

    pub async fn update_config(&self, patch: HostServiceConfigPatch) -> Result<(), String> {
        self.record_desired_patch(patch);
        self.converge_entry(None, false, ipc::IPC_CALL_TIMEOUT, false)
            .await
            .map(|_| ())
    }

    pub async fn update_unattended_config_strong(
        &self,
        patch: HostServiceConfigPatch,
    ) -> Result<(), String> {
        self.update_unattended_config_strong_with_rollback(patch, None)
            .await
    }

    pub async fn update_unattended_config_strong_with_rollback(
        &self,
        mut patch: HostServiceConfigPatch,
        rollback_secret_patch: Option<PatchValue<String>>,
    ) -> Result<(), String> {
        patch.unattended_secret_b64 =
            super::state::normalize_secret_patch(patch.unattended_secret_b64);
        let (checkpoint, revision) = {
            let mut connection = lock_unpoison(&self.connected_online);
            let checkpoint = connection.desired.clone();
            let revision = connection.apply_desired_patch(patch.clone());
            (checkpoint, revision)
        };
        let _ = self
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
        let mut rollback = UnattendedRollbackGuard {
            client: self,
            revision,
            patch,
            checkpoint: Some(checkpoint),
            rollback_secret_patch,
        };
        let result = self
            .converge_entry(None, false, ipc::IPC_CALL_TIMEOUT, false)
            .await
            .map(|_| ());
        if result.is_ok() {
            rollback.defuse();
        }
        result
    }

    pub fn push_config_async(self: &Arc<Self>, patch: HostServiceConfigPatch) {
        let revision = self.record_desired_patch(patch);
        let client = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            let result = client
                .converge_entry(None, false, ipc::IPC_CALL_TIMEOUT, false)
                .await
                .map(|_| ());
            if let Err(err) = &result {
                debug!("Background config sync to the system service failed: {err}");
            }
            let _ = client
                .window_cmd_tx
                .send(WindowCommand::ConfigSyncResult { revision, result });
            let _ = client
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        });
    }

    pub fn push_account_session_async(self: &Arc<Self>, session_json: Option<String>) {
        self.push_config_async(HostServiceConfigPatch {
            account_session_json: ghostdesk_infrastructure::PatchValue::from_clearable(
                session_json,
            ),
            ..HostServiceConfigPatch::default()
        });
    }

    pub async fn clear_cloud_session(&self) -> Result<(), String> {
        self.record_desired_patch(HostServiceConfigPatch {
            account_session_json: ghostdesk_infrastructure::PatchValue::Clear,
            ..HostServiceConfigPatch::default()
        });
        let _guard = self.mutation_lock.lock().await;
        let start_stamp = self.capture_snapshot_stamp();
        match ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::ClearCloudSession,
            ipc::IPC_CALL_TIMEOUT,
        )
        .await
        {
            Ok(HostServiceResponse::Ok) => {
                self.mark_mutation_roundtrip_online();
                Ok(())
            }
            Ok(HostServiceResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!(
                "Cleaning up the system service cloud session returned an abnormal response: {other:?}"
            )),
            Err(err) => {
                self.mark_offline_if_stamp_fresh(start_stamp);
                Err(format!(
                    "Failed to clean up the system service cloud session: {err}"
                ))
            }
        }
    }

    pub async fn kick_session(&self, session_id: SessionId) -> Result<(), String> {
        let res = ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::KickSession { session_id },
            Duration::from_secs(4),
        )
        .await;
        lock_unpoison(&self.disconnecting_ids).remove(&session_id);
        let _ = self.refresh_snapshot_once().await;
        match res {
            Ok(HostServiceResponse::Ok) => Ok(()),
            Ok(HostServiceResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!(
                "Disconnecting the system service inbound session returned an abnormal response: {other:?}"
            )),
            Err(err) => Err(format!(
                "Failed to disconnect the system service inbound session: {err}"
            )),
        }
    }

    pub async fn kick_all_sessions(&self) -> Result<(), String> {
        let res = ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::KickAllSessions,
            Duration::from_secs(4),
        )
        .await;
        lock_unpoison(&self.disconnecting_ids).clear();
        let _ = self.refresh_snapshot_once().await;
        match res {
            Ok(HostServiceResponse::Ok) => Ok(()),
            Ok(HostServiceResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!(
                "Disconnecting all system service inbound sessions returned an abnormal response: {other:?}"
            )),
            Err(err) => Err(format!(
                "Failed to disconnect all system service inbound sessions: {err}"
            )),
        }
    }

    pub fn refresh_drivers_and_broadcast_async(self: &Arc<Self>) {
        let client = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            let _ = ipc::send_request(
                &client.pipe_name,
                &HostServiceRequest::RefreshDriversAndBroadcast,
                Duration::from_secs(4),
            )
            .await;
        });
    }

    pub fn record_hardware_codec_preference(&self, enabled: bool) -> u64 {
        self.record_desired_patch(HostServiceConfigPatch {
            hardware_codec_enabled: Some(enabled),
            ..HostServiceConfigPatch::default()
        })
    }

    pub async fn converge_hardware_codec_preference_await(
        &self,
    ) -> Result<HostServiceSnapshot, String> {
        self.converge_entry(None, true, ipc::CODEC_PROBE_IPC_TIMEOUT, false)
            .await
    }

    pub async fn await_hardware_codec_probe_await(&self) -> Result<HostServiceSnapshot, String> {
        let _guard = self.mutation_lock.lock().await;
        match ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::AwaitHardwareCodecProbe,
            ipc::CODEC_PROBE_IPC_TIMEOUT,
        )
        .await
        {
            Ok(HostServiceResponse::Ok) => {
                self.mark_mutation_roundtrip_online();
            }
            Ok(HostServiceResponse::Error { message }) => {
                debug!(
                    "Waiting for the system service in-flight hardware probe returned a degradable error (compatible with older services): {message}"
                );
            }
            Ok(other) => {
                debug!(
                    "Waiting for the system service in-flight hardware probe returned an unexpected response (continuing to refresh the snapshot): {other:?}"
                );
            }
            Err(err) => {
                debug!(
                    "Waiting for the system service in-flight hardware probe transport returned a degradable error (continuing to refresh the snapshot): {err}"
                );
            }
        }
        self.fetch_snapshot_and_apply_authoritative(ipc::IPC_CALL_TIMEOUT)
            .await
    }

    pub async fn sync_hardware_codec_preference_await(
        &self,
        enabled: bool,
    ) -> Result<HostServiceSnapshot, String> {
        self.record_hardware_codec_preference(enabled);
        self.converge_hardware_codec_preference_await().await
    }

    pub async fn reprobe_hardware_codecs_await(&self) -> Result<HostServiceSnapshot, String> {
        let _guard = self.mutation_lock.lock().await;
        let start_stamp = self.capture_snapshot_stamp();
        match ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::ReprobeHardwareCodecs,
            ipc::CODEC_PROBE_IPC_TIMEOUT,
        )
        .await
        {
            Ok(HostServiceResponse::Ok) => {
                self.mark_mutation_roundtrip_online();
                self.fetch_snapshot_and_apply_authoritative(ipc::IPC_CALL_TIMEOUT)
                    .await?;
                self.converge_locked(None, false, ipc::IPC_CALL_TIMEOUT, false)
                    .await
            }
            Ok(HostServiceResponse::Error { message }) => {
                self.mark_mutation_roundtrip_online();
                Err(format!(
                    "The system service failed to detect hardware codecs again: {message}"
                ))
            }
            Ok(other) => Err(format!(
                "The system service hardware codec redetection returned an abnormal response: {other:?}"
            )),
            Err(err) => {
                self.mark_offline_if_stamp_fresh(start_stamp);
                Err(format!(
                    "Failed to ask the system service to detect hardware codecs again: {err}"
                ))
            }
        }
    }

    pub async fn retry_connect_await(&self) -> Result<HostServiceSnapshot, String> {
        let snapshot = self
            .converge_entry(None, true, Duration::from_secs(4), true)
            .await?;
        if !self.is_online() {
            return Err("The background system service has not finished identity or config convergence yet. Please retry later".to_owned());
        }
        Ok(snapshot)
    }

    pub async fn refresh_snapshot_now(&self) -> bool {
        self.refresh_snapshot_once().await
    }
}
