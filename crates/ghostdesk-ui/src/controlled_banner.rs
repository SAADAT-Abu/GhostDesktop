//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::ports::storage::ThemePreference;
use gpui_kit::{
    ClickEvent, Context, FontWeight, IntoElement, MouseButton, Render, Subscription, Window,
    assets::IconName,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

use crate::{
    bridge::{IncomingControllerSession, UiAppBridge},
    theme::{ActiveThemePreferences, ThemeTokens, apply_theme_preference},
    window_drag::{TitlebarInteractiveExt, WindowDragRegion},
};

pub fn format_duration_hms(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

pub trait HostBannerLocalActionGuard: Send + Sync {
    fn active_local_press_generation(&self) -> Option<u64>;

    fn take_action_authorization(&self, expected_generation: u64) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BannerActionKind {
    Details,
    Disconnect,
}

pub struct HostControlledBannerView {
    bridge: Arc<dyn UiAppBridge>,
    on_expand_console: Arc<dyn Fn() + Send + Sync>,
    local_action_guard: Option<Arc<dyn HostBannerLocalActionGuard>>,
    armed_action: Option<(BannerActionKind, u64)>,
    controllers: Vec<IncomingControllerSession>,
    theme_prefs: ActiveThemePreferences,
    _appearance_sub: Subscription,
}

impl HostControlledBannerView {
    pub fn new(
        bridge: Arc<dyn UiAppBridge>,
        on_expand_console: Arc<dyn Fn() + Send + Sync>,
        theme_prefs: ActiveThemePreferences,
        local_action_guard: Option<Arc<dyn HostBannerLocalActionGuard>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        apply_theme_preference(
            theme_prefs.preference,
            theme_prefs.reduce_motion,
            window.appearance(),
            cx,
        );
        let controllers = bridge.incoming_controllers();
        let appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            if view.theme_prefs.preference == ThemePreference::System {
                apply_theme_preference(
                    ThemePreference::System,
                    view.theme_prefs.reduce_motion,
                    window.appearance(),
                    cx,
                );
                cx.notify();
            }
        });
        Self {
            bridge,
            on_expand_console,
            local_action_guard,
            armed_action: None,
            controllers,
            theme_prefs,
            _appearance_sub: appearance_sub,
        }
    }

    fn arm_local_action(&mut self, kind: BannerActionKind) {
        self.armed_action = self.local_action_guard.as_ref().and_then(|guard| {
            guard
                .active_local_press_generation()
                .map(|generation| (kind, generation))
        });
    }

    fn local_action_permitted(
        &mut self,
        event: &ClickEvent,
        expected_kind: BannerActionKind,
    ) -> bool {
        let Some(guard) = self.local_action_guard.as_ref() else {
            self.armed_action = None;
            return true;
        };
        let armed = self.armed_action.take();
        if !matches!(event, ClickEvent::Mouse(_)) {
            return false;
        }
        let Some((armed_kind, generation)) = armed else {
            return false;
        };
        armed_kind == expected_kind && guard.take_action_authorization(generation)
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.controllers = self.bridge.incoming_controllers();
        cx.notify();
    }

    pub fn apply_theme(
        &mut self,
        preference: ThemePreference,
        reduce_motion: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_prefs = ActiveThemePreferences {
            preference,
            reduce_motion,
        };
        apply_theme_preference(preference, reduce_motion, window.appearance(), cx);
        cx.notify();
    }
}

impl Render for HostControlledBannerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let count = self.controllers.len();
        let longest_secs = self
            .controllers
            .iter()
            .map(|item| item.connected_secs)
            .max()
            .unwrap_or(0);
        let summary = match self.controllers.first() {
            Some(first) if count > 1 => {
                format!("{} and {} more", first.client_name, count - 1)
            }
            Some(first) => format!("Controlled by {}", first.client_name),
            None => "Remote control of this computer has ended".to_owned(),
        };
        let expand_cb = Arc::clone(&self.on_expand_console);

        WindowDragRegion::new("ghostdesk-host-controlled-banner")
            .allow_double_click(false)
            .size_full()
            .px(px(12.0))
            .bg(theme.popup_surface)
            .border_1()
            .border_color(theme.accent)
            .rounded(theme.radius_panel)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("host-controlled-banner-drag")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pr(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(8.0))
                            .h(px(8.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(theme.accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.text_xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(summary),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(ThemeTokens::mono_font_family())
                            .text_size(theme.text_xs)
                            .text_color(theme.accent)
                            .child(format_duration_hms(longest_secs)),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::new("host-banner-expand")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Maximize2)
                            .label("Details")
                            .titlebar_interactive()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _, _| {
                                    view.arm_local_action(BannerActionKind::Details)
                                }),
                            )
                            .on_click(cx.listener(move |view, event: &ClickEvent, _, _| {
                                if view.local_action_permitted(event, BannerActionKind::Details) {
                                    (expand_cb)();
                                }
                            })),
                    )
                    .child(
                        Button::new("host-banner-disconnect")
                            .danger()
                            .xsmall()
                            .label("Disconnect")
                            .titlebar_interactive()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _, _| {
                                    view.arm_local_action(BannerActionKind::Disconnect)
                                }),
                            )
                            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                                if !view.local_action_permitted(event, BannerActionKind::Disconnect)
                                {
                                    return;
                                }
                                let _ = view.bridge.disconnect_all_incoming_controllers();
                                view.controllers = view.bridge.incoming_controllers();
                                cx.notify();
                            })),
                    ),
            )
    }
}
