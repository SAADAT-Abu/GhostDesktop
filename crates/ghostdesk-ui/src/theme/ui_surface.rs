//! @author kongweiguang

use std::sync::{Arc, OnceLock};

use ghostdesk_domain::DeviceOs;
use gpui_kit::{
    AnyElement, Div, FontWeight, Hsla, Image, ImageFormat, ObjectFit, Pixels, Point, SharedString,
    Size, Window,
    assets::IconName,
    component::{Icon, window_paddings},
    div, img, linear_color_stop, linear_gradient,
    prelude::*,
    px,
};

use crate::session::input_bridge::current_local_os;
use crate::theme::ThemeTokens;

pub use crate::theme::window_controls::native_window_controls;

const BRAND_LOGO_PNG_BYTES: &[u8] = include_bytes!("../../../../resources/icons/ghostdesk-256.png");
const BRAND_LOGO_SMALL_PNG_BYTES: &[u8] =
    include_bytes!("../../../../resources/icons/ghostdesk-64.png");

pub fn brand_logo_png_bytes() -> &'static [u8] {
    BRAND_LOGO_PNG_BYTES
}

pub fn brand_logo_image() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            BRAND_LOGO_PNG_BYTES.to_vec(),
        ))
    })
    .clone()
}

pub fn panel_card(theme: ThemeTokens) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .p(theme.metrics.panel_padding)
        .gap(px(14.0))
        .rounded(theme.radius_panel)
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface)
        .shadow_xs()
        .text_color(theme.foreground)
}

pub fn section_header(
    theme: ThemeTokens,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .min_w_0()
        .gap(theme.metrics.gap)
        .child(
            div()
                .min_w_0()
                .text_size(theme.text_sm)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title.into()),
        )
        .when_some(subtitle, |row, subtitle| {
            row.child(
                div()
                    .min_w_0()
                    .text_size(theme.text_xs)
                    .text_color(theme.subtle)
                    .child(subtitle),
            )
        })
}

pub fn brand_mark(size_px: f32) -> Div {
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            img(if size_px <= 32.0 {
                brand_logo_small_image()
            } else {
                brand_logo_image()
            })
            .w(px(size_px))
            .h(px(size_px))
            .object_fit(ObjectFit::Contain),
        )
}

/// Usable size of the window: on Linux, the area inside the shadow the app draws itself.
pub fn content_size(window: &Window) -> Size<Pixels> {
    let paddings = window_paddings(window);
    let viewport = window.viewport_size();
    Size {
        width: viewport.width - paddings.left - paddings.right,
        height: viewport.height - paddings.top - paddings.bottom,
    }
}

/// Where that usable area starts, for popups placed by window position.
pub fn content_origin(window: &Window) -> Point<Pixels> {
    let paddings = window_paddings(window);
    Point {
        x: paddings.left,
        y: paddings.top,
    }
}

/// Small copy of the brand icon, so title bars do not have to shrink the large one.
fn brand_logo_small_image() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            BRAND_LOGO_SMALL_PNG_BYTES.to_vec(),
        ))
    })
    .clone()
}

/// Renders the thin cyan-to-violet brand line taken from the GhostDesk icon.
pub fn neon_hairline(theme: ThemeTokens) -> Div {
    let half = |from: Hsla, to: Hsla| {
        div().flex_1().h_full().bg(linear_gradient(
            90.0,
            linear_color_stop(from, 0.0),
            linear_color_stop(to, 1.0),
        ))
    };
    div()
        .w_full()
        .h(px(1.5))
        .flex_shrink_0()
        .flex()
        .child(half(theme.neon_cyan, theme.accent))
        .child(half(theme.accent, theme.neon_violet))
}

pub fn status_dot(theme: ThemeTokens, online: bool) -> Div {
    div()
        .w(px(7.0))
        .h(px(7.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(if online {
            theme.success_dot
        } else {
            theme.os_offline
        })
}

pub fn os_badge(theme: ThemeTokens, os: DeviceOs, online: bool) -> Div {
    let bg = if !online {
        theme.os_offline
    } else {
        match os {
            DeviceOs::Windows => theme.os_windows,
            DeviceOs::MacOs => theme.os_macos,
            DeviceOs::Linux => theme.os_linux,
            DeviceOs::Unknown => theme.muted,
        }
    };
    let fg = theme.primary_foreground;
    let glyph: AnyElement = match os {
        DeviceOs::Windows => {
            let pane = || div().w(px(4.5)).h(px(4.5)).rounded(px(1.0)).bg(fg);
            div()
                .flex()
                .flex_col()
                .gap(px(1.5))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(1.5))
                        .child(pane())
                        .child(pane()),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(1.5))
                        .child(pane())
                        .child(pane()),
                )
                .into_any_element()
        }
        DeviceOs::MacOs => div()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w(px(12.0))
                    .h(px(8.5))
                    .rounded(px(1.8))
                    .border(px(1.4))
                    .border_color(fg),
            )
            .child(div().w(px(2.0)).h(px(1.5)).bg(fg))
            .child(div().w(px(6.5)).h(px(1.4)).rounded_full().bg(fg))
            .into_any_element(),
        DeviceOs::Linux => Icon::new(IconName::SquareTerminal)
            .size(px(12.0))
            .text_color(fg)
            .into_any_element(),
        DeviceOs::Unknown => Icon::new(IconName::Monitor)
            .size(px(11.5))
            .text_color(fg)
            .into_any_element(),
    };

    div()
        .w(px(20.0))
        .h(px(20.0))
        .flex_shrink_0()
        .rounded(px(5.0))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(glyph)
}

pub fn soft_tag(theme: ThemeTokens, text: impl Into<SharedString>) -> Div {
    div()
        .px(px(7.5))
        .py(px(1.5))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(
            theme
                .accent
                .opacity(if theme.is_dark() { 0.30 } else { 0.20 }),
        )
        .bg(theme.accent_soft)
        .text_color(theme.accent)
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn mono_meta_badge(theme: ThemeTokens, text: impl Into<SharedString>) -> Div {
    div()
        .px(px(8.0))
        .py(px(2.0))
        .flex_shrink_0()
        .rounded(theme.radius_sm)
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface_subtle)
        .font_family(ThemeTokens::mono_font_family())
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .child(text.into())
}

pub fn status_pill(theme: ThemeTokens, online: bool, label: impl Into<SharedString>) -> Div {
    let (bg, fg) = theme.status_pill_colors(online);
    let border = if online {
        theme.success_pill_border
    } else {
        theme.border
    };
    div()
        .px(px(10.0))
        .py(px(3.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(theme.text_xs)
        .font_weight(FontWeight::SEMIBOLD)
        .child(status_dot(theme, online))
        .child(label.into())
}

pub fn empty_state(
    theme: ThemeTokens,
    icon: IconName,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .px(theme.metrics.panel_padding)
        .py(px(24.0))
        .text_center()
        .child(
            div()
                .w(px(40.0))
                .h(px(40.0))
                .rounded(theme.radius_panel)
                .border_1()
                .border_color(theme.border)
                .bg(theme.surface_subtle)
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).size(px(18.0)).text_color(theme.muted)),
        )
        .child(
            div()
                .text_size(theme.text_sm)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title.into()),
        )
        .when_some(detail, |box_el, detail| {
            box_el.child(
                div()
                    .max_w(px(340.0))
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(detail),
            )
        })
}

pub const MACOS_TRAFFIC_LIGHT_INSET_PX: f32 = 76.0;
pub const CONSOLE_TITLEBAR_LEFT_INSET_PX: f32 = 14.0;
pub const SESSION_TOPBAR_LEFT_INSET_PX: f32 = 10.0;
pub const CONTROL_CENTER_RIGHT_MARGIN_PX: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TitlebarLayoutBudget {
    pub left_inset_px: f32,
    pub right_edge_padding_px: f32,
    pub show_right_window_controls: bool,
    pub right_controls_width_px: f32,
}

pub fn titlebar_layout_budget(
    os: DeviceOs,
    default_left_inset_px: f32,
    window_control_width_px: f32,
    control_button_count: usize,
) -> TitlebarLayoutBudget {
    if os == DeviceOs::MacOs {
        TitlebarLayoutBudget {
            left_inset_px: MACOS_TRAFFIC_LIGHT_INSET_PX,
            right_edge_padding_px: CONTROL_CENTER_RIGHT_MARGIN_PX,
            show_right_window_controls: false,
            right_controls_width_px: 0.0,
        }
    } else {
        let show_controls = control_button_count > 0;
        TitlebarLayoutBudget {
            left_inset_px: default_left_inset_px,
            right_edge_padding_px: if show_controls {
                0.0
            } else {
                CONTROL_CENTER_RIGHT_MARGIN_PX
            },
            show_right_window_controls: show_controls,
            right_controls_width_px: if show_controls {
                window_control_width_px.max(0.0) * (control_button_count as f32)
            } else {
                0.0
            },
        }
    }
}

pub fn console_titlebar_budget(
    os: DeviceOs,
    window_control_width_px: f32,
    control_button_count: usize,
) -> TitlebarLayoutBudget {
    titlebar_layout_budget(
        os,
        CONSOLE_TITLEBAR_LEFT_INSET_PX,
        window_control_width_px,
        control_button_count,
    )
}

pub fn session_topbar_budget(
    os: DeviceOs,
    window_control_width_px: f32,
    control_button_count: usize,
) -> TitlebarLayoutBudget {
    titlebar_layout_budget(
        os,
        SESSION_TOPBAR_LEFT_INSET_PX,
        window_control_width_px,
        control_button_count,
    )
}

pub fn control_center_right_offset_px(
    os: DeviceOs,
    fullscreen: bool,
    window_control_width_px: f32,
    control_button_count: usize,
) -> f32 {
    if fullscreen {
        return 16.0;
    }
    let budget = session_topbar_budget(os, window_control_width_px, control_button_count);
    if budget.show_right_window_controls {
        budget.right_controls_width_px + CONTROL_CENTER_RIGHT_MARGIN_PX
    } else {
        budget.right_edge_padding_px
    }
}

pub fn visible_window_control_count(window: &Window) -> usize {
    crate::theme::window_controls::visible_window_control_count_for(
        current_local_os(),
        window.window_decorations(),
        window.window_controls(),
    )
}

pub fn titlebar_separator(theme: ThemeTokens) -> Div {
    div()
        .w(px(1.0))
        .h(px(14.0))
        .mx(px(4.0))
        .flex_shrink_0()
        .bg(theme.border)
}

pub fn toast_pill(
    theme: ThemeTokens,
    icon: IconName,
    bg: Hsla,
    fg: Hsla,
    border: Hsla,
    text: impl Into<SharedString>,
) -> AnyElement {
    div()
        .max_w(px(520.0))
        .px(px(14.0))
        .py(px(8.0))
        .rounded(theme.radius_panel)
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(theme.text_xs)
        .shadow_lg()
        .flex()
        .items_center()
        .gap(px(7.0))
        .child(div().flex_shrink_0().child(Icon::new(icon).size(px(14.0))))
        .child(div().min_w_0().child(text.into()))
        .into_any_element()
}
