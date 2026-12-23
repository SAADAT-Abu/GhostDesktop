//! @author kongweiguang

use ghostdesk_domain::{
    P2pUpgradePhase, TelemetrySnapshot,
    TransportPathKind::{Connecting, DirectLan, DirectWan, Relay},
};
use std::time::{Duration, Instant};

const MANUAL_P2P_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, Default)]
pub struct PathFeedbackState {
    last_settled_path: Option<ghostdesk_domain::TransportPathKind>,
    last_settled_rtt_ms: u32,
    pending: Option<Instant>,
    saw_probing: bool,
}

impl PathFeedbackState {
    pub fn from_telemetry(telemetry: &TelemetrySnapshot) -> Self {
        let mut state = Self::default();
        state.seed(telemetry);
        state
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn seed(&mut self, telemetry: &TelemetrySnapshot) {
        self.pending = None;
        self.saw_probing = false;
        self.last_settled_path = settled_path(telemetry.path_kind);
        self.last_settled_rtt_ms = if self.last_settled_path.is_some() {
            telemetry.rtt_ms
        } else {
            0
        };
    }

    pub fn begin_manual_p2p_upgrade(&mut self, now: Instant) {
        self.pending = Some(now);
        self.saw_probing = false;
    }

    pub fn manual_p2p_upgrade_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn observe(
        &mut self,
        next: &TelemetrySnapshot,
        forced: bool,
        now: Instant,
    ) -> Option<String> {
        if forced && self.pending.is_some() {
            self.pending = None;
            self.saw_probing = false;
        }
        if self.pending.is_some() && next.p2p_upgrade_phase == P2pUpgradePhase::Probing {
            self.saw_probing = true;
        }
        if next.path_kind == Connecting {
            return None;
        }
        let previous_path = self.last_settled_path;
        let previous_rtt = self.last_settled_rtt_ms;
        let banner = match (previous_path, next.path_kind) {
            (Some(Relay), DirectLan | DirectWan) => {
                let prefix = if self.pending.take().is_some() {
                    "Switched to a P2P direct connection"
                } else {
                    "Switched to a P2P direct connection automatically"
                };
                self.saw_probing = false;
                Some(match (previous_rtt, next.rtt_ms) {
                    (0, _) | (_, 0) => prefix.into(),
                    (before, after) => format!("{prefix} (latency {before}ms → {after}ms)"),
                })
            }
            (Some(DirectLan | DirectWan), Relay) if !forced => {
                self.pending = None;
                self.saw_probing = false;
                Some(
                    "The direct link fluctuated; switched back to the encrypted relay seamlessly"
                        .into(),
                )
            }
            (_, Relay) if self.pending.is_some() => {
                let mut banner = None;
                if let Some(started) = self.pending {
                    if next.p2p_upgrade_phase == P2pUpgradePhase::Probing {
                        self.saw_probing = true;
                    } else if self.saw_probing
                        || now.saturating_duration_since(started) >= MANUAL_P2P_TIMEOUT
                    {
                        self.pending = None;
                        self.saw_probing = false;
                        banner = Some("This direct traversal attempt did not succeed; continuing with the encrypted relay".into());
                    }
                }
                banner
            }
            _ => None,
        };
        self.last_settled_path = Some(next.path_kind);
        self.last_settled_rtt_ms = next.rtt_ms;
        if next.path_kind != Relay {
            self.saw_probing = false;
        }
        banner
    }
}

const fn settled_path(
    kind: ghostdesk_domain::TransportPathKind,
) -> Option<ghostdesk_domain::TransportPathKind> {
    match kind {
        Connecting => None,
        other => Some(other),
    }
}

pub fn path_banner(
    previous: &TelemetrySnapshot,
    next: &TelemetrySnapshot,
    forced: bool,
    pending: &mut Option<Instant>,
    saw_probing: &mut bool,
    now: Instant,
) -> Option<String> {
    let mut state = PathFeedbackState {
        last_settled_path: settled_path(previous.path_kind),
        last_settled_rtt_ms: previous.rtt_ms,
        pending: *pending,
        saw_probing: *saw_probing,
    };
    let banner = state.observe(next, forced, now);
    *pending = state.pending;
    *saw_probing = state.saw_probing;
    banner
}
