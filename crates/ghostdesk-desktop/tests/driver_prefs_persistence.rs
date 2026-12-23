//! @author kongweiguang

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError, AssistAuthMode as AppAssistAuthMode, ShutdownDeadline,
    ports::{
        storage::{AppSettings, SecretVault, SettingsStore},
        system::{AutoStartPort, SleepInhibitPort},
    },
};
use ghostdesk_desktop::{
    desktop_prefs::DesktopPrefsManager,
    runtime::{DesktopRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY},
    ui_bridge::build_service_config_patch_for_ui_preferences,
};
use ghostdesk_domain::AccessPolicy;
use ghostdesk_infrastructure::{
    DataDirLayout, EncryptedSecretVault, HostAssistAuthModeDto, LocalSealedKeyFileProvider,
    PatchValue, TomlSettingsStore,
};
use ghostdesk_ui::{AssistAuthMode, UiExtraPreferences};

#[derive(Default)]
struct RecordingSleepInhibitor {
    inhibited: AtomicBool,
    calls: AtomicUsize,
}

impl SleepInhibitPort for RecordingSleepInhibitor {
    fn set_inhibited(&self, inhibited: bool, _reason: &str) -> Result<(), AppError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inhibited.store(inhibited, Ordering::SeqCst);
        Ok(())
    }

    fn is_inhibited(&self) -> bool {
        self.inhibited.load(Ordering::SeqCst)
    }
}

struct NoopAutoStart;

impl AutoStartPort for NoopAutoStart {
    fn is_enabled(&self) -> Result<bool, AppError> {
        Ok(false)
    }

    fn set_enabled(&self, _enabled: bool) -> Result<(), AppError> {
        Ok(())
    }
}

#[test]
fn desktop_prefs_persists_normalizes_and_migrates_driver_preferences() {
    let dir = tempfile::tempdir().expect("tempdir");

    let legacy_json = r#"{
        "prevent_sleep": false,
        "clipboard_assist_auto_detect": true,
        "allow_same_account_control": true,
        "assist_auth_mode": "pin_only",
        "allow_assist_file_transfer": true,
        "mac_win": "command",
        "mac_alt": "option",
        "mac_ctrl": "control",
        "server_url": ""
    }"#;
    std::fs::write(dir.path().join("ui_preferences.json"), legacy_json).expect("write legacy");
    let migrated = DesktopPrefsManager::load_with_isolation(dir.path(), true).ui_preferences();
    assert_eq!(migrated.preferred_virtual_display_driver, None);
    assert_eq!(migrated.preferred_virtual_audio_driver, None);
    assert!(
        migrated.hardware_codec_enabled,
        "legacy ui_preferences.json missing hardware_codec_enabled should default to enabled"
    );
    assert!(
        !migrated.keep_virtual_displays_on_disconnect,
        "legacy ui_preferences.json missing keep_virtual_displays_on_disconnect should default to disabled"
    );

    let mgr = DesktopPrefsManager::load_with_isolation(dir.path(), true);
    let prefs = UiExtraPreferences {
        preferred_virtual_display_driver: Some("parsec_vdd".to_owned()),
        preferred_virtual_audio_driver: Some("{td-c}".to_owned()),
        ..Default::default()
    };
    mgr.save_ui_preferences(prefs).expect("save prefs ok");

    let reloaded = DesktopPrefsManager::load_with_isolation(dir.path(), true).ui_preferences();
    assert_eq!(
        reloaded.preferred_virtual_display_driver.as_deref(),
        Some("parsec_vdd")
    );
    assert_eq!(
        reloaded.preferred_virtual_audio_driver.as_deref(),
        Some("{td-c}")
    );

    let auto_prefs = UiExtraPreferences {
        preferred_virtual_display_driver: Some("auto".to_owned()),
        preferred_virtual_audio_driver: Some("   ".to_owned()),
        ..reloaded
    };
    mgr.save_ui_preferences(auto_prefs)
        .expect("save auto prefs ok");
    let reloaded_auto = DesktopPrefsManager::load_with_isolation(dir.path(), true).ui_preferences();
    assert_eq!(reloaded_auto.preferred_virtual_display_driver, None);
    assert_eq!(reloaded_auto.preferred_virtual_audio_driver, None);

    let sw_only_prefs = UiExtraPreferences {
        hardware_codec_enabled: false,
        keep_virtual_displays_on_disconnect: true,
        ..reloaded_auto
    };
    mgr.save_ui_preferences(sw_only_prefs)
        .expect("save hardware_codec_enabled = false");
    let reloaded_sw = DesktopPrefsManager::load_with_isolation(dir.path(), true).ui_preferences();
    assert!(!reloaded_sw.hardware_codec_enabled);
    assert!(reloaded_sw.keep_virtual_displays_on_disconnect);
}

#[test]
fn unrelated_preference_save_preserves_in_flight_hardware_codec_toggle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = DesktopPrefsManager::load_with_isolation(dir.path(), true);
    let stale_ui_snapshot = mgr.ui_preferences();
    assert!(stale_ui_snapshot.hardware_codec_enabled);

    let toggled = mgr
        .set_hardware_codec_enabled(false)
        .expect("persist hardware toggle");
    assert!(!toggled.hardware_codec_enabled);

    let mut unrelated = stale_ui_snapshot;
    unrelated.prevent_sleep = true;
    let applied = mgr
        .update_ui_preferences_preserving_hardware_codec(unrelated)
        .expect("save unrelated pref");
    assert!(applied.prevent_sleep);
    assert!(
        !applied.hardware_codec_enabled,
        "regular preference save must preserve the latest persisted value of an in-flight hardware toggle"
    );
    let current = mgr.ui_preferences();
    assert!(current.prevent_sleep);
    assert!(!current.hardware_codec_enabled);

    let reloaded = DesktopPrefsManager::load_with_isolation(dir.path(), true).ui_preferences();
    assert!(reloaded.prevent_sleep);
    assert!(
        !reloaded.hardware_codec_enabled,
        "reloading from disk must not revert the hardware toggle to a stale UI snapshot"
    );
}

#[test]
fn single_ui_preference_save_builds_one_complete_service_patch() {
    let previous = UiExtraPreferences::default();
    let applied = UiExtraPreferences {
        assist_auth_mode: AssistAuthMode::Both,
        allow_assist_file_transfer: false,
        allow_same_account_control: false,
        preferred_virtual_display_driver: Some("mtt_vdd".to_owned()),
        preferred_virtual_audio_driver: Some("virtual-mic".to_owned()),
        keep_virtual_displays_on_disconnect: true,
        ..previous.clone()
    };
    let patch = build_service_config_patch_for_ui_preferences(&previous, &applied);
    assert_eq!(patch.assist_auth_mode, Some(HostAssistAuthModeDto::Both));
    assert_eq!(patch.allow_file_transfer, Some(false));
    assert_eq!(patch.allow_same_account, Some(false));
    assert_eq!(
        patch.preferred_virtual_display,
        PatchValue::Set("mtt_vdd".to_owned())
    );
    assert_eq!(
        patch.preferred_virtual_audio,
        PatchValue::Set("virtual-mic".to_owned())
    );
    assert_eq!(patch.keep_virtual_displays_on_disconnect, Some(true));

    let unchanged = build_service_config_patch_for_ui_preferences(&applied, &applied);
    assert_eq!(unchanged.keep_virtual_displays_on_disconnect, None);
}

#[test]
fn partial_legacy_ui_preferences_preserves_assist_auth_mode_and_defaults_missing_fields() {
    let dir_both = tempfile::tempdir().expect("tempdir both");
    std::fs::write(
        dir_both.path().join("ui_preferences.json"),
        r#"{ "assist_auth_mode": "both" }"#,
    )
    .expect("write partial both prefs");

    let mgr_both = DesktopPrefsManager::load_with_isolation(dir_both.path(), true);
    assert!(
        mgr_both.has_explicit_ui_preferences(),
        "partial legacy ui_preferences.json should still be recognized as an existing explicit config"
    );
    let prefs_both = mgr_both.ui_preferences();
    assert_eq!(prefs_both.assist_auth_mode, AssistAuthMode::Both);
    assert_eq!(
        prefs_both,
        UiExtraPreferences {
            assist_auth_mode: AssistAuthMode::Both,
            ..UiExtraPreferences::default()
        }
    );

    let dir_unattended = tempfile::tempdir().expect("tempdir unattended");
    std::fs::write(
        dir_unattended.path().join("ui_preferences.json"),
        r#"{
            "assist_auth_mode": "unattended_only",
            "server_url": "https://relay.example.com"
        }"#,
    )
    .expect("write partial unattended prefs");

    let mgr_unattended = DesktopPrefsManager::load_with_isolation(dir_unattended.path(), true);
    assert!(mgr_unattended.has_explicit_ui_preferences());
    let prefs_unattended = mgr_unattended.ui_preferences();
    assert_eq!(
        prefs_unattended.assist_auth_mode,
        AssistAuthMode::UnattendedOnly
    );
    assert!(!prefs_unattended.prevent_sleep);
    assert!(prefs_unattended.allow_same_account_control);
    assert!(prefs_unattended.clipboard_assist_auto_detect);
    assert!(prefs_unattended.allow_assist_file_transfer);
    assert!(prefs_unattended.hardware_codec_enabled);
    assert!(!prefs_unattended.keep_virtual_displays_on_disconnect);
    assert_eq!(
        prefs_unattended,
        UiExtraPreferences {
            assist_auth_mode: AssistAuthMode::UnattendedOnly,
            server_url: "https://relay.example.com".to_owned(),
            ..UiExtraPreferences::default()
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_ui_preferences_without_assist_auth_mode_preserves_explicit_flag_false_and_derives_both()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy_json = r#"{
        "prevent_sleep": true,
        "allow_same_account_control": false,
        "server_url": "https://relay.legacy.example"
    }"#;
    std::fs::write(dir.path().join("ui_preferences.json"), legacy_json).expect("write legacy");

    let mgr = DesktopPrefsManager::load_with_isolation(dir.path(), true);
    assert!(mgr.has_explicit_ui_preferences());
    assert!(
        !mgr.has_explicit_assist_auth_mode(),
        "legacy config missing assist_auth_mode must not be misclassified as an explicit auth mode selection"
    );
    assert_eq!(
        mgr.ui_preferences().assist_auth_mode,
        AssistAuthMode::PinOnly
    );

    mgr.set_hardware_codec_enabled(false)
        .expect("toggle hardware codec");
    let reloaded = DesktopPrefsManager::load_with_isolation(dir.path(), true);
    assert!(!reloaded.has_explicit_assist_auth_mode());

    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let settings_store = TomlSettingsStore::from_layout(&layout);
    let settings = AppSettings {
        access_policy: AccessPolicy {
            allow_unattended: true,
            ..AccessPolicy::default()
        },
        ..AppSettings::default()
    };
    settings_store
        .save_if_revision_matches(&settings, 0)
        .await
        .expect("seed settings with allow_unattended = true");

    let vault = EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        )),
    );
    vault
        .store_secret(
            UNATTENDED_CHALLENGE_SECRET_VAULT_KEY,
            b"legacy-unattended-secret",
        )
        .await
        .expect("seed unattended secret in vault");

    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");
    assert!(
        !rt.prefs.has_explicit_assist_auth_mode(),
        "startup derivation must not fabricate or write back an explicit assist_auth_mode flag"
    );
    assert_eq!(
        rt.prefs.ui_preferences().assist_auth_mode,
        AssistAuthMode::Both,
        "when explicit assist_auth_mode is absent and an unattended password exists, startup derivation must preserve Both"
    );
    assert_eq!(
        rt.host_orchestrator.assist_auth_mode(),
        AppAssistAuthMode::Both,
        "host_orchestrator auth mode must synchronously derive to Both"
    );

    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[test]
fn unrelated_ui_prefs_updates_preserve_non_explicit_assist_auth_mode_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy_json = r#"{
        "prevent_sleep": false,
        "allow_same_account_control": true
    }"#;
    std::fs::write(dir.path().join("ui_preferences.json"), legacy_json).expect("write legacy");

    let mgr = DesktopPrefsManager::load_with_isolation(dir.path(), true);
    mgr.set_startup_derived_auth_mode(AssistAuthMode::Both);
    assert!(!mgr.has_explicit_assist_auth_mode());

    let mut unrelated = mgr.ui_preferences();
    unrelated.prevent_sleep = true;
    mgr.update_ui_preferences_preserving_hardware_codec(unrelated)
        .expect("preserving hw codec update");
    assert!(
        !mgr.has_explicit_assist_auth_mode(),
        "toggling only prevent_sleep must not fabricate an explicit assist_auth_mode flag"
    );

    mgr.update_ui_preferences_with(|prefs| {
        prefs.allow_same_account_control = false;
    })
    .expect("with unrelated update");
    assert!(
        !mgr.has_explicit_assist_auth_mode(),
        "update_ui_preferences_with without changing assist_auth_mode must preserve the non-explicit flag"
    );

    mgr.update_ui_preferences_with(|prefs| {
        prefs.assist_auth_mode = AssistAuthMode::PinOnly;
    })
    .expect("with explicit mode change");
    assert!(
        mgr.has_explicit_assist_auth_mode(),
        "explicit flag should only be set after actually changing assist_auth_mode"
    );
}

#[test]
fn failed_prevent_sleep_persistence_never_mutates_os_sleep_inhibition() {
    if std::env::var_os(ghostdesk_infrastructure::CONFIG_ROOT_ENV_VAR).is_some() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let inhibitor = Arc::new(RecordingSleepInhibitor::default());
    let mgr = DesktopPrefsManager::load_with_ports(
        dir.path(),
        false,
        Arc::new(NoopAutoStart),
        Arc::clone(&inhibitor) as Arc<dyn SleepInhibitPort>,
    );
    let prefs_path = dir.path().join("ui_preferences.json");

    std::fs::create_dir(&prefs_path).expect("block prefs path with directory");
    let mut enable = mgr.ui_preferences();
    enable.prevent_sleep = true;
    let err = mgr
        .save_ui_preferences(enable)
        .expect_err("preference disk write failure must return an error");
    assert!(
        err.contains("preference") || err.contains("replace"),
        "unexpected error: {err}"
    );
    assert_eq!(
        inhibitor.calls.load(Ordering::SeqCst),
        0,
        "must not call OS prevent-sleep API early when disk write fails"
    );
    assert!(!inhibitor.is_inhibited());
    assert!(!mgr.ui_preferences().prevent_sleep);

    std::fs::remove_dir(&prefs_path).expect("unblock prefs path");
    let mut enable = mgr.ui_preferences();
    enable.prevent_sleep = true;
    mgr.save_ui_preferences(enable)
        .expect("save prevent_sleep = true");
    assert!(inhibitor.is_inhibited());
    assert_eq!(inhibitor.calls.load(Ordering::SeqCst), 1);

    std::fs::remove_file(&prefs_path).expect("remove saved prefs");
    std::fs::create_dir(&prefs_path).expect("block prefs path again");
    let mut disable = mgr.ui_preferences();
    disable.prevent_sleep = false;
    mgr.save_ui_preferences(disable)
        .expect_err("disk write failure when disabling preference must return an error");
    assert!(
        inhibitor.is_inhibited(),
        "disable write failure must not release existing OS prevent-sleep state early"
    );
    assert_eq!(
        inhibitor.calls.load(Ordering::SeqCst),
        1,
        "failed disable save must not invoke OS prevent-sleep API again"
    );
    assert!(
        mgr.ui_preferences().prevent_sleep,
        "in-memory preferences must retain the old value on disk write failure"
    );
}
