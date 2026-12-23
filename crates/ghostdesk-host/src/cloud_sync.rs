//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Utc;
use ghostdesk_application::{
    HostSessionOrchestrator,
    ports::{
        storage::SecretVault,
        transport::{RelayPolicy, TransportEndpoint},
    },
};
use ghostdesk_domain::{AccessMode, AccessPolicy, EndpointIdentity, TrustRecord};
use ghostdesk_infrastructure::{
    EncryptedSecretVault,
    cloud::server_client::{
        HeartbeatDeviceRequest, RegisterDeviceRequest, ServerApiClient, ServerDevicesListResponse,
        device_os_to_api, is_controller_device_view,
    },
};
use ghostdesk_transport::{CustomRelayHint, IrohTransportEndpoint};
#[path = "cloud_sync_session.rs"]
mod session;
pub use session::{StoredHostAccountSession, extract_startup_custom_relay_hint};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::shared_peer::{current_device_os, resolve_effective_device_name};

pub const HOST_ACCOUNT_SESSION_VAULT_KEY: &str = "ghostdesk/account/session/v1";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const PRE_HANDSHAKE_SYNC_TIMEOUT: Duration = Duration::from_millis(1_800);
const UNKNOWN_PEER_SYNC_DEBOUNCE: Duration = Duration::from_millis(300);
const KNOWN_PEER_SYNC_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct CloudSyncState {
    session: Option<StoredHostAccountSession>,
    last_synced_instant: Option<Instant>,
    synced_endpoints: Vec<EndpointIdentity>,
    controller_endpoints: Vec<EndpointIdentity>,
}

#[derive(Default)]
struct CoalescedCloudSync {
    pending_relay_policy: Option<RelayPolicy>,
    pending: bool,
    restart_heartbeat: bool,
    worker_running: bool,
}

pub struct HostCloudSyncManager {
    api: ServerApiClient,
    runtime_handle: tokio::runtime::Handle,
    vault: Arc<EncryptedSecretVault>,
    endpoint: Arc<IrohTransportEndpoint>,
    orchestrator: Arc<HostSessionOrchestrator>,
    state: Mutex<CloudSyncState>,
    base_policy: Mutex<AccessPolicy>,
    allow_same_account: Mutex<bool>,
    device_name: Mutex<String>,
    sync_lock: AsyncMutex<()>,
    pub(crate) session_op_lock: AsyncMutex<()>,
    policy_apply_lock: Mutex<()>,
    heartbeat_cancel: AsyncMutex<Option<CancellationToken>>,
    coalesced_sync: Mutex<CoalescedCloudSync>,
    session_generation: AtomicU64,
}

impl HostCloudSyncManager {
    pub fn new(
        runtime_handle: tokio::runtime::Handle,
        vault: Arc<EncryptedSecretVault>,
        endpoint: Arc<IrohTransportEndpoint>,
        orchestrator: Arc<HostSessionOrchestrator>,
        initial_policy: AccessPolicy,
        allow_same_account: bool,
        device_name: String,
    ) -> Result<Arc<Self>, String> {
        let clean_name = resolve_effective_device_name(&device_name);
        orchestrator.update_host_name(&clean_name);
        Ok(Arc::new(Self {
            api: ServerApiClient::new()?,
            runtime_handle,
            vault,
            endpoint,
            orchestrator,
            state: Mutex::new(CloudSyncState::default()),
            base_policy: Mutex::new(initial_policy),
            allow_same_account: Mutex::new(allow_same_account),
            device_name: Mutex::new(clean_name),
            sync_lock: AsyncMutex::new(()),
            session_op_lock: AsyncMutex::new(()),
            policy_apply_lock: Mutex::new(()),
            heartbeat_cancel: AsyncMutex::new(None),
            coalesced_sync: Mutex::new(CoalescedCloudSync::default()),
            session_generation: AtomicU64::new(0),
        }))
    }

    pub(crate) fn is_same_session(&self, stored: &StoredHostAccountSession) -> bool {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .session
            .as_ref()
            .is_some_and(|existing| same_stored_session(existing, stored))
    }

    pub(crate) fn commit_stored_session_memory_with_guard(
        &self,
        _op_guard: &tokio::sync::MutexGuard<'_, ()>,
        stored: StoredHostAccountSession,
    ) -> Result<bool, String> {
        let unchanged = self.is_same_session(&stored);
        if unchanged {
            return Ok(false);
        }
        self.apply_stored_session_memory(stored)?;
        Ok(true)
    }

    pub(crate) async fn commit_cleared_session_memory_with_guard(
        &self,
        _op_guard: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<(), String> {
        self.revoke_session_memory_locked().await
    }

    fn apply_stored_session_memory(&self, stored: StoredHostAccountSession) -> Result<(), String> {
        let need_policy_refresh = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.session_generation.fetch_add(1, Ordering::SeqCst);
            let identity_changed = guard.session.as_ref().is_some_and(|prev| {
                prev.server_url != stored.server_url || prev.username != stored.username
            });
            let had_stale_endpoints =
                !guard.synced_endpoints.is_empty() || !guard.controller_endpoints.is_empty();
            guard.session = Some(stored);
            if identity_changed || had_stale_endpoints {
                guard.synced_endpoints.clear();
                guard.controller_endpoints.clear();
                guard.last_synced_instant = None;
            }
            identity_changed || had_stale_endpoints
        };
        if need_policy_refresh {
            self.apply_effective_access_policy()?;
        }
        Ok(())
    }

    pub async fn store_session_without_sync(
        &self,
        stored: StoredHostAccountSession,
    ) -> Result<(), String> {
        let _op_guard = self.session_op_lock.lock().await;
        self.store_session_without_sync_locked(stored).await
    }

    async fn store_session_without_sync_locked(
        &self,
        stored: StoredHostAccountSession,
    ) -> Result<(), String> {
        self.session_generation.fetch_add(1, Ordering::SeqCst);
        let encoded = serde_json::to_vec(&stored)
            .map_err(|err| format!("Failed to encode the service account session: {err}"))?;
        self.vault
            .store_secret(HOST_ACCOUNT_SESSION_VAULT_KEY, &encoded)
            .await
            .map_err(|err| {
                format!("Failed to write the account session to the service encrypted Vault: {err}")
            })?;
        self.apply_stored_session_memory(stored)
    }

    pub async fn store_session_without_sync_if_changed(
        &self,
        stored: StoredHostAccountSession,
    ) -> Result<bool, String> {
        let _op_guard = self.session_op_lock.lock().await;
        if self.is_same_session(&stored) {
            return Ok(false);
        }
        self.store_session_without_sync_locked(stored).await?;
        Ok(true)
    }

    pub fn schedule_background_sync(self: &Arc<Self>, restart_heartbeat: bool) {
        self.schedule_relay_rebind_and_sync(None, true, restart_heartbeat);
    }

    pub fn schedule_relay_rebind_and_sync(
        self: &Arc<Self>,
        relay_policy: Option<RelayPolicy>,
        sync_cloud: bool,
        restart_heartbeat: bool,
    ) {
        let effective_sync = sync_cloud && self.has_session();
        if relay_policy.is_none() && !effective_sync {
            return;
        }
        let should_spawn = {
            let mut guard = self
                .coalesced_sync
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(policy) = relay_policy {
                guard.pending_relay_policy = Some(policy);
            }
            if effective_sync {
                guard.pending = true;
            }
            guard.restart_heartbeat |= restart_heartbeat;
            if guard.worker_running {
                false
            } else {
                guard.worker_running = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let mgr = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            loop {
                let (next_relay_policy, do_sync, restart_hb) = {
                    let mut guard = mgr.coalesced_sync.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.pending_relay_policy.is_none() && !guard.pending {
                        guard.worker_running = false;
                        break;
                    }
                    (
                        guard.pending_relay_policy.take(),
                        std::mem::take(&mut guard.pending),
                        std::mem::take(&mut guard.restart_heartbeat),
                    )
                };
                if let Some(policy) = next_relay_policy {
                    mgr.apply_relay_policy_with_matching_hint(&policy).await;
                }
                if !do_sync || !mgr.has_session() {
                    continue;
                }
                let _ = mgr.register_and_sync_once().await;
                if restart_hb && mgr.has_session() {
                    mgr.restart_heartbeat_task().await;
                }
            }
        });
    }

    pub fn has_session(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .session
            .is_some()
    }

    pub async fn sync_and_restart_heartbeat(self: &Arc<Self>) {
        if !self.has_session() {
            return;
        }
        let _ = self.register_and_sync_once().await;
        self.restart_heartbeat_task().await;
    }

    pub async fn apply_session(
        self: &Arc<Self>,
        session: Option<StoredHostAccountSession>,
    ) -> Result<(), String> {
        let Some(stored) = session else {
            return self.clear_session().await;
        };
        self.store_session_without_sync(stored).await?;
        self.apply_relay_policy_with_matching_hint(&self.endpoint.relay_policy())
            .await;
        self.schedule_background_sync(true);
        Ok(())
    }

    pub async fn clear_session(&self) -> Result<(), String> {
        let _op_guard = self.session_op_lock.lock().await;
        self.clear_session_locked().await
    }

    pub async fn clear_session_if_generation(&self, expected_gen: u64) -> Result<bool, String> {
        let _op_guard = self.session_op_lock.lock().await;
        if self.session_generation.load(Ordering::SeqCst) != expected_gen {
            return Ok(false);
        }
        self.clear_session_locked().await?;
        Ok(true)
    }

    async fn revoke_session_memory_locked(&self) -> Result<(), String> {
        self.session_generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut guard = self
                .coalesced_sync
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.pending = false;
            guard.restart_heartbeat = false;
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.session_generation.fetch_add(1, Ordering::SeqCst);
            guard.session = None;
            guard.last_synced_instant = None;
            guard.synced_endpoints.clear();
            guard.controller_endpoints.clear();
        }
        self.shutdown().await;
        self.apply_effective_access_policy()
    }

    async fn clear_session_locked(&self) -> Result<(), String> {
        let policy_res = self.revoke_session_memory_locked().await;
        self.vault
            .delete_secret(HOST_ACCOUNT_SESSION_VAULT_KEY)
            .await
            .map_err(|err| {
                format!("Failed to clear the cloud session from the service Vault: {err}")
            })?;
        policy_res
    }

    pub(crate) fn apply_policy_and_name_local(
        &self,
        policy: AccessPolicy,
        allow_same_account: Option<bool>,
        device_name: String,
    ) -> Result<bool, String> {
        let effective = resolve_effective_device_name(&device_name);
        let policy_changed = {
            let mut guard = self.base_policy.lock().unwrap_or_else(|p| p.into_inner());
            if *guard != policy {
                *guard = policy;
                true
            } else {
                false
            }
        };
        let (allow_changed, allow_enabled) = if let Some(allow) = allow_same_account {
            let mut guard = self
                .allow_same_account
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if *guard != allow {
                *guard = allow;
                (true, allow)
            } else {
                (false, false)
            }
        } else {
            (false, false)
        };
        let name_changed = {
            let mut guard = self.device_name.lock().unwrap_or_else(|p| p.into_inner());
            if *guard != effective {
                *guard = effective.clone();
                true
            } else {
                false
            }
        };
        if name_changed {
            self.orchestrator.update_host_name(&effective);
        }
        if policy_changed || allow_changed {
            self.apply_effective_access_policy()?;
        }
        Ok(policy_changed || allow_enabled || name_changed)
    }

    pub fn update_policy_and_name(
        self: &Arc<Self>,
        policy: AccessPolicy,
        allow_same_account: Option<bool>,
        device_name: String,
    ) -> Result<(), String> {
        let changed = self.apply_policy_and_name_local(policy, allow_same_account, device_name)?;
        if changed && self.has_session() {
            self.schedule_background_sync(false);
        }
        Ok(())
    }

    pub fn allow_same_account(&self) -> bool {
        *self
            .allow_same_account
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub async fn apply_relay_policy_with_matching_hint(&self, policy: &RelayPolicy) {
        let hint = if matches!(policy, RelayPolicy::Disabled) {
            CustomRelayHint::default()
        } else {
            self.nat_discovery_hint_for(policy)
        };
        if let Err(err) = self
            .endpoint
            .apply_relay_policy_with_hint(policy.clone(), hint)
            .await
        {
            debug!("The service failed to apply the relay policy and QAD hints: {err}");
        }
    }

    pub async fn refresh_trust_for_incoming_peer(&self, peer: &EndpointIdentity) {
        if *peer == self.endpoint.local_endpoint_id() {
            return;
        }
        if !*self
            .allow_same_account
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            return;
        }
        if self
            .base_policy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .trusted_peers
            .iter()
            .any(|tp| &tp.peer_endpoint == peer && !tp.revoked)
        {
            return;
        }
        let Ok(_sync_guard) =
            tokio::time::timeout(PRE_HANDSHAKE_SYNC_TIMEOUT, self.sync_lock.lock()).await
        else {
            return;
        };
        let (expected_gen, sess) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let Some(sess) = guard.session.clone() else {
                return;
            };
            let known =
                guard.synced_endpoints.contains(peer) || guard.controller_endpoints.contains(peer);
            let debounce = if known {
                KNOWN_PEER_SYNC_DEBOUNCE
            } else {
                UNKNOWN_PEER_SYNC_DEBOUNCE
            };
            if guard
                .last_synced_instant
                .is_some_and(|ts| ts.elapsed() < debounce)
            {
                return;
            }
            (self.session_generation.load(Ordering::SeqCst), sess)
        };
        match tokio::time::timeout(
            PRE_HANDSHAKE_SYNC_TIMEOUT,
            self.api.list_devices(&sess.server_url, &sess.token),
        )
        .await
        {
            Ok(Ok(list)) => {
                if self.update_cloud_endpoints_if_generation(expected_gen, &list) {
                    let _ = self.apply_effective_access_policy();
                }
            }
            Ok(Err(err)) if err.contains("unauthorized") => {
                drop(_sync_guard);
                let _ = self.clear_session_if_generation(expected_gen).await;
            }
            Ok(Err(err)) => debug!(
                "Refreshing the cloud allowlist before the service handshake is temporarily unavailable: {err}"
            ),
            Err(_) => debug!(
                "Refreshing the cloud allowlist before the service handshake timed out; using the latest cache"
            ),
        }
    }

    pub async fn shutdown(&self) {
        if let Some(cancel) = self.heartbeat_cancel.lock().await.take() {
            cancel.cancel();
        }
    }

    async fn register_and_sync_once(&self) -> Result<usize, String> {
        let _guard = self.sync_lock.lock().await;
        let (expected_gen, sess) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let sess = guard
                .session
                .clone()
                .ok_or_else(|| "The service has no cloud session configured".to_owned())?;
            (self.session_generation.load(Ordering::SeqCst), sess)
        };

        let local_id = self.endpoint.local_endpoint_id();
        let local_addr = self.endpoint.local_peer_address().ok();
        let direct_addrs = local_addr
            .as_ref()
            .map(|a| a.direct_addrs.clone())
            .unwrap_or_default();
        let relay_url = local_addr
            .as_ref()
            .and_then(|a| a.relay_url.clone())
            .or_else(|| sess.relay_url.clone());
        let name = self
            .device_name
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();

        let reg_req = RegisterDeviceRequest {
            endpoint_id: local_id.as_str().to_owned(),
            name,
            os: device_os_to_api(current_device_os()).to_owned(),
            role: Some("host".to_owned()),
            favorite: None,
            wol_mac: None,
            wol_broadcast: None,
            relay_url,
            direct_addrs,
        };
        if let Err(err) = self
            .api
            .register_device(&sess.server_url, &sess.token, &reg_req)
            .await
        {
            if err.contains("unauthorized") {
                drop(_guard);
                let _ = self.clear_session_if_generation(expected_gen).await;
            }
            return Err(err);
        }
        if self.session_generation.load(Ordering::SeqCst) != expected_gen {
            return Ok(0);
        }
        let list = match self.api.list_devices(&sess.server_url, &sess.token).await {
            Ok(list) => list,
            Err(err) => {
                if err.contains("unauthorized") {
                    drop(_guard);
                    let _ = self.clear_session_if_generation(expected_gen).await;
                }
                return Err(err);
            }
        };
        if !self.update_cloud_endpoints_if_generation(expected_gen, &list) {
            return Ok(0);
        }
        if self.session_generation.load(Ordering::SeqCst) == expected_gen {
            self.apply_effective_access_policy()?;
        }
        Ok(list.devices.len())
    }

    async fn restart_heartbeat_task(self: &Arc<Self>) {
        let next_cancel = CancellationToken::new();
        {
            let mut guard = self.heartbeat_cancel.lock().await;
            if !self.has_session() {
                return;
            }
            if let Some(old) = guard.replace(next_cancel.clone()) {
                old.cancel();
            }
        }
        let mgr = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            let mut interval = tokio::time::interval(HEARTBEAT_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = next_cancel.cancelled() => break,
                    _ = interval.tick() => {
                        let (expected_gen, sess) = {
                            let guard = mgr.state.lock().unwrap_or_else(|p| p.into_inner());
                            let Some(sess) = guard.session.clone() else {
                                break;
                            };
                            (mgr.session_generation.load(Ordering::SeqCst), sess)
                        };
                        let local_id = mgr.endpoint.local_endpoint_id();
                        let local_addr = mgr.endpoint.local_peer_address().ok();
                        let hb_req = HeartbeatDeviceRequest {
                            endpoint_id: local_id.as_str().to_owned(),
                            relay_url: local_addr
                                .as_ref()
                                .and_then(|a| a.relay_url.clone())
                                .or_else(|| sess.relay_url.clone()),
                            direct_addrs: local_addr
                                .map(|a| a.direct_addrs)
                                .unwrap_or_default(),
                        };
                        match mgr.api.heartbeat_device(&sess.server_url, &sess.token, &hb_req).await {
                            Ok(_) => {}
                            Err(err) if err.contains("unauthorized") => {
                                warn!("The service 30s heartbeat detected an invalid account token; clearing the session: {err}");
                                if mgr.clear_session_if_generation(expected_gen).await.unwrap_or(false)
                                    || !mgr.has_session()
                                {
                                    break;
                                }
                                continue;
                            }
                            Err(err) if err.contains("not_found") => {
                                if mgr.session_generation.load(Ordering::SeqCst) == expected_gen {
                                    let _ = mgr.register_and_sync_once().await;
                                }
                                continue;
                            }
                            Err(err) => {
                                debug!("The service 30s heartbeat report failed: {err}");
                                continue;
                            }
                        }
                        if mgr.session_generation.load(Ordering::SeqCst) != expected_gen {
                            continue;
                        }
                        let _guard = mgr.sync_lock.lock().await;
                        if mgr.session_generation.load(Ordering::SeqCst) != expected_gen {
                            continue;
                        }
                        match mgr.api.list_devices(&sess.server_url, &sess.token).await {
                            Ok(list) => {
                                if mgr.update_cloud_endpoints_if_generation(expected_gen, &list) {
                                    let _ = mgr.apply_effective_access_policy();
                                }
                            }
                            Err(err) if err.contains("unauthorized") => {
                                drop(_guard);
                                if mgr.clear_session_if_generation(expected_gen).await.unwrap_or(false)
                                    || !mgr.has_session()
                                {
                                    break;
                                }
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
        });
    }

    fn update_cloud_endpoints_if_generation(
        &self,
        expected_gen: u64,
        cloud: &ServerDevicesListResponse,
    ) -> bool {
        let local_id = self.endpoint.local_endpoint_id();
        let mut controller_eps = Vec::new();
        for raw in &cloud.controller_endpoint_ids {
            if let Ok(ep) = EndpointIdentity::parse(raw)
                && ep != local_id
                && !controller_eps.contains(&ep)
            {
                controller_eps.push(ep);
            }
        }
        let mut synced_eps = Vec::new();
        for item in &cloud.devices {
            let Ok(ep) = EndpointIdentity::parse(&item.endpoint_id) else {
                continue;
            };
            if ep == local_id {
                continue;
            }
            if is_controller_device_view(item) {
                if !controller_eps.contains(&ep) {
                    controller_eps.push(ep);
                }
            } else if !synced_eps.contains(&ep) {
                synced_eps.push(ep);
            }
        }
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if self.session_generation.load(Ordering::SeqCst) != expected_gen || guard.session.is_none()
        {
            return false;
        }
        guard.synced_endpoints = synced_eps;
        guard.controller_endpoints = controller_eps;
        guard.last_synced_instant = Some(Instant::now());
        true
    }

    fn apply_effective_access_policy(&self) -> Result<(), String> {
        let _apply_guard = self
            .policy_apply_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut policy = self
            .base_policy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let allow_same = *self
            .allow_same_account
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let local_id = self.endpoint.local_endpoint_id();
        let (signed_in, synced_eps, controller_eps) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (
                guard.session.is_some(),
                guard.synced_endpoints.clone(),
                guard.controller_endpoints.clone(),
            )
        };
        if signed_in && allow_same {
            let now = Utc::now();
            for (ep, label) in synced_eps
                .into_iter()
                .map(|ep| (ep, "Same-account trusted device"))
                .chain(
                    controller_eps
                        .into_iter()
                        .map(|ep| (ep, "Same-account trusted controller")),
                )
            {
                if ep == local_id {
                    continue;
                }
                if !policy
                    .trusted_peers
                    .iter()
                    .any(|tp| tp.peer_endpoint == ep && !tp.revoked)
                {
                    policy.trusted_peers.push(TrustRecord {
                        peer_endpoint: ep,
                        display_name: label.to_owned(),
                        granted_mode: AccessMode::FullControl,
                        trusted_at: now,
                        expires_at: None,
                        revoked: false,
                    });
                }
            }
        }
        self.orchestrator
            .update_access_policy(policy)
            .map_err(|err| format!("Failed to update the service host access policy: {err}"))
    }
}

fn same_stored_session(a: &StoredHostAccountSession, b: &StoredHostAccountSession) -> bool {
    a.server_url == b.server_url
        && a.username == b.username
        && a.token == b.token
        && a.relay_url == b.relay_url
        && a.relay_quic_port == b.relay_quic_port
        && a.relay_stun_ports == b.relay_stun_ports
        && a.relay_quic_cert_pem == b.relay_quic_cert_pem
        && a.nat_discovery == b.nat_discovery
}
