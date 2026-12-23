//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use chrono::{Local, Utc};
use ghostdesk_application::{
    clean_peer_display_name_for_os, is_placeholder_device_name,
    ports::{storage::DeviceRepository, transport::PeerAddress},
};
use ghostdesk_domain::{AccessMode, AccessPolicy, Device, EndpointIdentity, TrustRecord};
use tracing::{debug, warn};

use super::AccountSyncManager;
use crate::server_client::{
    PatchDeviceRequest, ServerDevicesListResponse, api_to_device_os, is_controller_device_view,
};

const PRE_HANDSHAKE_SYNC_TIMEOUT: Duration = Duration::from_millis(1_800);
const UNKNOWN_PEER_SYNC_DEBOUNCE: Duration = Duration::from_millis(300);
const KNOWN_PEER_SYNC_DEBOUNCE: Duration = Duration::from_millis(500);

pub(crate) fn strip_dynamic_same_account_trusted_peers(mut policy: AccessPolicy) -> AccessPolicy {
    policy
        .trusted_peers
        .retain(|tp| !is_dynamic_same_account_peer_name(&tp.display_name));
    policy
}

impl AccountSyncManager {
    pub(super) async fn merge_cloud_devices(
        &self,
        expected_gen: u64,
        cloud: &ServerDevicesListResponse,
    ) -> Result<bool, String> {
        if !self.session_generation_matches(expected_gen) {
            return Ok(false);
        }
        let now = Utc::now();
        let existing = self
            .device_repo
            .list_devices()
            .await
            .map_err(|err| format!("Failed to read the local device list: {err}"))?;
        if !self.session_generation_matches(expected_gen) {
            return Ok(false);
        }
        let mut by_ep: HashMap<String, Device> = existing
            .into_iter()
            .map(|dev| (dev.endpoint_id.as_str().to_owned(), dev))
            .collect();

        let mut controller_endpoints = Vec::new();
        for raw_ctrl_id in &cloud.controller_endpoint_ids {
            let Ok(ep) = EndpointIdentity::parse(raw_ctrl_id) else {
                continue;
            };
            if self.is_self_endpoint(&ep) || controller_endpoints.contains(&ep) {
                continue;
            }
            controller_endpoints.push(ep);
        }

        let mut peer_hints = HashMap::new();
        let mut synced_endpoints = Vec::new();
        let mut remote_count = 0usize;
        for item in &cloud.devices {
            if !self.session_generation_matches(expected_gen) {
                return Ok(false);
            }
            let Ok(ep) = EndpointIdentity::parse(&item.endpoint_id) else {
                continue;
            };
            if self.is_self_endpoint(&ep) {
                if is_placeholder_device_name(&item.name) {
                    let local_name = self
                        .device_name
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .clone();
                    if !is_placeholder_device_name(&local_name) {
                        self.spawn_cloud_name_repair(ep.as_str().to_owned(), local_name);
                    }
                }
                continue;
            }
            if is_controller_device_view(item) {
                if !controller_endpoints.contains(&ep) {
                    controller_endpoints.push(ep);
                }
                continue;
            }

            remote_count += 1;
            synced_endpoints.push(ep.clone());
            peer_hints.insert(
                ep.as_str().to_owned(),
                PeerAddress {
                    endpoint_id: ep.clone(),
                    relay_url: item.relay_url.clone(),
                    direct_addrs: item.direct_addrs.clone(),
                },
            );

            let item_os = api_to_device_os(&item.os);
            let mut dev = match by_ep.remove(ep.as_str()) {
                Some(mut existing_dev) => {
                    existing_dev.os = item_os;
                    if is_placeholder_device_name(&item.name) {
                        if !is_placeholder_device_name(&existing_dev.name) {
                            self.spawn_cloud_name_repair(
                                ep.as_str().to_owned(),
                                existing_dev.name.clone(),
                            );
                        } else {
                            let friendly = clean_peer_display_name_for_os(&item.name, item_os);
                            let _ = existing_dev.rename(friendly, now);
                        }
                    } else {
                        let _ = existing_dev.rename(&item.name, now);
                    }
                    existing_dev.favorite = item.favorite;
                    existing_dev
                }
                None => {
                    let clean_name = clean_peer_display_name_for_os(&item.name, item_os);
                    match Device::new(clean_name, ep.clone(), item_os, now) {
                        Ok(mut created) => {
                            created.favorite = item.favorite;
                            created
                        }
                        Err(_) => continue,
                    }
                }
            };
            if let Some(mac) = item.wol_mac.as_deref()
                && let Ok(parsed_mac) = ghostdesk_domain::MacAddress::parse(mac)
            {
                let mut wol = ghostdesk_domain::WakeOnLanConfig::new(parsed_mac);
                if let Some(broadcast) = item.wol_broadcast.as_deref().map(str::trim)
                    && !broadcast.is_empty()
                {
                    wol.broadcast_addr = broadcast.to_owned();
                }
                dev.wol = Some(wol);
            }
            if item.online {
                dev.mark_online(item.direct_addrs.clone(), now);
            } else {
                dev.mark_offline(now);
            }
            if !self.session_generation_matches(expected_gen) {
                return Ok(false);
            }
            if let Err(err) = self.device_repo.save_device_details(&dev).await {
                warn!(endpoint = %ep.short_label(), "Failed to write cloud-synced devices to local SQLite: {err}");
            }
        }

        for ctrl_ep in &controller_endpoints {
            if !self.session_generation_matches(expected_gen) {
                return Ok(false);
            }
            if let Some(accidental) = by_ep.remove(ctrl_ep.as_str()) {
                let _ = self.device_repo.delete_device(accidental.id).await;
            }
        }

        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if self.session_generation.load(Ordering::SeqCst) != expected_gen || guard.session.is_none()
        {
            return Ok(false);
        }
        guard.peer_hints = peer_hints;
        guard.synced_endpoints = synced_endpoints;
        guard.controller_endpoints = controller_endpoints;
        guard.last_sync_count = remote_count;
        guard.last_synced_at = Some(Local::now().format("%H:%M:%S").to_string());
        guard.last_synced_instant = Some(Instant::now());
        Ok(true)
    }

    fn session_generation_matches(&self, expected_gen: u64) -> bool {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        self.session_generation.load(Ordering::SeqCst) == expected_gen && guard.session.is_some()
    }

    pub(super) fn apply_effective_access_policy(&self) -> Result<(), String> {
        let _apply_guard = self
            .policy_apply_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        self.apply_effective_access_policy_locked()
    }

    pub(super) fn apply_effective_access_policy_locked(&self) -> Result<(), String> {
        let mut policy = self
            .base_policy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        policy
            .trusted_peers
            .retain(|tp| !is_dynamic_same_account_peer_name(&tp.display_name));
        let allow_same = *self
            .allow_same_account
            .lock()
            .unwrap_or_else(|p| p.into_inner());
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
                        .map(|ep| (ep, "Same-account trusted mobile device")),
                )
            {
                if self.is_self_endpoint(&ep) {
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

        self.host_orchestrator
            .update_access_policy(policy)
            .map_err(|err| format!("Failed to update the host access policy: {err}"))
    }

    pub async fn refresh_trust_for_incoming_peer(&self, peer: &EndpointIdentity) {
        if self.is_self_endpoint(peer) {
            return;
        }
        let allow_same = *self
            .allow_same_account
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !allow_same {
            return;
        }
        let is_statically_trusted = self
            .base_policy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .trusted_peers
            .iter()
            .any(|tp| &tp.peer_endpoint == peer && !tp.revoked);
        if is_statically_trusted {
            return;
        }
        let signed_in = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .session
            .is_some();
        if !signed_in {
            return;
        }

        let Ok(_sync_guard) =
            tokio::time::timeout(PRE_HANDSHAKE_SYNC_TIMEOUT, self.sync_lock.lock()).await
        else {
            return;
        };

        let (maybe_sess, expected_gen) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let Some(sess) = guard.session.clone() else {
                return;
            };
            let known_cloud =
                guard.synced_endpoints.contains(peer) || guard.controller_endpoints.contains(peer);
            let debounce = if known_cloud {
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
            (sess, self.session_generation.load(Ordering::SeqCst))
        };

        match tokio::time::timeout(
            PRE_HANDSHAKE_SYNC_TIMEOUT,
            self.api
                .list_devices(&maybe_sess.server_url, &maybe_sess.token),
        )
        .await
        {
            Ok(Ok(cloud_resp)) => match self.merge_cloud_devices(expected_gen, &cloud_resp).await {
                Ok(true) => {
                    let _ = self.apply_effective_access_policy();
                }
                Ok(false) => {
                    debug!(
                        "The inbound precheck cloud response belongs to an expired account session generation; dropped"
                    );
                }
                Err(err) => {
                    debug!("Inbound precheck failed to merge the cloud allowlist: {err}");
                }
            },
            Ok(Err(err)) if err.contains("unauthorized") => {
                warn!(
                    "Inbound precheck found the desktop account token expired; cleaning up the expired session: {err}"
                );
                drop(_sync_guard);
                if let Err(clear_err) = self.clear_local_session_if_generation(expected_gen).await {
                    warn!(
                        "Inbound precheck failed to clear local credentials of the expired session: {clear_err}"
                    );
                }
            }
            Ok(Err(err)) => {
                debug!(
                    "Inbound precheck cannot refresh the cloud allowlist right now; using the latest cache: {err}"
                );
            }
            Err(_) => {
                debug!(
                    "Inbound precheck timed out refreshing the cloud allowlist; continuing the handshake with the latest cache"
                );
            }
        }
    }

    fn spawn_cloud_name_repair(&self, endpoint_id: String, known_real_name: String) {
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
                name: Some(known_real_name),
                favorite: None,
            };
            if let Err(err) = api
                .patch_device(&sess.server_url, &sess.token, &endpoint_id, &req)
                .await
            {
                debug!(%endpoint_id, "Failed to backfill the cloud placeholder device name: {err}");
            }
        });
    }
}

/// Returns whether a trusted peer name marks a dynamic same-account entry.
///
/// Older builds wrote the Chinese names, so both languages are recognized to keep stripping entries
/// that were saved before the translation.
fn is_dynamic_same_account_peer_name(name: &str) -> bool {
    matches!(
        name,
        "Same-account trusted device" | "Same-account trusted mobile device"
    )
}
