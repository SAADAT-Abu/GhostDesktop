//! @author kongweiguang

use ghostdesk_application::AuthMethod;
use ghostdesk_host::host_file_security::build_headless_file_access_guard;
use ghostdesk_infrastructure::{FileAccessOperation, canonical_compare_key};

#[cfg(windows)]
#[test]
fn service_data_parent_preserves_security_boundary() {
    if let Some(base) = std::env::var_os("GHOSTDESK_GUARD_TEST_BASE") {
        let base = std::path::PathBuf::from(base);
        let parent = base.join("GhostDesk");
        let root = parent.join("host");
        let downloads = root.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        for name in ["logs", "terminal_helpers"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        let guard = build_headless_file_access_guard(
            Some(&root),
            &downloads,
            false,
            AuthMethod::TrustedPeerKey,
            true,
        );
        let safe = downloads.join("safe.txt");
        std::fs::write(&safe, b"safe").unwrap();
        assert!(
            guard
                .authorize(&safe, FileAccessOperation::ReadDownload)
                .is_ok()
        );
        assert!(
            guard
                .authorize(&downloads.join("new.txt"), FileAccessOperation::WriteUpload)
                .is_ok()
        );
        assert!(
            guard
                .authorize(&downloads, FileAccessOperation::ListDir)
                .is_ok()
        );
        for path in [
            parent.join("other-secret"),
            root.join("devices.sqlite.v2.bak"),
            root.join(".tmp-snapshot"),
            root.join("logs"),
            root.join("terminal_helpers"),
        ] {
            assert!(
                guard
                    .authorize(&path, FileAccessOperation::WriteUpload)
                    .is_err(),
                "{}",
                path.display()
            );
        }
        for name in ["logs", "terminal_helpers"] {
            let sensitive = root.join(name);
            let restricted = build_headless_file_access_guard(
                Some(&root),
                &sensitive,
                false,
                AuthMethod::TrustedPeerKey,
                true,
            );
            assert!(
                restricted
                    .authorize(&sensitive, FileAccessOperation::ListDir)
                    .is_err()
            );
        }
        let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert!(
            guard
                .authorize(&windows, FileAccessOperation::ListDir)
                .is_err()
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "service_data_parent_preserves_security_boundary",
            "--nocapture",
        ])
        .env("ProgramData", temp.path())
        .env("GHOSTDESK_GUARD_TEST_BASE", temp.path())
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn nested_downloads_do_not_expose_config_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("config");
    let downloads = root.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let guard = build_headless_file_access_guard(
        Some(&root),
        &downloads,
        false,
        AuthMethod::TrustedPeerKey,
        true,
    );
    for name in [
        "devices.sqlite.v2.bak",
        "devices.sqlite.v2.bak-wal",
        "future-secret",
        ".tmp-snapshot",
    ] {
        let path = root.join(name);
        std::fs::write(&path, b"secret").unwrap();
        assert!(
            guard
                .authorize(&path, FileAccessOperation::ReadDownload)
                .is_err(),
            "{name}"
        );
        assert!(
            guard
                .authorize(&path, FileAccessOperation::WriteUpload)
                .is_err(),
            "{name}"
        );
        assert!(
            guard.replace_clipboard_offered_files(&[path]).is_empty(),
            "{name}"
        );
    }
    let safe = downloads.join("safe.txt");
    std::fs::write(&safe, b"safe").unwrap();
    assert!(
        guard
            .authorize(&safe, FileAccessOperation::ReadDownload)
            .is_ok()
    );
    assert!(
        guard
            .authorize(&downloads.join("new.txt"), FileAccessOperation::WriteUpload)
            .is_ok()
    );
    assert!(guard.authorize(&root, FileAccessOperation::ListDir).is_ok());
    let same = build_headless_file_access_guard(
        Some(&root),
        &root,
        false,
        AuthMethod::TrustedPeerKey,
        true,
    );
    assert!(
        same.authorize(
            &root.join("future-secret"),
            FileAccessOperation::ReadDownload
        )
        .is_err()
    );
}

#[test]
fn system_service_config_downloads_never_become_allowed_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("config");
    let downloads = root.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let safe = downloads.join("safe.txt");
    std::fs::write(&safe, b"safe").unwrap();
    let guard = build_headless_file_access_guard(
        Some(&root),
        &downloads,
        true,
        AuthMethod::TrustedPeerKey,
        true,
    );

    let allowed = guard
        .allowed_roots()
        .expect("system service must always use restricted roots");
    let download_key = canonical_compare_key(&downloads);
    assert!(
        !allowed
            .iter()
            .any(|root| canonical_compare_key(root) == download_key),
        "caller downloads directory must not independently enter service-mode allowed roots"
    );
    assert!(
        guard
            .authorize(&downloads, FileAccessOperation::ListDir)
            .is_err()
    );
    assert!(
        guard
            .authorize(&safe, FileAccessOperation::ReadDownload)
            .is_err()
    );
    if allowed.is_empty() {
        assert!(guard.check_list_roots_permitted().is_err());
    }
}
