//! @author kongweiguang

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, MouseButton, SharedString, Stateful,
    Window,
    assets::IconName,
    component::{Disableable as _, Icon, switch::Switch, tooltip::Tooltip},
    div,
    prelude::*,
    px,
};

use crate::theme::{ThemeTokens, ui_popup::PopupClickCallback};

pub fn apple_group_card(theme: ThemeTokens) -> Div {
    div()
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .p(px(11.0))
        .gap(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface_subtle)
}

pub fn apple_section_header(
    theme: ThemeTokens,
    title: impl Into<SharedString>,
    trailing: Option<SharedString>,
) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(2.0))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.subtle)
                .child(title.into()),
        )
        .when_some(trailing, |row, val| {
            row.child(
                div()
                    .font_family(ThemeTokens::mono_font_family())
                    .text_size(px(11.0))
                    .text_color(theme.muted)
                    .child(val),
            )
        })
}

pub fn apple_segmented_trough(theme: ThemeTokens) -> Div {
    div()
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .p(px(2.5))
        .rounded(px(7.5))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .flex()
        .items_center()
        .gap(px(2.0))
}

pub fn apple_segment_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(24.0))
        .px(px(3.0))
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
        .when(disabled, |el| el.opacity(0.48).cursor_not_allowed())
        .when(!disabled, |el| el.cursor_pointer())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.5))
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
        .hover(move |style| {
            if selected {
                style
            } else {
                style.bg(theme.hover).text_color(theme.foreground)
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(div().min_w_0().truncate().child(label.into()))
        .into_any_element()
}

pub struct AppleSwitchRowSpec {
    pub id: &'static str,
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub checked: bool,
    pub disabled: bool,
    pub disabled_badge: Option<&'static str>,
}

pub fn apple_switch_row(
    spec: AppleSwitchRowSpec,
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
        .w_full()
        .min_w_0()
        .px(px(6.0))
        .py(px(5.0))
        .rounded(px(6.0))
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
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(if disabled {
                            theme.muted
                        } else {
                            theme.foreground
                        })
                        .child(spec.label),
                )
                .when_some(spec.subtitle, |col, sub| {
                    col.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.subtle)
                            .child(sub),
                    )
                }),
        )
        .child(
            if let Some(badge) = spec.disabled_badge.filter(|_| disabled) {
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(theme.radius_sm)
                    .bg(theme.hover)
                    .text_size(px(10.5))
                    .text_color(theme.subtle)
                    .child(badge)
                    .into_any_element()
            } else {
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
                    )
                    .into_any_element()
            },
        )
        .into_any_element()
}

pub fn apple_option_row(
    id: impl Into<ElementId>,
    theme: ThemeTokens,
    label: impl Into<SharedString>,
    meta: Option<SharedString>,
    checked: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.0))
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .px(px(8.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(if checked {
            theme.foreground
        } else {
            theme.muted
        })
        .when(checked, |row| {
            row.bg(theme.selected).font_weight(FontWeight::MEDIUM)
        })
        .hover(move |style| {
            if checked {
                style
            } else {
                style.bg(theme.hover).text_color(theme.foreground)
            }
        })
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.0))
                .child(div().min_w_0().truncate().child(label.into()))
                .when_some(meta, |inner, val| {
                    inner.child(
                        div()
                            .flex_shrink_0()
                            .font_family(ThemeTokens::mono_font_family())
                            .text_size(px(10.5))
                            .text_color(theme.subtle)
                            .child(val),
                    )
                }),
        )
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

pub struct AppleToolTileSpec {
    pub id: &'static str,
    pub icon: IconName,
    pub label: &'static str,
    pub shortcut: Option<&'static str>,
    pub active: bool,
    pub disabled: bool,
    pub disabled_tip: Option<SharedString>,
}

pub fn apple_tool_tile(
    spec: AppleToolTileSpec,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let AppleToolTileSpec {
        id,
        icon,
        label,
        shortcut,
        active,
        disabled,
        disabled_tip,
    } = spec;
    let mut tile = div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(48.0))
        .px(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(if active { theme.accent } else { theme.border })
        .bg(if active {
            theme.accent_soft
        } else {
            theme.surface
        })
        .shadow_xs()
        .flex()
        .items_center()
        .gap(px(8.0))
        .when(disabled, |el| el.opacity(0.48).cursor_not_allowed())
        .when(!disabled, |el| {
            el.cursor_pointer().hover(move |s| {
                s.bg(if active { theme.selected } else { theme.hover })
                    .border_color(if active {
                        theme.accent
                    } else {
                        theme.border_strong
                    })
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(
            div()
                .w(px(26.0))
                .h(px(26.0))
                .flex_shrink_0()
                .rounded(px(6.0))
                .bg(if active {
                    theme.accent
                } else {
                    theme.surface_subtle
                })
                .flex()
                .items_center()
                .justify_center()
                .text_color(if active {
                    theme.primary_foreground
                } else {
                    theme.foreground
                })
                .child(Icon::new(icon).size(px(14.0))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(1.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(label),
                )
                .when_some(shortcut, |col, sc| {
                    col.child(
                        div()
                            .font_family(ThemeTokens::mono_font_family())
                            .text_size(px(10.0))
                            .text_color(theme.subtle)
                            .truncate()
                            .child(sc),
                    )
                }),
        );

    if let Some(tip) = disabled_tip.filter(|_| disabled) {
        tile = tile.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
    }

    tile.into_any_element()
}

pub fn apple_action_button(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    danger: bool,
    disabled: bool,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let fg = if danger {
        theme.danger
    } else if disabled {
        theme.subtle
    } else {
        theme.foreground
    };
    let border = if danger {
        theme.danger.opacity(0.36)
    } else {
        theme.border
    };
    let hover_bg = if danger {
        theme.danger_hover
    } else {
        theme.hover
    };

    div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(6.5))
        .border_1()
        .border_color(border)
        .bg(theme.surface)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .when(disabled, |el| el.opacity(0.48).cursor_not_allowed())
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(fg))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .when_some(icon, |btn, ic| {
            btn.child(Icon::new(ic).size(px(13.0)).text_color(fg))
        })
        .child(div().min_w_0().truncate().child(label.into()))
        .into_any_element()
}
