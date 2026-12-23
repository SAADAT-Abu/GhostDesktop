//! @author kongweiguang

use super::*;

#[test]
fn reconnect_tree_excludes_ancestors_and_siblings() {
    let edges = [
        (1, None),
        (2, Some(1)),
        (3, Some(2)),
        (4, Some(1)),
        (5, None),
    ];
    assert_eq!(
        selected_descendants(&HashSet::from([2]), &edges),
        HashSet::from([2, 3])
    );
    assert!(selected_descendants(&HashSet::new(), &edges).is_empty());
}

#[test]
fn packaged_notepad_requires_system_entry_and_package_identity() {
    let system = r"c:\windows\system32\notepad.exe";
    assert!(is_system_notepad_entry(
        &stable_app_id(system),
        system,
        system
    ));
    assert!(!is_system_notepad_entry(
        &stable_app_id(r"c:\users\user\note.lnk"),
        system,
        system
    ));
    assert!(!is_system_notepad_entry(
        &stable_app_id(system),
        r"c:\custom\notepad.exe",
        system
    ));
    assert!(!is_system_notepad_entry(
        &stable_app_id(system),
        r"c:\windows\system32\..\system32\notepad.exe",
        system
    ));
    let family = "Microsoft.WindowsNotepad_8wekyb3d8bbwe";
    assert!(is_system_notepad_candidate(true, Some(family)));
    assert!(!is_system_notepad_candidate(false, Some(family)));
    assert!(!is_system_notepad_candidate(
        true,
        Some("Other.Notepad_8wekyb3d8bbwe")
    ));
    assert!(!is_system_notepad_candidate(true, None));
}

#[test]
fn process_identity_requires_matching_creation_time() {
    assert!(identity_matches(Some(&123), 123));
    assert!(!identity_matches(Some(&123), 124));
    assert!(!identity_matches(Some(&0), 0));
    assert!(!identity_matches(None, 123));
}

#[test]
fn duplicate_image_rejects_other_app_only() {
    let apps = BTreeMap::from([("one".to_owned(), "image".to_owned())]);
    assert!(!duplicate_image(&apps, "one", "image"));
    assert!(duplicate_image(&apps, "two", "image"));
    assert!(!duplicate_image(&apps, "two", "other"));
}

#[test]
fn notepad_system_and_package_entries_conflict_before_launch() {
    let system = r"c:\windows\system32\notepad.exe";
    let packaged = r"c:\program files\windowsapps\microsoft.windowsnotepad_11.2412.21.0_x64__8wekyb3d8bbwe\notepad\notepad.exe";
    let system_apps = BTreeMap::from([("system".to_owned(), system.to_owned())]);
    let package_apps = BTreeMap::from([("package".to_owned(), packaged.to_owned())]);
    assert!(duplicate_image_with_system(
        &system_apps,
        "package",
        packaged,
        Some(system)
    ));
    assert!(duplicate_image_with_system(
        &package_apps,
        "system",
        system,
        Some(system)
    ));
    assert!(!duplicate_image_with_system(
        &system_apps,
        "system",
        packaged,
        Some(system)
    ));
    assert!(!duplicate_image_with_system(
        &system_apps,
        "other",
        r"c:\custom\notepad.exe",
        Some(system)
    ));
    assert!(duplicate_image_with_system(
        &system_apps,
        "package",
        packaged,
        None
    ));
}

#[test]
fn process_owner_preserves_existing_entry_and_rejects_alias() {
    let mut owners = BTreeMap::from([((42, 100), "system-notepad".to_owned())]);
    assert!(!claim_process_owner(
        &mut owners,
        42,
        100,
        "package-shortcut"
    ));
    assert!(claim_process_owner(&mut owners, 42, 100, "system-notepad"));
    assert_eq!(
        owners.get(&(42, 100)).map(String::as_str),
        Some("system-notepad")
    );
    assert!(claim_process_owner(
        &mut owners,
        42,
        101,
        "package-shortcut"
    ));
    assert_eq!(
        launch_discovery_decision(false, true, false),
        LaunchDiscoveryDecision::Reject
    );
}

#[test]
fn reconnect_accepts_secondary_and_modal_windows() {
    use ghostdesk_application::{DiscoveredWindowRect, NativeWindowHandle, WindowInstanceToken};
    let rect = DiscoveredWindowRect {
        width: 100,
        height: 100,
        ..Default::default()
    };
    let mut window = Window {
        window_id: 1,
        parent_window_id: None,
        token: WindowInstanceToken {
            handle: NativeWindowHandle(1),
            pid: 1,
            process_create_time_100ns: 1,
            class_name: "class".into(),
        },
        app_id: "app".into(),
        title: String::new(),
        kind: Kind::Secondary,
        rect,
        client_rect: rect,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: false,
        z_order: 0,
    };
    assert!(!eligible_window(&window, "app", false));
    assert!(eligible_window(&window, "app", true));
    window.kind = Kind::ModalDialog;
    assert!(eligible_window(&window, "app", true));
    window.kind = Kind::TransientPopup;
    assert!(!eligible_window(&window, "app", true));
    window.kind = Kind::Main;
    window.rect.width = 0;
    assert!(!eligible_window(&window, "app", true));
}

#[test]
fn transient_window_omission_and_process_snapshot_failure_preserve_ownership() {
    assert_eq!(
        decide_missing_window(true, false, 0),
        MissingWindowDecision::Retain { misses: 1 }
    );
    assert_eq!(
        decide_missing_window(true, false, DISCOVERY_MISS_GRACE_SCANS - 1),
        MissingWindowDecision::Retain {
            misses: DISCOVERY_MISS_GRACE_SCANS
        }
    );
    assert_eq!(
        decide_missing_window(true, false, DISCOVERY_MISS_GRACE_SCANS),
        MissingWindowDecision::Remove
    );
    assert_eq!(
        decide_missing_window(true, true, 3),
        MissingWindowDecision::Retain { misses: 3 }
    );
    assert_eq!(
        decide_missing_window(true, false, DISCOVERY_MISS_GRACE_SCANS + 1),
        MissingWindowDecision::Remove
    );
    assert_eq!(
        decide_missing_window(false, true, 0),
        MissingWindowDecision::Remove
    );
}

#[test]
fn launch_requires_successful_discovery_and_a_missing_main_window() {
    assert_eq!(
        launch_discovery_decision(false, false, false),
        LaunchDiscoveryDecision::Start
    );
    assert_eq!(
        launch_discovery_decision(true, false, false),
        LaunchDiscoveryDecision::Attach
    );
    assert_eq!(
        launch_discovery_decision(false, true, false),
        LaunchDiscoveryDecision::Reject
    );
    assert_eq!(
        launch_discovery_decision(false, false, true),
        LaunchDiscoveryDecision::Reject
    );
    assert_eq!(
        launch_discovery_decision(true, false, true),
        LaunchDiscoveryDecision::Attach
    );
}

#[test]
fn independent_modal_never_shares_parent_input_scope() {
    use ghostdesk_application::{DiscoveredWindowRect, NativeWindowHandle, WindowInstanceToken};
    let rect = DiscoveredWindowRect {
        x: 0,
        y: 0,
        width: 400,
        height: 300,
    };
    let token = |handle| WindowInstanceToken {
        handle: NativeWindowHandle(handle),
        pid: 42,
        process_create_time_100ns: 99,
        class_name: "App".into(),
    };
    let parent = Window {
        window_id: 1,
        parent_window_id: None,
        token: token(1001),
        app_id: "app".into(),
        title: "parent".into(),
        kind: Kind::Main,
        rect,
        client_rect: rect,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: true,
        z_order: 0,
    };
    let modal = Window {
        window_id: 2,
        parent_window_id: Some(1),
        token: token(1002),
        app_id: "app".into(),
        title: "modal".into(),
        kind: Kind::ModalDialog,
        rect,
        client_rect: rect,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: false,
        z_order: 1,
    };
    let adapter: Arc<dyn WindowDiscoveryPort> = Arc::new(WinWindowDiscoveryAdapter::default());
    let mut discovery = Discovery::default();
    discovery
        .windows
        .insert(1, (parent.clone(), adapter.clone()));
    discovery.windows.insert(2, (modal, adapter));
    let cancel = tokio_util::sync::CancellationToken::new();
    discovery.selected = HashSet::from([1]);
    let unselected_modal = discovery.input(1, &cancel).expect("parent target");
    assert!(
        unselected_modal.owned.is_empty(),
        "unselected modal dialog must not inherit parent shell input either"
    );
    discovery.selected.insert(2);
    let separately_streamed = discovery.input(1, &cancel).expect("parent target");
    assert!(
        separately_streamed.owned.is_empty(),
        "separately streamed modal dialog must be excluded from parent shell click allowlist"
    );
}

#[test]
fn selected_transient_popup_stays_in_parent_scope_but_siblings_and_modal_do_not() {
    use ghostdesk_application::{DiscoveredWindowRect, NativeWindowHandle, WindowInstanceToken};
    let rect = DiscoveredWindowRect {
        x: 0,
        y: 0,
        width: 400,
        height: 300,
    };
    let token = |handle| WindowInstanceToken {
        handle: NativeWindowHandle(handle),
        pid: 42,
        process_create_time_100ns: 99,
        class_name: "App".into(),
    };
    let window = |id, parent, handle, kind| Window {
        window_id: id,
        parent_window_id: parent,
        token: token(handle),
        app_id: "app".into(),
        title: format!("window-{id}"),
        kind,
        rect,
        client_rect: rect,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: false,
        z_order: id as u32,
    };
    let parent = window(1, None, 1001, Kind::Main);
    let popup = window(2, Some(1), 1002, Kind::TransientPopup);
    let modal = window(3, Some(1), 1003, Kind::ModalDialog);
    let sibling = window(4, None, 1004, Kind::TransientPopup);
    let weak = window(5, Some(1), 1005, Kind::WeaklyAssociatedOverlay);
    let adapter: Arc<dyn WindowDiscoveryPort> = Arc::new(WinWindowDiscoveryAdapter::default());
    let mut discovery = Discovery::default();
    for window in [parent, popup, modal, sibling, weak] {
        let id = window.window_id;
        discovery.windows.insert(id, (window, adapter.clone()));
    }
    let cancel = tokio_util::sync::CancellationToken::new();
    discovery.selected = HashSet::from([1, 2, 3]);
    let target = discovery.input(1, &cancel).expect("parent target");
    let handles: HashSet<u64> = target.owned.iter().map(|token| token.handle.0).collect();
    assert!(
        handles.contains(&1002),
        "selected transient popup still belongs to parent shell input scope"
    );
    assert!(
        !handles.contains(&1003),
        "separately streamed modal must not enter parent shell input scope"
    );
    assert!(
        !handles.contains(&1004),
        "unowned same-process sibling must not enter parent shell input scope"
    );
    assert!(
        !handles.contains(&1005),
        "weakly associated overlay is visual-composition only and must not enter parent shell input scope"
    );
}
