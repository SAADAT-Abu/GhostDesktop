//! @author kongweiguang

use chrono::Utc;
use ghostdesk_application::ports::storage::AppSettings;
use ghostdesk_domain::{
    Device, DeviceId, DeviceOs, EndpointIdentity, QuickLaunchApp, TransferDirection, TransferState,
};
use ghostdesk_ui::{
    FsDirectoryListing, InMemoryUiBridge, InstalledAppDescriptor, RemoteFsEntry, RemoteFsEntryKind,
    UiAppBridge, file_transfer::FilePaneState,
};
use uuid::Uuid;

fn make_bridge_with_device() -> (InMemoryUiBridge, DeviceId) {
    let now = Utc::now();
    let local_ep = EndpointIdentity::parse("gd1local00001").expect("valid local endpoint");
    let remote_ep = EndpointIdentity::parse("gd1remote0001").expect("valid remote endpoint");
    let device =
        Device::new("Office Desktop", remote_ep, DeviceOs::Windows, now).expect("valid device");
    let device_id = device.id;
    let bridge = InMemoryUiBridge::new(local_ep, vec![device], Vec::new(), AppSettings::default());
    (bridge, device_id)
}

#[test]
fn quick_app_upsert_validation_remove_and_launch_roundtrip() {
    let (bridge, device_id) = make_bridge_with_device();

    let invalid_name = QuickLaunchApp {
        launch_mode: Default::default(),
        app_id: None,
        id: Uuid::new_v4(),
        name: "   ".to_owned(),
        executable_path: "msedge.exe".to_owned(),
        args: Vec::new(),
        icon_key: None,
    };
    assert!(bridge.upsert_quick_app(device_id, invalid_name).is_err());

    let invalid_path = QuickLaunchApp {
        launch_mode: Default::default(),
        app_id: None,
        id: Uuid::new_v4(),
        name: "Edge".to_owned(),
        executable_path: "  ".to_owned(),
        args: Vec::new(),
        icon_key: None,
    };
    assert!(bridge.upsert_quick_app(device_id, invalid_path).is_err());
    assert!(bridge.devices()[0].quick_apps.is_empty());

    let discovered = bridge
        .list_remote_installed_apps(device_id)
        .expect("list remote apps");
    assert!(!discovered.is_empty());
    bridge.set_remote_installed_apps(vec![InstalledAppDescriptor {
        name: "Notepad++".to_owned(),
        executable_path: r"C:\Program Files\Notepad++\notepad++.exe".to_owned(),
        icon_key: Some("code".to_owned()),
    }]);
    assert_eq!(
        bridge
            .list_remote_installed_apps(device_id)
            .expect("updated remote apps")
            .len(),
        1
    );

    let app_id = Uuid::new_v4();
    let app = QuickLaunchApp {
        launch_mode: Default::default(),
        app_id: None,
        id: app_id,
        name: "  VS Code  ".to_owned(),
        executable_path: r"  C:\Users\Demo\Code.exe  ".to_owned(),
        args: vec!["--reuse-window".to_owned()],
        icon_key: Some("code".to_owned()),
    };
    let updated = bridge
        .upsert_quick_app(device_id, app)
        .expect("upsert quick app");
    assert_eq!(updated.quick_apps.len(), 1);
    assert_eq!(updated.quick_apps[0].name, "VS Code");
    assert_eq!(
        updated.quick_apps[0].executable_path,
        r"C:\Users\Demo\Code.exe"
    );

    let renamed_app = QuickLaunchApp {
        launch_mode: Default::default(),
        app_id: None,
        id: app_id,
        name: "VS Code Insiders".to_owned(),
        executable_path: r"C:\Users\Demo\Code-Insiders.exe".to_owned(),
        args: Vec::new(),
        icon_key: Some("code".to_owned()),
    };
    let updated2 = bridge
        .upsert_quick_app(device_id, renamed_app.clone())
        .expect("update quick app by id");
    assert_eq!(updated2.quick_apps.len(), 1);
    assert_eq!(updated2.quick_apps[0].name, "VS Code Insiders");

    bridge
        .launch_quick_app(device_id, renamed_app.clone())
        .expect("launch quick app");
    let launched = bridge.launched_quick_apps();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].0, device_id);
    assert_eq!(launched[0].1.id, app_id);

    let after_remove = bridge
        .remove_quick_app(device_id, app_id)
        .expect("remove quick app");
    assert!(after_remove.quick_apps.is_empty());
    assert!(bridge.remove_quick_app(device_id, app_id).is_err());
}

#[test]
fn file_pane_state_navigation_history_selection_and_send_guards() {
    let mut local = FilePaneState::new();
    let mut remote = FilePaneState::new();

    assert!(local.is_at_root());
    assert!(!local.can_go_back());
    assert!(!local.can_go_up());
    assert_eq!(local.up_target(), None);

    local.apply_listing(
        FsDirectoryListing {
            path: String::new(),
            parent: None,
            entries: vec![
                RemoteFsEntry {
                    name: "Local Disk (C:)".to_owned(),
                    path: r"C:\".to_owned(),
                    kind: RemoteFsEntryKind::Drive,
                    size_bytes: 0,
                    modified_unix_secs: 0,
                },
                RemoteFsEntry {
                    name: "Desktop".to_owned(),
                    path: r"C:\Users\Local\Desktop".to_owned(),
                    kind: RemoteFsEntryKind::Directory,
                    size_bytes: 0,
                    modified_unix_secs: 1_735_000_000,
                },
            ],
        },
        false,
    );
    assert_eq!(local.selectable_count(), 1);

    local.apply_listing(
        FsDirectoryListing {
            path: r"C:\".to_owned(),
            parent: None,
            entries: vec![RemoteFsEntry {
                name: "Users".to_owned(),
                path: r"C:\Users".to_owned(),
                kind: RemoteFsEntryKind::Directory,
                size_bytes: 0,
                modified_unix_secs: 1_735_000_000,
            }],
        },
        true,
    );
    assert!(local.can_go_back());
    assert!(local.can_go_up());
    assert_eq!(local.up_target(), Some(String::new()));

    local.apply_listing(
        FsDirectoryListing {
            path: r"C:\Users\Local\Desktop".to_owned(),
            parent: Some(r"C:\Users\Local".to_owned()),
            entries: vec![
                RemoteFsEntry {
                    name: "a.txt".to_owned(),
                    path: r"C:\Users\Local\Desktop\a.txt".to_owned(),
                    kind: RemoteFsEntryKind::File,
                    size_bytes: 128,
                    modified_unix_secs: 1_735_000_000,
                },
                RemoteFsEntry {
                    name: "b.png".to_owned(),
                    path: r"C:\Users\Local\Desktop\b.png".to_owned(),
                    kind: RemoteFsEntryKind::File,
                    size_bytes: 2048,
                    modified_unix_secs: 1_735_000_000,
                },
            ],
        },
        true,
    );
    assert_eq!(local.history, vec![String::new(), r"C:\".to_owned()]);
    assert_eq!(local.up_target(), Some(r"C:\Users\Local".to_owned()));

    local.toggle_select(r"C:\Users\Local\Desktop\a.txt");
    assert_eq!(local.selected_list(), vec![r"C:\Users\Local\Desktop\a.txt"]);
    assert!(!local.can_send_to(&remote));

    remote.apply_listing(
        FsDirectoryListing {
            path: r"D:\Work".to_owned(),
            parent: Some(r"D:\".to_owned()),
            entries: Vec::new(),
        },
        true,
    );
    assert!(local.can_send_to(&remote));

    local.toggle_select_all();
    assert!(local.all_selected());
    assert_eq!(
        local.selected_list(),
        vec![
            r"C:\Users\Local\Desktop\a.txt".to_owned(),
            r"C:\Users\Local\Desktop\b.png".to_owned(),
        ]
    );
    local.toggle_select_all();
    assert!(local.selected_paths.is_empty());
    assert!(!local.can_send_to(&remote));

    local.select_only(r"C:\Users\Local\Desktop\b.png");
    assert_eq!(local.pop_back_target(), Some(r"C:\".to_owned()));
    local.apply_listing(
        FsDirectoryListing {
            path: r"C:\".to_owned(),
            parent: None,
            entries: Vec::new(),
        },
        false,
    );
    assert!(local.selected_paths.is_empty());
    assert_eq!(local.pop_back_target(), Some(String::new()));
    assert!(!local.can_go_back());
}

#[test]
fn in_memory_bridge_fs_browsing_and_transfer_queue_batch_controls() {
    let (bridge, device_id) = make_bridge_with_device();

    assert!(!bridge.local_hostname().is_empty());
    let local_roots = bridge.list_local_roots().expect("local roots");
    assert!(local_roots.path.is_empty());
    assert!(!local_roots.entries.is_empty());

    let created_local = bridge
        .create_local_dir(r"C:\Users\Local\Desktop", "Exports")
        .expect("create local dir");
    assert_eq!(created_local, r"C:\Users\Local\Desktop\Exports");
    assert!(
        bridge
            .create_local_dir(r"C:\Users\Local\Desktop", "Exports")
            .is_err()
    );
    assert!(
        bridge
            .create_local_dir(r"C:\Users\Local\Desktop", "../evil")
            .is_err()
    );

    let remote_roots = bridge.list_remote_roots(device_id).expect("remote roots");
    assert!(!remote_roots.entries.is_empty());
    let created_remote = bridge
        .create_remote_dir(device_id, r"D:\Work", "Incoming")
        .expect("create remote dir");
    assert_eq!(created_remote, r"D:\Work\Incoming");
    let remote_work = bridge
        .list_remote_dir(device_id, r"D:\Work")
        .expect("list remote work");
    assert!(remote_work.entries.iter().any(|e| e.name == "Incoming"));

    let uploads = bridge
        .start_file_upload_to_dir(
            device_id,
            vec![r"C:\Users\Local\Desktop\release-notes.md".to_owned()],
            r"D:\Work\Incoming".to_owned(),
        )
        .expect("enqueue upload");
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].task.direction, TransferDirection::Upload);
    assert_eq!(
        uploads[0].task.remote_path,
        r"D:\Work\Incoming\release-notes.md"
    );

    let downloads = bridge
        .start_file_download_to_dir(
            device_id,
            vec![r"D:\Work\report.pdf".to_owned()],
            r"C:\Users\Local\Downloads".to_owned(),
        )
        .expect("enqueue download");
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].task.direction, TransferDirection::Download);
    assert_eq!(
        downloads[0].task.local_path,
        r"C:\Users\Local\Downloads\report.pdf"
    );

    let finished_batch = bridge
        .start_file_upload_to_dir(
            device_id,
            vec![r"C:\Users\Local\Downloads\archive.zip".to_owned()],
            r"D:\Work".to_owned(),
        )
        .expect("enqueue third task");

    let t_up = uploads[0].task.id;
    let t_down = downloads[0].task.id;
    let t_done = finished_batch[0].task.id;

    bridge
        .advance_transfer_to_in_progress(t_up, 262_144, 12_000_000)
        .expect("advance upload");
    bridge
        .advance_transfer_to_in_progress(t_down, 524_288, 24_000_000)
        .expect("advance download");
    bridge.complete_transfer(t_done).expect("complete third");

    bridge.pause_all_transfers().expect("pause all");
    let snap = bridge.transfers();
    assert_eq!(
        snap.iter().find(|i| i.task.id == t_up).unwrap().task.state,
        TransferState::Paused
    );
    assert_eq!(
        snap.iter()
            .find(|i| i.task.id == t_down)
            .unwrap()
            .task
            .state,
        TransferState::Paused
    );
    assert_eq!(
        snap.iter()
            .find(|i| i.task.id == t_done)
            .unwrap()
            .task
            .state,
        TransferState::Completed
    );

    bridge.resume_all_transfers().expect("resume all");
    let snap = bridge.transfers();
    assert_eq!(
        snap.iter().find(|i| i.task.id == t_up).unwrap().task.state,
        TransferState::InProgress
    );
    assert_eq!(
        snap.iter()
            .find(|i| i.task.id == t_down)
            .unwrap()
            .task
            .state,
        TransferState::InProgress
    );

    bridge.clear_finished_transfers().expect("clear finished");
    assert_eq!(bridge.transfers().len(), 2);
    assert!(bridge.transfers().iter().all(|i| i.task.id != t_done));

    bridge.cancel_all_transfers().expect("cancel all");
    assert!(
        bridge
            .transfers()
            .iter()
            .all(|i| i.task.state == TransferState::Cancelled)
    );
    bridge.clear_finished_transfers().expect("clear cancelled");
    assert!(bridge.transfers().is_empty());
}

#[test]
fn file_pane_state_nav_generation_monotonic_and_discards_stale_responses() {
    let mut pane = FilePaneState::new();
    assert_eq!(pane.nav_generation, 0);
    assert!(!pane.loading);

    let gen1 = pane.begin_navigation();
    let gen2 = pane.begin_navigation();
    let gen3 = pane.begin_navigation();
    assert_eq!(gen1, 1);
    assert_eq!(gen2, 2);
    assert_eq!(gen3, 3);
    assert_eq!(pane.nav_generation, 3);
    assert!(pane.loading);

    let stale_listing = FsDirectoryListing {
        path: r"C:\Stale".to_owned(),
        parent: Some(r"C:\".to_owned()),
        entries: vec![RemoteFsEntry {
            name: "old.txt".to_owned(),
            path: r"C:\Stale\old.txt".to_owned(),
            kind: RemoteFsEntryKind::File,
            size_bytes: 64,
            modified_unix_secs: 1_735_000_000,
        }],
    };
    assert!(!pane.apply_listing_for_generation(gen1, stale_listing, true));
    assert!(pane.current_path.is_empty());
    assert!(pane.entries.is_empty());
    assert!(pane.loading);

    assert!(!pane.apply_error_for_generation(gen2, "Stale request timed out".to_owned()));
    assert!(pane.error.is_none());
    assert!(pane.loading);

    let fresh_listing = FsDirectoryListing {
        path: r"D:\Latest".to_owned(),
        parent: Some(r"D:\".to_owned()),
        entries: vec![RemoteFsEntry {
            name: "fresh.txt".to_owned(),
            path: r"D:\Latest\fresh.txt".to_owned(),
            kind: RemoteFsEntryKind::File,
            size_bytes: 512,
            modified_unix_secs: 1_735_000_000,
        }],
    };
    assert!(pane.apply_listing_for_generation(gen3, fresh_listing, true));
    assert_eq!(pane.current_path, r"D:\Latest");
    assert_eq!(pane.entries.len(), 1);
    assert_eq!(pane.entries[0].name, "fresh.txt");
    assert!(!pane.loading);
    assert!(pane.error.is_none());

    let gen4 = pane.begin_navigation();
    assert_eq!(gen4, 4);
    assert!(gen4 > gen3);
    assert!(!pane.apply_error_for_generation(gen3, "Expired error".to_owned()));
    assert!(pane.error.is_none());
    assert!(pane.apply_error_for_generation(gen4, "Remote connection timed out".to_owned()));
    assert_eq!(pane.error.as_deref(), Some("Remote connection timed out"));
    assert!(!pane.loading);
}
