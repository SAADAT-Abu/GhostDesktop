//! @author kongweiguang

use ghostdesk_application::ports::storage::AppSettings;
use ghostdesk_domain::EndpointIdentity;
use ghostdesk_ui::{
    InMemoryUiBridge, UiAppBridge, UpdatePanelUiState, UpdatePhase, UpdateStatusSnapshot,
};

fn available_snapshot(version: &str) -> UpdateStatusSnapshot {
    let mut snap = UpdateStatusSnapshot::configured_idle("0.1.8");
    snap.phase = UpdatePhase::Available {
        version: version.to_owned(),
        release_tag: format!("v{version}"),
        notes:
            "- Added on-demand update icon in titlebar\n- Added periodic silent background checks"
                .to_owned(),
        published_at: "2026-12-08".to_owned(),
        size_bytes: 25 * 1024 * 1024,
    };
    snap
}

#[test]
fn update_panel_auto_opens_on_available_keeps_titlebar_icon_on_dismiss_and_reopens_from_titlebar() {
    let idle = UpdateStatusSnapshot::configured_idle("0.1.8");
    let mut panel = UpdatePanelUiState::from_initial_snapshot(&idle, false);
    assert!(!idle.has_titlebar_indicator());
    assert!(!panel.is_open());

    let avail_019 = available_snapshot("0.1.9");
    panel.sync_with_snapshot(&avail_019, false);
    assert!(avail_019.has_titlebar_indicator());
    assert!(panel.is_open());

    panel.dismiss(&avail_019);
    assert!(!panel.is_open());
    assert!(avail_019.has_titlebar_indicator());
    panel.sync_with_snapshot(&avail_019, false);
    assert!(
        !panel.is_open(),
        "after dismissing the same version with Later, routine snapshot refreshes must not reopen the panel"
    );

    panel.toggle_from_titlebar(&avail_019);
    assert!(panel.is_open());
    panel.toggle_from_titlebar(&avail_019);
    assert!(!panel.is_open());

    let avail_0110 = available_snapshot("0.1.10");
    panel.sync_with_snapshot(&avail_0110, false);
    assert!(panel.is_open());
}

#[test]
fn background_downloading_stays_quiet_across_progress_ticks_then_reopens_when_ready_to_install() {
    let avail = available_snapshot("0.1.9");
    let mut panel = UpdatePanelUiState::from_initial_snapshot(&avail, false);
    assert!(panel.is_open());

    let mut downloading = UpdateStatusSnapshot::configured_idle("0.1.8");
    downloading.phase = UpdatePhase::Downloading {
        version: "0.1.9".to_owned(),
        received_bytes: 5 * 1024 * 1024,
        total_bytes: 25 * 1024 * 1024,
    };
    panel.sync_with_snapshot(&downloading, false);
    assert!(panel.is_open());

    panel.dismiss(&downloading);
    assert!(!panel.is_open());

    downloading.phase = UpdatePhase::Downloading {
        version: "0.1.9".to_owned(),
        received_bytes: 20 * 1024 * 1024,
        total_bytes: 25 * 1024 * 1024,
    };
    panel.sync_with_snapshot(&downloading, false);
    assert!(
        !panel.is_open(),
        "background download byte-progress refreshes must not reopen a dismissed panel"
    );
    assert_eq!(
        downloading.titlebar_tooltip().as_deref(),
        Some("Downloading update v0.1.9 (80%)")
    );

    let mut ready = UpdateStatusSnapshot::configured_idle("0.1.8");
    ready.phase = UpdatePhase::ReadyToInstall {
        version: "0.1.9".to_owned(),
        release_tag: "v0.1.9".to_owned(),
        notes: "Signature verified and ready".to_owned(),
    };
    panel.sync_with_snapshot(&ready, false);
    assert!(
        panel.is_open(),
        "panel should auto-open when download finishes and enters ready-to-install"
    );
}

#[test]
fn viewing_settings_about_tab_suppresses_duplicate_floating_panel_auto_open() {
    let avail = available_snapshot("0.1.9");
    let mut panel = UpdatePanelUiState::default();

    panel.sync_with_snapshot(&avail, true);
    assert!(!panel.is_open());
    assert!(avail.has_titlebar_indicator());
    assert_eq!(panel.dismissed_token(), Some("available:v0.1.9"));

    panel.sync_with_snapshot(&avail, false);
    assert!(!panel.is_open());

    panel.toggle_from_titlebar(&avail);
    assert!(panel.is_open());
}

#[test]
fn update_panel_manual_retry_stays_open_during_checking_and_notifies_on_up_to_date() {
    let mut err_snap = UpdateStatusSnapshot::configured_idle("0.1.8");
    err_snap.phase = UpdatePhase::Error {
        message: "User cancelled the UAC administrator elevation prompt (exit code 1223)"
            .to_owned(),
    };
    let mut panel = UpdatePanelUiState::from_initial_snapshot(&err_snap, false);
    assert!(
        panel.is_open(),
        "initial error state must auto-open to show the reason"
    );

    panel.begin_manual_check_from_panel();
    let mut checking = UpdateStatusSnapshot::configured_idle("0.1.8");
    checking.phase = UpdatePhase::Checking;
    panel.sync_with_snapshot(&checking, false);
    assert!(panel.is_open());
    assert!(panel.is_manual_check_in_progress());

    let mut up_to_date = UpdateStatusSnapshot::configured_idle("0.1.8");
    up_to_date.phase = UpdatePhase::UpToDate {
        checked_at: "12:00:00".to_owned(),
    };
    panel.sync_with_snapshot(&up_to_date, false);
    assert!(!panel.is_open());
    assert!(!panel.is_manual_check_in_progress());
    assert!(panel.take_up_to_date_notice());
    assert!(
        !panel.take_up_to_date_notice(),
        "up-to-date notice flag must be consumed once"
    );

    panel.sync_with_snapshot(&err_snap, false);
    assert!(panel.is_open());
    panel.dismiss(&err_snap);
    assert!(!panel.is_open());
    panel.sync_with_snapshot(&err_snap, false);
    assert!(
        !panel.is_open(),
        "the same error message must not repeatedly reopen after the user dismisses it"
    );

    let mut new_err = UpdateStatusSnapshot::configured_idle("0.1.8");
    new_err.phase = UpdatePhase::Error {
        message: "Downloaded update verification failed".to_owned(),
    };
    panel.sync_with_snapshot(&new_err, false);
    assert!(
        panel.is_open(),
        "a new error message must auto-open the panel"
    );
}

#[test]
fn in_memory_bridge_drives_download_cancel_install_and_manual_release_fallback() {
    let local = EndpointIdentity::parse("gd1localupd01").expect("valid local");
    let bridge = InMemoryUiBridge::new(local, Vec::new(), Vec::new(), AppSettings::default());

    bridge.set_update_status(available_snapshot("0.1.9"));
    bridge.download_update().expect("start download");
    assert!(matches!(
        bridge.update_status().phase,
        UpdatePhase::Downloading { ref version, .. } if version == "0.1.9"
    ));

    bridge.cancel_update_download().expect("cancel download");
    assert!(matches!(
        bridge.update_status().phase,
        UpdatePhase::Available { ref version, .. } if version == "0.1.9"
    ));

    let mut ready = UpdateStatusSnapshot::configured_idle("0.1.8");
    ready.phase = UpdatePhase::ReadyToInstall {
        version: "0.1.9".to_owned(),
        release_tag: "v0.1.9".to_owned(),
        notes: String::new(),
    };
    bridge.set_update_status(ready);
    bridge
        .install_update_and_restart()
        .expect("install and restart");
    assert_eq!(bridge.install_restart_count(), 1);
    assert!(matches!(
        bridge.update_status().phase,
        UpdatePhase::Installing { ref version } if version == "0.1.9"
    ));

    let mut manual = UpdateStatusSnapshot::configured_manual_only(
        "0.1.8",
        "For Linux deb packages, please download updates from the releases page",
    );
    manual.phase = UpdatePhase::Available {
        version: "0.1.9".to_owned(),
        release_tag: "v0.1.9".to_owned(),
        notes: String::new(),
        published_at: String::new(),
        size_bytes: 1024,
    };
    bridge.set_update_status(manual);
    assert!(bridge.download_update().is_err());
    bridge.open_releases_page().expect("open releases");
    assert_eq!(bridge.opened_releases_count(), 1);
}

#[test]
fn unconfigured_update_snapshot_gates_actionable_update_and_titlebar_indicator() {
    let mut unconfigured =
        UpdateStatusSnapshot::unavailable("0.1.8", "Update public key is not configured");
    unconfigured.phase = UpdatePhase::Available {
        version: "0.1.9".to_owned(),
        release_tag: "v0.1.9".to_owned(),
        notes: "test".to_owned(),
        published_at: "2026-12-09".to_owned(),
        size_bytes: 1024,
    };
    assert!(!unconfigured.has_actionable_update());
    assert!(!unconfigured.has_titlebar_indicator());

    unconfigured.phase = UpdatePhase::ReadyToInstall {
        version: "0.1.9".to_owned(),
        release_tag: "v0.1.9".to_owned(),
        notes: String::new(),
    };
    assert!(!unconfigured.has_actionable_update());
    assert!(!unconfigured.has_titlebar_indicator());

    let configured_avail = available_snapshot("0.1.9");
    assert!(configured_avail.has_actionable_update());
    assert!(configured_avail.has_titlebar_indicator());
}
