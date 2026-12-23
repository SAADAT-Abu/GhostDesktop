//! Regression tests for picker projection, quota, and transaction failures. @author kongweiguang

use super::*;
use chrono::Utc;
use ghostdesk_domain::{DeviceOs, EndpointIdentity};

fn device() -> Device {
    Device::new(
        "Remote",
        EndpointIdentity::parse("test-remote-12345678").unwrap(),
        DeviceOs::Windows,
        Utc::now(),
    )
    .unwrap()
}

fn entry(name: &str) -> RemoteAppCatalogEntry {
    let path = format!("C:/Apps/{name}.exe");
    RemoteAppCatalogEntry {
        app_id: stable_app_id(&path),
        name: name.into(),
        executable_path: path,
        english_name: None,
        icon_key: None,
        is_running: false,
        window_titles: vec![],
    }
}

#[test]
fn multilingual_filter_and_selection_survive_search_refresh_and_failed_save() {
    let mut picker = Picker::new(&device());
    let mut chat = entry("\u{5FAE}\u{4FE1}");
    chat.english_name = Some("WeChat".into());
    chat.window_titles.push("Project Discussion".into());
    picker.loaded(Ok(vec![chat.clone(), entry("Music")]), "");
    picker.toggle(0);
    for query in ["\u{5FAE}\u{4FE1}", "weixin", "wx", "wEchAt", "discussion"] {
        picker.filter(query);
        assert_eq!(picker.visible, [0], "{query}");
    }
    picker.filter("Music");
    picker.toggle(0);
    picker.filter("no-match");
    assert!(picker.visible.is_empty());
    assert_eq!(picker.batch().len(), 2);
    assert_eq!(picker.remaining(), MAX_QUICK_LAUNCH_APPS - 2);
    picker.loaded(Err("Connection failed".into()), "");
    assert_eq!(picker.selected.len(), 2);
    picker.loaded(Ok(vec![entry("Music"), chat]), "");
    picker.saving = true;
    picker.toggle(0);
    assert!(!picker.finish(Err("Write failed".into())));
    assert_eq!(picker.save_error.as_deref(), Some("Write failed"));
    assert!(!picker.saving);
    assert_eq!(picker.batch().len(), 2);
    assert!(picker.finish(Ok(device())));
}

#[test]
fn current_mode_only_excludes_existing_paths_and_enforces_quota() {
    let mut device = device();
    let mut picker = Picker::new(&device);
    assert_eq!(picker.mode, QuickAppLaunchMode::DesktopQuick);
    let catalog: Vec<_> = (0..26).map(|index| entry(&format!("app{index}"))).collect();
    picker.loaded(Ok(catalog.clone()), "");
    for index in 0..26 {
        picker.toggle(index);
    }
    assert_eq!(picker.selected.len(), 24);
    picker.toggle(1);
    picker.toggle(25);
    assert_eq!(picker.selected.len(), 24);
    device.quick_apps = picker.batch();
    device.quick_apps[0].app_id = None;
    device.quick_apps[0].executable_path = r"c:\apps\APP0.EXE".into();
    let mut full = Picker::new(&device);
    full.loaded(Ok(catalog.clone()), "");
    assert_eq!(full.visible.len(), 2);
    full.toggle(0);
    assert!(full.selected.is_empty());
    device.quick_apps.pop();
    let mut last = Picker::new(&device);
    last.loaded(Ok(catalog.clone()), "");
    last.toggle(0);
    last.toggle(1);
    assert_eq!(last.selected.len(), 1);
    assert_eq!(last.remaining(), 0);
    last.toggle(0);
    assert_eq!(last.remaining(), 1);
    device.last_app_tab = QuickAppLaunchMode::StandaloneApp;
    let mut other = Picker::new(&device);
    other.loaded(Ok(catalog), "");
    assert_eq!(other.visible.len(), 26);
    other.toggle(0);
    let item = other.batch().pop().unwrap();
    assert_ne!(item.id, device.quick_apps[0].id);
    assert_eq!(item.launch_mode, QuickAppLaunchMode::StandaloneApp);
    assert!(item.app_id.is_some());
}
