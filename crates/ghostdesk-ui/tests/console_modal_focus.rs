//! @author kongweiguang

use ghostdesk_ui::MainConsoleView;

#[test]
fn every_console_modal_variant_participates_in_dialog_focus_containment() {
    let policies = MainConsoleView::console_modal_focus_policies();
    let kinds: Vec<&str> = policies.iter().map(|policy| policy.kind()).collect();
    assert_eq!(
        kinds,
        vec![
            "RenameDevice",
            "RenameLocalDevice",
            "ConfirmDeleteDevice",
            "ConfirmPowerAction",
            "QuickAppPicker",
            "QuickAppManager",
            "PortForward",
            "ConnectLanPeer",
            "ConfirmDisableHostService",
            "ConfirmClearUnattendedPassword",
        ]
    );

    for policy in &policies {
        assert!(
            policy.wraps_dialog_focus(),
            "{} must wrap track_focus + tab_group + Role::Dialog focus containment",
            policy.kind()
        );
        assert!(
            policy.mounts_end_sentinel(),
            "{} must mount a unique app_modal_end trailing sentinel",
            policy.kind()
        );
        let wrapper_sentinel = policy.wrapper_mounts_end_sentinel();
        let child_sentinel = policy.child_embeds_end_sentinel();
        assert!(
            wrapper_sentinel ^ child_sentinel,
            "{} must neither omit nor duplicate its trailing sentinel",
            policy.kind()
        );
    }
}

#[test]
fn end_sentinel_ownership_matches_quick_app_child_views() {
    let policies = MainConsoleView::console_modal_focus_policies();
    let policy_for = |kind: &str| {
        policies
            .iter()
            .find(|policy| policy.kind() == kind)
            .expect("missing console modal policy")
    };
    for kind in [
        "RenameDevice",
        "RenameLocalDevice",
        "ConfirmDeleteDevice",
        "ConfirmPowerAction",
        "PortForward",
        "ConnectLanPeer",
        "ConfirmDisableHostService",
        "ConfirmClearUnattendedPassword",
    ] {
        let policy = policy_for(kind);
        assert!(policy.wrapper_mounts_end_sentinel(), "{kind}");
        assert!(!policy.child_embeds_end_sentinel(), "{kind}");
    }

    for kind in ["QuickAppPicker", "QuickAppManager"] {
        let policy = policy_for(kind);
        assert!(!policy.wrapper_mounts_end_sentinel(), "{kind}");
        assert!(policy.child_embeds_end_sentinel(), "{kind}");
    }
}

#[test]
fn all_modals_use_unified_ime_guarded_escape_and_tab_routing() {
    let policies = MainConsoleView::console_modal_focus_policies();
    let policy_for = |kind: &str| {
        policies
            .iter()
            .find(|policy| policy.kind() == kind)
            .expect("missing console modal policy")
    };
    for policy in &policies {
        assert!(
            policy.contains_tab_focus(),
            "{} must contain Tab/Shift+Tab uniformly via app_keys",
            policy.kind()
        );
        assert!(
            policy.closes_on_escape(),
            "{} must close on Escape and restore focus uniformly via app_keys",
            policy.kind()
        );
        assert!(
            policy.guards_escape_ime(),
            "{} must guard Escape against active input IME composition",
            policy.kind()
        );
    }

    let quick_inputs = [
        "quick_app_search",
        "quick_app_name_input",
        "quick_app_path_input",
    ];
    let port_forward_inputs = [
        "pf_rule_name_input",
        "pf_local_port_input",
        "pf_remote_host_input",
        "pf_remote_port_input",
    ];
    for kind in ["QuickAppPicker", "QuickAppManager"] {
        assert_eq!(policy_for(kind).ime_guard_inputs(), quick_inputs, "{kind}");
    }
    for kind in ["RenameDevice", "RenameLocalDevice"] {
        assert_eq!(
            policy_for(kind).ime_guard_inputs(),
            ["rename_device_input"],
            "{kind}"
        );
    }
    assert_eq!(
        policy_for("PortForward").ime_guard_inputs(),
        port_forward_inputs
    );
    assert_eq!(
        policy_for("ConnectLanPeer").ime_guard_inputs(),
        ["lan_connect_credential_input"]
    );
    for kind in [
        "ConfirmDeleteDevice",
        "ConfirmPowerAction",
        "ConfirmDisableHostService",
        "ConfirmClearUnattendedPassword",
    ] {
        assert!(policy_for(kind).ime_guard_inputs().is_empty(), "{kind}");
    }
}

#[test]
fn picker_shortcuts_and_confirm_classification_stay_scoped() {
    let policies = MainConsoleView::console_modal_focus_policies();
    let policy_for = |kind: &str| {
        policies
            .iter()
            .find(|policy| policy.kind() == kind)
            .expect("missing console modal policy")
    };
    for policy in &policies {
        assert_eq!(
            policy.uses_picker_shortcuts(),
            policy.kind() == "QuickAppPicker",
            "{} has incorrect list shortcut ownership",
            policy.kind()
        );
    }

    for kind in [
        "ConfirmDeleteDevice",
        "ConfirmPowerAction",
        "ConfirmDisableHostService",
        "ConfirmClearUnattendedPassword",
    ] {
        assert!(policy_for(kind).is_confirm(), "{kind}");
    }
    for kind in [
        "RenameDevice",
        "RenameLocalDevice",
        "QuickAppPicker",
        "QuickAppManager",
        "PortForward",
        "ConnectLanPeer",
    ] {
        assert!(!policy_for(kind).is_confirm(), "{kind}");
    }
}
