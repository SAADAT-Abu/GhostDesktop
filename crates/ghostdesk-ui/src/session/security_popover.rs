//! @author kongweiguang

use ghostdesk_domain::{AccessMode, DeviceOs, PrivacyScreenMode};
use gpui_kit::{
    AnyElement, Context, FontWeight, Hsla, MouseButton, SharedString, Window,
    assets::IconName,
    component::{Icon, tooltip::Tooltip},
    div,
    prelude::*,
    px,
};

use crate::{
    session::{
        RemoteSessionView,
        ack_tracker::SystemControlAckTracker,
        capabilities::{BannerTone, SessionFeature},
        capture_policy::can_open_session_topbar_popovers,
        control_center_security::evaluate_host_audio_switch_gates,
    },
    theme::{
        ThemeTokens,
        ui_popup::{PopupSwitchRowSpec, popup_surface, popup_switch_row},
    },
    window_drag::TitlebarInteractiveExt,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecurityStatusLevel {
    Protected,
    Attention,
    Standard,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SecurityStatusSummary {
    pub level: SecurityStatusLevel,
    pub icon: IconName,
    pub badge_label: &'static str,
    pub tooltip: &'static str,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SecurityStatusInput {
    pub privacy_enabled: bool,
    pub lock_on_disconnect: bool,
    pub remote_input_locked: bool,
    pub privacy_supported: bool,
    pub privacy_reconcile_required: bool,
    pub privacy_recovery_pending: bool,
    pub input_lock_reconcile_required: bool,
    pub input_lock_recovery_pending: bool,
}

pub const fn resolve_security_status_detailed(input: SecurityStatusInput) -> SecurityStatusSummary {
    if input.privacy_recovery_pending || input.input_lock_recovery_pending {
        SecurityStatusSummary {
            level: SecurityStatusLevel::Attention,
            icon: IconName::ShieldAlert,
            badge_label: "Recovery not finished",
            tooltip: "Security status: remote protection recovery did not finish. Click to try turning it off or confirm the recovery",
        }
    } else if input.privacy_reconcile_required || input.input_lock_reconcile_required {
        SecurityStatusSummary {
            level: SecurityStatusLevel::Attention,
            icon: IconName::ShieldAlert,
            badge_label: "State unconfirmed",
            tooltip: "Security status: the previous operation confirmation timed out and the state is unconfirmed (click to try turning it off to recover)",
        }
    } else if input.privacy_enabled || input.lock_on_disconnect || input.remote_input_locked {
        SecurityStatusSummary {
            level: SecurityStatusLevel::Protected,
            icon: IconName::ShieldCheck,
            badge_label: "Protected",
            tooltip: "Security status: protected (click to manage)",
        }
    } else if input.privacy_supported {
        SecurityStatusSummary {
            level: SecurityStatusLevel::Attention,
            icon: IconName::ShieldAlert,
            badge_label: "Protection recommended",
            tooltip: "Security status: privacy mode or auto lock is off (click to set up)",
        }
    } else {
        SecurityStatusSummary {
            level: SecurityStatusLevel::Standard,
            icon: IconName::ShieldKeyhole,
            badge_label: "Encrypted connection",
            tooltip: "Security status: end-to-end encrypted (click to manage)",
        }
    }
}

pub const fn resolve_security_status_from_tracker(
    tracker: &SystemControlAckTracker,
    lock_on_disconnect: bool,
    privacy_supported: bool,
) -> SecurityStatusSummary {
    resolve_security_status_detailed(SecurityStatusInput {
        privacy_enabled: tracker.privacy_screen_enabled,
        lock_on_disconnect,
        remote_input_locked: tracker.remote_input_locked,
        privacy_supported,
        privacy_reconcile_required: tracker.privacy_reconcile_required(),
        privacy_recovery_pending: tracker.privacy_recovery_pending,
        input_lock_reconcile_required: tracker.input_lock_reconcile_required(),
        input_lock_recovery_pending: tracker.input_lock_recovery_pending,
    })
}

pub const fn resolve_security_status(
    privacy_enabled: bool,
    lock_on_disconnect: bool,
    remote_input_locked: bool,
    privacy_supported: bool,
) -> SecurityStatusSummary {
    resolve_security_status_detailed(SecurityStatusInput {
        privacy_enabled,
        lock_on_disconnect,
        remote_input_locked,
        privacy_supported,
        privacy_reconcile_required: false,
        privacy_recovery_pending: false,
        input_lock_reconcile_required: false,
        input_lock_recovery_pending: false,
    })
}

pub const fn resolve_privacy_popover_click_target(
    requested_checked: bool,
    reconcile_required: bool,
    recovery_pending: bool,
) -> PrivacyScreenMode {
    if reconcile_required || recovery_pending {
        PrivacyScreenMode::Off
    } else if requested_checked {
        PrivacyScreenMode::BlackoutCurtain
    } else {
        PrivacyScreenMode::Off
    }
}

pub const fn next_input_lock_toggle_target(
    remote_input_locked: bool,
    reconcile_required: bool,
    recovery_pending: bool,
) -> bool {
    if reconcile_required || recovery_pending {
        false
    } else {
        !remote_input_locked
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrivacyPopoverSubtitleInput<'a> {
    pub privacy_supported: bool,
    pub privacy_pending: bool,
    pub reconcile_required: bool,
    pub recovery_pending: bool,
    pub privacy_mode: PrivacyScreenMode,
    pub remote_os: Option<DeviceOs>,
    pub vd_supported: bool,
    pub disabled_reason: Option<&'a str>,
}

pub fn format_privacy_popover_subtitle(input: PrivacyPopoverSubtitleInput<'_>) -> String {
    if !input.privacy_supported {
        return input
            .disabled_reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("The remote does not support the privacy black screen")
            .to_owned();
    }
    if input.privacy_pending {
        return "Waiting for the host to confirm…".to_owned();
    }
    if input.recovery_pending {
        return "Recovery not finished, click to turn off again".to_owned();
    }
    if input.reconcile_required {
        return "State unconfirmed, click to try turning off to recover".to_owned();
    }
    match (input.privacy_mode, input.remote_os) {
        (PrivacyScreenMode::BlackoutCurtain, _) => "Privacy black screen on".to_owned(),
        (PrivacyScreenMode::MonitorPowerOff, Some(DeviceOs::Windows)) if input.vd_supported => {
            "Physical screen off (real screen-off via virtual display)".to_owned()
        }
        (PrivacyScreenMode::MonitorPowerOff, Some(DeviceOs::Windows)) => {
            "Plain black curtain on (fallback without a virtual display driver)".to_owned()
        }
        (PrivacyScreenMode::MonitorPowerOff, Some(DeviceOs::MacOs)) => {
            "All-black Gamma real screen-off on".to_owned()
        }
        (PrivacyScreenMode::MonitorPowerOff, _) => "Physical screen off".to_owned(),
        (PrivacyScreenMode::Off, _) => "Off; onlookers can see the remote screen".to_owned(),
    }
}

pub fn format_input_lock_popover_subtitle(
    supported: bool,
    pending: bool,
    reconcile_required: bool,
    recovery_pending: bool,
    remote_input_locked: bool,
    disabled_reason: Option<&str>,
) -> String {
    if !supported {
        return disabled_reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("The remote does not support locking its local keyboard & mouse")
            .to_owned();
    }
    if pending {
        "Waiting for the host to confirm…".to_owned()
    } else if recovery_pending {
        "Recovery not finished, click to unlock again".to_owned()
    } else if reconcile_required {
        "State unconfirmed, click to try unlocking to recover".to_owned()
    } else if remote_input_locked {
        "The host's physical keyboard and mouse input is locked".to_owned()
    } else {
        "Not locked; the host can operate at the same time".to_owned()
    }
}

pub fn current_security_status(view: &RemoteSessionView) -> SecurityStatusSummary {
    let privacy_supported = view
        .feature_capability(SessionFeature::PrivacyScreen)
        .enabled;
    let control_ack = view.control_ack_snapshot();
    resolve_security_status_from_tracker(&control_ack, view.lock_on_disconnect, privacy_supported)
}

fn security_badge_colors(level: SecurityStatusLevel, theme: ThemeTokens) -> (Hsla, Hsla, Hsla) {
    let dark = theme.is_dark();
    match level {
        SecurityStatusLevel::Protected => (
            theme.success_text,
            theme.success.opacity(if dark { 0.16 } else { 0.10 }),
            theme.success.opacity(if dark { 0.36 } else { 0.26 }),
        ),
        SecurityStatusLevel::Attention => (
            theme.warning_text,
            theme.warning.opacity(if dark { 0.16 } else { 0.10 }),
            theme.warning.opacity(if dark { 0.36 } else { 0.26 }),
        ),
        SecurityStatusLevel::Standard => (
            theme.muted,
            theme.surface,
            if dark {
                theme.border_strong
            } else {
                theme.border
            },
        ),
    }
}

fn render_security_shield_emblem(
    status: SecurityStatusSummary,
    theme: ThemeTokens,
    box_size: f32,
    icon_size: f32,
) -> AnyElement {
    let (fg, bg, border) = security_badge_colors(status.level, theme);
    div()
        .w(px(box_size))
        .h(px(box_size))
        .rounded(px(7.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .text_color(fg)
        .child(Icon::new(status.icon).size(px(icon_size)))
        .into_any_element()
}

pub fn render_security_status_trigger(
    view: &RemoteSessionView,
    open: bool,
    compact_bar: bool,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let disabled = !can_open_session_topbar_popovers(view.snapshot.phase);
    let status = current_security_status(view);
    let (fg, rest_bg, rest_border) = security_badge_colors(status.level, theme);
    let hover_bg = match status.level {
        SecurityStatusLevel::Protected => {
            theme
                .success
                .opacity(if theme.is_dark() { 0.24 } else { 0.16 })
        }
        SecurityStatusLevel::Attention => {
            theme
                .warning
                .opacity(if theme.is_dark() { 0.24 } else { 0.16 })
        }
        SecurityStatusLevel::Standard => theme.hover,
    };
    let hover_fg = match status.level {
        SecurityStatusLevel::Standard => theme.foreground,
        _ => fg,
    };
    let active_bg = if open { theme.selected } else { rest_bg };
    let active_border = if open {
        match status.level {
            SecurityStatusLevel::Standard => theme.accent,
            _ => fg.opacity(0.65),
        }
    } else {
        rest_border
    };

    div()
        .id("session-security-status-trigger")
        .titlebar_occlude()
        .w(px(if compact_bar { 26.0 } else { 28.0 }))
        .h(px(26.0))
        .flex_shrink_0()
        .rounded(theme.radius_ctrl)
        .border_1()
        .border_color(active_border)
        .bg(active_bg)
        .flex()
        .items_center()
        .justify_center()
        .text_color(fg)
        .when(!disabled, |btn| {
            btn.cursor_pointer().hover(move |style| {
                style
                    .bg(if open { theme.selected } else { hover_bg })
                    .border_color(if open {
                        active_border
                    } else {
                        fg.opacity(0.45)
                    })
                    .text_color(hover_fg)
            })
        })
        .when(disabled, |btn| btn.opacity(0.45).cursor_not_allowed())
        .when(!open, |btn| {
            let tip = if disabled {
                "The session has ended; reconnect to view the security status"
            } else {
                status.tooltip
            };
            btn.tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _, window, cx| {
            if !disabled {
                view.toggle_security_popover(window, cx);
            }
            cx.stop_propagation();
        }))
        .child(Icon::new(status.icon).size(px(14.5)))
        .into_any_element()
}

pub fn render_security_popover(
    view: &RemoteSessionView,
    theme: ThemeTokens,
    window: &Window,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let status = current_security_status(view);
    let (status_color, pill_bg, pill_border) = security_badge_colors(status.level, theme);
    let control_ack = view.control_ack_snapshot();
    let privacy_enabled = control_ack.privacy_screen_enabled;
    let privacy_mode = control_ack.privacy_mode;
    let privacy_pending = control_ack.pending_privacy_screen.is_some();
    let privacy_reconcile = control_ack.privacy_reconcile_required();
    let privacy_recovery_pending = control_ack.privacy_recovery_pending;
    let host_muted = control_ack.host_muted;
    let mute_pending = control_ack.pending_host_mute.is_some();
    let remote_input_locked = control_ack.remote_input_locked;
    let lock_input_pending = control_ack.pending_remote_input_lock.is_some();
    let input_lock_reconcile = control_ack.input_lock_reconcile_required();
    let input_lock_recovery_pending = control_ack.input_lock_recovery_pending;
    let privacy_cap = view.feature_capability(SessionFeature::PrivacyScreen);
    let vd_cap = view.feature_capability(SessionFeature::VirtualDisplay);
    let mute_cap = view.feature_capability(SessionFeature::HostMute);
    let lock_input_cap = view.feature_capability(SessionFeature::LockRemoteInput);

    let privacy_reason = privacy_cap
        .disabled_reason
        .clone()
        .unwrap_or_else(|| "The remote does not support the privacy black screen".to_owned());
    let privacy_subtitle = format_privacy_popover_subtitle(PrivacyPopoverSubtitleInput {
        privacy_supported: privacy_cap.enabled,
        privacy_pending,
        reconcile_required: privacy_reconcile,
        recovery_pending: privacy_recovery_pending,
        privacy_mode,
        remote_os: view.snapshot.remote_os,
        vd_supported: vd_cap.enabled,
        disabled_reason: privacy_cap.disabled_reason.as_deref(),
    });

    let lock_input_reason = lock_input_cap.disabled_reason.clone().unwrap_or_else(|| {
        "The remote does not support locking its local keyboard & mouse".to_owned()
    });
    let lock_input_subtitle = format_input_lock_popover_subtitle(
        lock_input_cap.enabled,
        lock_input_pending,
        input_lock_reconcile,
        input_lock_recovery_pending,
        remote_input_locked,
        lock_input_cap.disabled_reason.as_deref(),
    );

    let mute_reason = mute_cap
        .disabled_reason
        .clone()
        .unwrap_or_else(|| "The remote does not support remote mute".to_owned());
    let mute_gate = evaluate_host_audio_switch_gates(
        view.is_streaming(),
        view.effective_access_mode() == AccessMode::FullControl,
        mute_cap.enabled,
        mute_pending,
        mute_pending,
    );
    let mute_subtitle = if mute_pending {
        "Waiting for the host to confirm…".to_owned()
    } else if !mute_cap.enabled {
        mute_reason.clone()
    } else if let Some(reason) = mute_gate.disabled_reason.clone() {
        reason
    } else if host_muted {
        "Remote speakers silenced (the controller can still hear)".to_owned()
    } else {
        "Silences the remote computer's own speakers without affecting audio on the controller"
            .to_owned()
    };

    let privacy_disabled = !privacy_cap.enabled || privacy_pending;
    let lock_input_disabled = !lock_input_cap.enabled || lock_input_pending;
    let mute_disabled = !mute_gate.mute_enabled;
    let priv_toast = if privacy_pending {
        "Waiting for the host to confirm the privacy switch…".to_owned()
    } else {
        privacy_reason
    };
    let lock_input_toast = if lock_input_pending {
        "Waiting for the host to confirm the keyboard & mouse lock state…".to_owned()
    } else {
        lock_input_reason
    };
    let mute_toast = if mute_pending {
        "Waiting for the host to confirm the mute switch…".to_owned()
    } else {
        mute_gate
            .disabled_reason
            .clone()
            .or_else(|| mute_cap.disabled_reason.clone())
            .unwrap_or_else(|| "The remote does not support remote mute".to_owned())
    };
    let max_body_height =
        (f32::from(crate::theme::ui_surface::content_size(window).height) - 48.0).max(80.0);

    let panel = popup_surface(theme, px(296.0))
        .id("session-security-popover-scroll")
        .p(px(12.0))
        .gap(px(4.0))
        .max_h(px(max_body_height))
        .overflow_y_scroll()
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .px(px(4.0))
                .pb(px(9.0))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(render_security_shield_emblem(status, theme, 24.0, 14.0))
                        .child(
                            div()
                                .text_size(theme.text_sm)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Security status"),
                        ),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .border_1()
                        .border_color(pill_border)
                        .bg(pill_bg)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(status_color)
                        .child(status.badge_label),
                ),
        )
        .child(popup_switch_row(
            PopupSwitchRowSpec {
                id: "sec-pop-privacy",
                label: SharedString::from("Privacy black screen"),
                subtitle: Some(SharedString::from(privacy_subtitle)),
                checked: privacy_enabled,
                disabled: privacy_disabled,
                border_bottom: true,
            },
            theme,
            cx.listener(|view, checked: &bool, _, cx| {
                let ack = view.control_ack_snapshot();
                let target = resolve_privacy_popover_click_target(
                    *checked,
                    ack.privacy_reconcile_required(),
                    ack.privacy_recovery_pending,
                );
                view.set_privacy_mode(target, cx);
            }),
            Some(Box::new(cx.listener(move |view, _, _, cx| {
                view.show_banner_with_tone(BannerTone::Info, priv_toast.clone(), cx);
            }))),
        ))
        .child(popup_switch_row(
            PopupSwitchRowSpec {
                id: "sec-pop-lock-input",
                label: SharedString::from("Lock keyboard & mouse"),
                subtitle: Some(SharedString::from(lock_input_subtitle)),
                checked: remote_input_locked,
                disabled: lock_input_disabled,
                border_bottom: true,
            },
            theme,
            cx.listener(|view, _, _, cx| {
                view.toggle_lock_remote_input(cx);
            }),
            Some(Box::new(cx.listener(move |view, _, _, cx| {
                view.show_banner_with_tone(BannerTone::Info, lock_input_toast.clone(), cx);
            }))),
        ))
        .child(popup_switch_row(
            PopupSwitchRowSpec {
                id: "sec-pop-mute",
                label: SharedString::from("Mute remote speakers"),
                subtitle: Some(SharedString::from(mute_subtitle)),
                checked: host_muted,
                disabled: mute_disabled,
                border_bottom: true,
            },
            theme,
            cx.listener(|view, _, _, cx| {
                view.toggle_host_muted(cx);
            }),
            Some(Box::new(cx.listener(move |view, _, _, cx| {
                view.show_banner_with_tone(BannerTone::Info, mute_toast.clone(), cx);
            }))),
        ))
        .child(popup_switch_row(
            PopupSwitchRowSpec {
                id: "sec-pop-autolock",
                label: SharedString::from("Lock screen after disconnect"),
                subtitle: Some(SharedString::from(if view.lock_on_disconnect {
                    "Locks the remote desktop automatically when remote control ends"
                } else {
                    "Off"
                })),
                checked: view.lock_on_disconnect,
                disabled: false,
                border_bottom: false,
            },
            theme,
            cx.listener(|view, checked: &bool, _, cx| {
                view.set_lock_on_disconnect(*checked, cx);
            }),
            None,
        ))
        .child(
            div()
                .flex_shrink_0()
                .mt(px(2.0))
                .pt(px(8.0))
                .px(px(6.0))
                .border_t_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.0))
                .text_color(theme.subtle)
                .child(Icon::new(IconName::Lock).size(px(11.0)))
                .child("Protected by a TLS 1.3 end-to-end encrypted channel"),
        );

    div()
        .id("session-security-popover")
        .occlude()
        .pt(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(panel)
        .into_any_element()
}
