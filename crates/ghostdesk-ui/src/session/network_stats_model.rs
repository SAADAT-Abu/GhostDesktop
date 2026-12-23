//! @author kongweiguang

use ghostdesk_application::StreamNegotiation;
use ghostdesk_domain::{
    ChromaSubsampling, ColorDepth, DeviceOs, P2pUpgradePhase, TelemetrySnapshot, TransportPathKind,
    VideoCodecKind,
};

use crate::session::telemetry_hud::{
    FrameDelaySeverity, classify_frame_delay_severity, compute_frame_delay_ms,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalQualityTone {
    Connecting,
    Good,
    Fair,
    Poor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SignalQualitySummary {
    pub bars: u8,
    pub tone: SignalQualityTone,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricSeverity {
    Normal,
    Warning,
    Critical,
}

pub fn evaluate_signal_quality(telemetry: &TelemetrySnapshot) -> SignalQualitySummary {
    if telemetry.path_kind == TransportPathKind::Connecting {
        return SignalQualitySummary {
            bars: 0,
            tone: SignalQualityTone::Connecting,
        };
    }
    if telemetry.packet_loss_pct >= 3.0 || telemetry.rtt_ms >= 120 {
        SignalQualitySummary {
            bars: 1,
            tone: SignalQualityTone::Poor,
        }
    } else if telemetry.path_kind == TransportPathKind::Relay
        || telemetry.packet_loss_pct >= 0.5
        || telemetry.rtt_ms >= 45
    {
        SignalQualitySummary {
            bars: 2,
            tone: SignalQualityTone::Fair,
        }
    } else {
        SignalQualitySummary {
            bars: 3,
            tone: SignalQualityTone::Good,
        }
    }
}

pub fn format_bandwidth_label(bitrate_kbps: u32) -> String {
    if bitrate_kbps < 1_000 {
        format!("{bitrate_kbps} Kbps")
    } else {
        format!("{:.1} Mbps", f64::from(bitrate_kbps) / 1_000.0)
    }
}

pub const fn format_encrypted_channel_label(path_kind: TransportPathKind) -> &'static str {
    match path_kind {
        TransportPathKind::DirectLan => "UDP P2P (LAN)",
        TransportPathKind::DirectWan => "UDP P2P",
        TransportPathKind::Relay => "Encrypted relay (Relay)",
        TransportPathKind::Connecting => "Connecting…",
    }
}

pub fn format_resolution_label(effective_res: (u32, u32), telemetry: &TelemetrySnapshot) -> String {
    let (w, h) = if telemetry.width > 0 && telemetry.height > 0 {
        (telemetry.width, telemetry.height)
    } else {
        effective_res
    };
    if w == 0 || h == 0 {
        "--".to_owned()
    } else if w >= 3840 && h >= 2160 {
        format!("{w}×{h} (4K)")
    } else if w == 2560 && h == 1440 {
        format!("{w}×{h} (2K)")
    } else {
        format!("{w}×{h}")
    }
}

pub fn format_codec_accel_label(
    telemetry: &TelemetrySnapshot,
    negotiated: Option<&StreamNegotiation>,
    hardware_codec_enabled: bool,
) -> &'static str {
    let encoder_hw = if let Some(authoritative_hw) = telemetry.host_hw_encode {
        authoritative_hw
    } else {
        let codec = telemetry
            .codec
            .or_else(|| negotiated.map(|n| n.selected_codec));
        let negotiated_sw_fallback = negotiated.is_some_and(|n| {
            n.adjustment_reasons.iter().any(|r| {
                r.contains("OpenH264") || r.to_ascii_lowercase().contains("software encod")
            })
        });
        match codec {
            Some(VideoCodecKind::Hevc | VideoCodecKind::Av1) => true,
            Some(VideoCodecKind::H264) => hardware_codec_enabled && !negotiated_sw_fallback,
            None => hardware_codec_enabled,
        }
    };
    let decoder_hw = telemetry.hw_accelerated;
    match (encoder_hw, decoder_hw) {
        (true, true) => "HW encode / HW decode",
        (true, false) => "HW encode / SW decode",
        (false, true) => "SW encode / HW decode",
        (false, false) => "SW encode / SW decode",
    }
}

pub fn format_codec_mode_label(
    telemetry: &TelemetrySnapshot,
    negotiated: Option<&StreamNegotiation>,
) -> String {
    let base = match telemetry
        .codec
        .or_else(|| negotiated.map(|n| n.selected_codec))
    {
        Some(VideoCodecKind::Hevc) => "H.265 (HEVC)",
        Some(VideoCodecKind::H264) => "H.264",
        Some(VideoCodecKind::Av1) => "AV1",
        None => "Auto negotiate",
    };
    let actual_codec = telemetry
        .codec
        .or_else(|| negotiated.map(|n| n.selected_codec));
    let chroma = telemetry.chroma.or_else(|| {
        negotiated.map(|n| {
            if Some(n.selected_codec) == actual_codec {
                n.chroma
            } else {
                ChromaSubsampling::Yuv420
            }
        })
    });
    let is_hdr10 = telemetry.color_depth.map_or_else(
        || {
            negotiated.is_some_and(|n| {
                n.color_depth == ColorDepth::Bit10 && Some(n.selected_codec) == actual_codec
            })
        },
        |depth| depth == ColorDepth::Bit10,
    );
    match (chroma == Some(ChromaSubsampling::Yuv444), is_hdr10) {
        (true, true) => format!("{base} · 4:4:4 · HDR10"),
        (true, false) => format!("{base} · 4:4:4"),
        (false, true) => format!("{base} · HDR10"),
        (false, false) => base.to_owned(),
    }
}

pub const fn format_capture_method_label(remote_os: Option<DeviceOs>) -> &'static str {
    match remote_os {
        Some(DeviceOs::Windows) => "DXGI",
        Some(DeviceOs::MacOs) => "SCK",
        Some(DeviceOs::Linux) => "PipeWire / X11",
        Some(DeviceOs::Unknown) | None => "--",
    }
}

pub fn resolve_capture_method_label(
    telemetry: &TelemetrySnapshot,
    remote_os: Option<DeviceOs>,
) -> String {
    telemetry
        .capture_backend
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format_capture_method_label(remote_os).to_owned())
}

pub fn format_local_os_label_for(os: DeviceOs, arch: &str) -> String {
    let arch_suffix = match (os, arch) {
        (DeviceOs::MacOs, "x86_64") => "Intel",
        (DeviceOs::MacOs, "aarch64") => "Apple Silicon",
        (_, "x86_64") => "64-bit",
        (_, "aarch64") => "ARM64",
        (_, "x86") => "32-bit",
        (_, other) => other,
    };
    let os_name = match os {
        DeviceOs::Windows => "Windows",
        DeviceOs::MacOs => "macOS",
        DeviceOs::Linux => "Linux",
        DeviceOs::Unknown => "Desktop",
    };
    format!("{os_name} {arch_suffix}")
}

pub const fn format_remote_os_label(remote_os: Option<DeviceOs>) -> &'static str {
    match remote_os {
        Some(DeviceOs::Windows) => "Windows",
        Some(DeviceOs::MacOs) => "macOS",
        Some(DeviceOs::Linux) => "Linux",
        Some(DeviceOs::Unknown) | None => "--",
    }
}

pub fn build_signal_trigger_tooltip(telemetry: &TelemetrySnapshot) -> String {
    let channel = format_encrypted_channel_label(telemetry.path_kind);
    if telemetry.path_kind == TransportPathKind::Connecting {
        format!("{channel} · click to view network and video details")
    } else {
        format!(
            "{channel} · latency {} ms · loss {:.1}% (click for details)",
            telemetry.rtt_ms,
            telemetry.packet_loss_pct.max(0.0)
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct P2pUpgradeActionModel {
    pub status_text: &'static str,
    pub button_label: &'static str,
    pub button_disabled: bool,
    pub diagnostic: &'static str,
}

fn concise_p2p_diagnostic(raw: &str) -> &'static str {
    let tail = raw.rsplit(" · ").next().unwrap_or(raw).trim();
    let lower = tail.to_ascii_lowercase();
    if tail.is_empty() || lower == "native path" || lower == "p2p upgrade path" {
        return "";
    }
    let has = |en: &[&str]| en.iter().any(|k| lower.contains(k));
    if has(&["revoked", "forced relay"]) {
        "Policy revoked"
    } else if has(&["timed out", "timeout"]) {
        "This probe round timed out"
    } else if has(&["signaling", "invalid"]) {
        "Invalid candidates or signaling"
    } else if has(&["maintenance", "continu"]) {
        "Background maintenance recheck"
    } else if has(&["transport"]) {
        "Transport verification failed"
    } else if has(&["cancel"]) {
        "This round was cancelled"
    } else if has(&["probe", "probing", "handshake"]) {
        "Probing the peer"
    } else {
        ""
    }
}

impl P2pUpgradeActionModel {
    pub fn for_path(
        telemetry: &TelemetrySnapshot,
        force_relay: bool,
        optimistic_probing: bool,
    ) -> Option<Self> {
        if force_relay || telemetry.path_kind != TransportPathKind::Relay {
            return None;
        }
        let (status_text, button_label, button_disabled) = match telemetry.p2p_upgrade_phase {
            P2pUpgradePhase::Unavailable => return None,
            _ if optimistic_probing => ("Traversing in background…", "Traversing…", true),
            P2pUpgradePhase::Probing => ("Traversing in background…", "Traversing…", true),
            P2pUpgradePhase::Cooldown => (
                "Retrying background maintenance",
                "Try switching to P2P",
                false,
            ),
            P2pUpgradePhase::Idle | P2pUpgradePhase::UpgradedDirect => (
                "Direct connection not established",
                "Try switching to P2P",
                false,
            ),
        };
        Some(Self {
            status_text,
            button_label,
            button_disabled,
            diagnostic: concise_p2p_diagnostic(&telemetry.p2p_diagnostics),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkPopoverModel {
    pub signal: SignalQualitySummary,
    pub rtt_label: String,
    pub frame_delay_label: String,
    pub frame_delay_severity: FrameDelaySeverity,
    pub fps_label: String,
    pub bandwidth_label: String,
    pub loss_label: String,
    pub loss_severity: MetricSeverity,
    pub channel_label: &'static str,
    pub channel_is_relay: bool,
    pub p2p_upgrade_action: Option<P2pUpgradeActionModel>,
    channel_phase_suffix: &'static str,
    pub remote_addr_row_label: &'static str,
    pub remote_ip_label: String,
    pub local_ip_label: String,
    pub client_version_label: String,
    pub local_os_label: String,
    pub remote_os_label: &'static str,
    pub resolution_label: String,
    pub codec_accel_label: &'static str,
    pub codec_mode_label: String,
    pub capture_method_label: String,
}

#[derive(Clone, Copy, Debug)]
pub struct NetworkPopoverInput<'a> {
    pub telemetry: &'a TelemetrySnapshot,
    pub force_relay: bool,
    pub negotiated: Option<&'a StreamNegotiation>,
    pub effective_res: (u32, u32),
    pub remote_os: Option<DeviceOs>,
    pub hardware_codec_enabled: bool,
    pub local_os: DeviceOs,
    pub local_arch: &'a str,
    pub client_version: &'a str,
}

impl NetworkPopoverModel {
    pub fn build(input: NetworkPopoverInput<'_>) -> Self {
        Self::build_with_pending(input, false)
    }

    pub(super) fn build_with_pending(
        input: NetworkPopoverInput<'_>,
        optimistic_probing: bool,
    ) -> Self {
        let NetworkPopoverInput {
            telemetry,
            force_relay,
            negotiated,
            effective_res,
            remote_os,
            hardware_codec_enabled,
            local_os,
            local_arch,
            client_version,
        } = input;
        let signal = evaluate_signal_quality(telemetry);
        let is_connecting = telemetry.path_kind == TransportPathKind::Connecting;
        let rtt_label = if is_connecting {
            "--".to_owned()
        } else {
            format!("{} ms", telemetry.rtt_ms)
        };
        let frame_ms = compute_frame_delay_ms(telemetry);
        let frame_delay_severity = if is_connecting {
            FrameDelaySeverity::Normal
        } else {
            classify_frame_delay_severity(frame_ms)
        };
        let loss_pct = telemetry.packet_loss_pct.max(0.0);
        let loss_severity = if is_connecting {
            MetricSeverity::Normal
        } else if loss_pct >= 5.0 {
            MetricSeverity::Critical
        } else if loss_pct >= 2.0 {
            MetricSeverity::Warning
        } else {
            MetricSeverity::Normal
        };
        let clean_ip = |opt: &Option<String>| {
            opt.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "--".to_owned())
        };
        let version_trimmed = client_version.trim().trim_start_matches('v');
        let client_version_label = if version_trimmed.is_empty() {
            "--".to_owned()
        } else {
            format!("v{version_trimmed}")
        };
        let channel_is_relay = telemetry.path_kind == TransportPathKind::Relay;

        Self {
            signal,
            rtt_label,
            frame_delay_label: if is_connecting {
                "--".to_owned()
            } else {
                format!("{frame_ms:.1} ms")
            },
            frame_delay_severity,
            fps_label: if is_connecting {
                "--".to_owned()
            } else {
                format!("{:.0} fps", telemetry.fps.max(0.0))
            },
            bandwidth_label: if is_connecting {
                "--".to_owned()
            } else {
                format_bandwidth_label(telemetry.bitrate_kbps)
            },
            loss_label: if is_connecting {
                "--".to_owned()
            } else {
                format!("{loss_pct:.1}%")
            },
            loss_severity,
            channel_label: format_encrypted_channel_label(telemetry.path_kind),
            channel_is_relay,
            p2p_upgrade_action: P2pUpgradeActionModel::for_path(
                telemetry,
                force_relay,
                optimistic_probing,
            ),
            channel_phase_suffix: match (telemetry.path_kind, telemetry.p2p_upgrade_phase) {
                (TransportPathKind::Relay, P2pUpgradePhase::Probing) if !force_relay => {
                    " · traversing"
                }
                (
                    TransportPathKind::DirectLan | TransportPathKind::DirectWan,
                    P2pUpgradePhase::UpgradedDirect,
                ) => " · upgraded to direct",
                _ => "",
            },
            remote_addr_row_label: if channel_is_relay {
                "Relay node: "
            } else {
                "Host IP: "
            },
            remote_ip_label: clean_ip(&telemetry.remote_addr),
            local_ip_label: clean_ip(&telemetry.local_addr),
            client_version_label,
            local_os_label: format_local_os_label_for(local_os, local_arch),
            remote_os_label: format_remote_os_label(remote_os),
            resolution_label: format_resolution_label(effective_res, telemetry),
            codec_accel_label: if is_connecting {
                "--"
            } else {
                format_codec_accel_label(telemetry, negotiated, hardware_codec_enabled)
            },
            codec_mode_label: format_codec_mode_label(telemetry, negotiated),
            capture_method_label: resolve_capture_method_label(telemetry, remote_os),
        }
    }

    pub fn format_copy_summary(&self) -> String {
        let mut summary = format!(
            "Network latency: {} | Frame latency: {} | Frame rate: {} | Bandwidth: {} | Packet loss: {}\nEncrypted channel: {}{} | {}{} | Controller IP: {}\nClient version: {} | Controller OS: {} | Host OS: {}\nVideo resolution: {} | Codec: {} | Encoding mode: {} | Capture method: {}",
            self.rtt_label,
            self.frame_delay_label,
            self.fps_label,
            self.bandwidth_label,
            self.loss_label,
            self.channel_label,
            self.channel_phase_suffix,
            self.remote_addr_row_label,
            self.remote_ip_label,
            self.local_ip_label,
            self.client_version_label,
            self.local_os_label,
            self.remote_os_label,
            self.resolution_label,
            self.codec_accel_label,
            self.codec_mode_label,
            self.capture_method_label,
        );
        if let Some(diagnostic) = self
            .p2p_upgrade_action
            .as_ref()
            .map(|action| action.diagnostic)
            .filter(|diagnostic| !diagnostic.is_empty())
        {
            summary.push_str("\nP2P probe diagnostics: ");
            summary.push_str(diagnostic);
        }
        summary
    }
}
