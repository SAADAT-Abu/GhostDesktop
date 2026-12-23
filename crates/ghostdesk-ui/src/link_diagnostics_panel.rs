//! @author kongweiguang

#[path = "link_diagnostics_panel_build.rs"]
mod build;
#[path = "link_diagnostics_view.rs"]
mod view;

use std::time::Duration;

pub use view::{
    LinkDiagSectionSpec, diag_level_color, diag_tone_color, render_link_diagnostics_section,
};

use ghostdesk_application::{
    AiPromptRole, DiagHealthLevel, LinkDiagReport, LinkPathMode, LinkRootCause, PeerNetEnvSnapshot,
    ProxyRuleFlavor, build_ai_troubleshoot_prompt, build_local_ai_troubleshoot_prompt,
    build_proxy_direct_rules, diagnose_link, diagnose_local_env,
};
use ghostdesk_domain::{TelemetrySnapshot, TransportPathKind};

use crate::bridge::{ConsoleLinkDiagOutcome, LocalNetProbeSnapshot};

pub const DIAG_COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1_500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagVisualTone {
    Neutral,
    Probing,
    Good,
    Warning,
    Critical,
}

impl DiagVisualTone {
    pub const fn from_health(level: DiagHealthLevel) -> Self {
        match level {
            DiagHealthLevel::Good => Self::Good,
            DiagHealthLevel::Warning => Self::Warning,
            DiagHealthLevel::Critical => Self::Critical,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagCopyTarget {
    ProxyRules,
    AiPrompt,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinkDiagViewState {
    pub expanded: bool,
    pub running: bool,
    pub request_generation: u64,
    pub last_report: Option<LinkDiagReport>,
    pub last_local_probe: Option<LocalNetProbeSnapshot>,
    pub last_error: Option<String>,
    pub copy_feedback: Option<(u64, DiagCopyTarget)>,
    copy_generation: u64,
}

impl LinkDiagViewState {
    pub fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
    }

    pub fn begin_probe(&mut self) -> Option<u64> {
        if self.running {
            return None;
        }
        self.running = true;
        self.last_error = None;
        self.request_generation = self.request_generation.saturating_add(1);
        Some(self.request_generation)
    }

    pub fn finish_probe(
        &mut self,
        generation: u64,
        result: Result<LinkDiagReport, String>,
    ) -> bool {
        if self.request_generation != generation {
            return false;
        }
        self.running = false;
        match result {
            Ok(report) => {
                self.last_report = Some(report);
                self.last_local_probe = None;
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err);
            }
        }
        true
    }

    pub fn finish_console_probe(
        &mut self,
        generation: u64,
        result: Result<ConsoleLinkDiagOutcome, String>,
    ) -> bool {
        if self.request_generation != generation {
            return false;
        }
        self.running = false;
        match result {
            Ok(ConsoleLinkDiagOutcome::ActiveSession(report)) => {
                self.last_report = Some(report);
                self.last_local_probe = None;
                self.last_error = None;
            }
            Ok(ConsoleLinkDiagOutcome::LocalOnly(local_probe)) => {
                self.last_local_probe = Some(local_probe);
                self.last_report = None;
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err);
            }
        }
        true
    }

    pub fn mark_copied(&mut self, target: DiagCopyTarget) -> u64 {
        self.copy_generation = self.copy_generation.saturating_add(1);
        let generation = self.copy_generation;
        self.copy_feedback = Some((generation, target));
        generation
    }

    pub fn clear_copied(&mut self, generation: u64) -> bool {
        if self
            .copy_feedback
            .is_some_and(|(active_gen, _)| active_gen == generation)
        {
            self.copy_feedback = None;
            return true;
        }
        false
    }

    pub fn active_copied_target(&self) -> Option<DiagCopyTarget> {
        self.copy_feedback.map(|(_, target)| target)
    }

    pub fn reset_report(&mut self) {
        self.running = false;
        self.request_generation = self.request_generation.saturating_add(1);
        self.last_report = None;
        self.last_local_probe = None;
        self.last_error = None;
    }
}

pub fn synthesize_passive_link_report(
    telemetry: Option<&TelemetrySnapshot>,
    local_env: PeerNetEnvSnapshot,
) -> LinkDiagReport {
    let Some(t) = telemetry else {
        return LinkDiagReport {
            path_mode: LinkPathMode::Unknown,
            local_env,
            ..LinkDiagReport::default()
        };
    };
    let path_mode = match t.path_kind {
        TransportPathKind::DirectLan => LinkPathMode::Lan,
        TransportPathKind::DirectWan => {
            if t.remote_addr
                .as_deref()
                .is_some_and(|addr| addr.matches(':').count() > 1)
            {
                LinkPathMode::DirectIpv6
            } else {
                LinkPathMode::DirectIpv4
            }
        }
        TransportPathKind::Relay => LinkPathMode::Relay,
        TransportPathKind::Connecting => LinkPathMode::Unknown,
    };
    let remote_env = PeerNetEnvSnapshot {
        hw_encode: t.host_hw_encode.unwrap_or(false),
        capture_backend: t.capture_backend.clone().unwrap_or_default(),
        ..PeerNetEnvSnapshot::default()
    };
    LinkDiagReport {
        path_mode,
        rtt_avg_ms: t.rtt_ms,
        rtt_min_ms: t.rtt_ms,
        rtt_max_ms: t.rtt_ms,
        jitter_ms: t.jitter_ms,
        uplink_mbps: t.tx_bitrate_kbps as f32 / 1000.0,
        downlink_mbps: t.bitrate_kbps as f32 / 1000.0,
        loss_percent: t.packet_loss_pct.max(0.0),
        local_env,
        remote_env,
        same_lan_mdns_missed: false,
    }
}

pub fn format_peer_net_env_line(env: &PeerNetEnvSnapshot) -> String {
    format_net_env_line_inner(env, env.nat_kind.label_zh())
}

pub fn format_local_probe_env_line(env: &PeerNetEnvSnapshot, probed: bool) -> String {
    format_net_env_line_inner(env, env.nat_kind.local_label_zh(probed))
}

fn format_net_env_line_inner(env: &PeerNetEnvSnapshot, nat_label: &str) -> String {
    let ipv6 = if env.has_global_ipv6 { "Yes" } else { "No" };
    let tun = env
        .tun_interface
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("No");
    format!("{nat_label} · IPv6 {ipv6} · TUN {tun}")
}

pub fn build_proxy_rules_clipboard_text(endpoints: &[String]) -> String {
    let clash = build_proxy_direct_rules(ProxyRuleFlavor::ClashMihomo, endpoints);
    let surge = build_proxy_direct_rules(ProxyRuleFlavor::Surge, endpoints);
    let sing_box = build_proxy_direct_rules(ProxyRuleFlavor::SingBox, endpoints);
    format!("{clash}\n\n{surge}\n\n{sing_box}")
}

pub fn build_ai_prompt_clipboard_text(
    report: &LinkDiagReport,
    endpoints: &[String],
    local_os_label: &str,
) -> String {
    let diagnosis = diagnose_link(report);
    let preferred_role = match diagnosis.cause {
        LinkRootCause::LocalTunHijack
        | LinkRootCause::SameLanMissed
        | LinkRootCause::DirectHealthy
            if report.local_env.has_tun() || report.local_env.proxy_detected =>
        {
            AiPromptRole::Agent
        }
        _ => AiPromptRole::Chat,
    };
    build_ai_troubleshoot_prompt(
        preferred_role,
        report,
        &diagnosis,
        endpoints,
        local_os_label,
    )
}

pub fn build_local_ai_prompt_clipboard_text(
    probe: &LocalNetProbeSnapshot,
    endpoints: &[String],
    local_os_label: &str,
) -> String {
    let local_diag = diagnose_local_env(&probe.env, probe.probed);
    build_local_ai_troubleshoot_prompt(
        local_diag.preferred_ai_role,
        &probe.env,
        &local_diag,
        endpoints,
        local_os_label,
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkDiagPanelModel {
    pub level: DiagHealthLevel,
    pub tone: DiagVisualTone,
    pub collapsed_badge: &'static str,
    pub headline: String,
    pub detail: String,
    pub local_env_line: String,
    pub remote_env_line: Option<String>,
    pub metrics_line: String,
    pub probe_button_label: &'static str,
    pub probe_button_disabled: bool,
    pub rules_button_label: &'static str,
    pub ai_button_label: &'static str,
}
