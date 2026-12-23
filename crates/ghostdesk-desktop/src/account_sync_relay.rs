//! @author kongweiguang

use super::{AccountSyncManager, StoredAccountSession, tasks::urls_contain_relay};
use crate::server_client::{NatDiscovery, ServerHealthResponse, parse_pem_certs_to_der};
use ghostdesk_application::ports::transport::RelayPolicy;
use ghostdesk_transport::CustomRelayHint;

pub(super) fn discovery_hint(
    urls: &[String],
    policy: &RelayPolicy,
    advertised: Option<&str>,
    legacy_quic_port: Option<u16>,
    legacy_stun_ports: Option<[u16; 2]>,
    pem: Option<&str>,
    nat_discovery: Option<&NatDiscovery>,
) -> CustomRelayHint {
    if matches!(policy, RelayPolicy::Disabled) {
        return CustomRelayHint::default();
    }
    let mut hint = CustomRelayHint::default();
    let discovery = nat_discovery.filter(|discovery| discovery.is_v2());
    if let Some(discovery) = discovery {
        for site in discovery.stun_sites.iter().take(8) {
            hint.add_stun_site(&site.host, site.ports);
        }
    }

    let Some(advertised) = advertised.map(str::trim).filter(|url| !url.is_empty()) else {
        return hint;
    };
    let relay_matched =
        matches!(policy, RelayPolicy::Custom(_)) && urls_contain_relay(urls, advertised);

    if relay_matched && hint.stun_addrs.is_empty() && hint.stun_hosts.is_empty() {
        hint = CustomRelayHint::from_stun_ports(Some(advertised), legacy_stun_ports);
    }
    if !relay_matched {
        return hint;
    }

    hint.extra_root_certs_der = parse_pem_certs_to_der(pem);
    if let Some(entry) = nat_discovery.and_then(|discovery| discovery.qad_for_relay(advertised)) {
        hint.set_qad_configured(&entry.relay_url, &entry.host, entry.port);
        return hint;
    }
    if discovery.is_some() && legacy_quic_port.is_none() {
        hint.set_qad_disabled(advertised);
        return hint;
    }
    if let Some(port) = legacy_quic_port {
        hint.set_qad_configured(advertised, advertised, port);
    }
    hint
}

pub(super) fn hint_from_health(
    urls: &[String],
    policy: &RelayPolicy,
    health: &ServerHealthResponse,
) -> CustomRelayHint {
    discovery_hint(
        urls,
        policy,
        health.relay_url.as_deref(),
        health.relay_quic_port,
        health.relay_stun_ports,
        health.relay_quic_cert_pem.as_deref(),
        health.nat_discovery.as_ref(),
    )
}

pub fn extract_startup_custom_relay_hint(
    saved_session_json: Option<&str>,
    policy: &RelayPolicy,
) -> CustomRelayHint {
    let Some(stored) =
        saved_session_json.and_then(|raw| serde_json::from_str::<StoredAccountSession>(raw).ok())
    else {
        return CustomRelayHint::default();
    };
    let urls = match policy {
        RelayPolicy::Custom(urls) => urls.clone(),
        RelayPolicy::DefaultN0 | RelayPolicy::Disabled => Vec::new(),
    };
    discovery_hint(
        &urls,
        policy,
        stored.relay_url.as_deref(),
        stored.relay_quic_port,
        stored.relay_stun_ports,
        stored.relay_quic_cert_pem.as_deref(),
        stored.nat_discovery.as_ref(),
    )
}

impl AccountSyncManager {
    pub fn custom_relay_hint_for(&self, urls: &[String]) -> CustomRelayHint {
        self.hint_for_policy(urls, &RelayPolicy::Custom(urls.to_vec()))
    }

    pub fn nat_discovery_hint_for(&self, policy: &RelayPolicy) -> CustomRelayHint {
        if matches!(policy, RelayPolicy::Disabled) {
            return CustomRelayHint::default();
        }
        let urls = match policy {
            RelayPolicy::Custom(urls) => urls.as_slice(),
            RelayPolicy::DefaultN0 | RelayPolicy::Disabled => &[],
        };
        self.hint_for_policy(urls, policy)
    }

    fn hint_for_policy(&self, urls: &[String], policy: &RelayPolicy) -> CustomRelayHint {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let discovered = &guard.discovered_relay;
        if discovered.relay_url.is_some() || discovered.nat_discovery.is_some() {
            discovery_hint(
                urls,
                policy,
                discovered.relay_url.as_deref(),
                discovered.relay_quic_port,
                discovered.relay_stun_ports,
                discovered.relay_quic_cert_pem.as_deref(),
                discovered.nat_discovery.as_ref(),
            )
        } else if let Some(session) = &guard.session {
            discovery_hint(
                urls,
                policy,
                session.relay_url.as_deref(),
                session.relay_quic_port,
                session.relay_stun_ports,
                session.relay_quic_cert_pem.as_deref(),
                session.nat_discovery.as_ref(),
            )
        } else {
            CustomRelayHint::default()
        }
    }
}
