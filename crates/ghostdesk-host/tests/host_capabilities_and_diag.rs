//! @author kongweiguang

use ghostdesk_application::AuthMethod;
use ghostdesk_host::{
    fs_browser::list_directory_with_guard_blocking,
    host_file_security::build_headless_file_access_guard,
    host_net_diag::{
        HOST_EXT_FEATURE_BITS, build_host_peer_capabilities_ext,
        default_platform_capture_backend_label, interactive_app_desktop,
        peer_supports_live_preview, read_local_net_env_fast,
    },
};
use ghostdesk_infrastructure::FileAccessOperation;
use ghostdesk_protocol::{
    FEAT_APPS_CATALOG_V2, FEAT_DIAG_PROBE, FEAT_MOBILE_VIEWPORT_FIT, FEAT_REMOTE_FILE_OFFER,
    FEAT_STANDALONE_APP, FEAT_STANDALONE_APP_CATALOG, FEAT_STANDALONE_INPUT_EPOCH,
    FEAT_STANDALONE_LIVE_PREVIEW, FEAT_WEBRTC_SIGNAL, FileBrowserFrame, PeerCapabilitiesExtInfo,
};

#[test]
fn headless_host_capabilities_ext_and_fast_net_env_are_consistent() {
    let backend = default_platform_capture_backend_label();
    assert!(!backend.is_empty());

    let hw_msg = build_host_peer_capabilities_ext(true, backend);
    let hw_info = PeerCapabilitiesExtInfo::from_message(&hw_msg).expect("PeerCapabilitiesExt");
    let interactive = cfg!(windows) && interactive_app_desktop();
    assert_eq!(hw_info.supports(FEAT_STANDALONE_APP), interactive);
    assert_eq!(hw_info.supports(FEAT_STANDALONE_APP_CATALOG), interactive);
    assert_eq!(hw_info.supports(FEAT_STANDALONE_LIVE_PREVIEW), interactive);
    assert_eq!(hw_info.supports(FEAT_STANDALONE_INPUT_EPOCH), interactive);
    assert_eq!(
        hw_info.feature_bits
            | FEAT_STANDALONE_APP
            | FEAT_STANDALONE_APP_CATALOG
            | FEAT_STANDALONE_LIVE_PREVIEW
            | FEAT_STANDALONE_INPUT_EPOCH,
        HOST_EXT_FEATURE_BITS
    );
    assert!(hw_info.supports(ghostdesk_protocol::FEAT_APP_ICONS));
    assert!(hw_info.hw_encode);
    assert_eq!(hw_info.capture_backend, backend);
    for bit in [
        FEAT_DIAG_PROBE,
        FEAT_REMOTE_FILE_OFFER,
        FEAT_MOBILE_VIEWPORT_FIT,
        FEAT_APPS_CATALOG_V2,
        FEAT_WEBRTC_SIGNAL,
    ] {
        assert!(hw_info.supports(bit));
    }

    let sw_msg = build_host_peer_capabilities_ext(false, backend);
    let sw_info = PeerCapabilitiesExtInfo::from_message(&sw_msg).expect("PeerCapabilitiesExt");
    assert_eq!(sw_info.feature_bits, hw_info.feature_bits);
    assert!(!sw_info.hw_encode);

    let env = read_local_net_env_fast();
    assert!(env.missing_permissions.is_empty());
}

#[test]
fn handshake_capabilities_select_legacy_recovery_without_misclassifying_new_viewers() {
    let live = PeerCapabilitiesExtInfo {
        feature_bits: FEAT_STANDALONE_APP | FEAT_STANDALONE_LIVE_PREVIEW,
        hw_encode: true,
        capture_backend: "DXGI".into(),
    };
    let legacy = PeerCapabilitiesExtInfo {
        feature_bits: FEAT_STANDALONE_APP,
        hw_encode: true,
        capture_backend: "DXGI".into(),
    };
    assert!(peer_supports_live_preview(Some(&live)));
    assert!(!peer_supports_live_preview(Some(&legacy)));
    assert!(!peer_supports_live_preview(None));
}

#[test]
fn headless_file_access_guard_protects_config_secrets_and_filters_fs_browser_listing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let config_root = temp.path().join("host-root");
    let downloads = config_root.join("downloads");
    std::fs::create_dir_all(&downloads).expect("create downloads");
    let vault_path = config_root.join("vault.toml");
    let key_path = config_root.join("local_vault.key");
    let settings_path = config_root.join("settings.toml");
    let safe_file = downloads.join("readme.txt");
    std::fs::write(&vault_path, b"vault").expect("vault");
    std::fs::write(&key_path, b"key").expect("key");
    std::fs::write(&settings_path, b"settings").expect("settings");
    std::fs::write(&safe_file, b"ok").expect("safe");

    let guard = build_headless_file_access_guard(
        Some(&config_root),
        &downloads,
        false,
        AuthMethod::TrustedPeerKey,
        true,
    );
    assert!(
        guard
            .authorize(&vault_path, FileAccessOperation::ReadDownload)
            .is_err()
    );
    assert!(
        guard
            .authorize(&key_path, FileAccessOperation::ReadDownload)
            .is_err()
    );
    assert!(
        guard
            .authorize(&settings_path, FileAccessOperation::WriteUpload)
            .is_err()
    );
    assert!(
        guard
            .authorize(&safe_file, FileAccessOperation::ReadDownload)
            .is_ok()
    );

    let listing =
        list_directory_with_guard_blocking(&config_root.to_string_lossy(), Some(guard.as_ref()));
    match listing {
        FileBrowserFrame::DirListing { entries, error, .. } => {
            assert!(error.is_none());
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            assert!(names.contains(&"downloads"));
            assert!(!names.contains(&"vault.toml"));
            assert!(!names.contains(&"local_vault.key"));
            assert!(!names.contains(&"settings.toml"));
        }
        other => panic!("expected DirListing, got {other:?}"),
    }
}
#[test]
fn supported_protocol_does_not_authorize_locked_desktop() {
    use ghostdesk_host::host_net_diag::standalone_app_authorized_with;
    assert!(!standalone_app_authorized_with(true, || false));
    assert!(standalone_app_authorized_with(true, || true));
    assert!(!standalone_app_authorized_with(false, || panic!(
        "must not check desktop when protocol capability is absent"
    )));
}
