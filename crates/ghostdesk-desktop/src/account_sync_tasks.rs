//! @author kongweiguang

use std::sync::{Arc, Mutex, OnceLock, atomic::Ordering};

use ghostdesk_application::ports::{
    storage::{SecretVault, SettingsStore},
    transport::{RelayPolicy, TransportEndpoint},
};
use ghostdesk_transport::CustomRelayHint;
use ghostdesk_ui::AccountSessionSnapshot;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::{
    ACCOUNT_SESSION_LOGOUT_MARKER_JSON, ACCOUNT_SESSION_VAULT_KEY, AccountSyncManager,
    DiscoveredRelayInfo, HEARTBEAT_INTERVAL, StoredAccountSession, relay::hint_from_health,
};
use crate::{
    server_client::{
        HeartbeatDeviceRequest, RegisterDeviceRequest, ServerHealthResponse, device_os_to_api,
    },
    shared_peer::{current_device_os, resolve_effective_device_name},
};

type AdvertisedRelaySaveHook = Arc<dyn Fn() + Send + Sync + 'static>;
static ADVERTISED_RELAY_SAVE_HOOK: OnceLock<Mutex<Option<AdvertisedRelaySaveHook>>> =
    OnceLock::new();

fn advertised_relay_save_hook() -> &'static Mutex<Option<AdvertisedRelaySaveHook>> {
    ADVERTISED_RELAY_SAVE_HOOK.get_or_init(|| Mutex::new(None))
}

impl AccountSyncManager {
    pub(super) async fn reapply_matching_custom_relay_hint(&self) {
        let current = match self.settings_store.load().await {
            Ok(settings) => settings,
            Err(_) => self
                .cached_settings
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        };
        if matches!(current.relay_policy, RelayPolicy::Disabled) {
            return;
        }
        let hint = self.nat_discovery_hint_for(&current.relay_policy);
        if hint != CustomRelayHint::default()
            && let Err(err) = self
                .endpoint
                .apply_relay_policy_with_hint(current.relay_policy.clone(), hint)
                .await
        {
            warn!(
                "Failed to restore the self-hosted STUN sites and relay QAD hints at startup: {err}"
            );
        }
    }

    pub(super) async fn apply_health_hint(&self, health: &ServerHealthResponse) {
        let policy = self.endpoint.relay_policy();
        if matches!(policy, RelayPolicy::Disabled) {
            return;
        }
        let urls = match &policy {
            RelayPolicy::Custom(urls) => urls.clone(),
            RelayPolicy::DefaultN0 | RelayPolicy::Disabled => Vec::new(),
        };
        let hint = hint_from_health(&urls, &policy, health);
        if let Err(err) = self
            .endpoint
            .apply_relay_policy_with_hint(policy, hint)
            .await
        {
            warn!("Failed to apply the self-hosted STUN sites and relay QAD hints: {err}");
        }
    }

    pub(super) async fn register_local_and_sync(&self) -> Result<usize, String> {
        let _sync_guard = self.sync_lock.lock().await;
        let (sess, expected_gen) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let sess = guard.session.clone().ok_or_else(|| {
                "Please sign in to your self-hosted server account before syncing devices"
                    .to_owned()
            })?;
            (sess, self.session_generation.load(Ordering::SeqCst))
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
        let raw_name = self
            .device_name
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let effective_name = resolve_effective_device_name(&raw_name);
        *self.device_name.lock().unwrap_or_else(|p| p.into_inner()) = effective_name.clone();
        self.host_orchestrator.update_host_name(&effective_name);

        let reg_req = RegisterDeviceRequest {
            endpoint_id: local_id.as_str().to_owned(),
            name: effective_name,
            os: device_os_to_api(current_device_os()).to_owned(),
            role: self.service_host.as_ref().map(|_| "controller".to_owned()),
            favorite: None,
            wol_mac: None,
            wol_broadcast: None,
            relay_url,
            direct_addrs,
        };
        self.api
            .register_device(&sess.server_url, &sess.token, &reg_req)
            .await?;
        if self.session_generation.load(Ordering::SeqCst) != expected_gen {
            debug!(
                "The sign-in session switched before the account device registration response arrived; dropped the old generation result"
            );
            return Ok(0);
        }

        let cloud_resp = self.api.list_devices(&sess.server_url, &sess.token).await?;
        if !self.merge_cloud_devices(expected_gen, &cloud_resp).await? {
            debug!(
                "The account device list response belongs to an expired session generation; dropped"
            );
            return Ok(0);
        }
        self.apply_effective_access_policy()?;
        Ok(cloud_resp.devices.len())
    }

    pub(super) async fn restart_heartbeat_task(self: &Arc<Self>) {
        let next_cancel = CancellationToken::new();
        {
            let mut guard = self.heartbeat_cancel.lock().await;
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
                        let (sess, expected_gen) = {
                            let guard = mgr
                                .state
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            let Some(sess) = guard.session.clone() else {
                                break;
                            };
                            (sess, mgr.session_generation.load(Ordering::SeqCst))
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
                        if let Err(err) = mgr
                            .api
                            .heartbeat_device(&sess.server_url, &sess.token, &hb_req)
                            .await
                        {
                            if err.contains("unauthorized") {
                                warn!("The 30s heartbeat found the account session token expired; switched back to signed out automatically: {err}");
                                if let Err(clear_err) = mgr
                                    .clear_local_session_if_generation(expected_gen)
                                    .await
                                {
                                    warn!("Failed to clear local credentials of the session expired by heartbeat: {clear_err}");
                                }
                                break;
                            }
                            if err.contains("not_found") {
                                let _ = mgr.register_local_and_sync().await;
                                continue;
                            }
                            debug!("Self-hosted server 30s heartbeat report failed: {err}");
                            continue;
                        }
                        if mgr.session_generation.load(Ordering::SeqCst) != expected_gen {
                            debug!("The account session switched before the heartbeat success response arrived; stopping the old heartbeat loop");
                            break;
                        }

                        let _sync_guard = mgr.sync_lock.lock().await;
                        if mgr.session_generation.load(Ordering::SeqCst) != expected_gen {
                            break;
                        }
                        match mgr
                            .api
                            .list_devices(&sess.server_url, &sess.token)
                            .await
                        {
                            Ok(cloud_resp) => {
                                if matches!(
                                    mgr.merge_cloud_devices(expected_gen, &cloud_resp).await,
                                    Ok(true)
                                ) {
                                    let _ = mgr.apply_effective_access_policy();
                                }
                            }
                            Err(err) if err.contains("unauthorized") => {
                                warn!("Heartbeat device sync found the account token expired; switched back to signed out automatically: {err}");
                                drop(_sync_guard);
                                if let Err(clear_err) = mgr
                                    .clear_local_session_if_generation(expected_gen)
                                    .await
                                {
                                    warn!("Failed to clear local credentials of the session expired by heartbeat: {clear_err}");
                                }
                                break;
                            }
                            Err(err) => {
                                debug!("Heartbeat failed to fetch the account device list: {err}");
                            }
                        }
                    }
                }
            }
        });
    }

    pub(super) async fn clear_local_session_if_generation(
        &self,
        expected_gen: u64,
    ) -> Result<bool, String> {
        self.clear_local_session_impl(expected_gen).await
    }

    async fn clear_local_session_impl(&self, expected_gen: u64) -> Result<bool, String> {
        let _op_guard = self.session_op_lock.lock().await;
        if self.session_generation.load(Ordering::SeqCst) != expected_gen {
            return Ok(false);
        }
        let policy_res = self.revoke_session_memory_locked().await;
        let vault_res = match self.vault.delete_secret(ACCOUNT_SESSION_VAULT_KEY).await {
            Ok(()) => Ok(()),
            Err(delete_err) => {
                match self
                    .vault
                    .store_secret(
                        ACCOUNT_SESSION_VAULT_KEY,
                        ACCOUNT_SESSION_LOGOUT_MARKER_JSON,
                    )
                    .await
                {
                    Ok(()) => Err(format!(
                        "Failed to clear the local encrypted Vault account session (sign-out tombstone written): {delete_err}"
                    )),
                    Err(marker_err) => Err(format!(
                        "Failed to clear the local encrypted Vault account session: {delete_err}; writing the sign-out tombstone also failed: {marker_err}"
                    )),
                }
            }
        };
        match (policy_res, vault_res) {
            (Ok(()), Ok(())) => Ok(true),
            (Err(policy_err), Ok(())) => Err(policy_err),
            (Ok(()), Err(vault_err)) => Err(vault_err),
            (Err(policy_err), Err(vault_err)) => Err(format!("{policy_err}; {vault_err}")),
        }
    }

    async fn revoke_session_memory_locked(&self) -> Result<(), String> {
        if let Some(ref svc) = self.service_host {
            svc.push_account_session_async(None);
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.session_generation.fetch_add(1, Ordering::SeqCst);
            guard.session = None;
            guard.discovered_relay = DiscoveredRelayInfo::default();
            guard.last_synced_at = None;
            guard.last_synced_instant = None;
            guard.last_sync_count = 0;
            guard.peer_hints.clear();
            guard.synced_endpoints.clear();
            guard.controller_endpoints.clear();
        }
        let policy_res = self.apply_effective_access_policy();
        self.shutdown().await;
        policy_res
    }

    pub(super) async fn finish_auth_session(
        self: &Arc<Self>,
        server_url: String,
        username: String,
        token: String,
    ) -> Result<AccountSessionSnapshot, String> {
        let health_opt = self.api.health(&server_url).await.ok().map(|(h, _)| h);
        let relay_url = health_opt.as_ref().and_then(|h| h.relay_url.clone());
        let relay_quic_port = health_opt.as_ref().and_then(|h| h.relay_quic_port);
        let relay_quic_cert_pem = health_opt
            .as_ref()
            .and_then(|h| h.relay_quic_cert_pem.clone());

        let stored = StoredAccountSession {
            server_url,
            username,
            token,
            relay_url: relay_url.clone(),
            relay_quic_port,
            relay_stun_ports: health_opt
                .as_ref()
                .and_then(|health| health.relay_stun_ports),
            relay_quic_cert_pem,
            nat_discovery: health_opt.as_ref().and_then(|h| h.nat_discovery.clone()),
        };
        let discovered = health_opt
            .as_ref()
            .map(|health| DiscoveredRelayInfo {
                relay_url: health.relay_url.clone(),
                relay_quic_port: health.relay_quic_port,
                relay_stun_ports: health.relay_stun_ports,
                relay_quic_cert_pem: health.relay_quic_cert_pem.clone(),
                nat_discovery: health.nat_discovery.clone(),
            })
            .unwrap_or_default();
        let encoded = serde_json::to_vec(&stored)
            .map_err(|err| format!("Failed to encode the account session: {err}"))?;
        let installed_gen = {
            let _op_guard = self.session_op_lock.lock().await;
            self.vault
                .store_secret(ACCOUNT_SESSION_VAULT_KEY, &encoded)
                .await
                .map_err(|err| {
                    format!("Failed to write the account session to the encrypted Vault: {err}")
                })?;
            let installed_gen = {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                guard.session = Some(stored);
                guard.discovered_relay = discovered;
                guard.last_synced_at = None;
                guard.last_synced_instant = None;
                guard.last_sync_count = 0;
                guard.peer_hints.clear();
                guard.synced_endpoints.clear();
                guard.controller_endpoints.clear();
                self.session_generation.fetch_add(1, Ordering::SeqCst) + 1
            };
            self.apply_effective_access_policy()?;
            self.push_current_session_to_service_host();
            installed_gen
        };

        if let Some(url) = &relay_url {
            self.auto_apply_advertised_relay(url).await;
        }
        if let Some(health) = &health_opt {
            self.apply_health_hint(health).await;
        }

        let _ = self.register_local_and_sync().await?;
        if self.session_generation.load(Ordering::SeqCst) == installed_gen {
            self.restart_heartbeat_task().await;
        }
        Ok(self.snapshot())
    }

    pub(super) fn record_discovered_health(&self, health: &ServerHealthResponse) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.discovered_relay = DiscoveredRelayInfo {
            relay_url: health.relay_url.clone(),
            relay_quic_port: health.relay_quic_port,
            relay_stun_ports: health.relay_stun_ports,
            relay_quic_cert_pem: health.relay_quic_cert_pem.clone(),
            nat_discovery: health.nat_discovery.clone(),
        };
    }

    pub(super) fn record_discovered_health_if_generation(
        &self,
        expected_gen: u64,
        health: &ServerHealthResponse,
    ) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if self.session_generation.load(Ordering::SeqCst) != expected_gen || guard.session.is_none()
        {
            return false;
        }
        guard.discovered_relay = DiscoveredRelayInfo {
            relay_url: health.relay_url.clone(),
            relay_quic_port: health.relay_quic_port,
            relay_stun_ports: health.relay_stun_ports,
            relay_quic_cert_pem: health.relay_quic_cert_pem.clone(),
            nat_discovery: health.nat_discovery.clone(),
        };
        true
    }

    pub(super) async fn update_session_relay_metadata_and_persist(
        &self,
        expected_gen: u64,
        health: &ServerHealthResponse,
    ) {
        let _op_guard = self.session_op_lock.lock().await;
        if self.session_generation.load(Ordering::SeqCst) != expected_gen {
            return;
        }
        let updated_to_persist = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if self.session_generation.load(Ordering::SeqCst) != expected_gen {
                return;
            }
            let Some(sess) = guard.session.as_mut() else {
                return;
            };
            let changed = sess.relay_url != health.relay_url
                || sess.relay_quic_port != health.relay_quic_port
                || sess.relay_stun_ports != health.relay_stun_ports
                || sess.relay_quic_cert_pem != health.relay_quic_cert_pem
                || sess.nat_discovery != health.nat_discovery;
            if !changed {
                return;
            }
            sess.relay_url = health.relay_url.clone();
            sess.relay_quic_port = health.relay_quic_port;
            sess.relay_stun_ports = health.relay_stun_ports;
            sess.relay_quic_cert_pem = health.relay_quic_cert_pem.clone();
            sess.nat_discovery = health.nat_discovery.clone();
            sess.clone()
        };
        if self.session_generation.load(Ordering::SeqCst) != expected_gen {
            return;
        }
        match serde_json::to_vec(&updated_to_persist) {
            Ok(encoded) => {
                if let Err(err) = self
                    .vault
                    .store_secret(ACCOUNT_SESSION_VAULT_KEY, &encoded)
                    .await
                {
                    warn!(
                        "Failed to persist the refreshed self-hosted relay QAD metadata to the encrypted Vault: {err}"
                    );
                }
            }
            Err(err) => {
                warn!("Failed to encode the refreshed account session JSON: {err}");
            }
        }
    }

    #[doc(hidden)]
    pub fn set_advertised_relay_save_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *advertised_relay_save_hook()
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = hook;
    }

    fn run_advertised_relay_save_hook_for_test(&self) {
        let hook = advertised_relay_save_hook()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(super) async fn auto_apply_advertised_relay(&self, relay_url: &str) {
        let _save_guard = match self.settings_save_lock.get() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        let runtime = self.runtime_weak.get().and_then(std::sync::Weak::upgrade);
        if let Some(rt) = &runtime {
            rt.drain_settings_save_queue_locked().await;
        }
        let current = match self.settings_store.load().await {
            Ok(settings) => settings,
            Err(_) => self
                .cached_settings
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        };
        let urls = vec![relay_url.to_owned()];
        let hint = self.custom_relay_hint_for(&urls);

        match &current.relay_policy {
            RelayPolicy::DefaultN0 => {
                let mut next = current.clone();
                next.device_name = resolve_effective_device_name(&next.device_name);
                next.relay_policy = RelayPolicy::Custom(urls);
                self.run_advertised_relay_save_hook_for_test();
                if let Ok(saved) = self
                    .settings_store
                    .save_if_revision_matches(&next, current.revision)
                    .await
                {
                    *self.device_name.lock().unwrap_or_else(|p| p.into_inner()) =
                        saved.device_name.clone();
                    self.host_orchestrator.update_host_name(&saved.device_name);
                    if let Some(rt) = &runtime {
                        rt.commit_advertised_relay_settings(saved.clone());
                    } else {
                        let mut updated = saved.clone();
                        updated.launch_on_startup = self
                            .cached_settings
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .launch_on_startup;
                        *self
                            .cached_settings
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) = updated;
                    }
                    let _ = self
                        .endpoint
                        .apply_relay_policy_with_hint(saved.relay_policy.clone(), hint)
                        .await;
                    if let Some(ref svc) = self.service_host {
                        svc.push_config_async(ghostdesk_infrastructure::HostServiceConfigPatch {
                            relay_policy: Some(saved.relay_policy),
                            ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
                        });
                    }
                    info!(%relay_url, "Switched automatically from the default N0 to the self-hosted relay and saved it");
                }
            }
            RelayPolicy::Custom(existing) if urls_contain_relay(existing, relay_url) => {
                let _ = self
                    .endpoint
                    .apply_relay_policy_with_hint(current.relay_policy.clone(), hint)
                    .await;
            }
            RelayPolicy::Disabled | RelayPolicy::Custom(_) => {}
        }
    }
}

pub(super) fn urls_contain_relay(urls: &[String], advertised: &str) -> bool {
    let target = advertised.trim().trim_end_matches('/');
    if target.is_empty() {
        return false;
    }
    urls.iter().any(|entry| {
        entry
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(target)
    })
}
