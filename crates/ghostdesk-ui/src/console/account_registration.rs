//! @author kongweiguang

use std::sync::Arc;

use gpui_kit::{Context, Window};

use crate::{
    bridge::{RegistrationError, RegistrationErrorKind, RegistrationMode},
    console::MainConsoleView,
};

pub const UNKNOWN_INVITE_PLACEHOLDER: &str = "Invite code (optional, only for invite registration)";
pub const INVITE_REQUIRED_PLACEHOLDER: &str = "Please enter an invite code";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountRequestScope {
    pub normalized_url: String,
    pub form_revision: u64,
}

pub fn normalize_account_server_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_owned()
}

pub fn account_request_scope_matches(
    scope: &AccountRequestScope,
    normalized_url: &str,
    form_revision: u64,
) -> bool {
    scope.form_revision == form_revision
        && scope.normalized_url == normalize_account_server_url(normalized_url)
}

pub fn registration_invite_code(mode: RegistrationMode, draft: &str) -> Option<String> {
    let trimmed = draft.trim();
    match mode {
        RegistrationMode::Open | RegistrationMode::Closed => None,
        RegistrationMode::Invite | RegistrationMode::Unknown if trimmed.is_empty() => None,
        RegistrationMode::Invite | RegistrationMode::Unknown => Some(trimmed.to_owned()),
    }
}

pub const fn registration_mode_clears_invite(mode: RegistrationMode) -> bool {
    matches!(mode, RegistrationMode::Open | RegistrationMode::Closed)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RegistrationPolicyPresentation {
    pub show_invite_code: bool,
    pub invite_code_required: bool,
    pub submit_blocked: bool,
    pub status_badge: Option<&'static str>,
    pub invite_placeholder: &'static str,
    pub invite_caption: Option<&'static str>,
    pub notice: Option<&'static str>,
}

pub fn registration_policy_presentation(mode: RegistrationMode) -> RegistrationPolicyPresentation {
    match mode {
        RegistrationMode::Open => RegistrationPolicyPresentation {
            show_invite_code: false,
            invite_code_required: false,
            submit_blocked: false,
            status_badge: Some("This server has open registration"),
            invite_placeholder: UNKNOWN_INVITE_PLACEHOLDER,
            invite_caption: None,
            notice: None,
        },
        RegistrationMode::Invite => RegistrationPolicyPresentation {
            show_invite_code: true,
            invite_code_required: true,
            submit_blocked: false,
            status_badge: Some("Invite registration"),
            invite_placeholder: INVITE_REQUIRED_PLACEHOLDER,
            invite_caption: Some(
                "This server requires an invite code. Please contact the administrator",
            ),
            notice: None,
        },
        RegistrationMode::Closed => RegistrationPolicyPresentation {
            show_invite_code: false,
            invite_code_required: false,
            submit_blocked: true,
            status_badge: Some("Registration closed"),
            invite_placeholder: UNKNOWN_INVITE_PLACEHOLDER,
            invite_caption: None,
            notice: Some(
                "This server has closed new account registration. Existing accounts can sign in directly",
            ),
        },
        RegistrationMode::Unknown => RegistrationPolicyPresentation {
            show_invite_code: true,
            invite_code_required: false,
            submit_blocked: false,
            status_badge: None,
            invite_placeholder: UNKNOWN_INVITE_PLACEHOLDER,
            invite_caption: Some("Leave empty for older servers; fill in for invite registration"),
            notice: None,
        },
    }
}

pub fn registration_error_guidance(error: &RegistrationError) -> String {
    let retry = error
        .retry_after_secs
        .map(|secs| format!(", please retry in {secs} s"))
        .unwrap_or_default();
    match error.kind {
        RegistrationErrorKind::InviteCodeInvalid => {
            format!(
                "The invite code is invalid or expired. Please contact the administrator and retry{retry}"
            )
        }
        RegistrationErrorKind::RegistrationClosed => {
            format!(
                "This server has closed registration. Please sign in with an existing account{retry}"
            )
        }
        RegistrationErrorKind::Other => sanitize_account_error_message(&error.message),
    }
}

fn sanitize_account_error_message(message: &str) -> String {
    let trimmed = message.trim();
    let lower = trimmed.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    let has_raw_identifier = trimmed
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token.contains('_') && token.chars().any(|ch| ch.is_ascii_alphabetic()));
    let is_raw_single_token =
        !trimmed.is_empty() && trimmed.is_ascii() && !trimmed.chars().any(char::is_whitespace);
    if compact.contains("forbidden")
        || compact.contains("inputinjection")
        || compact.contains("invitecode")
        || compact.contains("registrationclosed")
        || compact.contains("password")
        || compact.contains("passwd")
        || trimmed.contains(".env")
        || has_raw_identifier
        || is_raw_single_token
    {
        "The operation did not complete. Please check the server and account info and retry"
            .to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn validate_registration_submission(
    mode: RegistrationMode,
    invite_code: Option<&str>,
) -> Result<(), String> {
    let presentation = registration_policy_presentation(mode);
    if presentation.submit_blocked {
        return Err("This server has closed new account registration. Existing accounts can sign in directly".to_owned());
    }
    if presentation.invite_code_required
        && invite_code.map(str::trim).unwrap_or_default().is_empty()
    {
        return Err(
            "This server uses invite registration. Please enter an invite code first".to_owned(),
        );
    }
    Ok(())
}

pub(crate) fn apply_registration_mode(
    view: &mut MainConsoleView,
    mode: RegistrationMode,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    view.account_registration_mode = mode;
    if registration_mode_clears_invite(mode) {
        clear_invite_draft(view, window, cx);
    }
    let placeholder = registration_policy_presentation(mode).invite_placeholder;
    view.account_invite_code_input.update(cx, |input, cx| {
        input.set_placeholder(placeholder, window, cx)
    });
    cx.notify();
}

fn clear_invite_draft(
    view: &mut MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    view.account_invite_code_input
        .update(cx, |input, cx| input.set_value(String::new(), window, cx));
    view.account_invite_error = false;
}

pub(crate) fn current_account_request_scope(
    view: &MainConsoleView,
    cx: &Context<MainConsoleView>,
) -> AccountRequestScope {
    let input = view.server_url_input.read(cx).value();
    let effective = if input.trim().is_empty() {
        effective_server_url(view)
    } else {
        input.to_string()
    };
    AccountRequestScope {
        normalized_url: normalize_account_server_url(&effective),
        form_revision: view.account_form_revision,
    }
}

pub(crate) fn bump_account_form_revision(view: &mut MainConsoleView) {
    view.account_form_revision = view.account_form_revision.wrapping_add(1);
    view.account_policy_probe_generation = view.account_policy_probe_generation.wrapping_add(1);
}

pub(crate) fn trigger_registration_policy_probe(
    view: &mut MainConsoleView,
    debounce_ms: u64,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.account_busy.is_busy() {
        return;
    }
    view.account_policy_probe_generation = view.account_policy_probe_generation.wrapping_add(1);
    let generation = view.account_policy_probe_generation;
    if !view.account_register_mode {
        return;
    }
    let scope = current_account_request_scope(view, cx);
    let server_url = scope.normalized_url.clone();
    apply_registration_mode(view, RegistrationMode::Unknown, window, cx);
    if server_url.is_empty() {
        return;
    }
    let bridge = Arc::clone(&view.bridge);
    let url = server_url;
    cx.spawn(async move |this, cx| {
        if debounce_ms > 0 {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(debounce_ms))
                .await;
        }
        let still_current = this
            .update(cx, |view, cx| {
                view.account_policy_probe_generation == generation
                    && view.account_register_mode
                    && !view.account_busy.is_busy()
                    && current_account_request_scope(view, cx) == scope
            })
            .unwrap_or(false);
        if !still_current {
            return;
        }
        let result = cx
            .background_executor()
            .spawn(async move { bridge.probe_server_registration_policy(&url) })
            .await;
        let _ = this.update_in(cx, |view, window, cx| {
            if view.account_policy_probe_generation != generation
                || !view.account_register_mode
                || view.account_busy.is_busy()
                || current_account_request_scope(view, cx) != scope
            {
                return;
            }
            let mode = result
                .as_ref()
                .map(|probe| probe.registration_mode)
                .unwrap_or(RegistrationMode::Unknown);
            apply_registration_mode(view, mode, window, cx);
        });
    })
    .detach();
}

pub(crate) fn on_server_url_changed(
    view: &mut MainConsoleView,
    new_url: String,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.account_busy.is_busy() {
        return;
    }
    bump_account_form_revision(view);
    if new_url != view.account_last_server_url {
        view.account_last_server_url = new_url;
        clear_invite_draft(view, window, cx);
        view.account_error = None;
    }
    if view.account_register_mode {
        trigger_registration_policy_probe(view, 350, window, cx);
    } else {
        view.account_policy_probe_generation = view.account_policy_probe_generation.wrapping_add(1);
        apply_registration_mode(view, RegistrationMode::Unknown, window, cx);
    }
}

pub(crate) fn toggle_register_mode(
    view: &mut MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.account_busy.is_busy() {
        return;
    }
    bump_account_form_revision(view);
    view.account_register_mode = !view.account_register_mode;
    view.account_error = None;
    view.account_invite_error = false;
    if view.account_register_mode {
        trigger_registration_policy_probe(view, 0, window, cx);
    } else {
        view.account_policy_probe_generation = view.account_policy_probe_generation.wrapping_add(1);
        clear_invite_draft(view, window, cx);
        apply_registration_mode(view, RegistrationMode::Unknown, window, cx);
    }
    cx.notify();
}

pub(crate) fn effective_server_url(view: &MainConsoleView) -> String {
    let from_prefs = view.ui_prefs.server_url.trim();
    if !from_prefs.is_empty() {
        from_prefs.to_owned()
    } else {
        view.account_snapshot.server_url.trim().to_owned()
    }
}
