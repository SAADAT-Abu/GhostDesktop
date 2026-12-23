//! @author kongweiguang

use ghostdesk_domain::DeviceOs;
use gpui_kit::{
    AnyElement, Context, FontWeight, SharedString,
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
    console::{MainConsoleView, NoticeKind, settings_update},
    session::input_bridge::current_local_os,
    theme::{
        ThemeTokens,
        ui_surface::{brand_mark, mono_meta_badge, panel_card},
    },
};

pub(crate) fn render_about_tab(
    view: &MainConsoleView,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let version_tag = settings_update::format_version_tag(&view.update_status.current_version);
    let platform_label = match current_local_os() {
        DeviceOs::Windows => "Windows",
        DeviceOs::MacOs => "macOS",
        DeviceOs::Linux => "Linux",
        DeviceOs::Unknown => "Desktop",
    };
    let copy_payload = format!("GhostDesk {version_tag} ({platform_label}) · GPL-3.0-or-later");

    let about_card = panel_card(theme)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .pb(px(12.0))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .min_w_0()
                        .child(brand_mark(40.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(theme.text_heading)
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(theme.foreground)
                                                .child("GhostDesk"),
                                        )
                                        .child(mono_meta_badge(
                                            theme,
                                            SharedString::from(version_tag.clone()),
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_xs)
                                        .text_color(theme.muted)
                                        .truncate()
                                        .child("Open source encrypted remote desktop"),
                                ),
                        ),
                )
                .child(
                    Button::new("settings-about-copy-version")
                        .ghost()
                        .small()
                        .icon(IconName::Copy)
                        .label("Copy version info")
                        .on_click(cx.listener(move |view, _, _, cx| {
                            match view.bridge.copy_to_clipboard(&copy_payload) {
                                Ok(()) => view.show_notice(
                                    NoticeKind::Success,
                                    format!("Copied version info: {copy_payload}"),
                                    cx,
                                ),
                                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
                            }
                        })),
                ),
        )
        .child(about_meta_row(
            "Platform",
            platform_label,
            false,
            true,
            theme,
        ))
        .child(about_meta_row(
            "License",
            "GPL-3.0-or-later",
            true,
            false,
            theme,
        ));

    div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(about_card)
        .child(settings_update::render_update_card(view, theme, cx))
        .into_any_element()
}

fn about_meta_row(
    label: &'static str,
    value: impl Into<SharedString>,
    mono: bool,
    border_bottom: bool,
    theme: ThemeTokens,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .pb(if border_bottom { px(10.0) } else { px(0.0) })
        .when(border_bottom, |row| {
            row.border_b_1().border_color(theme.border)
        })
        .child(
            div()
                .text_size(theme.text_sm)
                .text_color(theme.muted)
                .child(label),
        )
        .child(
            div()
                .text_size(if mono { theme.text_xs } else { theme.text_sm })
                .text_color(theme.foreground)
                .when(mono, |el| el.font_family(ThemeTokens::mono_font_family()))
                .child(value.into()),
        )
        .into_any_element()
}
