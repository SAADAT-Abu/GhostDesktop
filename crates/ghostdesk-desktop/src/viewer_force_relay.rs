//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use ghostdesk_application::{AppError, ShutdownDeadline, ports::transport::PeerAddress};
use ghostdesk_domain::TransportPathKind;

use crate::viewer_session::LiveViewerSession;

pub type HomeRelayProvider = Arc<dyn Fn() -> Option<String> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForceRelayResolution {
    NotRequested,
    TargetRelay(String),
    LocalHomeRelay(String),
    Unavailable,
}

impl ForceRelayResolution {
    pub const fn has_relay(&self) -> bool {
        matches!(self, Self::TargetRelay(_) | Self::LocalHomeRelay(_))
    }
}

pub const FORCE_RELAY_UNAVAILABLE_REASON: &str = "This computer is not connected to a relay server yet, so the secure relay cannot be switched. Please check the relay policy in “Settings → Network” and retry";

fn normalize_relay(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn resolve_force_relay(
    force: bool,
    target_relay: Option<&str>,
    local_home_relay: Option<&str>,
) -> ForceRelayResolution {
    if !force {
        return ForceRelayResolution::NotRequested;
    }
    if let Some(url) = normalize_relay(target_relay) {
        return ForceRelayResolution::TargetRelay(url);
    }
    match normalize_relay(local_home_relay) {
        Some(url) => ForceRelayResolution::LocalHomeRelay(url),
        None => ForceRelayResolution::Unavailable,
    }
}

pub fn apply_force_relay_to_target(
    target: &mut PeerAddress,
    force: bool,
    local_home_relay: Option<&str>,
) -> ForceRelayResolution {
    let resolution = resolve_force_relay(force, target.relay_url.as_deref(), local_home_relay);
    match &resolution {
        ForceRelayResolution::TargetRelay(url) | ForceRelayResolution::LocalHomeRelay(url) => {
            target.relay_url = Some(url.clone());
            target.direct_addrs.clear();
        }
        ForceRelayResolution::NotRequested | ForceRelayResolution::Unavailable => {}
    }
    resolution
}

impl LiveViewerSession {
    pub fn take_force_relay_error(&self) -> Option<String> {
        self.force_relay_error
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .filter(|(generation, _)| *generation == self.orchestrator.snapshot().generation)
            .map(|(_, message)| message)
    }
    pub fn precheck_force_relay(&self, enabled: bool) -> Result<(), String> {
        if !enabled {
            return Ok(());
        }
        let target_relay = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .target
            .relay_url
            .clone();
        let resolution = resolve_force_relay(
            true,
            target_relay.as_deref(),
            self.local_home_relay().as_deref(),
        );
        if resolution.has_relay() {
            Ok(())
        } else {
            Err(FORCE_RELAY_UNAVAILABLE_REASON.to_owned())
        }
    }

    pub async fn apply_force_relay(self: &Arc<Self>, enabled: bool) -> Result<(), AppError> {
        let _guard = self.force_relay_lock.lock().await;
        let previous = self.force_relay.swap(enabled, Ordering::AcqRel);
        let result = async {
            self.orchestrator.set_force_relay(enabled).await?;
            self.precheck_force_relay(enabled)
                .map_err(AppError::InvalidState)?;
            if let Some(peer) = self.active_transport()
                && force_relay_requires_rebind(
                    enabled,
                    self.active_transport_forced_relay.load(Ordering::Acquire),
                    peer.stats().path_kind,
                )
            {
                self.reconnect_and_restart(
                    if enabled {
                        "Switch to the forced secure relay path"
                    } else {
                        "Restore the P2P direct-first path"
                    },
                    ShutdownDeadline::from_timeout(Duration::from_secs(10)),
                )
                .await?;
            }
            Ok(())
        }
        .await;
        if let Err(err) = &result {
            self.force_relay.store(previous, Ordering::Release);
            if let Err(rollback) = self.orchestrator.set_force_relay(previous).await {
                tracing::warn!(%rollback, "Failed to restore the relay policy");
            }
            *self
                .force_relay_error
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some((
                self.orchestrator.snapshot().generation,
                format!("Failed to switch the secure relay: {err}"),
            ));
        }
        self.notify_all_session_windows();
        result
    }
}

pub fn force_relay_requires_rebind(
    enabled: bool,
    dial_forced: bool,
    path: TransportPathKind,
) -> bool {
    if enabled {
        !dial_forced
    } else {
        path == TransportPathKind::Relay
    }
}
