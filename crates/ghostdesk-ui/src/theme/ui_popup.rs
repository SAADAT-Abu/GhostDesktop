//! @author kongweiguang

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, MouseButton, SharedString, Stateful,
    Window,
    assets::IconName,
    component::{Disableable as _, Icon, Sizable as _, switch::Switch, tooltip::Tooltip},
    div,
    prelude::*,
    px,
};

use crate::theme::ThemeTokens;

pub fn popup_surface(theme: ThemeTokens, width: gpui_kit::Pixels) -> Div {
    div()
        .w(width)
        .flex()
        .flex_col()
        .p(px(7.0))
        .rounded(theme.radius_panel)
        .border_1()
        .border_color(theme.popup_border)
        .bg(theme.popup_surface)
        .text_color(theme.foreground)
        .shadow_lg()
}

pub fn popup_divider(theme: ThemeTokens) -> Div {
    div()
        .h(px(1.0))
        .flex_shrink_0()
        .mx(px(6.0))
        .my(px(5.0))
        .bg(theme.border)
}

pub fn submenu_group_title(theme: ThemeTokens, title: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(4.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.subtle)
        .child(title.into())
}

pub fn menu_item_row(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    icon: IconName,
    label: impl Into<SharedString>,
    trailing: Option<SharedString>,
    highlighted: bool,
    danger: bool,
) -> Stateful<Div> {
    let fg = if danger {
        theme.danger
    } else {
        theme.foreground
    };
    let icon_color = if danger { theme.danger } else { theme.muted };
    let hover_bg = if danger {
        theme.danger_hover
    } else {
        theme.hover
    };

    div()
        .id(id)
        .h(theme.metrics.cc_item_height)
        .flex_shrink_0()
        .px(px(10.0))
        .rounded(theme.radius_ctrl)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .cursor_pointer()
        .text_size(theme.text_sm)
        .text_color(fg)
        .when(highlighted, |row| row.bg(hover_bg))
        .hover(move |style| style.bg(hover_bg))
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap(px(10.0))
                .min_w_0()
                .child(Icon::new(icon).small().text_color(icon_color))
                .child(div().flex_1().min_w_0().truncate().child(label.into())),
        )
        .when_some(trailing, |row, trailing| {
            row.child(
                div()
                    .flex_shrink_0()
                    .font_family(ThemeTokens::mono_font_family())
                    .text_size(px(11.5))
                    .text_color(if danger { theme.danger } else { theme.subtle })
                    .child(trailing),
            )
        })
}

pub fn submenu_option_row(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
    checked: bool,
    highlighted: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(theme.metrics.cc_sub_item_height)
        .flex_shrink_0()
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(theme.foreground)
        .when(highlighted, |row| row.bg(theme.hover))
        .hover(move |style| style.bg(theme.hover))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .when(checked, |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.accent)
                    .font_weight(FontWeight::BOLD)
                    .child("✓"),
            )
        })
}

pub fn submenu_option_row_danger(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(theme.metrics.cc_sub_item_height)
        .flex_shrink_0()
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(theme.danger)
        .hover(move |style| style.bg(theme.danger_hover).text_color(theme.danger))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
}

pub fn submenu_cascade_row(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
    summary: Option<SharedString>,
    active: bool,
) -> Stateful<Div> {
    submenu_cascade_row_with_check(id, theme, label, summary, false, active)
}

pub fn submenu_cascade_row_with_check(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
    summary: Option<SharedString>,
    checked: bool,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(theme.metrics.cc_sub_item_height)
        .flex_shrink_0()
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(theme.foreground)
        .when(active, |row| row.bg(theme.hover))
        .hover(move |style| style.bg(theme.hover))
        .child(div().min_w_0().truncate().child(label.into()))
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.5))
                .text_color(if active { theme.accent } else { theme.subtle })
                .when_some(summary, |right, val| {
                    right.child(div().max_w(px(96.0)).truncate().child(val))
                })
                .when(checked, |right| {
                    right.child(
                        div()
                            .text_color(theme.accent)
                            .font_weight(FontWeight::BOLD)
                            .child("✓"),
                    )
                })
                .child("›"),
        )
}

pub fn submenu_option_row_disabled(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
    reason: impl Into<SharedString>,
    on_disabled_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    submenu_option_row_disabled_with_badge(
        id,
        theme,
        label,
        "Not supported",
        reason,
        on_disabled_click,
    )
}

pub fn submenu_option_row_disabled_with_badge(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
    badge: impl Into<SharedString>,
    reason: impl Into<SharedString>,
    on_disabled_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let tip = reason.into();
    let badge_text = badge.into();
    div()
        .id(id)
        .h(theme.metrics.cc_sub_item_height)
        .flex_shrink_0()
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .opacity(0.48)
        .cursor_not_allowed()
        .text_size(px(12.5))
        .text_color(theme.subtle)
        .hover(move |style| style.bg(theme.hover))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_disabled_click(ev, window, cx);
        })
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.5))
                .text_color(theme.subtle)
                .child(badge_text),
        )
}

pub struct PopupSwitchRowSpec {
    pub id: &'static str,
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub checked: bool,
    pub disabled: bool,
    pub border_bottom: bool,
}

pub type PopupClickCallback = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub fn popup_switch_row(
    spec: PopupSwitchRowSpec,
    theme: ThemeTokens,
    on_toggle: impl Fn(&bool, &mut Window, &mut App) + 'static,
    on_disabled_click: Option<PopupClickCallback>,
) -> AnyElement {
    let toggle_cb = Rc::new(on_toggle);
    let row_cb = Rc::clone(&toggle_cb);
    let next_checked = !spec.checked;
    let id = spec.id;
    let disabled = spec.disabled;

    div()
        .id(SharedString::from(format!("{id}-row")))
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .when(spec.border_bottom, |row| {
            row.border_b_1().border_color(theme.border).rounded_b_none()
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .when(disabled, |row| {
            let row = row
                .opacity(0.54)
                .cursor_not_allowed()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            if let Some(cb) = on_disabled_click {
                row.hover(move |s| s.bg(theme.hover))
                    .on_click(move |ev, window, cx| {
                        cx.stop_propagation();
                        cb(ev, window, cx);
                    })
            } else {
                row
            }
        })
        .when(!disabled, |row| {
            row.cursor_pointer()
                .hover(move |style| style.bg(theme.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    row_cb(&next_checked, window, cx);
                })
        })
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(if disabled {
                            theme.muted
                        } else {
                            theme.foreground
                        })
                        .child(spec.label),
                )
                .when_some(spec.subtitle, |col, sub| {
                    col.child(div().text_size(px(11.0)).text_color(theme.muted).child(sub))
                }),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id}-switch-host")))
                .flex_shrink_0()
                .when(!disabled, |host| {
                    host.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(|_, _, cx| cx.stop_propagation())
                })
                .child(
                    Switch::new(SharedString::from(id))
                        .checked(spec.checked)
                        .disabled(disabled)
                        .on_click(move |val, window, cx| {
                            toggle_cb(val, window, cx);
                        }),
                ),
        )
        .into_any_element()
}

pub fn compact_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .h(px(27.0))
        .px(px(7.0))
        .rounded(theme.radius_ctrl)
        .border_1()
        .border_color(if selected {
            theme.accent.opacity(0.85)
        } else {
            theme.border
        })
        .bg(if selected {
            theme.selected
        } else {
            theme.surface_subtle
        })
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(11.5))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if selected {
            theme.accent
        } else {
            theme.foreground
        })
        .hover(move |style| {
            if selected {
                style
            } else {
                style.bg(theme.hover).border_color(theme.border_strong)
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(div().min_w_0().truncate().child(label.into()))
        .into_any_element()
}
