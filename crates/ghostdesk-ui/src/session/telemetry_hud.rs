//! @author kongweiguang

use ghostdesk_domain::{
    ChromaSubsampling, ColorDepth, P2pUpgradePhase, TelemetrySnapshot, TransportPathKind,
    VideoCodecKind,
};
use gpui_kit::{AnyElement, FontWeight, Hsla, div, prelude::*, px};

use crate::{
    session::network_popover::{format_bandwidth_label, format_resolution_label},
    theme::ThemeTokens,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameDelaySeverity {
    Normal,
    Warning,
    Critical,
}

pub fn classify_frame_delay_severity(frame_ms: f32) -> FrameDelaySeverity {
    if !frame_ms.is_finite() || frame_ms <= 25.0 {
        FrameDelaySeverity::Normal
    } else if frame_ms <= 50.0 {
        FrameDelaySeverity::Warning
    } else {
        FrameDelaySeverity::Critical
    }
}

pub fn compute_frame_delay_ms(telemetry: &TelemetrySnapshot) -> f32 {
    let sum = telemetry.encode_ms.max(0.0) + telemetry.decode_ms.max(0.0);
    if sum > 0.0 {
        return sum;
    }
    if telemetry.e2e_est_ms > telemetry.rtt_ms {
        return (telemetry.e2e_est_ms - telemetry.rtt_ms) as f32;
    }
    0.0
}

pub fn format_hud_resolution_summary(
    effective_res: (u32, u32),
    telemetry: &TelemetrySnapshot,
) -> String {
    let res_label = format_resolution_label(effective_res, telemetry);

    let codec = match telemetry.codec {
        Some(VideoCodecKind::Hevc) => "HEVC",
        Some(VideoCodecKind::Av1) => "AV1",
        Some(VideoCodecKind::H264) => "H.264",
        None => "AUTO",
    };
    let accel = match (telemetry.host_hw_encode, telemetry.hw_accelerated) {
        (Some(true) | None, true) => "HW",
        (Some(false) | None, false) => "SW",
        (Some(false), true) => "SW/HW",
        (Some(true), false) => "HW/SW",
    };
    if telemetry.chroma == Some(ChromaSubsampling::Yuv444)
        && telemetry.color_depth == Some(ColorDepth::Bit10)
    {
        format!("{res_label} · {codec} {accel} 4:4:4 HDR10")
    } else if telemetry.chroma == Some(ChromaSubsampling::Yuv444) {
        format!("{res_label} · {codec} {accel} 4:4:4")
    } else if telemetry.color_depth == Some(ColorDepth::Bit10) {
        format!("{res_label} · {codec} {accel} HDR10")
    } else {
        format!("{res_label} · {codec} {accel}")
    }
}

pub fn should_render_telemetry_hud(
    hud_visible: bool,
    has_open_overlay: bool,
    viewport_width: f32,
    viewport_height: f32,
) -> bool {
    if !hud_visible {
        return false;
    }
    if has_open_overlay && (viewport_width < 680.0 || viewport_height < 460.0) {
        return false;
    }
    true
}

pub const TELEMETRY_HUD_BOTTOM_RESERVE_PX: f32 = 144.0;

pub const fn format_hud_path_badge(
    path_kind: TransportPathKind,
    phase: P2pUpgradePhase,
) -> (&'static str, Option<&'static str>) {
    match (path_kind, phase) {
        (TransportPathKind::Relay, P2pUpgradePhase::Probing) => {
            ("Encrypted relay", Some("· traversing"))
        }
        (TransportPathKind::Relay, _) => ("Encrypted relay", None),
        (TransportPathKind::DirectLan, _) => ("P2P LAN", None),
        (TransportPathKind::DirectWan, _) => ("P2P direct", None),
        (TransportPathKind::Connecting, _) => ("Connecting…", None),
    }
}

pub fn render(
    elapsed_text: String,
    effective_res: (u32, u32),
    telemetry: &TelemetrySnapshot,
    theme: ThemeTokens,
) -> AnyElement {
    let (path_text, suffix) =
        format_hud_path_badge(telemetry.path_kind, telemetry.p2p_upgrade_phase);
    let path_color = match telemetry.path_kind {
        TransportPathKind::DirectLan | TransportPathKind::DirectWan => theme.hud_accent,
        TransportPathKind::Relay => theme.hud_warning,
        TransportPathKind::Connecting => theme.subtle,
    };

    let is_connecting = telemetry.path_kind == TransportPathKind::Connecting;
    let fps_text = if is_connecting {
        "--".to_owned()
    } else {
        format!("{:.0} fps", telemetry.fps.max(0.0))
    };
    let bitrate_text = if is_connecting {
        "--".to_owned()
    } else {
        format_bandwidth_label(telemetry.bitrate_kbps)
    };
    let rtt_text = if is_connecting {
        "--".to_owned()
    } else {
        format!("{} ms", telemetry.rtt_ms)
    };

    let frame_ms = compute_frame_delay_ms(telemetry);
    let frm_text = if is_connecting {
        "--".to_owned()
    } else {
        format!("{frame_ms:.1} ms")
    };
    let frm_color = if is_connecting {
        theme.hud_foreground
    } else {
        match classify_frame_delay_severity(frame_ms) {
            FrameDelaySeverity::Normal => theme.hud_foreground,
            FrameDelaySeverity::Warning => theme.hud_warning,
            FrameDelaySeverity::Critical => theme.hud_danger,
        }
    };

    let loss_pct = telemetry.packet_loss_pct.max(0.0);
    let loss_text = if is_connecting {
        "--".to_owned()
    } else {
        format!("{loss_pct:.1}%")
    };
    let loss_color = if is_connecting {
        theme.hud_foreground
    } else if loss_pct >= 5.0 {
        theme.hud_danger
    } else if loss_pct >= 2.0 {
        theme.hud_warning
    } else {
        theme.hud_foreground
    };

    let mode_text = if is_connecting {
        "--".to_owned()
    } else {
        format_hud_resolution_summary(effective_res, telemetry)
    };
    let label_color = theme.hud_foreground.opacity(0.62);

    div()
        .id("session-telemetry-hud")
        .absolute()
        .right(px(12.0))
        .bottom(px(18.0))
        .w(px(296.0))
        .px(px(12.0))
        .py(px(9.0))
        .rounded(theme.radius_panel)
        .border_1()
        .border_color(theme.hud_border)
        .bg(theme.hud_surface)
        .shadow_lg()
        .text_color(theme.hud_foreground)
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .pb(px(5.0))
                .border_b_1()
                .border_color(theme.hud_border)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w(px(6.5))
                                .h(px(6.5))
                                .rounded_full()
                                .bg(path_color)
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(path_color)
                                .child(path_text),
                        )
                        .when_some(suffix, |row, suffix| {
                            row.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(label_color)
                                    .child(suffix),
                            )
                        }),
                )
                .child(
                    div()
                        .font_family(ThemeTokens::mono_font_family())
                        .text_size(px(11.0))
                        .text_color(theme.hud_foreground.opacity(0.88))
                        .child(elapsed_text),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(hud_metric_cell(
                    "FPS",
                    fps_text,
                    label_color,
                    theme.hud_foreground,
                ))
                .child(hud_metric_cell(
                    "Bitrate",
                    bitrate_text,
                    label_color,
                    theme.hud_foreground,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(hud_metric_cell(
                    "Latency",
                    rtt_text,
                    label_color,
                    theme.hud_foreground,
                ))
                .child(hud_metric_cell(
                    "Frame time",
                    frm_text,
                    label_color,
                    frm_color,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(74.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(label_color)
                                .child("Loss"),
                        )
                        .child(
                            div()
                                .font_family(ThemeTokens::mono_font_family())
                                .text_size(px(11.0))
                                .text_color(loss_color)
                                .child(loss_text),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(ThemeTokens::mono_font_family())
                                .text_size(px(10.5))
                                .text_color(theme.hud_foreground.opacity(0.92))
                                .child(mode_text),
                        ),
                ),
        )
        .into_any_element()
}

fn hud_metric_cell(
    label: &'static str,
    value: String,
    label_color: Hsla,
    value_color: Hsla,
) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.0))
                .text_color(label_color)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(ThemeTokens::mono_font_family())
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(value_color)
                .child(value),
        )
        .into_any_element()
}
