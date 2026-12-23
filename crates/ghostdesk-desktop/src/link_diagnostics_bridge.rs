//! @author kongweiguang

use std::{collections::BTreeSet, net::IpAddr, sync::Arc, time::Duration};

use ghostdesk_application::ports::transport::RelayPolicy;
use ghostdesk_domain::{LinkDiagReport, PeerNetEnvSnapshot, TransportPathKind};
use ghostdesk_transport::{LinkDiagExecConfig, run_live_session_diagnostics};
use ghostdesk_ui::{ConsoleLinkDiagOutcome, LocalNetProbeSnapshot};

use crate::{
    host_net_diag::{
        default_platform_capture_backend_label, read_local_net_env_fast, read_local_net_probe_fast,
        refresh_local_net_probe_full,
    },
    session_bridge::DesktopSessionBridge,
    ui_bridge::{DesktopUiBridge, await_off_gui},
    viewer_session::LiveViewerSession,
};

const DIAG_BRIDGE_TIMEOUT: Duration = Duration::from_millis(2_600);

pub fn extract_domain_only_from_url(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']')?.0
    } else if host_port.matches(':').count() > 1 {
        host_port
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() || normalized.parse::<IpAddr>().is_ok() {
        return None;
    }
    normalized.contains('.').then_some(normalized)
}

fn extract_socket_or_ip_literal(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if let Ok(sock) = trimmed.parse::<std::net::SocketAddr>() {
        return Some(sock.ip());
    }
    trimmed.parse::<IpAddr>().ok()
}

async fn execute_session_diagnostics(
    session: Arc<LiveViewerSession>,
) -> Result<LinkDiagReport, String> {
    let transport = session.active_transport().ok_or_else(|| {
        "The current session has no active transport connection yet. Please retry later".to_owned()
    })?;
    let peer_direct_addrs = session
        .request
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .target
        .direct_addrs
        .clone();
    let cfg = LinkDiagExecConfig {
        peer_direct_addrs,
        ..LinkDiagExecConfig::default()
    };
    run_live_session_diagnostics(transport.as_ref(), &session.diag_router, cfg)
        .await
        .map_err(|err| format!("Seamless link diagnostics failed: {err}"))
}

impl DesktopSessionBridge {
    pub(crate) fn local_net_env_snapshot_impl(&self) -> PeerNetEnvSnapshot {
        read_local_net_env_fast(None)
    }

    pub(crate) fn diagnostic_direct_endpoints_impl(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        let local_ips: BTreeSet<IpAddr> = self
            .session
            .orchestrator
            .local_direct_addrs()
            .iter()
            .filter_map(|addr| extract_socket_or_ip_literal(addr))
            .collect();

        if let Some(ref ui) = self.ui_bridge {
            let acct = ui.account_snapshot();
            if let Some(domain) = extract_domain_only_from_url(&acct.server_url) {
                set.insert(domain);
            }
            if let Some(ref adv_relay) = acct.advertised_relay_url
                && let Some(domain) = extract_domain_only_from_url(adv_relay)
            {
                set.insert(domain);
            }
            if let RelayPolicy::Custom(ref urls) = ui.settings().relay_policy {
                for url in urls {
                    if let Some(domain) = extract_domain_only_from_url(url) {
                        set.insert(domain);
                    }
                }
            }
        }

        let target = self
            .session
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .target
            .clone();
        if let Some(ref relay_url) = target.relay_url
            && let Some(domain) = extract_domain_only_from_url(relay_url)
        {
            set.insert(domain);
        }
        if let Some(home_relay) = self.session.local_home_relay()
            && let Some(domain) = extract_domain_only_from_url(&home_relay)
        {
            set.insert(domain);
        }

        for addr in &target.direct_addrs {
            let trimmed = addr.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(ip) = extract_socket_or_ip_literal(trimmed)
                && local_ips.contains(&ip)
            {
                continue;
            }
            set.insert(trimmed.to_owned());
        }

        let snap = self.session.snapshot();
        if !matches!(
            snap.telemetry.path_kind,
            TransportPathKind::Relay | TransportPathKind::Connecting
        ) && let Some(remote) = snap.telemetry.remote_addr
        {
            let trimmed = remote.trim();
            let is_local =
                extract_socket_or_ip_literal(trimmed).is_some_and(|ip| local_ips.contains(&ip));
            if !trimmed.is_empty() && !is_local {
                set.insert(trimmed.to_owned());
            }
        }
        set.into_iter().collect()
    }

    pub(crate) fn run_link_diagnostics_impl(&self) -> Result<LinkDiagReport, String> {
        let session = Arc::clone(&self.session);
        await_off_gui(
            &self.session.runtime,
            DIAG_BRIDGE_TIMEOUT,
            execute_session_diagnostics(session),
        )
    }
}

impl DesktopUiBridge {
    pub(crate) fn local_net_env_snapshot_impl(&self) -> PeerNetEnvSnapshot {
        read_local_net_env_fast(None)
    }

    pub(crate) fn local_net_probe_snapshot_impl(&self) -> LocalNetProbeSnapshot {
        read_local_net_probe_fast()
    }

    pub(crate) fn run_console_link_diagnostics_impl(
        &self,
    ) -> Result<ConsoleLinkDiagOutcome, String> {
        let active_session = self
            .runtime
            .viewer_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .rev()
            .find(|s| !s.snapshot().phase.is_terminal() && s.active_transport().is_some())
            .cloned();

        if let Some(session) = active_session {
            return await_off_gui(
                &self.runtime.runtime_handle,
                DIAG_BRIDGE_TIMEOUT,
                async move {
                    execute_session_diagnostics(session)
                        .await
                        .map(ConsoleLinkDiagOutcome::ActiveSession)
                },
            );
        }

        let hw_enc = self.runtime.codec_report().has_hardware_encoder();
        await_off_gui(
            &self.runtime.runtime_handle,
            DIAG_BRIDGE_TIMEOUT,
            async move {
                let mut probe = refresh_local_net_probe_full().await;
                probe.env.hw_encode = hw_enc;
                probe.env.capture_backend = default_platform_capture_backend_label().to_owned();
                Ok(ConsoleLinkDiagOutcome::LocalOnly(probe))
            },
        )
    }

    pub(crate) fn run_link_diagnostics_impl(&self) -> Result<(LinkDiagReport, bool), String> {
        match self.run_console_link_diagnostics_impl()? {
            ConsoleLinkDiagOutcome::ActiveSession(report) => Ok((report, true)),
            ConsoleLinkDiagOutcome::LocalOnly(probe) => Ok((
                LinkDiagReport {
                    local_env: probe.env,
                    ..LinkDiagReport::default()
                },
                false,
            )),
        }
    }
}
