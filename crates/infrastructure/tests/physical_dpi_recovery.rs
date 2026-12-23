//! @author kongweiguang

use std::{
    cell::RefCell,
    collections::BTreeMap,
    error::Error,
    fs,
    sync::atomic::{AtomicBool, Ordering},
};

use ghostdesk_infrastructure::{
    DataDirLayout, InfraError, PHYSICAL_DPI_STATE_FILENAME, PHYSICAL_DPI_STATE_SCHEMA_VERSION,
    PersistedPhysicalDpiState, PhysicalDpiRecoveryStore, physical_display_dpi_state_path,
    virtual_display_state_path,
};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn physical_dpi_state_file_is_sibling_of_virtual_display_state() -> TestResult {
    let dir = tempfile::tempdir()?;
    let layout = DataDirLayout::from_root(dir.path())?;
    let vdd_path = virtual_display_state_path(dir.path());
    let dpi_path = physical_display_dpi_state_path(dir.path());

    assert_eq!(vdd_path.parent(), dpi_path.parent());
    assert_eq!(layout.physical_display_dpi_state_path(), dpi_path);
    assert_eq!(
        dpi_path.file_name().and_then(|n| n.to_str()),
        Some(PHYSICAL_DPI_STATE_FILENAME)
    );
    Ok(())
}

#[test]
fn physical_dpi_write_ahead_persists_before_apply_and_recovers_after_crash() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = PhysicalDpiRecoveryStore::in_config_root(dir.path());

    let seen_on_disk_before_apply = AtomicBool::new(false);
    let effective = store.apply_dpi_scale_with_recovery(r"\\.\DISPLAY1", 100, 150, || {
        let on_disk = store.load()?;
        let entry = on_disk
            .get(r"\\.\DISPLAY1")
            .ok_or_else(|| InfraError::SystemControl {
                action: "test",
                reason: "write-ahead state was not persisted before apply".to_owned(),
            })?;
        assert_eq!(entry.original_scale_percent, 100);
        assert_eq!(entry.applied_scale_percent, 150);
        seen_on_disk_before_apply.store(true, Ordering::SeqCst);
        Ok(125)
    })?;
    assert!(seen_on_disk_before_apply.load(Ordering::SeqCst));
    assert_eq!(effective, 125);

    let after_first = store.load()?;
    let entry = after_first
        .get(r"\\.\display1")
        .ok_or("should support case-insensitive lookup")?;
    assert_eq!(entry.original_scale_percent, 100);
    assert_eq!(entry.applied_scale_percent, 125);

    store.apply_dpi_scale_with_recovery(r"\\.\display1", 125, 200, || Ok(200))?;
    let after_second = store.load()?;
    assert_eq!(after_second.entries.len(), 1);
    let entry2 = after_second.get(r"\\.\DISPLAY1").ok_or("missing entry")?;
    assert_eq!(entry2.original_scale_percent, 100);
    assert_eq!(entry2.applied_scale_percent, 200);

    let rebooted_store = PhysicalDpiRecoveryStore::in_config_root(dir.path());
    let restored_calls: RefCell<Vec<(String, u16)>> = RefCell::new(Vec::new());
    let report = rebooted_store.restore_persisted_with(
        |_dev| true,
        |dev, pct| {
            restored_calls.borrow_mut().push((dev.to_owned(), pct));
            Ok(())
        },
    )?;

    assert!(report.is_clean());
    assert_eq!(report.restored_devices, vec![r"\\.\DISPLAY1".to_owned()]);
    assert_eq!(
        restored_calls.into_inner(),
        vec![(r"\\.\DISPLAY1".to_owned(), 100)]
    );
    assert!(!rebooted_store.path().exists());
    Ok(())
}

#[test]
fn physical_dpi_refuses_apply_when_write_ahead_fails_and_rolls_back_on_apply_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    let blocked_path = dir.path().join(PHYSICAL_DPI_STATE_FILENAME);
    fs::create_dir(&blocked_path)?;
    let blocked_store = PhysicalDpiRecoveryStore::new(blocked_path);
    let apply_invoked = AtomicBool::new(false);
    let err = blocked_store
        .apply_dpi_scale_with_recovery(r"\\.\DISPLAY1", 100, 150, || {
            apply_invoked.store(true, Ordering::SeqCst);
            Ok(150)
        })
        .err()
        .ok_or("disk write failure must refuse DPI modification")?;
    assert!(
        !apply_invoked.load(Ordering::SeqCst),
        "must never execute apply when disk write fails"
    );
    assert!(!err.to_string().is_empty());

    let clean_dir = tempfile::tempdir()?;
    let store = PhysicalDpiRecoveryStore::in_config_root(clean_dir.path());
    let apply_err = store
        .apply_dpi_scale_with_recovery(r"\\.\DISPLAY1", 100, 150, || {
            Err(InfraError::SystemControl {
                action: "set_display_scale",
                reason: "CCD driver rejected".to_owned(),
            })
        })
        .err()
        .ok_or("apply failure must propagate error upward")?;
    assert!(apply_err.to_string().contains("CCD driver rejected"));
    assert!(
        !store.path().exists(),
        "failed first modification must not leave empty dirty state file"
    );
    Ok(())
}

#[test]
fn physical_dpi_recovery_retains_failed_entries_prunes_inactive_and_rejects_corrupt_state()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let store = PhysicalDpiRecoveryStore::in_config_root(dir.path());

    store.apply_dpi_scale_with_recovery(r"\\.\DISPLAY1", 100, 150, || Ok(150))?;
    store.apply_dpi_scale_with_recovery(r"\\.\DISPLAY2", 125, 175, || Ok(175))?;
    store.apply_dpi_scale_with_recovery(r"\\.\DISPLAY3", 100, 200, || Ok(200))?;

    let restored: RefCell<BTreeMap<String, u16>> = RefCell::new(BTreeMap::new());
    let report = store.restore_persisted_with(
        |dev| !dev.eq_ignore_ascii_case(r"\\.\DISPLAY3"),
        |dev, pct| {
            if dev.eq_ignore_ascii_case(r"\\.\DISPLAY2") {
                return Err(InfraError::SystemControl {
                    action: "restore",
                    reason: "temporarily busy".to_owned(),
                });
            }
            restored.borrow_mut().insert(dev.to_owned(), pct);
            Ok(())
        },
    )?;

    assert!(!report.is_clean());
    assert_eq!(report.restored_devices, vec![r"\\.\DISPLAY1".to_owned()]);
    assert_eq!(
        report.pruned_inactive_devices,
        vec![r"\\.\DISPLAY3".to_owned()]
    );
    assert_eq!(report.failures.len(), 1);

    let remaining = store.load()?;
    assert_eq!(remaining.entries.len(), 1);
    assert!(remaining.get(r"\\.\DISPLAY2").is_some());

    let retry_report = store.restore_persisted_with(|_| true, |_, _| Ok(()))?;
    assert!(retry_report.is_clean());
    assert_eq!(
        retry_report.restored_devices,
        vec![r"\\.\DISPLAY2".to_owned()]
    );
    assert!(!store.path().exists());

    let bad_state = PersistedPhysicalDpiState {
        schema_version: PHYSICAL_DPI_STATE_SCHEMA_VERSION + 99,
        entries: BTreeMap::new(),
    };
    fs::write(store.path(), serde_json::to_vec(&bad_state)?)?;
    assert!(store.load().is_err());

    fs::write(store.path(), b"{invalid-json")?;
    assert!(store.load().is_err());
    Ok(())
}
