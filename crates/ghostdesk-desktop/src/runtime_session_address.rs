//! @author kongweiguang

use std::{sync::Arc, time::Instant};

use ghostdesk_application::ports::transport::PeerAddress;
use ghostdesk_domain::{DeviceId, EndpointIdentity};
use uuid::Uuid;

use super::DesktopRuntime;
use crate::viewer_session::PeerAddressRefresher;

impl DesktopRuntime {
    pub(super) fn build_peer_address_refresher(&self) -> PeerAddressRefresher {
        let account_sync_for_refresh = Arc::clone(&self.account_sync);
        let lan_discovery_for_refresh = self.lan_discovery.clone();
        let service_host_for_refresh = self.service_host.clone();
        Arc::new(move |current| {
            let mut refreshed = PeerAddress {
                endpoint_id: current.endpoint_id.clone(),
                relay_url: None,
                direct_addrs: Vec::new(),
            };
            if let Some(ref svc) = service_host_for_refresh
                && current.endpoint_id == svc.endpoint_id()
            {
                let svc_addr = svc.peer_address();
                crate::shared_peer::enrich_peer_address_with_hints(
                    &mut refreshed,
                    Some(&svc_addr),
                    &svc_addr.direct_addrs,
                );
            }
            let cloud_hint =
                account_sync_for_refresh.peer_address_hint(current.endpoint_id.as_str());
            let mdns_lan_addrs = lan_discovery_for_refresh
                .as_ref()
                .and_then(|mdns| {
                    mdns.discovered_peers_at(Instant::now())
                        .into_iter()
                        .find(|p| p.endpoint_id == current.endpoint_id)
                })
                .map(|p| p.addresses)
                .unwrap_or_default();
            crate::shared_peer::enrich_peer_address_with_hints(
                &mut refreshed,
                cloud_hint.as_ref(),
                &mdns_lan_addrs,
            );
            if refreshed.direct_addrs.is_empty() {
                refreshed.direct_addrs = current.direct_addrs.clone();
            }
            if refreshed
                .relay_url
                .as_deref()
                .is_none_or(|raw| raw.trim().is_empty())
            {
                refreshed.relay_url = current.relay_url.clone();
            }
            refreshed
        })
    }

    pub(super) fn resolve_display_name(
        &self,
        device_id: Option<DeviceId>,
        endpoint_id: &EndpointIdentity,
        ticket_name: Option<String>,
    ) -> String {
        if let Some(id) = device_id
            && let Some(dev) = self.cached_devices().into_iter().find(|d| d.id == id)
        {
            return dev.name;
        }
        if let Some(found) = self
            .cached_devices()
            .into_iter()
            .find(|d| &d.endpoint_id == endpoint_id)
        {
            return found.name;
        }
        ticket_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !ghostdesk_application::is_placeholder_device_name(n))
            .map(|n| n.chars().take(64).collect())
            .unwrap_or_else(|| {
                ghostdesk_application::default_device_display_name(
                    ghostdesk_domain::DeviceOs::Unknown,
                )
                .to_owned()
            })
    }

    pub fn set_port_forward_rule_owner(&self, rule_id: Uuid, device_id: DeviceId) {
        self.port_forward_owners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(rule_id, device_id);
    }

    pub fn port_forward_rule_owner(&self, rule_id: Uuid) -> Option<DeviceId> {
        self.port_forward_owners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&rule_id)
            .copied()
    }

    pub fn remove_port_forward_rule_owner(&self, rule_id: Uuid) {
        self.port_forward_owners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&rule_id);
    }
}
