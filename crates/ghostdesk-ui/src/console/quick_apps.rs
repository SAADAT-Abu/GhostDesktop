//! Device app tabs and launch entries; persistence and network work stay off the render thread.
//! @author kongweiguang

use ghostdesk_domain::{Device, DeviceId, DeviceStatus, QuickAppLaunchMode, QuickLaunchApp};
use gpui_kit::{
    AnyElement, Context, FontWeight, Role, SharedString, Window,
    assets::IconName,
    component::{Icon, Sizable as _, button::Button},
    div,
    prelude::*,
    px,
};

use super::{MainConsoleView, NoticeKind, modals::ConsoleModal, quick_apps_state::Picker};
use crate::theme::ThemeTokens;

pub(super) fn mode_label(mode: QuickAppLaunchMode) -> &'static str {
    match mode {
        QuickAppLaunchMode::DesktopQuick => "Quick launch",
        QuickAppLaunchMode::StandaloneApp => "Open separately",
    }
}

impl MainConsoleView {
    pub(super) fn apps_online(&self, id: DeviceId) -> bool {
        self.devices
            .iter()
            .any(|device| device.id == id && device.status == DeviceStatus::Online)
            || self.bridge.active_session_count(&id) > 0
    }

    fn change_tab(&mut self, device: DeviceId, mode: QuickAppLaunchMode, cx: &mut Context<Self>) {
        if self.tab_pending.is_some() {
            return;
        }
        self.tab_pending = Some((device, mode));
        let bridge = self.bridge.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { bridge.set_device_last_app_tab(device, mode) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.tab_pending = None;
                match result {
                    Ok(()) => view.refresh_snapshots(cx),
                    Err(error) => view.show_notice(NoticeKind::Error, error, cx),
                }
            });
        })
        .detach();
    }

    fn launch_app(&mut self, id: DeviceId, app: QuickLaunchApp, cx: &mut Context<Self>) {
        if !self.apps_online(id) {
            self.show_notice(
                NoticeKind::Info,
                "Device offline; unable to launch the remote app",
                cx,
            );
            return;
        }
        if app.launch_mode == QuickAppLaunchMode::StandaloneApp {
            if let Err(error) = self.bridge.launch_standalone_app(id, app) {
                self.show_notice(NoticeKind::Error, error, cx);
            }
            return;
        }
        let name = app.name.clone();
        match self.bridge.launch_quick_app(id, app) {
            Ok(()) => {
                self.refresh_snapshots(cx);
                self.show_notice(
                    NoticeKind::Info,
                    format!("Launching “{name}” on the remote"),
                    cx,
                );
            }
            Err(error) => self.show_notice(NoticeKind::Error, error, cx),
        }
    }

    fn open_apps(
        &mut self,
        id: DeviceId,
        manage: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(device) = self.devices.iter().find(|device| device.id == id) else {
            return;
        };
        self.device_menu_open = false;
        self.more_actions_open = false;
        self.pending_root_focus = false;
        self.app_return_focus = window.focused(cx);
        self.picker = Picker::new(device);
        self.app_generation += 1;
        if manage {
            self.active_modal = Some(ConsoleModal::QuickAppManager { device_id: id });
            window.focus(&self.app_modal_focus, cx);
        } else {
            self.active_modal = Some(ConsoleModal::QuickAppPicker { device_id: id });
            for input in [
                &self.quick_app_search,
                &self.quick_app_name_input,
                &self.quick_app_path_input,
            ] {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            self.set_manual(false, window, cx);
            self.refresh_catalog(id, cx);
        }
        cx.notify();
    }
}

fn tabs(
    view: &MainConsoleView,
    device: &Device,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let inset = px(3.0);
    let mut strip = div()
        .flex()
        .p(inset)
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface_subtle)
        .rounded(theme.radius_ctrl + inset);
    let id = device.id;
    for mode in [
        QuickAppLaunchMode::DesktopQuick,
        QuickAppLaunchMode::StandaloneApp,
    ] {
        let selected = device.last_app_tab == mode;
        strip = strip.child(
            div()
                .id(mode.as_str())
                .role(Role::Tab)
                .aria_selected(selected)
                .tab_index(0)
                .focus_visible(move |style| style.bg(theme.accent_soft).text_color(theme.accent))
                .aria_label(mode_label(mode))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.radius_ctrl)
                .px(px(12.0))
                .h(theme.metrics.control_height_sm)
                .text_size(theme.text_sm)
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .when(selected, |tab| {
                    tab.bg(theme.surface)
                        .border_1()
                        .border_color(theme.border_strong)
                        .shadow_xs()
                        .text_color(theme.foreground)
                })
                .when(!selected, |tab| {
                    tab.text_color(theme.muted)
                        .cursor_pointer()
                        .hover(move |style| style.bg(theme.hover).text_color(theme.foreground))
                        .on_click(cx.listener(move |view, _, _, cx| view.change_tab(id, mode, cx)))
                })
                .when(view.tab_pending == Some((id, mode)), |tab| {
                    tab.text_color(theme.accent)
                })
                .child(mode_label(mode)),
        );
    }
    strip.into_any_element()
}

pub fn render_quick_apps_section(
    view: &MainConsoleView,
    device: &Device,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let id = device.id;
    let online = view.apps_online(id);
    let tile = || {
        div()
            .w(px(176.0))
            .h(px(44.0))
            .px(theme.metrics.gap)
            .rounded(theme.radius_ctrl)
            .border_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .text_size(theme.text_sm)
    };
    let mut tiles = div().flex().flex_wrap().gap(theme.metrics.gap);
    for app in device.quick_apps_for_mode(device.last_app_tab) {
        let item = app.clone();
        tiles = tiles.child(
            tile()
                .id(SharedString::from(format!("quick-app-{}", app.id)))
                .role(Role::Button)
                .aria_label(app.name.clone())
                .when(online, |tile| {
                    tile.tab_index(0)
                        .focus_visible(move |style| style.border_color(theme.accent))
                })
                .bg(theme.surface_subtle)
                .when(online, |tile| {
                    tile.cursor_pointer()
                        .hover(move |style| style.bg(theme.hover).border_color(theme.border_strong))
                })
                .when(!online, |tile| tile.opacity(0.5).cursor_not_allowed())
                .on_click(cx.listener(move |view, _, _, cx| view.launch_app(id, item.clone(), cx)))
                .child(view.app_icons.slot(
                    id,
                    &app.executable_path,
                    &app.name,
                    app.icon_key.as_deref(),
                    px(24.0),
                    theme,
                ))
                .child(div().flex_1().min_w_0().truncate().child(app.name.clone())),
        );
    }
    tiles = tiles.child(
        tile()
            .id("quick-app-add-tile")
            .role(Role::Button)
            .tab_index(0)
            .focus_visible(move |style| style.border_color(theme.accent))
            .aria_label("Add app")
            .text_color(theme.muted)
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover).border_color(theme.accent))
            .child(Icon::new(IconName::Plus).size(theme.metrics.icon_size))
            .child("Add app")
            .on_click(
                cx.listener(move |view, _, window, cx| view.open_apps(id, false, window, cx)),
            ),
    );
    div()
        .tab_group()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme.metrics.gap)
                .child(tabs(view, device, theme, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .when(!online, |label| {
                            label.child("Device offline; unable to launch")
                        }),
                )
                .child(
                    Button::new("quick-apps-manage-btn")
                        .outline()
                        .small()
                        .label("Manage apps…")
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_apps(id, true, window, cx)
                        })),
                ),
        )
        .child(tiles)
        .into_any_element()
}
