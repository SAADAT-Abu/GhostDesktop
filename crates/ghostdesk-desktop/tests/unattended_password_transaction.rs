//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::{
    AssistAuthMode as AppAssistAuthMode, ShutdownDeadline, ports::storage::SecretVault,
};
use ghostdesk_desktop::{
    desktop_prefs::DesktopPrefsManager,
    runtime::{DesktopRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY},
    ui_bridge::DesktopUiBridge,
};
use ghostdesk_infrastructure::{DataDirLayout, UNATTENDED_PASSWORD_HASH_KEY};
use ghostdesk_ui::AssistAuthMode;
use tempfile::tempdir;

#[test]
fn committed_password_preference_fence_cancel_restores_absent_file_and_flags() {
    let temp = tempdir().expect("temp dir");
    let mgr = DesktopPrefsManager::load_with_isolation(temp.path(), true);
    let prefs_path = temp.path().join("ui_preferences.json");
    assert!(!prefs_path.exists());
    assert!(!mgr.has_explicit_assist_auth_mode());

    let fence = mgr.begin_preferences_fence();
    mgr.update_ui_preferences_with_fence(&fence, |prefs| {
        prefs.assist_auth_mode = AssistAuthMode::Both;
    })
    .expect("commit fenced Both preference");
    assert!(prefs_path.exists());
    assert!(mgr.has_explicit_assist_auth_mode());
    assert_eq!(mgr.ui_preferences().assist_auth_mode, AssistAuthMode::Both);

    mgr.cancel_preferences_fence(&fence)
        .expect("cancel committed fence");
    assert!(
        !prefs_path.exists(),
        "preferences file that did not exist before the transaction must not remain after cancellation"
    );
    assert!(!mgr.has_explicit_ui_preferences());
    assert!(!mgr.has_explicit_assist_auth_mode());
    assert_eq!(
        mgr.ui_preferences().assist_auth_mode,
        AssistAuthMode::PinOnly,
        "in-memory auth mode from before the transaction must be restored after cancellation"
    );
}

#[test]
fn preference_fence_panic_unwind_releases_cancellation_without_hanging() {
    let temp = tempdir().expect("temp dir");
    let mgr = Arc::new(DesktopPrefsManager::load_with_isolation(temp.path(), true));
    let fence = mgr.begin_preferences_fence();

    let panic_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = mgr.update_ui_preferences_with_fence(&fence, |_| {
            panic!("intentional fence mutator panic");
        });
    }));
    assert!(
        panic_result.is_err(),
        "test must actually trigger a mutator panic"
    );

    let cancel_mgr = Arc::clone(&mgr);
    let cancel_fence = Arc::clone(&fence);
    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
    let cancel_thread = std::thread::spawn(move || {
        let result = cancel_mgr.cancel_preferences_fence(&cancel_fence);
        cancel_tx.send(result).expect("send cancellation result");
    });
    let cancel_result = cancel_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("cancelling preferences transaction after panic deadlocked");
    cancel_thread.join().expect("join cancellation thread");
    cancel_result.expect("cancellation after panic cleanup should succeed without rollback");
    assert!(
        !temp.path().join("ui_preferences.json").exists(),
        "panicking mutator must not persist any preferences to disk"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unattended_clear_timeout_cannot_land_delayed_pin_only_write() {
    let temp = tempdir().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");

    rt.password_store
        .set_password("old-password-123")
        .await
        .expect("seed old password");
    rt.vault
        .store_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY, b"old-password-123")
        .await
        .expect("seed old challenge secret");
    rt.host_orchestrator
        .set_unattended_secret(Some(b"old-password-123".to_vec()));
    rt.host_orchestrator
        .set_assist_auth_mode(AppAssistAuthMode::Both);
    rt.prefs
        .update_ui_preferences_with(|prefs| {
            prefs.assist_auth_mode = AssistAuthMode::Both;
        })
        .expect("persist initial Both mode");
    let old_hash = rt
        .vault
        .load_secret(UNATTENDED_PASSWORD_HASH_KEY)
        .await
        .expect("load old hash")
        .expect("old hash exists");

    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let hold_prefs = Arc::clone(&rt.prefs);
    let hold_thread = std::thread::spawn(move || {
        hold_prefs
            .update_ui_preferences_with(|_| {
                entered_tx.send(()).expect("notify lock entered");
                release_rx
                    .recv_timeout(Duration::from_secs(15))
                    .expect("release preference lock");
            })
            .expect("hold preference mutation lock");
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("preference lock holder entered");

    let bridge = DesktopUiBridge::new(Arc::clone(&rt));
    let op_bridge = Arc::clone(&bridge);
    let err = tokio::task::spawn_blocking(move || {
        op_bridge.execute_unattended_password_op_with_budget(41, "", true, Duration::from_secs(2))
    })
    .await
    .expect("join clear operation")
    .expect_err("preference disk flush timeout must fail the clear operation");
    assert!(
        err.contains("timed out"),
        "expected timeout error, got: {err}"
    );

    let restored_hash = rt
        .vault
        .load_secret(UNATTENDED_PASSWORD_HASH_KEY)
        .await
        .expect("load restored hash")
        .expect("restored hash exists");
    assert_eq!(
        restored_hash, old_hash,
        "password hash must roll back to old value"
    );
    let restored_secret = rt
        .vault
        .load_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY)
        .await
        .expect("load restored challenge")
        .expect("restored challenge exists");
    assert_eq!(
        restored_secret.as_slice(),
        b"old-password-123",
        "challenge secret must roll back to old value"
    );
    assert!(
        rt.host_orchestrator.has_unattended_secret(),
        "failed clear must not erase the old password in orchestrator"
    );
    assert_eq!(
        rt.host_orchestrator.assist_auth_mode(),
        AppAssistAuthMode::Both,
        "failed clear must not prematurely switch orchestrator auth mode"
    );

    release_tx.send(()).expect("release preference lock");
    hold_thread.join().expect("join preference lock holder");
    tokio::time::sleep(Duration::from_millis(400)).await;

    assert_eq!(
        rt.prefs.ui_preferences().assist_auth_mode,
        AssistAuthMode::Both,
        "delayed task after timeout cancellation must not change in-memory preference to PinOnly"
    );
    let disk: serde_json::Value = serde_json::from_slice(
        &std::fs::read(temp.path().join("ui_preferences.json")).expect("read persisted prefs"),
    )
    .expect("parse persisted prefs");
    assert_eq!(
        disk.get("assist_auth_mode")
            .and_then(|value| value.as_str()),
        Some("both"),
        "delayed task after timeout cancellation must not flush stale PinOnly to disk"
    );

    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_time_unattended_setup_pref_failure_rolls_back_and_surfaces_error() {
    let temp = tempdir().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");
    assert!(
        !rt.prefs.has_explicit_assist_auth_mode(),
        "initial setup scenario must not have an explicit auth mode"
    );
    let initial_prefs = rt.prefs.ui_preferences();
    let initial_mode = rt.host_orchestrator.assist_auth_mode();
    let initial_secret = rt.host_orchestrator.has_unattended_secret();

    let prefs_path = temp.path().join("ui_preferences.json");
    if prefs_path.is_dir() {
        std::fs::remove_dir_all(&prefs_path).expect("remove old prefs dir");
    } else if prefs_path.exists() {
        std::fs::remove_file(&prefs_path).expect("remove old prefs file");
    }
    std::fs::create_dir(&prefs_path).expect("block prefs path with directory");

    let bridge = DesktopUiBridge::new(Arc::clone(&rt));
    let op_bridge = Arc::clone(&bridge);
    let err = tokio::task::spawn_blocking(move || {
        op_bridge.execute_unattended_password_op_with_budget(
            42,
            "brand-new-password",
            false,
            Duration::from_secs(5),
        )
    })
    .await
    .expect("join first-time setup")
    .expect_err("persisting Both preference failure must fail initial setup");
    assert!(
        err.contains("for the first time") && err.contains("ersist"),
        "error must clearly expose initial setup persistence failure, got: {err}"
    );

    assert!(
        rt.vault
            .load_secret(UNATTENDED_PASSWORD_HASH_KEY)
            .await
            .expect("load password hash")
            .is_none(),
        "new password hash must be rolled back and deleted after persistence failure"
    );
    assert!(
        rt.vault
            .load_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY)
            .await
            .expect("load challenge secret")
            .is_none(),
        "new challenge secret must be rolled back and deleted after persistence failure"
    );
    assert_eq!(
        rt.host_orchestrator.has_unattended_secret(),
        initial_secret,
        "persistence failure must not commit the new password to orchestrator"
    );
    assert_eq!(
        rt.host_orchestrator.assist_auth_mode(),
        initial_mode,
        "persistence failure must not commit Both to orchestrator"
    );
    assert_eq!(
        rt.prefs.ui_preferences().assist_auth_mode,
        initial_prefs.assist_auth_mode,
        "persistence failure must not alter in-memory auth mode"
    );

    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}
