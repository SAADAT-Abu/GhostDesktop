//! @author kongweiguang

use ghostdesk_application::{
    is_graphics_capture_unsupported_reason, is_windows_access_denied_reason,
    strip_redundant_media_error_prefix,
};
use gpui_kit::{
    AnyElement, Context, FontWeight,
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

use crate::{session::RemoteSessionView, theme::ThemeTokens};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailedCardPresentation {
    pub summary: String,
    pub guidance: Option<&'static str>,
    pub technical_detail: Option<String>,
}

pub fn classify_failed_card_guidance(reason: &str) -> Option<&'static str> {
    let lower = reason.to_ascii_lowercase();
    if is_windows_access_denied_reason(reason) || lower.contains("lock screen") {
        return Some(
            "Suggestion: enable the “Background system service” in “Settings → General” on the host to control the lock screen and secure desktop directly, or unlock the remote first and retry.",
        );
    }
    if is_graphics_capture_unsupported_reason(reason) {
        return Some(
            "Suggestion: update both sides to the latest version (automatic capture downgrade is supported), or check the host graphics driver and avoid running inside a restricted nested remote desktop (RDP).",
        );
    }
    if lower.contains("no active desktop detected")
        || lower.contains("no active dxgi display output")
        || lower.contains("no usable display output")
    {
        return Some(
            "Suggestion: wake the remote display, or enable a virtual display on the host and retry the connection.",
        );
    }
    if lower.contains("uipi")
        || lower.contains("sendinput")
        || lower.contains("elevated window")
        || lower.contains("administrator")
    {
        return Some(
            "Suggestion: the remote foreground is an elevated administrator process (UIPI isolation). Enable the “Background system service” on the host or switch focus back to a normal window and retry.",
        );
    }
    if reason.contains("TrustedPeerKey") || lower.contains("trusted device passwordless access") {
        return Some(
            "Suggestion: the peer has not added this computer as a trusted device, or both sides are not signed in to the same account. Exit to the console, enter the temporary PIN or unattended password, and reconnect.",
        );
    }
    if lower.contains("not enabled the selected authentication method") {
        return Some(
            "Suggestion: confirm whether the peer enabled the temporary PIN or the unattended password, choose the matching verification method, and reconnect.",
        );
    }
    if reason.contains("PIN") || lower.contains("authentication") || lower.contains("password") {
        return Some(
            "Tip: to use a different temporary PIN or unattended password, click Exit and start the connection again from the console.",
        );
    }
    None
}

fn contains_raw_technical_detail(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    lower.contains("d3d11createdevice")
        || lower.contains("duplicateoutput")
        || lower.contains("acquirenextframe")
        || lower.contains("createdxgifactory")
        || lower.contains("feature level")
        || lower.contains("not supported")
        || lower.contains("access is denied")
        || lower.contains("e_accessdenied")
        || lower.contains("dxgi_error_")
        || lower.contains("hresult")
}

fn localize_auth_method_enum_names(text: &str) -> String {
    text.replace("TrustedPeerKey", "Trusted device passwordless access")
        .replace("TemporaryPin", "Temporary PIN")
        .replace("UnattendedPassword", "Unattended password")
}

pub fn build_failed_card_presentation(reason: &str) -> FailedCardPresentation {
    let trimmed = reason.trim();
    let clean = strip_redundant_media_error_prefix(trimmed);
    let guidance = classify_failed_card_guidance(trimmed);

    if is_graphics_capture_unsupported_reason(trimmed) {
        let summary =
            "The host graphics environment does not support hardware desktop capture (0x887A0004)."
                .to_owned();
        let technical_detail = contains_raw_technical_detail(clean).then(|| clean.to_owned());
        return FailedCardPresentation {
            summary,
            guidance,
            technical_detail,
        };
    }

    if is_windows_access_denied_reason(trimmed) {
        let summary =
            "The host screen capture was denied by the system (0x80070005); the remote may be on the lock screen or secure desktop.".to_owned();
        let technical_detail = contains_raw_technical_detail(clean).then(|| clean.to_owned());
        return FailedCardPresentation {
            summary,
            guidance,
            technical_detail,
        };
    }

    let localized_clean = localize_auth_method_enum_names(clean);
    let summary = if localized_clean.is_empty() {
        "The remote refused access or the connection was interrupted. Please retry later."
            .to_owned()
    } else {
        localized_clean
    };
    FailedCardPresentation {
        summary,
        guidance,
        technical_detail: None,
    }
}

pub fn build_failed_card_copy_text(title: &str, device_name: &str, raw_reason: &str) -> String {
    let clean = strip_redundant_media_error_prefix(raw_reason);
    let detail = if clean.is_empty() {
        raw_reason.trim()
    } else {
        clean
    };
    format!("Status: {title}\nTarget host: {device_name}\nDetails: {detail}")
}

pub(super) fn render_failed_card(
    view: &RemoteSessionView,
    title: &'static str,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let raw_reason = view
        .snapshot
        .last_error
        .clone()
        .unwrap_or_else(|| "The remote refused access or authentication failed. Please check the PIN/password and retry".to_owned());
    let model = build_failed_card_presentation(&raw_reason);
    let copy_payload = build_failed_card_copy_text(title, &view.device_name, &raw_reason);
    let retrying = view.reconnect_in_flight;
    let badge_bg = theme
        .danger
        .opacity(if theme.is_dark() { 0.16 } else { 0.10 });

    div()
        .id("session-failed-overlay")
        .occlude()
        .absolute()
        .inset_0()
        .p(px(16.0))
        .bg(theme.scrim)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(408.0))
                .max_w_full()
                .max_h(px(340.0))
                .p(px(20.0))
                .rounded(theme.radius_panel)
                .border_1()
                .border_color(theme.popup_border)
                .bg(theme.popup_surface)
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(32.0))
                                .h(px(32.0))
                                .rounded(theme.radius_ctrl)
                                .bg(badge_bg)
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(IconName::CircleAlert)
                                        .size(px(16.0))
                                        .text_color(theme.danger),
                                ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(theme.text_heading)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_xs)
                                        .text_color(theme.muted)
                                        .truncate()
                                        .child(format!("Target host: {}", view.device_name)),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("session-failed-reason-scroll")
                        .max_h(px(172.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(theme.text_sm)
                                .text_color(theme.foreground)
                                .child(model.summary),
                        )
                        .when_some(model.guidance, |body, hint| {
                            body.child(
                                div()
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(theme.radius_ctrl)
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.surface_subtle)
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .child(hint),
                            )
                        })
                        .when_some(model.technical_detail, |body, detail| {
                            body.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .rounded(theme.radius_sm)
                                    .bg(theme.surface_subtle)
                                    .font_family(ThemeTokens::mono_font_family())
                                    .text_size(theme.text_xs)
                                    .text_color(theme.subtle)
                                    .child(detail),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            Button::new("session-failed-copy")
                                .ghost()
                                .small()
                                .icon(IconName::Copy)
                                .label("Copy details")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    match view.bridge.copy_to_clipboard(&copy_payload) {
                                        Ok(()) => view.show_banner_note(
                                            "Copied connection diagnostic details",
                                            cx,
                                        ),
                                        Err(err) => view.show_error_banner(err, cx),
                                    }
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    Button::new("session-failed-close")
                                        .small()
                                        .label("Exit")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.disconnect_session("Close failed session", cx);
                                        })),
                                )
                                .child(
                                    Button::new("session-failed-retry")
                                        .primary()
                                        .small()
                                        .disabled(retrying)
                                        .label(if retrying {
                                            "Reconnecting…"
                                        } else {
                                            "Retry connection"
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.trigger_reconnect_from_overlay(cx);
                                        })),
                                ),
                        ),
                ),
        )
        .into_any_element()
}
