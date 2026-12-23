//! @author kongweiguang

use ghostdesk_ui::{
    AssistAuthMode, HostServiceStatusSnapshot,
    console::{
        quick_assist_local::{
            DelegatedHostReadiness, LocalAssistCardPresentation, LocalAssistPrimaryAction,
            LocalAssistStatusTone, PAUSED_TICKET_COPY_SUCCESS_NOTICE,
            classify_delegated_host_readiness, copy_guard_rejection_notice,
            describe_local_assist_card, is_valid_share_ticket, is_valid_temporary_pin,
            ticket_copy_guard_rejection_notice,
        },
        settings_view::auto_start_setting_description,
    },
};

const EXPECTED_PAUSED_BANNER_TEXT: &str = "External temporary PINs and the unattended password are paused; only authorized trusted devices can connect to this computer. This computer's ticket only provides the direct address and node identity, with no access authorization";

fn host_service_snapshot(
    supported: bool,
    installed: bool,
    running: bool,
    delegated_active: bool,
    starting: bool,
    stopping: bool,
) -> HostServiceStatusSnapshot {
    HostServiceStatusSnapshot {
        supported,
        installed,
        running,
        delegated_active,
        ipc_online: false,
        starting,
        stopping,
        ipc_connection_failed: false,
        desired_config_revision: 0,
        synced_config_revision: 0,
    }
}

#[test]
fn describe_local_assist_card_covers_all_12_combinations() {
    let cases = [
        (
            true,
            AssistAuthMode::PinOnly,
            false,
            LocalAssistCardPresentation {
                status_tag: "Accepting connections",
                status_tone: LocalAssistStatusTone::Ready,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: false,
                paused_banner_text: "",
                show_temp_pin_block: true,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: false,
                refresh_pin_disabled: false,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: false,
            },
        ),
        (
            true,
            AssistAuthMode::PinOnly,
            true,
            LocalAssistCardPresentation {
                status_tag: "Accepting connections",
                status_tone: LocalAssistStatusTone::Ready,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: false,
                paused_banner_text: "",
                show_temp_pin_block: true,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: false,
                refresh_pin_disabled: false,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: false,
            },
        ),
        (
            true,
            AssistAuthMode::UnattendedOnly,
            false,
            LocalAssistCardPresentation {
                status_tag: "Password needed",
                status_tone: LocalAssistStatusTone::Warning,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: false,
                paused_banner_text: "",
                show_temp_pin_block: false,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: true,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::GoToSecuritySettings,
                primary_button_label: "Go to security settings",
                primary_button_disabled: false,
            },
        ),
        (
            true,
            AssistAuthMode::UnattendedOnly,
            true,
            LocalAssistCardPresentation {
                status_tag: "Accepting connections",
                status_tone: LocalAssistStatusTone::Ready,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: false,
                paused_banner_text: "",
                show_temp_pin_block: false,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: true,
                unattended_only_ready: true,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::CopyTicketOnly,
                primary_button_label: "Copy assist ticket",
                primary_button_disabled: false,
            },
        ),
        (
            true,
            AssistAuthMode::Both,
            false,
            LocalAssistCardPresentation {
                status_tag: "Accepting connections",
                status_tone: LocalAssistStatusTone::Ready,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: false,
                paused_banner_text: "",
                show_temp_pin_block: true,
                temp_pin_secondary_note: Some("No unattended password set"),
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: false,
                refresh_pin_disabled: false,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: false,
            },
        ),
        (
            true,
            AssistAuthMode::Both,
            true,
            LocalAssistCardPresentation {
                status_tag: "Accepting connections",
                status_tone: LocalAssistStatusTone::Ready,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: false,
                paused_banner_text: "",
                show_temp_pin_block: true,
                temp_pin_secondary_note: Some("Unattended password also supported"),
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: false,
                refresh_pin_disabled: false,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: false,
            },
        ),
        (
            false,
            AssistAuthMode::PinOnly,
            false,
            LocalAssistCardPresentation {
                status_tag: "Paused",
                status_tone: LocalAssistStatusTone::Muted,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: true,
                paused_banner_text: EXPECTED_PAUSED_BANNER_TEXT,
                show_temp_pin_block: true,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: true,
            },
        ),
        (
            false,
            AssistAuthMode::PinOnly,
            true,
            LocalAssistCardPresentation {
                status_tag: "Paused",
                status_tone: LocalAssistStatusTone::Muted,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: true,
                paused_banner_text: EXPECTED_PAUSED_BANNER_TEXT,
                show_temp_pin_block: true,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: true,
            },
        ),
        (
            false,
            AssistAuthMode::UnattendedOnly,
            false,
            LocalAssistCardPresentation {
                status_tag: "Paused",
                status_tone: LocalAssistStatusTone::Muted,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: true,
                paused_banner_text: EXPECTED_PAUSED_BANNER_TEXT,
                show_temp_pin_block: false,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: true,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::GoToSecuritySettings,
                primary_button_label: "Go to security settings",
                primary_button_disabled: true,
            },
        ),
        (
            false,
            AssistAuthMode::UnattendedOnly,
            true,
            LocalAssistCardPresentation {
                status_tag: "Paused",
                status_tone: LocalAssistStatusTone::Muted,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: true,
                paused_banner_text: EXPECTED_PAUSED_BANNER_TEXT,
                show_temp_pin_block: false,
                temp_pin_secondary_note: None,
                show_unattended_only_slot: true,
                unattended_only_ready: true,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::CopyTicketOnly,
                primary_button_label: "Copy assist ticket",
                primary_button_disabled: true,
            },
        ),
        (
            false,
            AssistAuthMode::Both,
            false,
            LocalAssistCardPresentation {
                status_tag: "Paused",
                status_tone: LocalAssistStatusTone::Muted,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: true,
                paused_banner_text: EXPECTED_PAUSED_BANNER_TEXT,
                show_temp_pin_block: true,
                temp_pin_secondary_note: Some("No unattended password set"),
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: true,
            },
        ),
        (
            false,
            AssistAuthMode::Both,
            true,
            LocalAssistCardPresentation {
                status_tag: "Paused",
                status_tone: LocalAssistStatusTone::Muted,
                host_service_ready: true,
                host_service_banner_text: None,
                show_paused_banner: true,
                paused_banner_text: EXPECTED_PAUSED_BANNER_TEXT,
                show_temp_pin_block: true,
                temp_pin_secondary_note: Some("Unattended password also supported"),
                show_unattended_only_slot: false,
                unattended_only_ready: false,
                show_credential_initializing_hint: false,
                copy_ticket_disabled: false,
                copy_pin_disabled: true,
                refresh_pin_disabled: true,
                primary_action: LocalAssistPrimaryAction::CopyShareBundle,
                primary_button_label: "Copy share invite",
                primary_button_disabled: true,
            },
        ),
    ];

    let local_host = HostServiceStatusSnapshot::default();
    for (allow_incoming, auth_mode, unattended_configured, expected) in cases {
        let actual = describe_local_assist_card(
            allow_incoming,
            auth_mode,
            unattended_configured,
            true,
            true,
            &local_host,
        );
        assert_eq!(
            actual, expected,
            "allow_incoming={allow_incoming}, auth_mode={auth_mode:?}, unattended_configured={unattended_configured}"
        );
    }
}

#[test]
fn credential_validators_reject_placeholders_and_accept_ready_values() {
    assert!(is_valid_temporary_pin("000000"));
    assert!(is_valid_temporary_pin("847291"));
    for invalid_pin in [
        "",
        "------",
        "12345",
        "1234567",
        "12345a",
        " 12345",
        "\u{FF11}\u{FF12}\u{FF13}\u{FF14}\u{FF15}\u{FF16}",
    ] {
        assert!(
            !is_valid_temporary_pin(invalid_pin),
            "placeholder or invalid PIN must be rejected: {invalid_pin:?}"
        );
    }

    assert!(is_valid_share_ticket("gd1:local0000"));
    assert!(is_valid_share_ticket("  gd1:abc  "));
    assert!(is_valid_share_ticket("abcdefgh"));
    for invalid_ticket in [
        "",
        "   ",
        "------",
        "---",
        "gd1:ab...cd",
        "gd1:ab…cd",
        "Generating...",
        "short",
    ] {
        assert!(
            !is_valid_share_ticket(invalid_ticket),
            "placeholder or invalid ticket must be rejected: {invalid_ticket:?}"
        );
    }
}

#[test]
fn unready_credentials_disable_copy_and_share_while_keeping_security_settings_enabled() {
    let pin_ready = is_valid_temporary_pin("------");
    let ticket_ready = is_valid_share_ticket("------");
    assert!(!pin_ready);
    assert!(!ticket_ready);

    let local_host = HostServiceStatusSnapshot::default();

    let pin_pending = describe_local_assist_card(
        true,
        AssistAuthMode::PinOnly,
        false,
        pin_ready,
        true,
        &local_host,
    );
    assert!(pin_pending.show_credential_initializing_hint);
    assert!(!pin_pending.copy_ticket_disabled);
    assert!(pin_pending.copy_pin_disabled);
    assert!(!pin_pending.refresh_pin_disabled);
    assert_eq!(
        pin_pending.primary_action,
        LocalAssistPrimaryAction::CopyShareBundle
    );
    assert!(pin_pending.primary_button_disabled);

    let ticket_pending = describe_local_assist_card(
        true,
        AssistAuthMode::PinOnly,
        false,
        true,
        ticket_ready,
        &local_host,
    );
    assert!(!ticket_pending.show_credential_initializing_hint);
    assert!(ticket_pending.copy_ticket_disabled);
    assert!(!ticket_pending.copy_pin_disabled);
    assert!(!ticket_pending.refresh_pin_disabled);
    assert!(ticket_pending.primary_button_disabled);

    let both_pending = describe_local_assist_card(
        true,
        AssistAuthMode::Both,
        true,
        pin_ready,
        is_valid_share_ticket("gd1:ab...cd"),
        &local_host,
    );
    assert!(both_pending.show_credential_initializing_hint);
    assert!(both_pending.copy_ticket_disabled);
    assert!(both_pending.copy_pin_disabled);
    assert!(!both_pending.refresh_pin_disabled);
    assert!(both_pending.primary_button_disabled);

    let unattended_waiting_ticket = describe_local_assist_card(
        true,
        AssistAuthMode::UnattendedOnly,
        true,
        pin_ready,
        ticket_ready,
        &local_host,
    );
    assert!(!unattended_waiting_ticket.show_credential_initializing_hint);
    assert!(unattended_waiting_ticket.copy_ticket_disabled);
    assert!(unattended_waiting_ticket.copy_pin_disabled);
    assert!(unattended_waiting_ticket.refresh_pin_disabled);
    assert_eq!(
        unattended_waiting_ticket.primary_action,
        LocalAssistPrimaryAction::CopyTicketOnly
    );
    assert!(unattended_waiting_ticket.primary_button_disabled);

    let unattended_ready_without_pin = describe_local_assist_card(
        true,
        AssistAuthMode::UnattendedOnly,
        true,
        pin_ready,
        true,
        &local_host,
    );
    assert!(!unattended_ready_without_pin.copy_ticket_disabled);
    assert!(!unattended_ready_without_pin.primary_button_disabled);

    let goto_settings = describe_local_assist_card(
        true,
        AssistAuthMode::UnattendedOnly,
        false,
        pin_ready,
        ticket_ready,
        &local_host,
    );
    assert!(!goto_settings.show_credential_initializing_hint);
    assert!(goto_settings.copy_ticket_disabled);
    assert!(goto_settings.copy_pin_disabled);
    assert!(goto_settings.refresh_pin_disabled);
    assert_eq!(
        goto_settings.primary_action,
        LocalAssistPrimaryAction::GoToSecuritySettings
    );
    assert!(
        !goto_settings.primary_button_disabled,
        "going to security settings must not be blocked by placeholder credential state"
    );

    let paused_goto = describe_local_assist_card(
        false,
        AssistAuthMode::UnattendedOnly,
        false,
        pin_ready,
        ticket_ready,
        &local_host,
    );
    assert!(!paused_goto.show_credential_initializing_hint);
    assert!(paused_goto.primary_button_disabled);
}

#[test]
fn delegated_host_readiness_gates_status_and_copy_actions_honestly() {
    let non_delegated_installed = host_service_snapshot(true, true, true, false, false, false);
    assert_eq!(
        classify_delegated_host_readiness(&non_delegated_installed),
        DelegatedHostReadiness::NotDelegated
    );
    assert_eq!(
        copy_guard_rejection_notice(true, &non_delegated_installed),
        None
    );
    let local_card = describe_local_assist_card(
        true,
        AssistAuthMode::PinOnly,
        false,
        true,
        true,
        &non_delegated_installed,
    );
    assert_eq!(local_card.status_tag, "Accepting connections");
    assert_eq!(local_card.status_tone, LocalAssistStatusTone::Ready);
    assert!(local_card.host_service_ready);
    assert_eq!(local_card.host_service_banner_text, None);
    assert!(!local_card.copy_ticket_disabled);
    assert!(!local_card.copy_pin_disabled);
    assert!(!local_card.refresh_pin_disabled);
    assert!(!local_card.primary_button_disabled);

    let delegated_ready = HostServiceStatusSnapshot {
        ipc_online: true,
        desired_config_revision: 4,
        synced_config_revision: 4,
        ..host_service_snapshot(true, true, true, true, false, false)
    };
    assert_eq!(
        classify_delegated_host_readiness(&delegated_ready),
        DelegatedHostReadiness::Ready
    );
    assert_eq!(copy_guard_rejection_notice(true, &delegated_ready), None);
    let ready_card = describe_local_assist_card(
        true,
        AssistAuthMode::Both,
        true,
        true,
        true,
        &delegated_ready,
    );
    assert_eq!(ready_card.status_tag, "Accepting connections");
    assert_eq!(ready_card.status_tone, LocalAssistStatusTone::Ready);
    assert!(ready_card.host_service_ready);
    assert_eq!(ready_card.host_service_banner_text, None);
    assert!(!ready_card.copy_ticket_disabled);
    assert!(!ready_card.copy_pin_disabled);
    assert!(!ready_card.primary_button_disabled);

    let offline_cases = [
        (
            "stopped",
            host_service_snapshot(true, true, false, true, false, false),
        ),
        (
            "stopping",
            host_service_snapshot(true, true, false, true, false, true),
        ),
        (
            "uninstalled_while_delegated",
            host_service_snapshot(true, false, false, true, false, false),
        ),
    ];
    for (name, snap) in offline_cases {
        assert_eq!(
            classify_delegated_host_readiness(&snap),
            DelegatedHostReadiness::Offline,
            "case={name}"
        );
        assert!(
            copy_guard_rejection_notice(true, &snap).is_some(),
            "case={name} must block click-to-copy"
        );
        let card =
            describe_local_assist_card(true, AssistAuthMode::PinOnly, false, true, true, &snap);
        assert_ne!(
            card.status_tag, "Accepting connections",
            "case={name} must not falsely report accepting connections"
        );
        assert_eq!(card.status_tag, "Service offline", "case={name}");
        assert_eq!(card.status_tone, LocalAssistStatusTone::Warning);
        assert!(!card.host_service_ready);
        assert!(card.host_service_banner_text.is_some());
        assert!(card.copy_ticket_disabled);
        assert!(card.copy_pin_disabled);
        assert!(card.refresh_pin_disabled);
        assert!(card.primary_button_disabled);
    }

    let disconnected_or_rejected = HostServiceStatusSnapshot {
        ipc_connection_failed: true,
        ..host_service_snapshot(true, true, true, true, false, false)
    };
    assert_eq!(
        classify_delegated_host_readiness(&disconnected_or_rejected),
        DelegatedHostReadiness::Disconnected
    );
    assert!(copy_guard_rejection_notice(true, &disconnected_or_rejected).is_some());
    for auth_mode in [
        AssistAuthMode::PinOnly,
        AssistAuthMode::Both,
        AssistAuthMode::UnattendedOnly,
    ] {
        let card = describe_local_assist_card(
            true,
            auth_mode,
            true,
            true,
            true,
            &disconnected_or_rejected,
        );
        assert_eq!(
            card.status_tag, "Service disconnected",
            "auth_mode={auth_mode:?}"
        );
        assert_eq!(card.status_tone, LocalAssistStatusTone::Warning);
        assert!(!card.host_service_ready);
        assert!(card.host_service_banner_text.is_some());
        assert!(card.copy_ticket_disabled);
        assert!(card.copy_pin_disabled);
        assert!(card.refresh_pin_disabled);
        assert!(card.primary_button_disabled);
    }

    let connecting_cases = [
        (
            "starting",
            host_service_snapshot(true, true, true, true, true, false),
        ),
        (
            "connecting_or_restarting",
            host_service_snapshot(true, true, true, true, false, false),
        ),
        (
            "syncing_config_revision",
            HostServiceStatusSnapshot {
                ipc_online: true,
                desired_config_revision: 5,
                synced_config_revision: 4,
                ..host_service_snapshot(true, true, true, true, false, false)
            },
        ),
    ];
    for (name, snap) in connecting_cases {
        assert_eq!(
            classify_delegated_host_readiness(&snap),
            DelegatedHostReadiness::Connecting,
            "case={name}"
        );
        assert!(copy_guard_rejection_notice(true, &snap).is_some());
        let card = describe_local_assist_card(
            true,
            AssistAuthMode::UnattendedOnly,
            true,
            true,
            true,
            &snap,
        );
        assert_eq!(card.status_tag, "Connecting to service", "case={name}");
        assert_eq!(card.status_tone, LocalAssistStatusTone::Muted);
        assert!(!card.host_service_ready);
        assert!(card.host_service_banner_text.is_some());
        assert!(card.copy_ticket_disabled);
        assert!(card.copy_pin_disabled);
        assert!(card.refresh_pin_disabled);
        assert!(card.primary_button_disabled);
    }

    let goto_while_offline = describe_local_assist_card(
        true,
        AssistAuthMode::UnattendedOnly,
        false,
        true,
        true,
        &disconnected_or_rejected,
    );
    assert_eq!(goto_while_offline.status_tag, "Service disconnected");
    assert!(goto_while_offline.copy_ticket_disabled);
    assert_eq!(
        goto_while_offline.primary_action,
        LocalAssistPrimaryAction::GoToSecuritySettings
    );
    assert!(!goto_while_offline.primary_button_disabled);

    let paused_while_disconnected = describe_local_assist_card(
        false,
        AssistAuthMode::PinOnly,
        false,
        true,
        true,
        &disconnected_or_rejected,
    );
    assert_eq!(paused_while_disconnected.status_tag, "Paused");
    assert!(paused_while_disconnected.show_paused_banner);
    assert_eq!(paused_while_disconnected.host_service_banner_text, None);
    assert!(paused_while_disconnected.copy_ticket_disabled);
    assert!(paused_while_disconnected.copy_pin_disabled);
    assert!(paused_while_disconnected.primary_button_disabled);
    assert!(copy_guard_rejection_notice(false, &delegated_ready).is_some());
}

#[test]
fn paused_access_allows_only_ready_ticket_copy_and_blocks_stale_credentials() {
    let local_ready = HostServiceStatusSnapshot::default();
    for ticket_ready in [false, true] {
        let card = describe_local_assist_card(
            false,
            AssistAuthMode::Both,
            true,
            true,
            ticket_ready,
            &local_ready,
        );
        assert_eq!(card.status_tag, "Paused");
        assert!(card.show_paused_banner);
        assert_eq!(card.paused_banner_text, EXPECTED_PAUSED_BANNER_TEXT);
        assert!(card.paused_banner_text.contains("with no access auth"));
        assert_eq!(card.copy_ticket_disabled, !ticket_ready);
        assert!(card.copy_pin_disabled);
        assert!(card.refresh_pin_disabled);
        assert!(card.primary_button_disabled);
    }

    assert_eq!(ticket_copy_guard_rejection_notice(&local_ready), None);
    assert!(copy_guard_rejection_notice(false, &local_ready).is_some());
    assert!(
        PAUSED_TICKET_COPY_SUCCESS_NOTICE
            .contains("only for addressing trusted/same-account devices")
    );
    assert!(PAUSED_TICKET_COPY_SUCCESS_NOTICE.contains("external access is currently paused"));

    let delegated_ready = HostServiceStatusSnapshot {
        ipc_online: true,
        desired_config_revision: 3,
        synced_config_revision: 3,
        ..host_service_snapshot(true, true, true, true, false, false)
    };
    assert_eq!(ticket_copy_guard_rejection_notice(&delegated_ready), None);

    let unavailable = [
        host_service_snapshot(true, true, false, true, false, false),
        host_service_snapshot(true, true, true, true, true, false),
        HostServiceStatusSnapshot {
            ipc_connection_failed: true,
            ..host_service_snapshot(true, true, true, true, false, false)
        },
        HostServiceStatusSnapshot {
            ipc_online: true,
            desired_config_revision: 4,
            synced_config_revision: 3,
            ..host_service_snapshot(true, true, true, true, false, false)
        },
    ];
    for snapshot in unavailable {
        assert!(
            ticket_copy_guard_rejection_notice(&snapshot).is_some(),
            "must not copy a stale ticket while delegated service is not ready: {snapshot:?}"
        );
        let card = describe_local_assist_card(
            false,
            AssistAuthMode::PinOnly,
            false,
            true,
            true,
            &snapshot,
        );
        assert!(card.copy_ticket_disabled);
        assert!(card.copy_pin_disabled);
        assert!(card.refresh_pin_disabled);
        assert!(card.primary_button_disabled);
    }
}

#[test]
fn auto_start_setting_description_distinguishes_running_host_service() {
    const DELEGATED_DESC: &str = "Start the console automatically at system login (the background host is kept resident by the system service)";
    const NORMAL_DESC: &str =
        "Start GhostDesk automatically at system login, keeping the device online and reachable";

    let fully_active = host_service_snapshot(true, true, true, true, false, false);
    assert_eq!(
        auto_start_setting_description(&fully_active),
        DELEGATED_DESC
    );

    let cases = [
        (
            "unsupported",
            host_service_snapshot(false, true, true, true, false, false),
        ),
        (
            "not_installed",
            host_service_snapshot(true, false, true, true, false, false),
        ),
        (
            "not_running",
            host_service_snapshot(true, true, false, true, false, false),
        ),
        (
            "starting",
            host_service_snapshot(true, true, true, true, true, false),
        ),
        (
            "stopping",
            host_service_snapshot(true, true, true, true, false, true),
        ),
        (
            "delegated_inactive_needs_restart",
            host_service_snapshot(true, true, true, false, false, false),
        ),
    ];
    for (name, snapshot) in cases {
        assert_eq!(
            auto_start_setting_description(&snapshot),
            NORMAL_DESC,
            "case={name} must use normal auto-start description"
        );
    }
}
