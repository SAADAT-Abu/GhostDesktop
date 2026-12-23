//! @author kongweiguang

use gpui_kit::{
    Context, Focusable as _, IntoElement, KeyDownEvent, Render, Window, div, prelude::*, px,
};

use crate::{
    console::{
        ConsoleNav, MainConsoleView, NoticeKind, account_view, controlled_view, device_detail,
        file_drawer, modals, quick_assist, settings_drivers_actions, settings_view, sidebar,
        titlebar, update_panel,
    },
    theme::ThemeTokens,
};

impl Render for MainConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let should_clear_lan_credential = !matches!(
            &self.active_modal,
            Some(modals::ConsoleModal::ConnectLanPeer { .. })
        ) && (self.lan_connect_error.is_some()
            || !self
                .lan_connect_credential_input
                .read(cx)
                .value()
                .is_empty());
        if should_clear_lan_credential {
            self.clear_lan_connect_credential(window, cx);
        }
        if self.pending_root_focus {
            self.pending_root_focus = false;
            if matches!(
                self.active_modal,
                Some(modals::ConsoleModal::PortForward { .. })
            ) {
                let modal_focus = self.pf_rule_name_input.read(cx).focus_handle(cx);
                self.begin_modal_focus(&modal_focus, window, cx);
            } else {
                let target = self
                    .app_return_focus
                    .take()
                    .unwrap_or_else(|| self.focus_handle.clone());
                window.focus(&target, cx);
            }
        }
        if self.settings_ui_sync_dirty {
            self.settings_ui_sync_dirty = false;
            self.sync_settings_ui_with_window(window, cx);
        }
        if self.unattended_placeholder_dirty {
            self.unattended_placeholder_dirty = false;
            settings_view::security_tab::sync_unattended_password_placeholder(self, window, cx);
        }
        if self.driver_selects_dirty {
            self.driver_selects_dirty = false;
            settings_drivers_actions::sync_driver_select_states(self, window, cx);
        }
        if self.pending_driver_silent_refresh {
            self.pending_driver_silent_refresh = false;
            settings_drivers_actions::trigger_silent_refresh_peripheral_drivers(self, window, cx);
        }
        let theme = ThemeTokens::current(window, cx);
        let main_pane = match self.active_nav {
            ConsoleNav::Device(id) => device_detail::render_device_detail(self, id, theme, cx),
            ConsoleNav::BeingControlled => controlled_view::render(self, theme, cx),
            ConsoleNav::QuickAssist => quick_assist::render(self, theme, cx),
            ConsoleNav::Account => account_view::render(self, theme, cx),
            ConsoleNav::Settings => settings_view::render(self, theme, cx),
        };

        div()
            .id("ghostdesk-console-window")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.background)
            .text_color(theme.foreground)
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.app_keys(event, window, cx);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.to_ascii_lowercase();
                if matches!(key.as_str(), "escape" | "esc") {
                    if view.active_modal.is_some() {
                        return;
                    }
                    let mut handled = false;
                    if view.confirming_cancel_transfer.take().is_some() {
                        cx.notify();
                        handled = true;
                    } else if view.file_drawer_open {
                        view.close_file_drawer(cx);
                        handled = true;
                    } else if view.device_menu_open || view.more_actions_open {
                        view.device_menu_open = false;
                        view.more_actions_open = false;
                        cx.notify();
                        handled = true;
                    } else if view.update_panel.is_open() {
                        view.dismiss_update_panel(cx);
                        handled = true;
                    }
                    if handled {
                        window.focus(&view.focus_handle, cx);
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                }
            }))
            .child(titlebar::render(self, theme, window, cx))
            .child(crate::theme::ui_surface::neon_hairline(theme))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .child(sidebar::render(self, theme, cx))
                    .child(main_pane),
            )
            .when(self.file_drawer_open, |root| {
                root.child(file_drawer::render(self, theme, cx))
            })
            .when_some(update_panel::render(self, theme, cx), |root, panel| {
                root.child(panel)
            })
            .when_some(self.active_modal.clone(), |root, modal| {
                root.child(modals::render_console_modal(
                    self, &modal, theme, window, cx,
                ))
            })
            .when_some(self.notice.clone(), |root, notice| {
                let (icon, bg, fg, border) = match notice.kind {
                    NoticeKind::Success => (
                        gpui_kit::assets::IconName::CircleCheck,
                        theme.success_pill_bg,
                        theme.primary_foreground,
                        theme.success_pill_border,
                    ),
                    NoticeKind::Error => (
                        gpui_kit::assets::IconName::CircleAlert,
                        theme.danger,
                        theme.foreground_on(theme.danger),
                        theme.danger,
                    ),
                    NoticeKind::Info => (
                        gpui_kit::assets::IconName::Info,
                        theme.popup_surface,
                        theme.foreground,
                        theme.border_strong,
                    ),
                };
                let update_panel_visible = !self.file_drawer_open && self.update_panel.is_open();
                root.child(
                    div()
                        .absolute()
                        .bottom(px(20.0))
                        .left(if update_panel_visible {
                            px(16.0)
                        } else {
                            px(0.0)
                        })
                        .right(if update_panel_visible {
                            px(392.0)
                        } else {
                            px(0.0)
                        })
                        .flex()
                        .justify_center()
                        .child(crate::theme::ui_surface::toast_pill(
                            theme,
                            icon,
                            bg,
                            fg,
                            border,
                            notice.text,
                        )),
                )
            })
    }
}
