//! Settings row for reaching this computer's login screen.
//!
//! @author kongweiguang

use std::sync::Arc;

use gpui_kit::{
    AnyElement, Context, Window,
    component::{Disableable as _, Sizable as _, button::Button, switch::Switch},
    div,
    prelude::*,
    px,
};

use crate::{
    bridge::LoginScreenAccess,
    console::{MainConsoleView, NoticeKind, settings_tabs::setting_row},
    theme::ThemeTokens,
};

/// What the row says and offers in the current state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoginScreenPresentation {
    pub description: &'static str,
    pub can_toggle: bool,
    /// The service was set up in a terminal and may have a different password.
    pub offer_shared_password: bool,
}

pub fn describe_login_screen_access(
    access: &LoginScreenAccess,
    password_configured: bool,
    busy: bool,
) -> LoginScreenPresentation {
    let shared = access.ticket.is_some();
    let description = if busy {
        "Waiting for administrator approval…"
    } else if access.enabled && shared {
        "On. Connect with the ticket below and your unattended password"
    } else if access.enabled && password_configured {
        "On, but set up outside this app, so it may have a different password"
    } else if access.enabled {
        "On, but set up outside this app. To share one password, choose “Both” above and save it"
    } else if password_configured {
        "Connect before anybody has signed in, with your unattended password. Asks for administrator approval"
    } else {
        "Connect before anybody has signed in. First choose “Both” above and save an unattended password"
    };
    LoginScreenPresentation {
        description,
        can_toggle: !busy && (access.enabled || password_configured),
        offer_shared_password: access.enabled && !shared && password_configured,
    }
}

pub(crate) fn render_login_screen_row(
    view: &MainConsoleView,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let access = &view.login_screen_access;
    let busy = view.login_screen_busy;
    let presentation =
        describe_login_screen_access(access, view.unattended_password_configured, busy);
    let ticket = access.ticket.clone().filter(|_| access.enabled);
    let controls = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .when(presentation.offer_shared_password, |row| {
            row.child(
                Button::new("settings-login-screen-share")
                    .outline()
                    .small()
                    .text_size(theme.text_xs)
                    .disabled(busy)
                    .label("Use my password")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.set_login_screen_access_async(true, window, cx);
                    })),
            )
        })
        .child(
            Switch::new("settings-login-screen")
                .checked(access.enabled)
                .disabled(!presentation.can_toggle)
                .on_click(cx.listener(|view, checked: &bool, window, cx| {
                    view.set_login_screen_access_async(*checked, window, cx);
                })),
        )
        .into_any_element();
    let row = setting_row(
        "Login screen access",
        presentation.description,
        ticket.is_none(),
        theme,
        controls,
    );
    let Some(ticket) = ticket else {
        return row;
    };
    let shown = ticket.clone();
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(
            div()
                .pb(px(12.0))
                .border_b_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(shown),
                )
                .child(
                    Button::new("settings-login-screen-copy")
                        .outline()
                        .small()
                        .text_size(theme.text_xs)
                        .label("Copy ticket")
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.copy_text(&ticket, "Login screen ticket copied", cx);
                        })),
                ),
        )
        .into_any_element()
}

impl MainConsoleView {
    pub(crate) fn set_login_screen_access_async(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.login_screen_busy {
            return;
        }
        self.login_screen_busy = true;
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { bridge.set_login_screen_access(enabled) })
                .await;
            // An error here means that the window was closed meanwhile.
            let _ = this.update(cx, |view, cx| {
                view.login_screen_busy = false;
                view.login_screen_access = view.bridge.login_screen_access();
                view.unattended_placeholder_dirty = true;
                match result {
                    Ok(message) => view.show_notice(NoticeKind::Success, message, cx),
                    Err(err) if err.starts_with("Cancelled") => {
                        view.show_notice(NoticeKind::Info, err, cx);
                    }
                    Err(err) => view.show_notice(NoticeKind::Error, err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shortest unattended password allowed now; login screen access asks for a longer one.
    pub(crate) fn min_unattended_password_chars(&self) -> usize {
        self.login_screen_access.min_unattended_password_chars()
    }
}
