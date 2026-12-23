//! @author kongweiguang

use ghostdesk_application::RemotePowerAction;
use gpui_kit::{
    AnyElement, Context, FontWeight,
    assets::IconName,
    component::{
        Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

use crate::{session::RemoteSessionView, theme::ThemeTokens};

pub fn render_power_confirm_overlay(
    view: &RemoteSessionView,
    action: RemotePowerAction,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let device_name = view.device_name.clone();
    let (title, body, confirm_label, sent_msg) = match action {
        RemotePowerAction::Restart => (
            "Confirm restarting the remote device",
            format!(
                "A system restart command will be sent to “{device_name}”. Unsaved work on the remote may be lost and this remote control session will disconnect temporarily."
            ),
            "Confirm restart",
            "Restart command sent to the remote, waiting for the host to confirm…",
        ),
        RemotePowerAction::Shutdown => (
            "Confirm shutting down the remote device",
            format!(
                "A shutdown command will be sent to “{device_name}”. After shutdown it must be powered on physically or through Wake on LAN (WoL) to reconnect."
            ),
            "Confirm shutdown",
            "Shutdown command sent to the remote, waiting for the host to confirm…",
        ),
        RemotePowerAction::LockScreen => (
            "Confirm locking the remote screen",
            format!("The operating system desktop of “{device_name}” will be locked."),
            "Confirm lock",
            "Lock command sent to the remote, waiting for the host to confirm…",
        ),
        RemotePowerAction::SignOut => (
            "Confirm signing out the remote session",
            format!(
                "The current operating system login session of “{device_name}” will be signed out. Unsaved app data may be lost."
            ),
            "Confirm sign out",
            "Sign out command sent to the remote, waiting for the host to confirm…",
        ),
        RemotePowerAction::SendCtrlAltDel => (
            "Confirm sending Ctrl+Alt+Del",
            format!("The secure key combination Ctrl+Alt+Del will be sent to “{device_name}”."),
            "Confirm send",
            "Sent the Ctrl+Alt+Del secure key combination, waiting for the host to confirm…",
        ),
    };

    div()
        .id("session-power-confirm-backdrop")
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
                .id("session-power-confirm-card")
                .occlude()
                .w(px(388.0))
                .max_w_full()
                .max_h_full()
                .overflow_y_scroll()
                .p(px(18.0))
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
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .min_w_0()
                                .child(
                                    Icon::new(IconName::TriangleAlert)
                                        .small()
                                        .text_color(theme.danger),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_heading)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(title),
                                ),
                        )
                        .child(
                            Button::new("session-power-close-btn")
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .tooltip("Close (Esc)")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.pending_power_confirm = None;
                                    view.restore_canvas_capture_state(window, cx);
                                    cx.stop_propagation();
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .text_color(theme.muted)
                        .child(body),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            Button::new("session-power-cancel")
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.pending_power_confirm = None;
                                    view.restore_canvas_capture_state(window, cx);
                                })),
                        )
                        .child(
                            Button::new("session-power-confirm")
                                .danger()
                                .small()
                                .label(confirm_label)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.execute_confirmed_power_action(
                                        action, sent_msg, window, cx,
                                    );
                                })),
                        ),
                ),
        )
        .into_any_element()
}
