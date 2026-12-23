//! @author kongweiguang

use gpui_kit::{
    AnyElement, Context, Hsla,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
};

use crate::{
    bridge::HostServiceStatusSnapshot,
    console::{
        MainConsoleView,
        modals::ConsoleModal,
        settings_tabs::{
            SettingStatusTone, setting_row, setting_status_colors, setting_status_indicator,
        },
    },
    theme::ThemeTokens,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostServiceTone {
    Success,
    Warning,
    Muted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostServiceActionKind {
    Enable,
    Disable,
    RetryConnect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostServiceActionPresentation {
    pub kind: HostServiceActionKind,
    pub label: &'static str,
    pub busy_label: &'static str,
    pub primary: bool,
    pub disabled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostServiceRowPresentation {
    pub status_label: &'static str,
    pub tone: HostServiceTone,
    pub action: Option<HostServiceActionPresentation>,
    pub secondary_action: Option<HostServiceActionPresentation>,
}

const fn disable_secondary_action(
    busy: Option<HostServiceActionKind>,
) -> HostServiceActionPresentation {
    HostServiceActionPresentation {
        kind: HostServiceActionKind::Disable,
        label: "Disable…",
        busy_label: "Disabling…",
        primary: false,
        disabled: busy.is_some(),
    }
}

pub fn describe_host_service_setting(
    status: &HostServiceStatusSnapshot,
    busy: Option<HostServiceActionKind>,
) -> Option<HostServiceRowPresentation> {
    if !status.supported {
        return None;
    }
    if status.starting {
        return Some(HostServiceRowPresentation {
            status_label: "Starting…",
            tone: HostServiceTone::Muted,
            action: None,
            secondary_action: None,
        });
    }
    if status.stopping {
        return Some(HostServiceRowPresentation {
            status_label: "Disabling…",
            tone: HostServiceTone::Muted,
            action: None,
            secondary_action: None,
        });
    }
    if status.running {
        if !status.delegated_active {
            return Some(HostServiceRowPresentation {
                status_label: "Restart required",
                tone: HostServiceTone::Warning,
                action: Some(HostServiceActionPresentation {
                    kind: HostServiceActionKind::Enable,
                    label: "Restart to apply",
                    busy_label: "Restarting…",
                    primary: true,
                    disabled: busy.is_some(),
                }),
                secondary_action: Some(disable_secondary_action(busy)),
            });
        }
        if !status.ipc_online {
            let (status_label, tone) = if status.ipc_connection_failed {
                ("Connection error", HostServiceTone::Warning)
            } else {
                ("Connecting…", HostServiceTone::Muted)
            };
            return Some(HostServiceRowPresentation {
                status_label,
                tone,
                action: Some(HostServiceActionPresentation {
                    kind: HostServiceActionKind::RetryConnect,
                    label: "Retry connection",
                    busy_label: "Retrying…",
                    primary: false,
                    disabled: busy.is_some(),
                }),
                secondary_action: status
                    .ipc_connection_failed
                    .then_some(disable_secondary_action(busy)),
            });
        }
        return Some(HostServiceRowPresentation {
            status_label: "Running",
            tone: HostServiceTone::Success,
            action: None,
            secondary_action: Some(disable_secondary_action(busy)),
        });
    }
    if status.installed {
        return Some(HostServiceRowPresentation {
            status_label: "Stopped",
            tone: HostServiceTone::Warning,
            action: Some(HostServiceActionPresentation {
                kind: HostServiceActionKind::Enable,
                label: "Start service",
                busy_label: "Starting…",
                primary: true,
                disabled: busy.is_some(),
            }),
            secondary_action: status
                .delegated_active
                .then_some(disable_secondary_action(busy)),
        });
    }
    if status.delegated_active {
        return Some(HostServiceRowPresentation {
            status_label: "Uninstalled (restart required)",
            tone: HostServiceTone::Warning,
            action: Some(HostServiceActionPresentation {
                kind: HostServiceActionKind::Disable,
                label: "Switch back to normal mode",
                busy_label: "Switching…",
                primary: true,
                disabled: busy.is_some(),
            }),
            secondary_action: None,
        });
    }
    Some(HostServiceRowPresentation {
        status_label: "Not installed",
        tone: HostServiceTone::Muted,
        action: Some(HostServiceActionPresentation {
            kind: HostServiceActionKind::Enable,
            label: "Enable system service",
            busy_label: "Enabling…",
            primary: true,
            disabled: busy.is_some(),
        }),
        secondary_action: None,
    })
}

const fn to_setting_status_tone(tone: HostServiceTone) -> SettingStatusTone {
    match tone {
        HostServiceTone::Success => SettingStatusTone::Success,
        HostServiceTone::Warning => SettingStatusTone::Warning,
        HostServiceTone::Muted => SettingStatusTone::Muted,
    }
}

pub const fn host_service_status_colors(tone: HostServiceTone, theme: ThemeTokens) -> (Hsla, Hsla) {
    setting_status_colors(to_setting_status_tone(tone), theme)
}

fn render_host_service_action_button(
    action: HostServiceActionPresentation,
    busy_kind: Option<HostServiceActionKind>,
    use_ghost: bool,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let busy = busy_kind == Some(action.kind);
    let label = if busy {
        action.busy_label
    } else {
        action.label
    };
    let button_id = match action.kind {
        HostServiceActionKind::Enable => "settings-host-service-enable",
        HostServiceActionKind::Disable => "settings-host-service-disable",
        HostServiceActionKind::RetryConnect => "settings-host-service-retry-connect",
    };
    let mut button = Button::new(button_id)
        .small()
        .disabled(action.disabled)
        .label(label);
    if action.primary {
        button = button.primary();
    } else if use_ghost {
        button = button.ghost();
    }
    match action.kind {
        HostServiceActionKind::Enable => button
            .on_click(cx.listener(|view, _, window, cx| {
                view.enable_host_service_async(window, cx);
            }))
            .into_any_element(),
        HostServiceActionKind::Disable => button
            .on_click(cx.listener(|view, _, window, cx| {
                if view.host_service_status.installed {
                    view.open_confirm_modal(ConsoleModal::ConfirmDisableHostService, window, cx);
                } else {
                    view.disable_host_service_async(window, cx);
                }
            }))
            .into_any_element(),
        HostServiceActionKind::RetryConnect => button
            .on_click(cx.listener(|view, _, _, cx| {
                view.retry_host_service_connection_async(cx);
            }))
            .into_any_element(),
    }
}

pub(crate) fn render_host_service_row(
    view: &MainConsoleView,
    show_divider: bool,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> Option<AnyElement> {
    let presentation =
        describe_host_service_setting(&view.host_service_status, view.host_service_busy)?;
    let mut controls =
        div()
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .child(setting_status_indicator(
                presentation.status_label,
                to_setting_status_tone(presentation.tone),
                theme,
            ));
    let has_secondary = presentation.secondary_action.is_some();
    if let Some(action) = presentation.action {
        controls = controls.child(render_host_service_action_button(
            action,
            view.host_service_busy,
            !has_secondary,
            cx,
        ));
    }
    if let Some(secondary) = presentation.secondary_action {
        controls = controls.child(render_host_service_action_button(
            secondary,
            view.host_service_busy,
            true,
            cx,
        ));
    }
    Some(setting_row(
        "Background system service",
        "Supports waking from screen-off, remote unlock at the lock screen and operating UAC administrator windows",
        show_divider,
        theme,
        controls.into_any_element(),
    ))
}
