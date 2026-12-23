//! @author kongweiguang

use std::sync::Arc;

use gpui_kit::{Context, Focusable as _, Window};

use crate::{
    bridge::{RegistrationError, RegistrationErrorKind, RegistrationMode},
    console::{
        AccountBusyState, MainConsoleView, NoticeKind,
        account_registration::{
            AccountRequestScope, apply_registration_mode, bump_account_form_revision,
            current_account_request_scope, effective_server_url, normalize_account_server_url,
            registration_error_guidance, registration_invite_code, registration_mode_clears_invite,
            validate_registration_submission,
        },
    },
};

pub(crate) fn submit_account_auth(
    view: &mut MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.account_busy.is_busy() {
        return;
    }
    let register_mode = view.account_register_mode;
    let registration_mode = view.account_registration_mode;
    let invite_draft = if register_mode {
        view.account_invite_code_input
            .read(cx)
            .value()
            .trim()
            .to_owned()
    } else {
        String::new()
    };
    let invite_code = registration_invite_code(registration_mode, &invite_draft);
    if register_mode
        && registration_mode_clears_invite(registration_mode)
        && !invite_draft.is_empty()
    {
        view.account_invite_code_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        view.account_invite_error = false;
    }
    if register_mode
        && let Err(err) =
            validate_registration_submission(registration_mode, invite_code.as_deref())
    {
        view.account_error = Some(err);
        view.account_invite_error = registration_mode == RegistrationMode::Invite;
        if view.account_invite_error {
            let focus = view.account_invite_code_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
        return;
    }
    let input_server = view.server_url_input.read(cx).value().trim().to_owned();
    let effective_server = if input_server.is_empty() {
        effective_server_url(view)
    } else {
        input_server
    };
    let server_url = normalize_account_server_url(&effective_server);
    if !server_url.is_empty()
        && server_url != view.ui_prefs.server_url
        && view.commit_ui_prefs_change(|prefs| prefs.server_url = server_url.clone(), cx)
    {
        view.account_snapshot.server_url = server_url.clone();
    }
    let username = view
        .account_username_input
        .read(cx)
        .value()
        .trim()
        .to_owned();
    let password = view.account_password_input.read(cx).value().to_string();
    let bridge = Arc::clone(&view.bridge);
    let scope = AccountRequestScope {
        normalized_url: server_url.clone(),
        form_revision: view.account_form_revision,
    };
    let generation = view.account_submit_generation.wrapping_add(1);
    view.account_submit_generation = generation;
    view.account_policy_probe_generation = view.account_policy_probe_generation.wrapping_add(1);
    view.account_busy = AccountBusyState::Submitting;
    view.account_error = None;
    view.account_invite_error = false;
    cx.notify();

    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                if register_mode {
                    bridge.register_account(
                        &server_url,
                        &username,
                        &password,
                        invite_code.as_deref(),
                    )
                } else {
                    bridge
                        .login_account(&server_url, &username, &password)
                        .map_err(RegistrationError::other)
                }
            })
            .await;
        let _ = this.update_in(cx, |view, window, cx| {
            if view.account_submit_generation != generation {
                return;
            }
            if current_account_request_scope(view, cx) != scope {
                view.account_submit_generation = view.account_submit_generation.wrapping_add(1);
                view.account_policy_probe_generation =
                    view.account_policy_probe_generation.wrapping_add(1);
                view.account_busy = AccountBusyState::Idle;
                view.account_error = Some("The form has changed. Please submit again".to_owned());
                cx.notify();
                return;
            }
            view.account_submit_generation = view.account_submit_generation.wrapping_add(1);
            view.account_busy = AccountBusyState::Idle;
            match result {
                Ok(snapshot) => {
                    bump_account_form_revision(view);
                    view.account_snapshot = snapshot;
                    view.account_error = None;
                    if register_mode {
                        view.account_invite_code_input
                            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
                        view.account_invite_error = false;
                        view.account_register_mode = false;
                        apply_registration_mode(view, RegistrationMode::Unknown, window, cx);
                    }
                    let latest_settings = view.bridge.settings();
                    view.sync_settings_from_saved(latest_settings, window, cx);
                    view.refresh_snapshots(cx);
                    view.show_notice(
                        NoticeKind::Success,
                        if register_mode {
                            "Account registered and signed in"
                        } else {
                            "Signed in to the self-hosted server account"
                        },
                        cx,
                    );
                }
                Err(err) => {
                    if register_mode {
                        match err.kind {
                            RegistrationErrorKind::InviteCodeInvalid => {
                                bump_account_form_revision(view);
                                apply_registration_mode(view, RegistrationMode::Invite, window, cx);
                                view.account_invite_error = true;
                                view.account_error = Some(registration_error_guidance(&err));
                                let focus =
                                    view.account_invite_code_input.read(cx).focus_handle(cx);
                                window.focus(&focus, cx);
                            }
                            RegistrationErrorKind::RegistrationClosed => {
                                bump_account_form_revision(view);
                                apply_registration_mode(view, RegistrationMode::Closed, window, cx);
                                view.account_invite_error = false;
                                view.account_error = Some(registration_error_guidance(&err));
                            }
                            RegistrationErrorKind::Other => {
                                view.account_invite_error = false;
                                view.account_error = Some(registration_error_guidance(&err));
                            }
                        }
                    } else {
                        view.account_error = Some(registration_error_guidance(&err));
                    }
                }
            }
            cx.notify();
        });
    })
    .detach();
}
