//! @author kongweiguang

#[path = "account_sync_registration.rs"]
mod registration;
#[path = "account_sync_relay.rs"]
mod relay;
#[path = "account_sync_tasks.rs"]
mod tasks;
pub use relay::extract_startup_custom_relay_hint;
#[path = "account_sync_trust.rs"]
mod trust;
pub(crate) use trust::strip_dynamic_same_account_trusted_peers;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    HostSessionOrchestrator,
    ports::{
        storage::{AppSettings, SecretVault},
        transport::{PeerAddress, TransportEndpoint},
    },
};
use ghostdesk_domain::{AccessPolicy, EndpointIdentity};
use ghostdesk_infrastructure::{EncryptedSecretVault, SqliteDeviceRepository, TomlSettingsStore};
use ghostdesk_transport::IrohTransportEndpoint;
use ghostdesk_ui::{AccountSessionSnapshot, RegistrationMode, ServerProbeResult};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::{
    server_client::{PatchDeviceRequest, ServerApiClient},
    service_host_client::ServiceHostClient,
    shared_peer::resolve_effective_device_name,
};

pub(crate) const ACCOUNT_SESSION_VAULT_KEY: &str = "ghostdesk/account/session/v1";
pub(crate) const ACCOUNT_SESSION_LOGOUT_MARKER_JSON: &[u8] = br#"{"state":"logged_out"}"#;
pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

fn is_logged_out_session_marker(raw: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| {
            value
                .get("state")
                .and_then(|state| state.as_str())
                .map(str::to_owned)
        })
        .is_some_and(|state| state == "logged_out")
}

pub(crate) fn decode_stored_account_session_json(raw: &[u8]) -> Result<Option<String>, String> {
    if raw.is_empty() || is_logged_out_session_marker(raw) {
        return Ok(None);
    }
    let text = std::str::from_utf8(raw)
        .map_err(|err| format!("The encrypted Vault cloud session is not valid UTF-8: {err}"))?
        .to_owned();
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredAccountSession {
    pub(crate) server_url: String,
    pub(crate) username: String,
    pub(crate) token: String,
    pub(crate) relay_url: Option<String>,
    #[serde(default)]
    pub(crate) relay_quic_port: Option<u16>,
    #[serde(default)]
    pub(crate) relay_stun_ports: Option<[u16; 2]>,
    #[serde(default)]
    pub(crate) relay_quic_cert_pem: Option<String>,
    #[serde(default)]
    pub(crate) nat_discovery: Option<ghostdesk_infrastructure::cloud::server_client::NatDiscovery>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DiscoveredRelayInfo {
    pub(crate) relay_url: Option<String>,
    pub(crate) relay_stun_ports: Option<[u16; 2]>,
    pub(crate) relay_quic_port: Option<u16>,
    pub(crate) relay_quic_cert_pem: Option<String>,
    pub(crate) nat_discovery: Option<ghostdesk_infrastructure::cloud::server_client::NatDiscovery>,
}

#[derive(Default)]
pub(crate) struct AccountRuntimeState {
    pub(crate) session: Option<StoredAccountSession>,
    pub(crate) discovered_relay: DiscoveredRelayInfo,
    pub(crate) last_synced_at: Option<String>,
    pub(crate) last_synced_instant: Option<Instant>,
    pub(crate) last_sync_count: usize,
    pub(crate) peer_hints: HashMap<String, PeerAddress>,
    pub(crate) synced_endpoints: Vec<EndpointIdentity>,
    pub(crate) controller_endpoints: Vec<EndpointIdentity>,
}

pub struct AccountSyncManager {
    pub(crate) api: ServerApiClient,
    pub(crate) runtime_handle: tokio::runtime::Handle,
    pub(crate) vault: Arc<EncryptedSecretVault>,
    pub(crate) device_repo: Arc<SqliteDeviceRepository>,
    pub(crate) settings_store: Arc<TomlSettingsStore>,
    pub(crate) cached_settings: Arc<Mutex<AppSettings>>,
    pub(crate) endpoint: Arc<IrohTransportEndpoint>,
    pub(crate) host_orchestrator: Arc<HostSessionOrchestrator>,
    pub(crate) service_host: Option<Arc<ServiceHostClient>>,
    pub(crate) state: Mutex<AccountRuntimeState>,
    pub(crate) base_policy: Mutex<AccessPolicy>,
    pub(crate) allow_same_account: Mutex<bool>,
    pub(crate) device_name: Mutex<String>,
    pub(crate) sync_lock: AsyncMutex<()>,
    pub(crate) policy_apply_lock: Mutex<()>,
    pub(crate) settings_save_lock: OnceLock<Arc<AsyncMutex<()>>>,
    pub(crate) runtime_weak: OnceLock<Weak<crate::runtime::DesktopRuntime>>,
    pub(crate) heartbeat_cancel: AsyncMutex<Option<CancellationToken>>,
    pub(crate) session_generation: AtomicU64,
    pub(crate) session_op_lock: AsyncMutex<()>,
}

pub struct AccountSyncInit {
    pub runtime_handle: tokio::runtime::Handle,
    pub vault: Arc<EncryptedSecretVault>,
    pub device_repo: Arc<SqliteDeviceRepository>,
    pub settings_store: Arc<TomlSettingsStore>,
    pub cached_settings: Arc<Mutex<AppSettings>>,
    pub endpoint: Arc<IrohTransportEndpoint>,
    pub host_orchestrator: Arc<HostSessionOrchestrator>,
    pub initial_policy: AccessPolicy,
    pub allow_same_account: bool,
    pub device_name: String,
    pub service_host: Option<Arc<ServiceHostClient>>,
}

impl AccountSyncManager {
    pub fn new(init: AccountSyncInit) -> Result<Arc<Self>, String> {
        let clean_name = resolve_effective_device_name(&init.device_name);
        init.host_orchestrator.update_host_name(&clean_name);
        Ok(Arc::new(Self {
            api: ServerApiClient::new()?,
            runtime_handle: init.runtime_handle,
            vault: init.vault,
            device_repo: init.device_repo,
            settings_store: init.settings_store,
            cached_settings: init.cached_settings,
            endpoint: init.endpoint,
            host_orchestrator: init.host_orchestrator,
            service_host: init.service_host,
            state: Mutex::new(AccountRuntimeState::default()),
            base_policy: Mutex::new(init.initial_policy),
            allow_same_account: Mutex::new(init.allow_same_account),
            device_name: Mutex::new(clean_name),
            sync_lock: AsyncMutex::new(()),
            policy_apply_lock: Mutex::new(()),
            settings_save_lock: OnceLock::new(),
            runtime_weak: OnceLock::new(),
            heartbeat_cancel: AsyncMutex::new(None),
            session_generation: AtomicU64::new(0),
            session_op_lock: AsyncMutex::new(()),
        }))
    }

    pub fn attach_settings_save_lock(&self, lock: Arc<AsyncMutex<()>>) {
        let _ = self.settings_save_lock.set(lock);
    }

    pub fn attach_desktop_runtime(&self, runtime: &Arc<crate::runtime::DesktopRuntime>) {
        let _ = self.runtime_weak.set(Arc::downgrade(runtime));
    }

    pub async fn restore_saved_session(self: &Arc<Self>) {
        let (stored, expected_gen) = {
            let _op_guard = self.session_op_lock.lock().await;
            let Ok(Some(raw)) = self.vault.load_secret(ACCOUNT_SESSION_VAULT_KEY).await else {
                return;
            };
            let decoded = match decode_stored_account_session_json(&raw) {
                Ok(Some(text)) => text,
                Ok(None) => {
                    debug!(
                        "The local Vault has no recoverable account session (empty value or explicit sign-out marker)"
                    );
                    return;
                }
                Err(err) => {
                    warn!(
                        "Failed to decode the encrypted Vault cloud session; ignored and staying offline: {err}"
                    );
                    return;
                }
            };
            let Ok(stored) = serde_json::from_str::<StoredAccountSession>(&decoded) else {
                warn!(
                    "The account session JSON in the encrypted Vault is corrupted; ignored and staying offline"
                );
                return;
            };
            let next_gen = {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if guard.session.is_some() {
                    return;
                }
                guard.discovered_relay = DiscoveredRelayInfo {
                    relay_url: stored.relay_url.clone(),
                    relay_quic_port: stored.relay_quic_port,
                    relay_stun_ports: stored.relay_stun_ports,
                    relay_quic_cert_pem: stored.relay_quic_cert_pem.clone(),
                    nat_discovery: stored.nat_discovery.clone(),
                };
                guard.session = Some(stored.clone());
                guard.last_synced_at = None;
                guard.last_synced_instant = None;
                guard.last_sync_count = 0;
                guard.peer_hints.clear();
                guard.synced_endpoints.clear();
                guard.controller_endpoints.clear();
                self.session_generation.fetch_add(1, Ordering::SeqCst) + 1
            };
            if let Err(err) = self.apply_effective_access_policy() {
                warn!(
                    "Failed to clean up the old dynamic trust policy after restoring the account session: {err}"
                );
            }
            (stored, next_gen)
        };
        match self.api.me(&stored.server_url, &stored.token).await {
            Ok(me) => {
                if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                    debug!(
                        "The account session was replaced by a new sign in or sign out during startup recovery; ignoring the expired recovery response"
                    );
                    return;
                }
                info!(username = %me.username, "Restored the self-hosted server account sign-in automatically");
                if let Ok((health, _)) = self.api.health(&stored.server_url).await {
                    if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                        return;
                    }
                    if !self.record_discovered_health_if_generation(expected_gen, &health) {
                        return;
                    }
                    self.update_session_relay_metadata_and_persist(expected_gen, &health)
                        .await;
                    if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                        return;
                    }
                    self.apply_health_hint(&health).await;
                    if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                        return;
                    }
                }
                self.push_current_session_to_service_host();
                self.reapply_matching_custom_relay_hint().await;
                if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                    return;
                }
                let _ = self.register_local_and_sync().await;
                if self.session_generation.load(Ordering::SeqCst) == expected_gen {
                    self.restart_heartbeat_task().await;
                }
            }
            Err(err) if err.contains("unauthorized") => {
                warn!(
                    "The saved account token has expired; switched back to signed out automatically: {err}"
                );
                if let Err(clear_err) = self.clear_local_session_if_generation(expected_gen).await {
                    warn!(
                        "Failed to clear local credentials of the expired account session: {clear_err}"
                    );
                }
            }
            Err(err) => {
                if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                    return;
                }
                warn!(
                    "The server is not reachable yet while restoring the account; keeping the session and retrying in the background with heartbeats: {err}"
                );
                self.reapply_matching_custom_relay_hint().await;
                if self.session_generation.load(Ordering::SeqCst) == expected_gen {
                    self.restart_heartbeat_task().await;
                }
            }
        }
    }

    pub fn snapshot(&self) -> AccountSessionSnapshot {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match &guard.session {
            Some(sess) => {
                let sync_summary = if guard.controller_endpoints.is_empty() {
                    format!(
                        "Synced {} account devices · 30s online heartbeat",
                        guard.last_sync_count
                    )
                } else {
                    format!(
                        "Synced {} account devices (including {} passwordless controllers) · 30s online heartbeat",
                        guard.last_sync_count,
                        guard.controller_endpoints.len()
                    )
                };
                let advertised_relay_url = sess
                    .relay_url
                    .clone()
                    .or_else(|| guard.discovered_relay.relay_url.clone());
                let qad_port = advertised_relay_url.as_deref().and_then(|url| {
                    sess.nat_discovery
                        .as_ref()
                        .and_then(|discovery| discovery.qad_for_relay(url))
                        .map(|entry| entry.port)
                        .or_else(|| {
                            guard
                                .discovered_relay
                                .nat_discovery
                                .as_ref()
                                .and_then(|discovery| discovery.qad_for_relay(url))
                                .map(|entry| entry.port)
                        })
                });
                AccountSessionSnapshot {
                    signed_in: true,
                    username: Some(sess.username.clone()),
                    server_url: sess.server_url.clone(),
                    sync_summary,
                    last_synced_at: guard.last_synced_at.clone(),
                    advertised_relay_url,
                    relay_quic_port: qad_port
                        .or(sess.relay_quic_port)
                        .or(guard.discovered_relay.relay_quic_port),
                }
            }
            None => AccountSessionSnapshot::default(),
        }
    }

    pub fn peer_address_hint(&self, endpoint_id: &str) -> Option<PeerAddress> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .peer_hints
            .get(endpoint_id)
            .cloned()
    }

    pub fn controller_endpoints(&self) -> Vec<EndpointIdentity> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .controller_endpoints
            .clone()
    }

    pub fn update_base_policy_and_name(
        self: &Arc<Self>,
        policy: AccessPolicy,
        device_name: String,
    ) -> Result<(), String> {
        self.update_base_policy_and_name_with_service_sync(policy, device_name, true)
    }

    pub(crate) fn update_base_policy_and_name_with_service_sync(
        self: &Arc<Self>,
        policy: AccessPolicy,
        device_name: String,
        push_to_service: bool,
    ) -> Result<(), String> {
        policy
            .validate()
            .map_err(|err| format!("Failed to update the host access policy: {err}"))?;
        let effective = resolve_effective_device_name(&device_name);
        {
            let _apply_guard = self
                .policy_apply_lock
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let prev_policy = {
                let mut guard = self.base_policy.lock().unwrap_or_else(|p| p.into_inner());
                let prev = guard.clone();
                *guard = policy.clone();
                prev
            };
            if let Err(err) = self.apply_effective_access_policy_locked() {
                *self.base_policy.lock().unwrap_or_else(|p| p.into_inner()) = prev_policy;
                return Err(err);
            }
            *self.device_name.lock().unwrap_or_else(|p| p.into_inner()) = effective.clone();
            self.host_orchestrator.update_host_name(&effective);
            if push_to_service && let Some(ref svc) = self.service_host {
                svc.push_config_async(ghostdesk_infrastructure::HostServiceConfigPatch {
                    device_name: Some(effective),
                    access_policy: Some(policy),
                    ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
                });
            }
        }
        let signed_in = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .session
            .is_some();
        if signed_in {
            let mgr = Arc::clone(self);
            self.runtime_handle.spawn(async move {
                let _ = mgr.register_local_and_sync().await;
            });
        }
        Ok(())
    }

    pub fn set_allow_same_account_control(&self, allow: bool) -> Result<(), String> {
        self.set_allow_same_account_control_with_service_sync(allow, true)
    }

    pub(crate) fn set_allow_same_account_control_with_service_sync(
        &self,
        allow: bool,
        push_to_service: bool,
    ) -> Result<(), String> {
        let _apply_guard = self
            .policy_apply_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev_allow = {
            let mut guard = self
                .allow_same_account
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let prev = *guard;
            *guard = allow;
            prev
        };
        if let Err(err) = self.apply_effective_access_policy_locked() {
            *self
                .allow_same_account
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = prev_allow;
            return Err(err);
        }
        if push_to_service && let Some(ref svc) = self.service_host {
            svc.push_config_async(ghostdesk_infrastructure::HostServiceConfigPatch {
                allow_same_account: Some(allow),
                ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
            });
        }
        Ok(())
    }

    pub async fn test_server_connection(
        &self,
        server_url: &str,
    ) -> Result<ServerProbeResult, String> {
        let (health, latency_ms) = self.api.health(server_url).await?;
        self.record_discovered_health(&health);
        let effective_qad_port =
            health.effective_qad_port_for(health.relay_url.as_deref().unwrap_or_default());
        let relay_status = match (&health.relay_url, effective_qad_port) {
            (Some(url), Some(port)) => format!(
                "Relay available: {url} (QAD UDP {port} · registration mode: {})",
                health.registration_mode
            ),
            (Some(url), None) => {
                format!(
                    "Relay available: {url} (registration mode: {})",
                    health.registration_mode
                )
            }
            (None, _) => format!(
                "Directory/direct only mode, no built-in relay advertised (registration mode: {})",
                health.registration_mode
            ),
        };
        Ok(ServerProbeResult {
            latency_ms,
            relay_status,
            relay_url: health.relay_url,
            relay_quic_port: effective_qad_port,
            registration_mode: RegistrationMode::parse(&health.registration_mode),
            embedded_relay_enabled: health.embedded_relay_enabled,
        })
    }

    pub async fn logout(&self) -> Result<(), String> {
        let (active, expected_gen) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (
                guard.session.clone(),
                self.session_generation.load(Ordering::SeqCst),
            )
        };
        let clear_result = self.clear_local_session_if_generation(expected_gen).await;
        let logout_gen = expected_gen.wrapping_add(1);
        let may_clear_service = !matches!(&clear_result, Ok(false));
        if let Some(sess) = active {
            if let Some(ref svc) = self.service_host {
                let viewer_id = self.endpoint.local_endpoint_id();
                if let Err(err) = self
                    .api
                    .delete_device(&sess.server_url, &sess.token, viewer_id.as_str())
                    .await
                {
                    debug!(
                        "Failed to clean up the desktop controller-only node record on sign out (continuing sign out): {err}"
                    );
                }
                if may_clear_service {
                    let _op_guard = self.session_op_lock.lock().await;
                    if self.session_generation.load(Ordering::SeqCst) == logout_gen {
                        if let Err(err) = svc.clear_cloud_session().await {
                            debug!(
                                "Failed to tell the system service to clean up the cloud session (continuing sign out): {err}"
                            );
                        }
                    } else {
                        debug!(
                            "The account session switched while waiting for remote sign out; skipping server-side cleanup of the old session"
                        );
                    }
                }
            }
            if let Err(err) = self.api.logout(&sess.server_url, &sess.token).await {
                debug!(
                    "Failed to tell the server to revoke the token on sign out (local cleanup continues): {err}"
                );
            }
        }
        clear_result.map(|_| ())
    }

    pub(crate) fn is_self_endpoint(&self, ep: &EndpointIdentity) -> bool {
        *ep == self.endpoint.local_endpoint_id()
            || self
                .service_host
                .as_ref()
                .is_some_and(|svc| svc.endpoint_id() == *ep)
    }

    pub(crate) fn push_current_session_to_service_host(&self) {
        let Some(ref svc) = self.service_host else {
            return;
        };
        let sess_json = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .session
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok());
        svc.push_account_session_async(sess_json);
    }

    pub async fn sync_devices(&self) -> Result<usize, String> {
        self.register_local_and_sync().await
    }

    pub fn sync_device_patch_best_effort(
        self: &Arc<Self>,
        endpoint_id: String,
        name: Option<String>,
        favorite: Option<bool>,
    ) {
        let filtered_name = name.and_then(|raw| {
            let trimmed = raw.trim();
            if ghostdesk_application::is_placeholder_device_name(trimmed) {
                None
            } else {
                Some(trimmed.chars().take(64).collect())
            }
        });
        if filtered_name.is_none() && favorite.is_none() {
            return;
        }
        let Some(sess) = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .session
            .clone()
        else {
            return;
        };
        let api = self.api.clone();
        self.runtime_handle.spawn(async move {
            let req = PatchDeviceRequest {
                name: filtered_name,
                favorite,
            };
            if let Err(err) = api
                .patch_device(&sess.server_url, &sess.token, &endpoint_id, &req)
                .await
            {
                debug!(%endpoint_id, "Failed to sync device property changes to the self-hosted server: {err}");
            }
        });
    }

    pub fn sync_device_delete_best_effort(self: &Arc<Self>, endpoint_id: String) {
        let Some(sess) = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .session
            .clone()
        else {
            return;
        };
        let api = self.api.clone();
        self.runtime_handle.spawn(async move {
            if let Err(err) = api
                .delete_device(&sess.server_url, &sess.token, &endpoint_id)
                .await
            {
                debug!(%endpoint_id, "Failed to sync device removal to the self-hosted server: {err}");
            }
        });
    }

    pub async fn shutdown(&self) {
        if let Some(cancel) = self.heartbeat_cancel.lock().await.take() {
            cancel.cancel();
        }
    }
}
