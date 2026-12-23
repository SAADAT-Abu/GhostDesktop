//! @author kongweiguang

#[path = "settings_security_actions.rs"]
mod actions;

pub use actions::{should_apply_unattended_password_result, unattended_password_result_notice};
use gpui_kit::{
    AnyElement, Context, SharedString, Window,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        switch::Switch,
    },
    div,
    prelude::*,
    px,
};

use crate::{
    bridge::AssistAuthMode,
    console::{
        MainConsoleView, NoticeKind, PendingUnattendedPasswordOp,
        modals::ConsoleModal,
        settings_login_screen::render_login_screen_row,
        settings_tabs::{
            SettingStatusTone, choice_button_with_disabled, setting_row, setting_row_with_desc,
            setting_status_indicator,
        },
    },
    theme::{
        ThemeTokens,
        ui_surface::{panel_card, section_header},
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SecurityAuthSectionPresentation {
    pub mode_controls_disabled: bool,
    pub subtitle: &'static str,
    pub subtitle_is_warning: bool,
    pub show_password_section: bool,
    pub password_status_label: &'static str,
    pub password_status_is_warning: bool,
    pub show_clear_button: bool,
    pub show_inactive_password_manage_row: bool,
}

pub fn describe_security_auth_section(
    allow_incoming: bool,
    auth_mode: AssistAuthMode,
    unattended_configured: bool,
) -> SecurityAuthSectionPresentation {
    if !allow_incoming {
        return SecurityAuthSectionPresentation {
            mode_controls_disabled: true,
            subtitle: "Takes effect after enabling “Allow external device access”",
            subtitle_is_warning: false,
            show_password_section: false,
            password_status_label: if unattended_configured {
                "Unattended password set"
            } else {
                "No password set yet"
            },
            password_status_is_warning: false,
            show_clear_button: false,
            show_inactive_password_manage_row: unattended_configured,
        };
    }
    let show_password_section = matches!(
        auth_mode,
        AssistAuthMode::UnattendedOnly | AssistAuthMode::Both
    );
    let missing_required_pwd =
        auth_mode == AssistAuthMode::UnattendedOnly && !unattended_configured;
    let password_status_label = if unattended_configured {
        "Unattended password set"
    } else if missing_required_pwd {
        "No password set yet; external devices cannot verify connections now"
    } else {
        "No password set yet"
    };
    SecurityAuthSectionPresentation {
        mode_controls_disabled: false,
        subtitle: "Choose temporary PIN only, unattended password only, or allow both for verifying access",
        subtitle_is_warning: false,
        show_password_section,
        password_status_label,
        password_status_is_warning: missing_required_pwd,
        show_clear_button: show_password_section && unattended_configured,
        show_inactive_password_manage_row: !show_password_section && unattended_configured,
    }
}

pub const fn unattended_password_button_label(
    busy: bool,
    clearing: bool,
    configured: bool,
) -> &'static str {
    if busy && clearing {
        "Clearing…"
    } else if busy {
        "Saving…"
    } else if configured {
        "Update password"
    } else {
        "Save password"
    }
}

pub fn unattended_password_placeholder(configured: bool, min_chars: usize) -> String {
    if configured {
        format!("Enter a new password to update (at least {min_chars} characters)")
    } else {
        format!("Please enter an unattended password of at least {min_chars} characters")
    }
}

pub(crate) fn sync_unattended_password_placeholder(
    view: &MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    let expected = unattended_password_placeholder(
        view.unattended_password_configured,
        view.min_unattended_password_chars(),
    );
    if view
        .unattended_password_input
        .read(cx)
        .presentation()
        .placeholder()
        .as_ref()
        != expected.as_str()
    {
        view.unattended_password_input.update(cx, |state, cx| {
            state.set_placeholder(expected, window, cx);
        });
    }
}

fn render_auth_mode_row(
    view: &MainConsoleView,
    presentation: &SecurityAuthSectionPresentation,
    auth_mode: AssistAuthMode,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    const AUTH_MODE_OPTIONS: [(&str, &str, AssistAuthMode); 3] = [
        (
            "settings-auth-pin",
            "Temporary PIN only",
            AssistAuthMode::PinOnly,
        ),
        (
            "settings-auth-unattended",
            "Unattended password only",
            AssistAuthMode::UnattendedOnly,
        ),
        ("settings-auth-both", "Both", AssistAuthMode::Both),
    ];
    let disabled =
        presentation.mode_controls_disabled || view.unattended_password_pending.is_some();
    let mut group = div().flex().flex_wrap().items_center().gap(px(6.0));
    for (id, label, target_mode) in AUTH_MODE_OPTIONS {
        group = group.child(choice_button_with_disabled(
            id,
            label,
            auth_mode == target_mode,
            disabled,
            theme,
            cx.listener(move |view, _, _, cx| {
                let _ = view.commit_ui_prefs_change(|p| p.assist_auth_mode = target_mode, cx);
            }),
        ));
    }
    let controls = group.into_any_element();
    let show_divider = !presentation.show_password_section;
    if !presentation.subtitle_is_warning {
        return setting_row(
            "External verification method",
            presentation.subtitle,
            show_divider,
            theme,
            controls,
        );
    }
    let warning_desc = div()
        .flex()
        .items_center()
        .gap(theme.metrics.gap_sm)
        .text_size(theme.text_xs)
        .text_color(theme.foreground)
        .child(
            div()
                .w(theme.metrics.gap_sm)
                .h(theme.metrics.gap_sm)
                .flex_shrink_0()
                .rounded_full()
                .bg(theme.warning),
        )
        .child(presentation.subtitle)
        .into_any_element();
    setting_row_with_desc(
        "External verification method",
        warning_desc,
        show_divider,
        theme,
        controls,
    )
}

fn render_clear_password_button(
    id: &'static str,
    auth_mode: AssistAuthMode,
    pending: Option<PendingUnattendedPasswordOp>,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let busy = pending.is_some();
    let clearing_busy = pending.is_some_and(|op| op.clearing);
    Button::new(id)
        .ghost()
        .small()
        .disabled(busy)
        .label(if clearing_busy {
            "Clearing…"
        } else {
            "Clear…"
        })
        .on_click(cx.listener(move |view, _, window, cx| {
            view.open_confirm_modal(
                ConsoleModal::ConfirmClearUnattendedPassword {
                    fallback_to_pin_only: auth_mode == AssistAuthMode::UnattendedOnly,
                },
                window,
                cx,
            );
        }))
        .into_any_element()
}

fn render_unattended_password_section(
    view: &MainConsoleView,
    auth_mode: AssistAuthMode,
    presentation: &SecurityAuthSectionPresentation,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let pending = view.unattended_password_pending;
    let busy = pending.is_some();
    let saving_busy = pending.is_some_and(|op| !op.clearing);
    let trimmed_len = view
        .unattended_password_input
        .read(cx)
        .value()
        .trim()
        .chars()
        .count();
    let min_chars = view.min_unattended_password_chars();
    let input_empty = trimmed_len == 0;
    let too_short = !input_empty && trimmed_len < min_chars;
    let status_tone = if view.unattended_password_configured {
        SettingStatusTone::Success
    } else if presentation.password_status_is_warning {
        SettingStatusTone::Warning
    } else {
        SettingStatusTone::Muted
    };
    let header_row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(setting_status_indicator(
            presentation.password_status_label,
            status_tone,
            theme,
        ))
        .when(presentation.show_clear_button, |row| {
            row.child(render_clear_password_button(
                "settings-clear-unattended-pwd",
                auth_mode,
                pending,
                cx,
            ))
        });
    let input_row = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div().flex_1().min_w_0().child(
                Input::new(&view.unattended_password_input)
                    .small()
                    .disabled(busy),
            ),
        )
        .child(
            Button::new("settings-save-unattended-pwd")
                .primary()
                .small()
                .disabled(busy || input_empty || too_short)
                .label(unattended_password_button_label(
                    saving_busy,
                    false,
                    view.unattended_password_configured,
                ))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.submit_unattended_password_from_input(window, cx);
                })),
        );

    div()
        .pb(px(12.0))
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .p(px(10.0))
                .rounded(theme.radius_ctrl)
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(header_row)
                .child(input_row)
                .when(too_short, |box_el| {
                    box_el.child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(format!(
                                "The password must be at least {min_chars} characters"
                            )),
                    )
                }),
        )
        .into_any_element()
}

fn render_inactive_password_manage_row(
    view: &MainConsoleView,
    auth_mode: AssistAuthMode,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    div()
        .pb(px(12.0))
        .border_b_1()
        .border_color(theme.border)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child("Unattended password · set (not enabled now)"),
        )
        .child(render_clear_password_button(
            "settings-clear-inactive-unattended-pwd",
            auth_mode,
            view.unattended_password_pending,
            cx,
        ))
        .into_any_element()
}

pub(super) fn render_security_tab(
    view: &MainConsoleView,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let settings = &view.settings_draft;
    let prefs = &view.ui_prefs;
    let auth_mode = prefs.assist_auth_mode;
    let presentation = describe_security_auth_section(
        settings.access_policy.allow_incoming,
        auth_mode,
        view.unattended_password_configured,
    );

    panel_card(theme)
        .child(section_header(
            theme,
            "Access permissions & security checks",
            Some(SharedString::from("Sensitive passwords are only saved in the system encrypted Vault")),
        ))
        .child(setting_row(
            "Allow same-account control of this device",
            "Trusted devices on the same account can connect to this computer directly, without a PIN or unattended password",
            true,
            theme,
            Switch::new("settings-allow-same-account")
                .checked(prefs.allow_same_account_control)
                .on_click(cx.listener(|view, checked: &bool, _, cx| {
                    let enabled = *checked;
                    let _ =
                        view.commit_ui_prefs_change(|p| p.allow_same_account_control = enabled, cx);
                }))
                .into_any_element(),
        ))
        .child(setting_row(
            "Allow external device access",
            "When off, only authorized trusted devices can connect to this computer (external temporary PINs and the unattended password are rejected)",
            true,
            theme,
            Switch::new("settings-allow-incoming-assist")
                .checked(settings.access_policy.allow_incoming)
                .on_click(cx.listener(|view, checked: &bool, window, cx| {
                    let enabled = *checked;
                    if !view.commit_settings_change(
                        |draft| draft.access_policy.allow_incoming = enabled,
                        window,
                        cx,
                    ) {
                        view.settings_draft.access_policy.allow_incoming =
                            view.bridge.settings().access_policy.allow_incoming;
                        if let Some(err) = view.last_settings_error().map(str::to_owned) {
                            view.show_notice(NoticeKind::Error, format!("Switch failed: {err}"), cx);
                        }
                    }
                }))
                .into_any_element(),
        ))
        .child(render_auth_mode_row(
            view,
            &presentation,
            auth_mode,
            theme,
            cx,
        ))
        .when(presentation.show_password_section, |card| {
            card.child(render_unattended_password_section(
                view,
                auth_mode,
                &presentation,
                theme,
                cx,
            ))
        })
        .when(presentation.show_inactive_password_manage_row, |card| {
            card.child(render_inactive_password_manage_row(
                view, auth_mode, theme, cx,
            ))
        })
        .when(view.login_screen_access.supported, |card| {
            card.child(render_login_screen_row(view, theme, cx))
        })
        .child(setting_row(
            "Allow file transfer during remote assistance",
            "When on, the remote assistant can transfer files with this computer over a low-priority secure channel",
            false,
            theme,
            Switch::new("settings-allow-assist-files")
                .checked(prefs.allow_assist_file_transfer)
                .on_click(cx.listener(|view, checked: &bool, _, cx| {
                    let enabled = *checked;
                    let _ =
                        view.commit_ui_prefs_change(|p| p.allow_assist_file_transfer = enabled, cx);
                }))
                .into_any_element(),
        ))
        .into_any_element()
}
