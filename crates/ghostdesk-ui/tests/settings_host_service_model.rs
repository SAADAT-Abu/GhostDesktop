//! @author kongweiguang

use ghostdesk_ui::{
    HostServiceStatusSnapshot, ThemeTokens,
    console::settings_host_service::{
        HostServiceActionKind, HostServiceActionPresentation, HostServiceTone,
        describe_host_service_setting, host_service_status_colors,
    },
    contrast_ratio,
};
use gpui_kit::px;

fn service_status(
    supported: bool,
    installed: bool,
    running: bool,
    delegated_active: bool,
    ipc_online: bool,
    starting: bool,
) -> HostServiceStatusSnapshot {
    HostServiceStatusSnapshot {
        supported,
        installed,
        running,
        delegated_active,
        ipc_online,
        starting,
        stopping: false,
        ipc_connection_failed: false,
        desired_config_revision: 0,
        synced_config_revision: 0,
    }
}

#[test]
fn healthy_delegated_online_row_shows_running_status_and_subtle_disable_action() {
    let status = service_status(true, true, true, true, true, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Running");
    assert_eq!(row.tone, HostServiceTone::Success);
    assert!(
        row.action.is_none(),
        "default healthy running state must never expose a prominent primary button that misleads users into disabling the default service"
    );
    assert_eq!(
        row.secondary_action,
        Some(HostServiceActionPresentation {
            kind: HostServiceActionKind::Disable,
            label: "Disable…",
            busy_label: "Disabling…",
            primary: false,
            disabled: false,
        })
    );

    let busy = describe_host_service_setting(&status, Some(HostServiceActionKind::Disable))
        .expect("Windows supported row should be visible");
    let busy_secondary = busy
        .secondary_action
        .expect("secondary disable button should remain visible in disabled state while busy");
    assert!(busy_secondary.disabled);
    assert_eq!(busy_secondary.kind, HostServiceActionKind::Disable);
}

#[test]
fn starting_row_shows_progress_without_action_buttons() {
    let status = service_status(true, true, true, true, false, true);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Starting…");
    assert_eq!(row.tone, HostServiceTone::Muted);
    assert!(row.action.is_none());
    assert!(row.secondary_action.is_none());

    let running = service_status(true, true, true, true, true, false);
    let running_row = describe_host_service_setting(&running, None)
        .expect("Windows supported row should be visible");
    assert_eq!(running_row.status_label, "Running");
    assert_ne!(row.status_label, running_row.status_label);
}

#[test]
fn stopping_row_shows_progress_without_action_buttons() {
    let mut status = service_status(true, true, true, true, true, false);
    status.stopping = true;
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Disabling…");
    assert_eq!(row.tone, HostServiceTone::Muted);
    assert!(row.action.is_none());
    assert!(row.secondary_action.is_none());
}

#[test]
fn failed_ipc_connection_shows_error_status_with_retry_connect_action() {
    let mut status = service_status(true, true, true, true, false, false);
    status.ipc_connection_failed = true;
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Connection error");
    assert_eq!(row.tone, HostServiceTone::Warning);
    let action = row
        .action
        .expect("connection error must provide a retry connection button");
    assert_eq!(action.kind, HostServiceActionKind::RetryConnect);
    assert_eq!(action.label, "Retry connection");
    assert!(!action.primary);
    assert!(!action.disabled);
    assert_eq!(
        row.secondary_action,
        Some(HostServiceActionPresentation {
            kind: HostServiceActionKind::Disable,
            label: "Disable…",
            busy_label: "Disabling…",
            primary: false,
            disabled: false,
        })
    );

    let busy = describe_host_service_setting(&status, Some(HostServiceActionKind::RetryConnect))
        .expect("Windows supported row should be visible");
    assert_eq!(busy.status_label, "Connection error");
    assert!(
        busy.action
            .expect("button should remain while busy")
            .disabled
    );
    assert!(
        busy.secondary_action
            .expect("secondary button should also be disabled while busy")
            .disabled
    );
}

#[test]
fn delegated_but_offline_row_offers_subtle_retry_connect_action() {
    let status = service_status(true, true, true, true, false, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Connecting…");
    assert_eq!(row.tone, HostServiceTone::Muted);
    let action = row
        .action
        .expect("offline delegated state must provide a retry connection button");
    assert_eq!(action.kind, HostServiceActionKind::RetryConnect);
    assert_eq!(action.label, "Retry connection");
    assert!(
        !action.primary,
        "retry connection should be a subtle ghost button"
    );
    assert!(!action.disabled);
    assert!(
        row.secondary_action.is_none(),
        "connecting transient state should not expose secondary disable button before connection error is determined"
    );

    let busy = describe_host_service_setting(&status, Some(HostServiceActionKind::RetryConnect))
        .expect("Windows supported row should be visible");
    let busy_action = busy
        .action
        .expect("button should remain visible in disabled state while busy");
    assert!(busy_action.disabled);
}

#[test]
fn running_but_not_delegated_row_prompts_restart_to_take_effect() {
    let status = service_status(true, true, true, false, false, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Restart required");
    assert_eq!(row.tone, HostServiceTone::Warning);
    let action = row
        .action
        .expect("restart-required state must provide a primary button");
    assert_eq!(action.kind, HostServiceActionKind::Enable);
    assert_eq!(action.label, "Restart to apply");
    assert_eq!(action.busy_label, "Restarting…");
    assert!(action.primary);
    assert!(!action.disabled);
    assert_eq!(
        row.secondary_action,
        Some(HostServiceActionPresentation {
            kind: HostServiceActionKind::Disable,
            label: "Disable…",
            busy_label: "Disabling…",
            primary: false,
            disabled: false,
        })
    );

    let busy = describe_host_service_setting(&status, Some(HostServiceActionKind::Enable))
        .expect("Windows supported row should be visible");
    let busy_action = busy
        .action
        .expect("primary restart-to-apply button should remain while busy");
    assert!(busy_action.disabled);
    assert_eq!(busy_action.busy_label, "Restarting…");
    let busy_secondary = busy
        .secondary_action
        .expect("secondary disable button should remain and be disabled while busy");
    assert!(busy_secondary.disabled);
    assert_eq!(busy_secondary.kind, HostServiceActionKind::Disable);
}

#[test]
fn installed_stopped_row_offers_primary_start_service_button() {
    let status = service_status(true, true, false, false, false, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Stopped");
    assert_eq!(row.tone, HostServiceTone::Warning);
    let action = row
        .action
        .expect("stopped state should provide a start service button");
    assert_eq!(action.kind, HostServiceActionKind::Enable);
    assert_eq!(action.label, "Start service");
    assert!(action.primary);

    let busy = describe_host_service_setting(&status, Some(HostServiceActionKind::Enable))
        .expect("Windows supported row should be visible");
    let busy_action = busy
        .action
        .expect("button should remain visible in disabled state while busy");
    assert!(busy_action.disabled);
    assert_eq!(busy_action.busy_label, "Starting…");
    assert!(row.secondary_action.is_none());
}

#[test]
fn installed_stopped_while_delegated_offers_start_and_disable_actions() {
    let status = service_status(true, true, false, true, false, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Stopped");
    assert_eq!(row.tone, HostServiceTone::Warning);
    let action = row
        .action
        .expect("stopped state should provide a start service button");
    assert_eq!(action.kind, HostServiceActionKind::Enable);
    assert_eq!(action.label, "Start service");
    assert!(action.primary);
    assert_eq!(
        row.secondary_action,
        Some(HostServiceActionPresentation {
            kind: HostServiceActionKind::Disable,
            label: "Disable…",
            busy_label: "Disabling…",
            primary: false,
            disabled: false,
        })
    );
}

#[test]
fn uninstalled_while_delegated_prompts_switch_back_to_normal_mode() {
    let status = service_status(true, false, false, true, false, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Uninstalled (restart required)");
    assert_eq!(row.tone, HostServiceTone::Warning);
    assert_eq!(
        row.action,
        Some(HostServiceActionPresentation {
            kind: HostServiceActionKind::Disable,
            label: "Switch back to normal mode",
            busy_label: "Switching…",
            primary: true,
            disabled: false,
        })
    );
    assert!(row.secondary_action.is_none());

    let busy = describe_host_service_setting(&status, Some(HostServiceActionKind::Disable))
        .expect("Windows supported row should be visible");
    let busy_action = busy
        .action
        .expect("switch-back-to-normal-mode button should remain while busy");
    assert!(busy_action.disabled);
    assert_eq!(busy_action.busy_label, "Switching…");
}

#[test]
fn not_installed_row_offers_primary_enable_system_service_button() {
    let status = service_status(true, false, false, false, false, false);
    let row = describe_host_service_setting(&status, None)
        .expect("Windows supported row should be visible");
    assert_eq!(row.status_label, "Not installed");
    assert_eq!(row.tone, HostServiceTone::Muted);
    let action = row
        .action
        .expect("not-installed state should provide an enable system service button");
    assert_eq!(action.kind, HostServiceActionKind::Enable);
    assert_eq!(action.label, "Enable system service");
    assert!(action.primary);
}

#[test]
fn unsupported_platform_hides_row_completely() {
    let status = service_status(false, false, false, false, false, false);
    assert_eq!(describe_host_service_setting(&status, None), None);
}

#[test]
fn host_service_status_text_meets_wcag_aa_contrast_in_both_themes() {
    for dark in [false, true] {
        let theme = ThemeTokens::from_dark(dark, px(16.0));
        let (warn_dot, warn_text) = host_service_status_colors(HostServiceTone::Warning, theme);
        assert_eq!(warn_dot, theme.warning);
        assert_eq!(warn_text, theme.foreground);

        for tone in [
            HostServiceTone::Success,
            HostServiceTone::Warning,
            HostServiceTone::Muted,
        ] {
            let (_dot, text) = host_service_status_colors(tone, theme);
            let ratio = contrast_ratio(text, theme.surface_subtle);
            assert!(
                ratio >= 4.5,
                "dark={dark} tone={tone:?} contrast={ratio:.2} must meet WCAG AA 4.5:1"
            );
        }
    }
}
