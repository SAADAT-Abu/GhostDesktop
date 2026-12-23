//! @author kongweiguang

use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, MouseButton, SharedString, Window, anchored,
    assets::IconName, deferred, div, point, prelude::*, px,
};

use crate::{
    session::{
        DEFERRED_PRIORITY_CC_MAIN, RemoteSessionView,
        capabilities::BannerTone,
        control_center_audio::render_audio_tab,
        control_center_display::render_display_tab,
        control_center_kit::{apple_action_button, apple_segmented_trough},
        control_center_quality::render_quality_tab,
        control_center_security::render_security_tab,
        control_center_tools::render_tools_tab,
        input_bridge::current_local_os,
    },
    theme::{
        ThemeTokens,
        ui_surface::{control_center_right_offset_px, visible_window_control_count},
    },
};

pub const CONTROL_CENTER_PANEL_WIDTH_PX: f32 = 364.0;
pub const CONTROL_CENTER_PANEL_MIN_WIDTH_PX: f32 = 280.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ControlCenterTab {
    #[default]
    Quality,
    Display,
    Audio,
    Security,
    Tools,
}

impl ControlCenterTab {
    pub const ALL: [Self; 5] = [
        Self::Quality,
        Self::Display,
        Self::Audio,
        Self::Security,
        Self::Tools,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Quality => "Quality",
            Self::Display => "Display",
            Self::Audio => "Audio",
            Self::Security => "Security",
            Self::Tools => "Tools",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Quality => 0,
            Self::Display => 1,
            Self::Audio => 2,
            Self::Security => 3,
            Self::Tools => 4,
        }
    }

    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Quality),
            1 => Some(Self::Display),
            2 => Some(Self::Audio),
            3 => Some(Self::Security),
            4 => Some(Self::Tools),
            _ => None,
        }
    }

    pub fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::ALL[next]
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ControlCenterState {
    pub open: bool,
    pub active_tab: ControlCenterTab,
    pub show_more_resolutions: bool,
    pub show_more_scales: bool,
}

impl ControlCenterState {
    pub fn open_menu(&mut self) {
        self.open = true;
        self.active_tab = ControlCenterTab::Quality;
        self.show_more_resolutions = false;
        self.show_more_scales = false;
    }

    pub fn close_menu(&mut self) {
        self.open = false;
        self.show_more_resolutions = false;
        self.show_more_scales = false;
    }

    pub fn select_tab(&mut self, tab: ControlCenterTab) -> bool {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.show_more_resolutions = false;
            self.show_more_scales = false;
            true
        } else {
            false
        }
    }

    pub fn step_tab(&mut self, delta: isize) -> bool {
        let next = self.active_tab.step(delta);
        self.select_tab(next)
    }

    pub fn dismiss_top_layer(&mut self) -> bool {
        if !self.open {
            return false;
        }
        if self.show_more_resolutions {
            self.show_more_resolutions = false;
            return true;
        }
        if self.show_more_scales {
            self.show_more_scales = false;
            return true;
        }
        self.close_menu();
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlCenterPanelGeometry {
    pub width_px: f32,
    pub max_height_px: f32,
    pub top_offset_px: f32,
}

pub fn compute_control_center_panel_geometry(
    viewport_width_px: f32,
    viewport_height_px: f32,
    topbar_height_px: f32,
    fullscreen: bool,
) -> ControlCenterPanelGeometry {
    compute_control_center_panel_geometry_with_hud(
        viewport_width_px,
        viewport_height_px,
        topbar_height_px,
        fullscreen,
        false,
    )
}

pub fn compute_control_center_panel_geometry_with_hud(
    viewport_width_px: f32,
    viewport_height_px: f32,
    topbar_height_px: f32,
    fullscreen: bool,
    reserve_bottom_hud: bool,
) -> ControlCenterPanelGeometry {
    let vw = viewport_width_px.max(296.0);
    let vh = viewport_height_px.max(140.0);
    let width_px =
        CONTROL_CENTER_PANEL_WIDTH_PX.min((vw - 16.0).max(CONTROL_CENTER_PANEL_MIN_WIDTH_PX));
    let top_offset_px = if fullscreen {
        44.0
    } else {
        topbar_height_px + 4.0
    };
    let bottom_margin = if reserve_bottom_hud && !fullscreen && vh >= 520.0 {
        crate::session::telemetry_hud::TELEMETRY_HUD_BOTTOM_RESERVE_PX
    } else {
        24.0
    };
    let max_height_px = (vh - topbar_height_px - bottom_margin).max(80.0);
    ControlCenterPanelGeometry {
        width_px,
        max_height_px,
        top_offset_px,
    }
}

pub fn render(
    view: &RemoteSessionView,
    theme: ThemeTokens,
    window: &Window,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let fullscreen = view.fullscreen_hud.is_active();
    let viewport = crate::theme::ui_surface::content_size(window);
    let vw = f32::from(viewport.width).max(320.0);
    let vh = f32::from(viewport.height).max(160.0);
    let topbar_h = f32::from(theme.metrics.session_topbar_height);
    let reserve_hud =
        crate::session::telemetry_hud::should_render_telemetry_hud(view.hud_visible, true, vw, vh);
    let geom =
        compute_control_center_panel_geometry_with_hud(vw, vh, topbar_h, fullscreen, reserve_hud);

    let anchor_right_x = if fullscreen {
        ((vw + geom.width_px) * 0.5).clamp(geom.width_px + 8.0, (vw - 8.0).max(geom.width_px + 8.0))
    } else {
        let right_offset = control_center_right_offset_px(
            current_local_os(),
            false,
            f32::from(theme.metrics.window_control_width),
            visible_window_control_count(window),
        );
        (vw - right_offset).clamp(geom.width_px + 8.0, (vw - 8.0).max(geom.width_px + 8.0))
    };

    let active_tab = view.control_center.active_tab;
    let body_content = match active_tab {
        ControlCenterTab::Quality => render_quality_tab(view, theme, cx),
        ControlCenterTab::Display => render_display_tab(view, theme, cx),
        ControlCenterTab::Audio => render_audio_tab(view, theme, cx),
        ControlCenterTab::Security => render_security_tab(view, theme, cx),
        ControlCenterTab::Tools => render_tools_tab(view, theme, cx),
    };

    let multi_display = view.snapshot.displays.len() > 1;
    let mut panel_card = div()
        .id("session-control-center-popover")
        .occlude()
        .w(px(geom.width_px))
        .max_h(px(geom.max_height_px))
        .rounded(theme.radius_panel)
        .border_1()
        .border_color(theme.popup_border)
        .bg(theme.popup_surface)
        .text_color(theme.foreground)
        .shadow_lg()
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_move(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .on_scroll(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .on_click(|_, _, cx| cx.stop_propagation());

    for button in MouseButton::all() {
        panel_card = panel_card
            .on_mouse_down(button, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(button, cx.listener(|_, _, _, cx| cx.stop_propagation()));
    }

    let panel_card = panel_card
        .child(render_segmented_header(active_tab, theme, cx))
        .child(
            div()
                .id("session-control-center-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(10.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(body_content),
        )
        .child(render_pinned_footer(multi_display, fullscreen, theme, cx));

    let mut backdrop = div()
        .id("session-control-center-layer")
        .occlude()
        .absolute()
        .inset_0()
        .on_mouse_move(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .on_scroll(cx.listener(|_, _, _, cx| cx.stop_propagation()));

    for button in MouseButton::all() {
        backdrop = backdrop
            .on_mouse_down(
                button,
                cx.listener(|view, _, window, cx| {
                    view.close_control_center_with_focus(window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(button, cx.listener(|_, _, _, cx| cx.stop_propagation()));
    }

    backdrop
        .child(
            deferred(
                anchored()
                    .position(
                        crate::theme::ui_surface::content_origin(window)
                            + point(px(anchor_right_x), px(geom.top_offset_px)),
                    )
                    .anchor(Anchor::TopRight)
                    .snap_to_window_with_margin(px(8.0))
                    .child(panel_card),
            )
            .with_priority(DEFERRED_PRIORITY_CC_MAIN),
        )
        .into_any_element()
}

fn render_segmented_header(
    active_tab: ControlCenterTab,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let mut trough = apple_segmented_trough(theme);
    for tab in ControlCenterTab::ALL {
        let selected = tab == active_tab;
        let id = SharedString::from(format!("cc-tab-{}", tab.index()));
        trough = trough.child(
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .h(px(26.0))
                .px(px(4.0))
                .rounded(px(5.5))
                .border_1()
                .border_color(if selected {
                    theme.border_strong
                } else {
                    theme.background.opacity(0.0)
                })
                .bg(if selected {
                    theme.surface
                } else {
                    theme.background.opacity(0.0)
                })
                .when(selected, |el| el.shadow_sm())
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if selected {
                    theme.foreground
                } else {
                    theme.muted
                })
                .hover(move |s| {
                    if selected {
                        s
                    } else {
                        s.bg(theme.hover).text_color(theme.foreground)
                    }
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.select_control_center_tab(tab, cx);
                    cx.stop_propagation();
                }))
                .child(div().min_w_0().truncate().child(tab.label())),
        );
    }

    div()
        .flex_shrink_0()
        .px(px(10.0))
        .pt(px(10.0))
        .pb(px(8.0))
        .border_b_1()
        .border_color(theme.border)
        .child(trough)
        .into_any_element()
}

fn render_pinned_footer(
    multi_display: bool,
    fullscreen: bool,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    div()
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.surface_subtle)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(apple_action_button(
                    "cc-footer-next-display",
                    Some(IconName::Monitor),
                    "Next screen",
                    false,
                    !multi_display,
                    theme,
                    cx.listener(move |view, _, window, cx| {
                        if multi_display {
                            view.switch_next_display(cx);
                            view.close_control_center_with_focus(window, cx);
                        } else {
                            view.show_banner_with_tone(
                                BannerTone::Info,
                                "Only one display was detected on the remote",
                                cx,
                            );
                        }
                    }),
                ))
                .child(apple_action_button(
                    "cc-footer-fullscreen",
                    Some(if fullscreen {
                        IconName::Minimize2
                    } else {
                        IconName::Maximize2
                    }),
                    if fullscreen {
                        "Exit full screen"
                    } else {
                        "Full screen"
                    },
                    false,
                    false,
                    theme,
                    cx.listener(|view, _, window, cx| {
                        view.close_control_center_with_focus(window, cx);
                        view.toggle_fullscreen(window, cx);
                    }),
                )),
        )
        .child(apple_action_button(
            "cc-footer-disconnect",
            Some(IconName::LogOut),
            "End remote control",
            true,
            false,
            theme,
            cx.listener(|view, _, _, cx| {
                view.close_control_center(cx);
                view.disconnect_session("User ended remote control", cx);
            }),
        ))
        .into_any_element()
}
