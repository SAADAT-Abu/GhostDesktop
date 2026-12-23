//! @author kongweiguang

use ghostdesk_application::RemotePowerAction;
use ghostdesk_domain::{DeviceId, DeviceStatus};
use gpui_kit::{
    AnyElement, Context, MouseButton, SharedString, assets::IconName, div, prelude::*, px,
};

use crate::{
    console::{
        MainConsoleView, NoticeKind, device_hero::render_hero_card, modals::ConsoleModal,
        quick_apps::render_quick_apps_section,
    },
    theme::{
        ThemeTokens,
        ui_popup::{menu_item_row, popup_divider, popup_surface},
        ui_surface::empty_state,
    },
};

pub fn render_device_detail(
    view: &mut MainConsoleView,
    device_id: DeviceId,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    if let Some(device) = view.devices.iter().find(|item| item.id == device_id) {
        let paths = device
            .quick_apps_for_mode(device.last_app_tab)
            .map(|app| app.executable_path.clone())
            .collect();
        view.request_icons(device_id, paths, cx);
    }
    let Some(device) = view.devices.iter().find(|item| item.id == device_id) else {
        return div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .px(theme.metrics.main_padding_x)
            .py(theme.metrics.main_padding_y)
            .bg(theme.background)
            .child(empty_state(
                theme,
                IconName::Monitor,
                "No device selected",
                Some(SharedString::from(
                    "Select a paired device on the left, or go to “Quick connect” to connect directly with a P2P ticket",
                )),
            ))
            .into_any_element();
    };

    let online = device.status == DeviceStatus::Online;
    let active_sessions = view.bridge.active_session_count(&device.id);
    let default_profile = device.default_profile.clone();
    let any_popover_open = view.device_menu_open || view.more_actions_open;

    div()
        .id("console-pane-device-detail-host")
        .relative()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(theme.background)
        .child(
            div()
                .id("console-pane-device-detail")
                .size_full()
                .overflow_y_scroll()
                .px(theme.metrics.main_padding_x)
                .py(theme.metrics.main_padding_y)
                .flex()
                .flex_col()
                .gap(px(22.0))
                .child(render_hero_card(
                    view,
                    device,
                    online,
                    active_sessions,
                    default_profile,
                    theme,
                    cx,
                ))
                .child(render_quick_apps_section(view, device, theme, cx)),
        )
        .when(any_popover_open, |host| {
            host.child(
                div()
                    .id("device-detail-popover-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.device_menu_open = false;
                        view.more_actions_open = false;
                        cx.stop_propagation();
                        cx.notify();
                    })),
            )
        })
        .into_any_element()
}

pub(crate) fn render_device_context_menu(
    device_id: DeviceId,
    device_name: String,
    active_sessions: usize,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let delete_disabled = active_sessions > 0;
    let rename_name = device_name.clone();

    div()
        .id("device-context-menu-popover")
        .occlude()
        .pt(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(
            popup_surface(theme, px(176.0))
                .child(
                    menu_item_row(
                        "dev-menu-refresh",
                        theme,
                        IconName::RefreshCw,
                        "Refresh status",
                        None,
                        false,
                        false,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.device_menu_open = false;
                        view.refresh_snapshots(cx);
                        view.show_notice(NoticeKind::Info, "Device and LAN status refreshed", cx);
                    })),
                )
                .child(
                    menu_item_row(
                        "dev-menu-rename",
                        theme,
                        IconName::Pencil,
                        "Rename",
                        None,
                        false,
                        false,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.device_menu_open = false;
                        view.open_rename_modal(device_id, &rename_name, window, cx);
                    })),
                )
                .child(popup_divider(theme))
                .child(
                    menu_item_row(
                        "dev-menu-remove",
                        theme,
                        IconName::Trash,
                        if delete_disabled {
                            "Remove device (under remote control)"
                        } else {
                            "Remove device"
                        },
                        None,
                        false,
                        !delete_disabled,
                    )
                    .when(delete_disabled, |row| row.opacity(0.45))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.device_menu_open = false;
                        if delete_disabled {
                            view.show_notice(
                                NoticeKind::Info,
                                "This device is under remote control. Disconnect first, then remove it",
                                cx,
                            );
                        } else {
                            view.open_confirm_modal(
                                ConsoleModal::ConfirmDeleteDevice {
                                    device_id,
                                    device_name: device_name.clone(),
                                },
                                window,
                                cx,
                            );
                        }
                    })),
                ),
        )
        .into_any_element()
}

pub(crate) fn render_more_actions_popover(
    device_id: DeviceId,
    device_name: String,
    remote_reachable: bool,
    has_wol: bool,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let restart_name = device_name.clone();

    div()
        .id("hero-more-menu-popover")
        .occlude()
        .pt(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .child(
            popup_surface(theme, px(200.0))
                .child(
                    menu_item_row(
                        "hero-more-wol",
                        theme,
                        IconName::Wifi,
                        "Wake on LAN (WoL)",
                        None,
                        false,
                        false,
                    )
                    .when(!has_wol, |row| row.opacity(0.45))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.more_actions_open = false;
                        if !has_wol {
                            view.show_notice(
                                NoticeKind::Info,
                                "This device has no Wake-on-LAN MAC address configured",
                                cx,
                            );
                            return;
                        }
                        match view.bridge.wake_device(device_id) {
                            Ok(()) => view.show_notice(
                                NoticeKind::Success,
                                "LAN wake magic packet sent",
                                cx,
                            ),
                            Err(err) => view.show_notice(NoticeKind::Error, err, cx),
                        }
                    })),
                )
                .child(popup_divider(theme))
                .child(
                    menu_item_row(
                        "hero-more-restart",
                        theme,
                        IconName::RotateCw,
                        "Restart remote device…",
                        None,
                        false,
                        remote_reachable,
                    )
                    .when(!remote_reachable, |row| row.opacity(0.45))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.more_actions_open = false;
                        if !remote_reachable {
                            view.show_notice(
                                NoticeKind::Info,
                                "The device is offline; the remote restart command cannot be sent",
                                cx,
                            );
                            return;
                        }
                        view.open_confirm_modal(
                            ConsoleModal::ConfirmPowerAction {
                                device_id,
                                device_name: restart_name.clone(),
                                action: RemotePowerAction::Restart,
                            },
                            window,
                            cx,
                        );
                    })),
                )
                .child(
                    menu_item_row(
                        "hero-more-shutdown",
                        theme,
                        IconName::Power,
                        "Shut down remote device…",
                        None,
                        false,
                        remote_reachable,
                    )
                    .when(!remote_reachable, |row| row.opacity(0.45))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.more_actions_open = false;
                        if !remote_reachable {
                            view.show_notice(
                                NoticeKind::Info,
                                "The device is offline; the remote shutdown command cannot be sent",
                                cx,
                            );
                            return;
                        }
                        view.open_confirm_modal(
                            ConsoleModal::ConfirmPowerAction {
                                device_id,
                                device_name: device_name.clone(),
                                action: RemotePowerAction::Shutdown,
                            },
                            window,
                            cx,
                        );
                    })),
                ),
        )
        .into_any_element()
}
