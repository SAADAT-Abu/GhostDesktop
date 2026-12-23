//! @author kongweiguang

use ghostdesk_application::ports::storage::AppSettings;
use ghostdesk_domain::EndpointIdentity;
use ghostdesk_ui::{
    AssistAuthMode, InMemoryUiBridge, UiAppBridge,
    bridge::LoginScreenAccess,
    console::{
        NoticeKind,
        settings_login_screen::describe_login_screen_access,
        settings_view::security_tab::{
            SecurityAuthSectionPresentation, describe_security_auth_section,
            should_apply_unattended_password_result, unattended_password_button_label,
            unattended_password_placeholder, unattended_password_result_notice,
        },
    },
};

fn make_bridge() -> InMemoryUiBridge {
    let local = EndpointIdentity::parse("gd1local00001").expect("valid local endpoint");
    InMemoryUiBridge::new(local, Vec::new(), Vec::new(), AppSettings::default())
}

#[test]
fn only_matching_pending_operation_can_apply_result() {
    assert!(should_apply_unattended_password_result(Some(7), 7));
    assert!(!should_apply_unattended_password_result(Some(8), 7));
    assert!(!should_apply_unattended_password_result(None, 7));
}

#[test]
fn successful_write_and_clear_have_distinct_final_notices() {
    let (kind, text) = unattended_password_result_notice(false, &Ok(()));
    assert_eq!(kind, NoticeKind::Success);
    assert_eq!(text, "Unattended password saved");

    let (kind, text) = unattended_password_result_notice(true, &Ok(()));
    assert_eq!(kind, NoticeKind::Success);
    assert_eq!(text, "Unattended password cleared");
}

#[test]
fn failed_write_and_clear_preserve_actionable_error_and_retry_copy() {
    let (kind, text) =
        unattended_password_result_notice(false, &Err("Vault denied write".to_owned()));
    assert_eq!(kind, NoticeKind::Error);
    assert!(text.contains("Failed to save the unattended password"));
    assert!(text.contains("Vault denied write"));
    assert!(text.contains("Keep your input and retry"));

    let (kind, text) = unattended_password_result_notice(
        true,
        &Err("Previous credential still exists".to_owned()),
    );
    assert_eq!(kind, NoticeKind::Error);
    assert_eq!(
        text,
        "Failed to clear the unattended password: Previous credential still exists"
    );
    assert!(!text.contains("Keep your input and retry"));
}

#[test]
fn timeout_notice_does_not_duplicate_retry_prompt_and_busy_button_label_tracks_intent() {
    let (kind, text) = unattended_password_result_notice(
        false,
        &Err(
            "Service confirmation timed out: background system service did not respond in time"
                .to_owned(),
        ),
    );
    assert_eq!(kind, NoticeKind::Error);
    assert_eq!(
        text,
        "Failed to save the unattended password: Service confirmation timed out: background system service did not respond in time. Keep your input and retry"
    );
    assert_eq!(text.matches("Keep your input and retry").count(), 1);

    assert_eq!(
        unattended_password_button_label(false, false, false),
        "Save password"
    );
    assert_eq!(
        unattended_password_button_label(false, false, true),
        "Update password"
    );
    assert_eq!(
        unattended_password_button_label(false, true, false),
        "Save password"
    );
    assert_eq!(
        unattended_password_button_label(false, true, true),
        "Update password"
    );
    assert_eq!(
        unattended_password_button_label(true, false, false),
        "Saving…"
    );
    assert_eq!(
        unattended_password_button_label(true, false, true),
        "Saving…"
    );
    assert_eq!(
        unattended_password_button_label(true, true, false),
        "Clearing…"
    );
    assert_eq!(
        unattended_password_button_label(true, true, true),
        "Clearing…"
    );
}

#[test]
fn describe_security_auth_section_covers_full_policy_and_password_matrix() {
    assert_eq!(
        unattended_password_placeholder(false, 6),
        "Please enter an unattended password of at least 6 characters"
    );
    assert_eq!(
        unattended_password_placeholder(true, 6),
        "Enter a new password to update (at least 6 characters)"
    );

    for auth_mode in [
        AssistAuthMode::PinOnly,
        AssistAuthMode::UnattendedOnly,
        AssistAuthMode::Both,
    ] {
        for configured in [false, true] {
            let p = describe_security_auth_section(false, auth_mode, configured);
            assert_eq!(
                p,
                SecurityAuthSectionPresentation {
                    mode_controls_disabled: true,
                    subtitle: "Takes effect after enabling “Allow external device access”",
                    subtitle_is_warning: false,
                    show_password_section: false,
                    password_status_label: if configured {
                        "Unattended password set"
                    } else {
                        "No password set yet"
                    },
                    password_status_is_warning: false,
                    show_clear_button: false,
                    show_inactive_password_manage_row: configured,
                },
                "allow_incoming=false auth_mode={auth_mode:?} configured={configured}"
            );
            assert_eq!(
                p.show_inactive_password_manage_row,
                !p.show_password_section && configured
            );
        }
    }

    assert_eq!(
        describe_security_auth_section(true, AssistAuthMode::UnattendedOnly, false),
        SecurityAuthSectionPresentation {
            mode_controls_disabled: false,
            subtitle: "Choose temporary PIN only, unattended password only, or allow both for verifying access",
            subtitle_is_warning: false,
            show_password_section: true,
            password_status_label: "No password set yet; external devices cannot verify connections now",
            password_status_is_warning: true,
            show_clear_button: false,
            show_inactive_password_manage_row: false,
        }
    );

    assert_eq!(
        describe_security_auth_section(true, AssistAuthMode::UnattendedOnly, true),
        SecurityAuthSectionPresentation {
            mode_controls_disabled: false,
            subtitle: "Choose temporary PIN only, unattended password only, or allow both for verifying access",
            subtitle_is_warning: false,
            show_password_section: true,
            password_status_label: "Unattended password set",
            password_status_is_warning: false,
            show_clear_button: true,
            show_inactive_password_manage_row: false,
        }
    );

    assert_eq!(
        describe_security_auth_section(true, AssistAuthMode::Both, false),
        SecurityAuthSectionPresentation {
            mode_controls_disabled: false,
            subtitle: "Choose temporary PIN only, unattended password only, or allow both for verifying access",
            subtitle_is_warning: false,
            show_password_section: true,
            password_status_label: "No password set yet",
            password_status_is_warning: false,
            show_clear_button: false,
            show_inactive_password_manage_row: false,
        }
    );
    assert_eq!(
        describe_security_auth_section(true, AssistAuthMode::Both, true),
        SecurityAuthSectionPresentation {
            mode_controls_disabled: false,
            subtitle: "Choose temporary PIN only, unattended password only, or allow both for verifying access",
            subtitle_is_warning: false,
            show_password_section: true,
            password_status_label: "Unattended password set",
            password_status_is_warning: false,
            show_clear_button: true,
            show_inactive_password_manage_row: false,
        }
    );

    for configured in [false, true] {
        let p = describe_security_auth_section(true, AssistAuthMode::PinOnly, configured);
        assert_eq!(
            p,
            SecurityAuthSectionPresentation {
                mode_controls_disabled: false,
                subtitle: "Choose temporary PIN only, unattended password only, or allow both for verifying access",
                subtitle_is_warning: false,
                show_password_section: false,
                password_status_label: if configured {
                    "Unattended password set"
                } else {
                    "No password set yet"
                },
                password_status_is_warning: false,
                show_clear_button: false,
                show_inactive_password_manage_row: configured,
            }
        );
        assert!(
            !p.show_clear_button,
            "PinOnly should not show the in-section clear button"
        );
        assert_eq!(
            p.show_inactive_password_manage_row,
            !p.show_password_section && configured
        );
    }
}

#[test]
fn in_memory_bridge_validates_unattended_password_with_trim_and_char_count() {
    let bridge = make_bridge();
    assert!(!bridge.unattended_password_configured());

    for invalid in ["12345", "  12345  ", "caféé"] {
        let err = bridge
            .set_unattended_password(invalid)
            .expect_err("fewer than 6 characters (including multi-byte chars and whitespace padding) should be rejected");
        assert!(
            err.contains("at least 6 characters"),
            "unexpected error: {err}"
        );
        assert!(!bridge.unattended_password_configured());
    }

    bridge
        .set_unattended_password("résumé")
        .expect("6 Unicode characters should be accepted as a valid password");
    assert!(bridge.unattended_password_configured());

    bridge
        .set_unattended_password("abc")
        .expect_err("overly short update should fail");
    assert!(bridge.unattended_password_configured());

    bridge
        .set_unattended_password("   ")
        .expect("whitespace-only input should clear configuration");
    assert!(!bridge.unattended_password_configured());

    bridge
        .set_unattended_password("  secret  ")
        .expect("input meeting 6 chars after trimming should save");
    assert!(bridge.unattended_password_configured());
    bridge
        .set_unattended_password("")
        .expect("empty string should clear configuration");
    assert!(!bridge.unattended_password_configured());
}

#[test]
fn clear_unattended_password_with_operation_clears_secret_and_handles_auth_fallback() {
    let bridge = make_bridge();

    let mut prefs = bridge.ui_preferences();
    prefs.assist_auth_mode = AssistAuthMode::UnattendedOnly;
    bridge
        .save_ui_preferences(prefs)
        .expect("save initial auth mode");
    assert!(
        bridge
            .set_unattended_password_with_operation(1, "secret12")
            .expect("write with operation id should succeed")
    );
    assert!(bridge.unattended_password_configured());

    assert!(
        bridge
            .clear_unattended_password_with_operation(2, false)
            .expect("clear transaction should succeed synchronously")
    );
    assert!(!bridge.unattended_password_configured());
    assert_eq!(
        bridge.ui_preferences().assist_auth_mode,
        AssistAuthMode::PinOnly
    );

    let mut prefs = bridge.ui_preferences();
    prefs.assist_auth_mode = AssistAuthMode::Both;
    bridge.save_ui_preferences(prefs).expect("switch to Both");
    bridge
        .set_unattended_password_with_operation(3, "secret12")
        .expect("write password");
    assert!(
        bridge
            .clear_unattended_password_with_operation(4, false)
            .expect("clear transaction should succeed synchronously")
    );
    assert!(!bridge.unattended_password_configured());
    assert_eq!(
        bridge.ui_preferences().assist_auth_mode,
        AssistAuthMode::Both
    );

    bridge
        .set_unattended_password_with_operation(5, "secret12")
        .expect("write password again");
    assert!(
        bridge
            .clear_unattended_password_with_operation(6, true)
            .expect("explicit fallback clear transaction should succeed synchronously")
    );
    assert!(!bridge.unattended_password_configured());
    assert_eq!(
        bridge.ui_preferences().assist_auth_mode,
        AssistAuthMode::PinOnly
    );
}

#[test]
fn login_screen_access_needs_the_shared_password() {
    let off = LoginScreenAccess {
        supported: true,
        min_password_chars: 10,
        ..LoginScreenAccess::default()
    };
    assert_eq!(off.min_unattended_password_chars(), 6);
    assert!(!describe_login_screen_access(&off, false, false).can_toggle);
    assert!(describe_login_screen_access(&off, true, false).can_toggle);
    assert!(!describe_login_screen_access(&off, true, true).can_toggle);

    let from_terminal = LoginScreenAccess {
        enabled: true,
        ..off
    };
    assert_eq!(from_terminal.min_unattended_password_chars(), 6);
    assert!(describe_login_screen_access(&from_terminal, true, false).offer_shared_password);
    // Turning it off must stay possible without a password.
    assert!(describe_login_screen_access(&from_terminal, false, false).can_toggle);

    let shared = LoginScreenAccess {
        ticket: Some("gd1:abc".to_owned()),
        ..from_terminal
    };
    assert_eq!(shared.min_unattended_password_chars(), 10);
    assert!(!describe_login_screen_access(&shared, true, false).offer_shared_password);
}
