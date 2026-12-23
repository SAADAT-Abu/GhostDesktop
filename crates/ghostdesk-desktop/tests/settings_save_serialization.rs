//! @author kongweiguang

#![allow(clippy::await_holding_lock)]

use std::{
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};

use ghostdesk_application::{
    AppError, ShutdownDeadline,
    ports::{
        storage::{SettingsStore, ThemePreference},
        system::AutoStartPort,
        transport::RelayPolicy,
    },
};
use ghostdesk_desktop::{
    runtime::{DesktopRuntime, WindowCommand},
    session_bridge::{is_real_gui_thread, record_gui_thread},
};
use ghostdesk_infrastructure::{DataDirLayout, TomlSettingsStore};
use tempfile::TempDir;

static GUI_THREAD_LOCK: Mutex<()> = Mutex::new(());

struct GuiThreadTestGuard(Option<MutexGuard<'static, ()>>);

impl GuiThreadTestGuard {
    fn acquire() -> Self {
        let guard = GUI_THREAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::thread::spawn(record_gui_thread).join();
        assert!(
            !is_real_gui_thread(),
            "current thread should not still be identified as real GUI thread after acquiring test lock"
        );
        Self(Some(guard))
    }
}

impl Drop for GuiThreadTestGuard {
    fn drop(&mut self) {
        let _ = std::thread::spawn(record_gui_thread).join();
        drop(self.0.take());
    }
}

struct GuiOptimisticHookGuard(Arc<DesktopRuntime>);

impl Drop for GuiOptimisticHookGuard {
    fn drop(&mut self) {
        self.0.set_gui_optimistic_transaction_hook_for_test(None);
    }
}

struct AdvertisedRelaySaveHookGuard(Arc<DesktopRuntime>);

impl Drop for AdvertisedRelaySaveHookGuard {
    fn drop(&mut self) {
        self.0
            .account_sync
            .set_advertised_relay_save_hook_for_test(None);
    }
}

struct ControlledFailingAutoStart {
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl ControlledFailingAutoStart {
    fn fail_immediately() -> Self {
        Self {
            gate: Mutex::new(None),
        }
    }

    fn fail_after_gate() -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Self {
                gate: Mutex::new(Some((entered_tx, release_rx))),
            },
            entered_rx,
            release_tx,
        )
    }
}

impl AutoStartPort for ControlledFailingAutoStart {
    fn is_enabled(&self) -> Result<bool, AppError> {
        Ok(false)
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), AppError> {
        if !enabled {
            return Ok(());
        }
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((entered_tx, release_rx)) = gate {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        }
        Err(AppError::Internal(
            "simulated auto_start failure".to_owned(),
        ))
    }
}

struct GatedRecordingAutoStart {
    enabled: Mutex<bool>,
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl GatedRecordingAutoStart {
    fn gated() -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Self {
                enabled: Mutex::new(false),
                gate: Mutex::new(Some((entered_tx, release_rx))),
            },
            entered_rx,
            release_tx,
        )
    }
}

impl AutoStartPort for GatedRecordingAutoStart {
    fn is_enabled(&self) -> Result<bool, AppError> {
        Ok(*self
            .enabled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), AppError> {
        if enabled {
            let gate = self
                .gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some((entered_tx, release_rx)) = gate {
                let _ = entered_tx.send(());
                if release_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                    return Err(AppError::Internal(
                        "timed out waiting to apply auto_start".to_owned(),
                    ));
                }
            }
        }
        *self
            .enabled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = enabled;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_rapid_sequential_saves_persist_in_exact_order_and_recover_on_failure() {
    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout.clone(), true)
        .await
        .expect("start desktop runtime");
    let cmd_rx = rt.take_window_command_receiver().expect("window cmd rx");
    let bridge = rt.ui_bridge();

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    let gui_thread = std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "dedicated GUI thread must enter GUI optimistic save path"
        );
        let mut expected_rev = rt_gui.cached_settings().revision;
        for step in 1..=5u64 {
            let mut draft = rt_gui.cached_settings();
            draft.device_name = format!("Rapid-Host-{step}");
            let saved = bridge_gui
                .save_settings(draft, expected_rev)
                .expect("optimistic GUI save succeeds");
            assert_eq!(saved.revision, expected_rev + 1);
            assert_eq!(saved.device_name, format!("Rapid-Host-{step}"));
            expected_rev = saved.revision;
        }
        expected_rev
    });
    let final_expected_rev = gui_thread.join().expect("join GUI thread rapid saves");

    rt.wait_for_settings_saves_idle().await;

    let disk_after_rapid = rt.settings_store.load().await.expect("load disk settings");
    assert_eq!(disk_after_rapid.revision, final_expected_rev);
    assert_eq!(disk_after_rapid.device_name, "Rapid-Host-5");
    assert_eq!(rt.cached_settings().revision, final_expected_rev);
    assert_eq!(rt.cached_settings().device_name, "Rapid-Host-5");

    let external_store = TomlSettingsStore::from_layout(&layout);
    let mut external_draft = disk_after_rapid.clone();
    external_draft.device_name = "External-Authoritative".to_owned();
    let external_saved = external_store
        .save_if_revision_matches(&external_draft, disk_after_rapid.revision)
        .await
        .expect("external store bumps disk revision");
    assert_eq!(external_saved.revision, final_expected_rev + 1);

    while cmd_rx.try_recv().is_ok() {}

    let rt_gui_fail = Arc::clone(&rt);
    let bridge_gui_fail = Arc::clone(&bridge);
    let fail_thread = std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "failure recovery test must use GUI path"
        );
        let mut stale_draft = rt_gui_fail.cached_settings();
        let stale_rev = stale_draft.revision;
        stale_draft.device_name = "Stale-Optimistic-Fail".to_owned();
        let _ = bridge_gui_fail
            .save_settings(stale_draft, stale_rev)
            .expect("optimistic GUI save enqueues");
    });
    fail_thread.join().expect("join GUI fail thread");

    rt.wait_for_settings_saves_idle().await;

    let healed_cached = rt.cached_settings();
    assert_eq!(healed_cached.revision, external_saved.revision);
    assert_eq!(healed_cached.device_name, "External-Authoritative");

    let mut saw_refresh = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if matches!(cmd, WindowCommand::RefreshConsoleSnapshots) {
            saw_refresh = true;
        }
    }
    assert!(
        saw_refresh,
        "must send RefreshConsoleSnapshots to notify UI after recovering from settings flush failure"
    );

    let rt_gui_recover = Arc::clone(&rt);
    let bridge_gui_recover = Arc::clone(&bridge);
    let recover_thread = std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "save after recovery must use GUI path"
        );
        let mut next = rt_gui_recover.cached_settings();
        let expected = next.revision;
        next.device_name = "Recovered-After-Failure".to_owned();
        bridge_gui_recover
            .save_settings(next, expected)
            .expect("recovered GUI save succeeds")
    });
    let recovered_opt = recover_thread.join().expect("join GUI recover thread");
    rt.wait_for_settings_saves_idle().await;

    let disk_final = rt.settings_store.load().await.expect("load final settings");
    assert_eq!(disk_final.revision, recovered_opt.revision);
    assert_eq!(disk_final.device_name, "Recovered-After-Failure");
    assert_eq!(rt.cached_settings().device_name, "Recovered-After-Failure");

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_optimistic_and_queue_failure_clears_dirty_jobs_and_keeps_revision_consistent() {
    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout.clone(), true)
        .await
        .expect("start desktop runtime");
    let cmd_rx = rt.take_window_command_receiver().expect("window cmd rx");
    let bridge = rt.ui_bridge();

    let rt_init = Arc::clone(&rt);
    let bridge_init = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "baseline settings save should use GUI path"
        );
        let mut draft = rt_init.cached_settings();
        let rev = draft.revision;
        draft.device_name = "Baseline-Host".to_owned();
        let saved = bridge_init
            .save_settings(draft, rev)
            .expect("baseline GUI save");
        assert_eq!(saved.revision, rev + 1);
    })
    .join()
    .expect("join baseline GUI thread");
    rt.wait_for_settings_saves_idle().await;
    let baseline = rt.settings_store.load().await.expect("load baseline");
    assert_eq!(baseline.revision, 1);
    assert_eq!(baseline.device_name, "Baseline-Host");

    let rt_rej = Arc::clone(&rt);
    let bridge_rej = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "optimistic pre-validation rejection test should use GUI path"
        );
        let mut wrong_rev_draft = rt_rej.cached_settings();
        wrong_rev_draft.device_name = "Dirty-Wrong-Rev".to_owned();
        assert!(
            bridge_rej.save_settings(wrong_rev_draft, 99).is_err(),
            "GUI optimistic save must synchronously reject on revision mismatch"
        );

        let mut invalid_relay_draft = rt_rej.cached_settings();
        let rev = invalid_relay_draft.revision;
        invalid_relay_draft.device_name = "Dirty-Invalid-Relay".to_owned();
        invalid_relay_draft.relay_policy = RelayPolicy::Custom(Vec::new());
        assert!(
            bridge_rej.save_settings(invalid_relay_draft, rev).is_err(),
            "invalid custom relay must be synchronously blocked before enqueueing"
        );
    })
    .join()
    .expect("join GUI rejection thread");
    rt.wait_for_settings_saves_idle().await;
    assert_eq!(rt.cached_settings().revision, 1);
    assert_eq!(rt.cached_settings().device_name, "Baseline-Host");
    let disk_after_rej = rt
        .settings_store
        .load()
        .await
        .expect("load after rejection");
    assert_eq!(disk_after_rej.revision, 1);
    assert_eq!(disk_after_rej.device_name, "Baseline-Host");

    let external_store = TomlSettingsStore::from_layout(&layout);
    let mut ext1 = disk_after_rej.clone();
    ext1.device_name = "External-Rev-2".to_owned();
    let ext1_saved = external_store
        .save_if_revision_matches(&ext1, 1)
        .await
        .expect("external bump to rev 2");
    let mut ext2 = ext1_saved.clone();
    ext2.device_name = "External-Rev-3".to_owned();
    let ext2_saved = external_store
        .save_if_revision_matches(&ext2, 2)
        .await
        .expect("external bump to rev 3");
    assert_eq!(ext2_saved.revision, 3);

    while cmd_rx.try_recv().is_ok() {}
    let rt_conflict = Arc::clone(&rt);
    let bridge_conflict = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "queue conflict test should use GUI path"
        );
        let mut d1 = rt_conflict.cached_settings();
        d1.device_name = "Dirty-Queue-1".to_owned();
        bridge_conflict
            .save_settings(d1, 1)
            .expect("optimistic enqueue #1");

        let mut d2 = rt_conflict.cached_settings();
        d2.device_name = "Dirty-Queue-2".to_owned();
        let _ = bridge_conflict.save_settings(d2, 2);
    })
    .join()
    .expect("join GUI conflict thread");
    rt.wait_for_settings_saves_idle().await;

    let disk_after_conflict = rt
        .settings_store
        .load()
        .await
        .expect("load disk after conflict");
    assert_eq!(disk_after_conflict.revision, 3);
    assert_eq!(disk_after_conflict.device_name, "External-Rev-3");
    assert_eq!(rt.cached_settings().revision, 3);
    assert_eq!(rt.cached_settings().device_name, "External-Rev-3");
    assert!(
        cmd_rx
            .try_iter()
            .any(|cmd| matches!(cmd, WindowCommand::RefreshConsoleSnapshots)),
        "must notify UI to refresh snapshots after recovering from queue conflict"
    );

    assert!(
        !is_real_gui_thread(),
        "synchronous save after conflict recovery must run on non-GUI thread"
    );
    let mut normal_draft = rt.cached_settings();
    normal_draft.device_name = "Normal-After-Conflict".to_owned();
    let normal_saved = bridge
        .save_settings(normal_draft, 3)
        .expect("off-GUI normal save after conflict");
    assert_eq!(normal_saved.revision, 4);
    assert_eq!(normal_saved.device_name, "Normal-After-Conflict");
    let disk_rev4 = rt.settings_store.load().await.expect("load rev 4");
    assert_eq!(disk_rev4.revision, 4);
    assert_eq!(disk_rev4.device_name, "Normal-After-Conflict");

    let settings_path = layout.settings_path();
    let backup_toml = std::fs::read(&settings_path).expect("backup settings.toml");
    std::fs::remove_file(&settings_path).expect("remove settings.toml");
    std::fs::create_dir(&settings_path).expect("block settings.toml with dir");

    while cmd_rx.try_recv().is_ok() {}
    let rt_io_fail = Arc::clone(&rt);
    let bridge_io_fail = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(is_real_gui_thread(), "I/O failure test should use GUI path");
        let mut d1 = rt_io_fail.cached_settings();
        d1.device_name = "Dirty-IO-1".to_owned();
        bridge_io_fail
            .save_settings(d1, 4)
            .expect("optimistic enqueue during IO failure");

        let mut d2 = rt_io_fail.cached_settings();
        d2.device_name = "Dirty-IO-2".to_owned();
        let _ = bridge_io_fail.save_settings(d2, 5);
    })
    .join()
    .expect("join GUI IO fail thread");
    rt.wait_for_settings_saves_idle().await;

    std::fs::remove_dir(&settings_path).expect("remove blocking dir");
    std::fs::write(&settings_path, &backup_toml).expect("restore settings.toml");

    assert_eq!(
        rt.cached_settings().revision,
        4,
        "when both flush and reload fail, cached_settings.revision must roll back to disk-consistent #4"
    );
    assert!(
        cmd_rx
            .try_iter()
            .any(|cmd| matches!(cmd, WindowCommand::RefreshConsoleSnapshots)),
        "must notify UI to refresh after recovering from flush failure"
    );

    assert!(
        !is_real_gui_thread(),
        "normal save after disk I/O recovery must run on non-GUI thread"
    );
    let mut clean_after_io = rt
        .settings_store
        .load()
        .await
        .expect("reload restored rev 4");
    clean_after_io.theme = ThemePreference::Dark;
    let saved_after_io = bridge
        .save_settings(clean_after_io, 4)
        .expect("normal save succeeds after IO recovery");
    assert_eq!(saved_after_io.revision, 5);
    assert_eq!(saved_after_io.device_name, "Normal-After-Conflict");
    assert_eq!(saved_after_io.theme, ThemePreference::Dark);

    let disk_final = rt.settings_store.load().await.expect("load final settings");
    assert_eq!(disk_final.revision, 5);
    assert_eq!(disk_final.device_name, "Normal-After-Conflict");
    assert_eq!(disk_final.theme, ThemePreference::Dark);
    assert_eq!(rt.cached_settings(), disk_final);

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn theme_only_save_emits_theme_refresh_without_autostart_blocking() {
    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");
    let cmd_rx = rt.take_window_command_receiver().expect("window cmd rx");
    let bridge = rt.ui_bridge();

    let initial = rt.cached_settings();
    assert!(!initial.launch_on_startup);
    while cmd_rx.try_recv().is_ok() {}

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    let saved_gui = std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "theme-only GUI test must use GUI path"
        );
        let mut draft = rt_gui.cached_settings();
        let rev = draft.revision;
        draft.theme = ThemePreference::Dark;
        bridge_gui
            .save_settings(draft, rev)
            .expect("GUI theme-only save succeeds")
    })
    .join()
    .expect("join GUI theme thread");
    assert_eq!(saved_gui.theme, ThemePreference::Dark);
    assert!(!saved_gui.launch_on_startup);

    tokio::time::timeout(Duration::from_secs(3), rt.wait_for_settings_saves_idle())
        .await
        .expect("theme-only background flush should finish within bounded time without autostart blocking");

    let cmds_gui: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        cmds_gui.iter().any(|cmd| matches!(
            cmd,
            WindowCommand::RefreshAllThemes {
                preference: ThemePreference::Dark,
                reduce_motion: false,
            }
        )),
        "theme-only change must dispatch RefreshAllThemes(Dark)"
    );
    let disk_after_gui = rt
        .settings_store
        .load()
        .await
        .expect("load after GUI theme");
    assert_eq!(disk_after_gui.theme, ThemePreference::Dark);
    assert!(!disk_after_gui.launch_on_startup);
    assert_eq!(rt.cached_settings(), disk_after_gui);

    assert!(
        !is_real_gui_thread(),
        "theme-only non-GUI test must run on non-GUI thread"
    );
    let mut off_gui_draft = rt.cached_settings();
    let expected_rev = off_gui_draft.revision;
    off_gui_draft.theme = ThemePreference::Light;
    let saved_off_gui = bridge
        .save_settings(off_gui_draft, expected_rev)
        .expect("off-GUI theme-only save succeeds without autostart blocking");
    assert_eq!(saved_off_gui.revision, expected_rev + 1);
    assert_eq!(saved_off_gui.theme, ThemePreference::Light);
    assert!(!saved_off_gui.launch_on_startup);

    let cmds_off_gui: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        cmds_off_gui.iter().any(|cmd| matches!(
            cmd,
            WindowCommand::RefreshAllThemes {
                preference: ThemePreference::Light,
                reduce_motion: false,
            }
        )),
        "theme-only change on non-GUI thread must also dispatch RefreshAllThemes(Light)"
    );
    let disk_final = rt.settings_store.load().await.expect("load final theme");
    assert_eq!(disk_final.theme, ThemePreference::Light);
    assert!(!disk_final.launch_on_startup);
    assert_eq!(rt.cached_settings(), disk_final);

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn theme_pre_apply_failure_cancels_queued_allow_incoming_without_runtime_drift() {
    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");
    let cmd_rx = rt.take_window_command_receiver().expect("window cmd rx");
    let bridge = rt.ui_bridge();

    assert!(
        !is_real_gui_thread(),
        "baseline setup must run synchronously on non-GUI thread"
    );
    let mut baseline = rt.cached_settings();
    baseline.access_policy.allow_incoming = false;
    baseline.theme = ThemePreference::Light;
    baseline.launch_on_startup = false;
    let baseline_saved = bridge
        .save_settings(baseline, 0)
        .expect("baseline save succeeds");
    assert_eq!(baseline_saved.revision, 1);
    assert!(!rt.host_orchestrator.access_policy().allow_incoming);

    let (auto_start, entered_rx, release_tx) = ControlledFailingAutoStart::fail_after_gate();
    rt.prefs.set_auto_start_for_test(Arc::new(auto_start));
    while cmd_rx.try_recv().is_ok() {}

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    let gui_handle = std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "enqueue test must run on real GUI thread"
        );

        let mut theme_draft = rt_gui.cached_settings();
        theme_draft.theme = ThemePreference::Dark;
        theme_draft.launch_on_startup = true;
        let opt_theme = bridge_gui
            .save_settings(theme_draft, 1)
            .expect("optimistic GUI theme + autostart save enqueues");
        assert_eq!(opt_theme.revision, 2);

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("background drain enters apply_auto_start gate");

        let mut allow_draft = rt_gui.cached_settings();
        allow_draft.access_policy.allow_incoming = true;
        let opt_allow = bridge_gui
            .save_settings(allow_draft, 2)
            .expect("queued allow_incoming = true save enqueues");
        assert_eq!(opt_allow.revision, 3);
        assert!(
            rt_gui.host_orchestrator.access_policy().allow_incoming,
            "optimistic policy temporarily enables allow_incoming during enqueue and must be authoritatively rolled back on failure"
        );

        release_tx
            .send(())
            .expect("release apply_auto_start gate to fail");
    });
    gui_handle.join().expect("join GUI queue cancel thread");

    rt.wait_for_settings_saves_idle().await;

    assert!(
        !rt.host_orchestrator.access_policy().allow_incoming,
        "after pre-failure clears pending write queue, host_orchestrator must revert to denying incoming connections (zero runtime drift)"
    );
    let cached = rt.cached_settings();
    assert_eq!(cached.revision, 1);
    assert!(!cached.access_policy.allow_incoming);
    assert_eq!(cached.theme, ThemePreference::Light);
    assert!(!cached.launch_on_startup);

    let disk = rt.settings_store.load().await.expect("load disk settings");
    assert_eq!(disk, cached);

    let cmds: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        cmds.iter().any(|cmd| matches!(
            cmd,
            WindowCommand::RefreshAllThemes {
                preference: ThemePreference::Light,
                reduce_motion: false,
            }
        )),
        "must broadcast authoritative Light theme after queue failure rollback to restore UI"
    );
    assert!(
        cmds.iter()
            .any(|cmd| matches!(cmd, WindowCommand::RefreshConsoleSnapshots)),
        "must notify main console to refresh snapshots after queue failure rollback"
    );

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autostart_failure_does_not_steal_revision_for_subsequent_allow_incoming_save() {
    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");
    let bridge = rt.ui_bridge();

    assert!(
        !is_real_gui_thread(),
        "baseline setup must run on non-GUI thread"
    );
    let mut base = rt.cached_settings();
    base.access_policy.allow_incoming = true;
    base.launch_on_startup = false;
    let base_saved = bridge.save_settings(base, 0).expect("baseline rev 1");
    assert_eq!(base_saved.revision, 1);

    rt.prefs
        .set_auto_start_for_test(Arc::new(ControlledFailingAutoStart::fail_immediately()));

    assert!(
        !is_real_gui_thread(),
        "non-GUI autostart failure path must run on non-GUI thread"
    );
    let mut fail_off_gui = rt.cached_settings();
    fail_off_gui.launch_on_startup = true;
    let err = bridge
        .save_settings(fail_off_gui, 1)
        .expect_err("apply_auto_start failure must abort save before bumping revision");
    assert!(err.contains("simulated auto_start failure"), "{err}");
    assert_eq!(rt.cached_settings().revision, 1);
    assert_eq!(
        rt.settings_store
            .load()
            .await
            .expect("load disk after off-GUI autostart failure")
            .revision,
        1
    );

    let mut deny_off_gui = rt.cached_settings();
    deny_off_gui.access_policy.allow_incoming = false;
    let saved_rev2 = bridge
        .save_settings(deny_off_gui, 1)
        .expect("subsequent allow_incoming = false save succeeds on rev 1");
    assert_eq!(saved_rev2.revision, 2);
    assert!(!saved_rev2.access_policy.allow_incoming);
    assert!(!rt.host_orchestrator.access_policy().allow_incoming);

    let mut reset_allow = rt.cached_settings();
    reset_allow.access_policy.allow_incoming = true;
    let saved_rev3 = bridge
        .save_settings(reset_allow, 2)
        .expect("reset allow_incoming = true to rev 3");
    assert_eq!(saved_rev3.revision, 3);

    let rt_gui_fail = Arc::clone(&rt);
    let bridge_gui_fail = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "GUI autostart failure test must run on GUI thread"
        );
        let mut draft = rt_gui_fail.cached_settings();
        draft.launch_on_startup = true;
        let opt = bridge_gui_fail
            .save_settings(draft, 3)
            .expect("optimistic GUI save enqueues");
        assert_eq!(opt.revision, 4);
    })
    .join()
    .expect("join GUI autostart fail thread");
    rt.wait_for_settings_saves_idle().await;

    assert_eq!(
        rt.cached_settings().revision,
        3,
        "after GUI queue autostart failure, cached revision must roll back to 3 and not consume #4"
    );
    assert_eq!(
        rt.settings_store
            .load()
            .await
            .expect("load disk after GUI autostart failure")
            .revision,
        3
    );

    let rt_gui_deny = Arc::clone(&rt);
    let bridge_gui_deny = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "saving allow_incoming = false after autostart failure must run on GUI thread"
        );
        let mut draft = rt_gui_deny.cached_settings();
        draft.access_policy.allow_incoming = false;
        let opt = bridge_gui_deny
            .save_settings(draft, 3)
            .expect("subsequent GUI allow_incoming = false succeeds on rev 3");
        assert_eq!(opt.revision, 4);
    })
    .join()
    .expect("join GUI deny thread");
    rt.wait_for_settings_saves_idle().await;

    let disk_final = rt.settings_store.load().await.expect("load final settings");
    assert_eq!(disk_final.revision, 4);
    assert!(!disk_final.access_policy.allow_incoming);
    assert!(!rt.host_orchestrator.access_policy().allow_incoming);
    assert_eq!(rt.cached_settings(), disk_final);

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_cloud_sync_cannot_overwrite_newly_disabled_allow_incoming() {
    use ghostdesk_application::{
        DefaultHostAuthVerifier, HostSessionConfig, HostSessionOrchestrator,
        ports::{
            storage::{AppSettings, SecretVault},
            transport::TransportEndpoint,
        },
    };
    use ghostdesk_desktop::{
        account_sync::{AccountSyncInit, AccountSyncManager},
        shared_peer::current_device_os,
    };
    use ghostdesk_domain::{AccessPolicy, EndpointIdentity, StreamProfile};
    use ghostdesk_infrastructure::{
        DataDirLayout, EncryptedSecretVault, LocalSealedKeyFileProvider, SqliteDeviceRepository,
        TomlSettingsStore,
    };
    use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let dir = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let vault = Arc::new(EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        )),
    ));
    let peer_ep = EndpointIdentity::parse("b".repeat(64)).expect("peer ep");
    let peer_ep_str = peer_ep.as_str().to_owned();

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock devices server");
    let server_url = format!("http://{}", listener.local_addr().expect("server addr"));
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                res = listener.accept() => {
                    let Ok((mut stream, _)) = res else { break; };
                    let peer_ep = peer_ep_str.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let body = if req.starts_with("GET /api/v1/auth/me") {
                            serde_json::json!({
                                "id": "u-sync",
                                "username": "sync-race-user",
                                "device_count": 1,
                                "controller_count": 0
                            })
                            .to_string()
                        } else if req.starts_with("POST /api/v1/devices/register") {
                            serde_json::json!({
                                "endpoint_id": peer_ep,
                                "name": "P1-05-Host",
                                "os": "windows",
                                "role": "host",
                                "favorite": false,
                                "wol_mac": null,
                                "wol_broadcast": null,
                                "relay_url": null,
                                "direct_addrs": [],
                                "last_seen_at": "2026-01-01T00:00:00Z",
                                "online": true
                            })
                            .to_string()
                        } else {
                            serde_json::json!({
                                "devices": [{
                                    "endpoint_id": peer_ep,
                                    "name": "Peer-PC",
                                    "os": "windows",
                                    "role": "host",
                                    "online": true,
                                    "favorite": false,
                                    "wol_mac": null,
                                    "wol_broadcast": null,
                                    "direct_addrs": [],
                                    "relay_url": null,
                                    "last_seen_at": "2026-01-01T00:00:00Z"
                                }],
                                "controller_endpoint_ids": []
                            })
                            .to_string()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        }
    });

    let sess_json = serde_json::json!({
        "server_url": server_url,
        "username": "sync-race-user",
        "token": "sync-race-token",
        "relay_url": null
    })
    .to_string();
    vault
        .store_secret("ghostdesk/account/session/v1", sess_json.as_bytes())
        .await
        .expect("store session");

    let endpoint = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind loopback endpoint"),
    );
    let orchestrator = Arc::new(
        HostSessionOrchestrator::new(
            AccessPolicy {
                allow_incoming: true,
                ..AccessPolicy::default()
            },
            HostSessionConfig {
                host_name: "P1-05-Host".to_owned(),
                host_os: current_device_os(),
                capabilities: Default::default(),
                displays: Vec::new(),
                default_profile: StreamProfile::balanced(),
            },
            Arc::new(DefaultHostAuthVerifier),
            None,
        )
        .expect("create orchestrator"),
    );
    let mgr = AccountSyncManager::new(AccountSyncInit {
        runtime_handle: tokio::runtime::Handle::current(),
        vault,
        device_repo: Arc::new(
            SqliteDeviceRepository::open(layout.devices_db_path()).expect("open device repo"),
        ),
        settings_store: Arc::new(TomlSettingsStore::from_layout(&layout)),
        cached_settings: Arc::new(Mutex::new(AppSettings::default())),
        endpoint: Arc::clone(&endpoint),
        host_orchestrator: Arc::clone(&orchestrator),
        initial_policy: AccessPolicy {
            allow_incoming: true,
            ..AccessPolicy::default()
        },
        allow_same_account: true,
        device_name: "P1-05-Host".to_owned(),
        service_host: None,
    })
    .expect("create account manager");
    mgr.restore_saved_session().await;

    let disable_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mgr_sync = Arc::clone(&mgr);
    let done_flag = Arc::clone(&disable_done);
    let orch_check = Arc::clone(&orchestrator);
    let sync_task = tokio::spawn(async move {
        for i in 0..20 {
            let _ = mgr_sync.set_allow_same_account_control(i % 2 == 0);
            let _ = mgr_sync.sync_devices().await;
            if done_flag.load(std::sync::atomic::Ordering::Acquire) {
                assert!(
                    !orch_check.access_policy().allow_incoming,
                    "after allow_incoming is disabled, concurrent cloud sync must never restore allow_incoming = true"
                );
            }
        }
    });

    mgr.update_base_policy_and_name(
        AccessPolicy {
            allow_incoming: false,
            ..AccessPolicy::default()
        },
        "P1-05-Host".to_owned(),
    )
    .expect("disable allow_incoming succeeds");
    disable_done.store(true, std::sync::atomic::Ordering::Release);

    sync_task.await.expect("join concurrent sync task");
    assert!(
        !orchestrator.access_policy().allow_incoming,
        "final effective policy must keep allow_incoming = false"
    );

    let _ = stop_tx.send(());
    let _ = srv_task.await;
    mgr.shutdown().await;
    endpoint
        .shutdown(std::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("shutdown endpoint");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_apply_advertised_relay_drains_queued_gui_saves_before_cas_save() {
    use ghostdesk_application::ports::transport::TransportEndpoint;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
        .await
        .expect("start desktop runtime");
    rt.account_sync.attach_desktop_runtime(&rt);
    let bridge = rt.ui_bridge();

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock auth server");
    let server_url = format!("http://{}", listener.local_addr().expect("server addr"));
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let local_ep_str = rt.endpoint.local_endpoint_id().as_str().to_owned();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                res = listener.accept() => {
                    let Ok((mut stream, _)) = res else { break; };
                    let local_ep = local_ep_str.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let body = if req.starts_with("GET /api/v1/health") {
                            serde_json::json!({
                                "status": "ok",
                                "version": "1.0.0",
                                "relay_url": "https://advertised-relay.example.com",
                                "embedded_relay_enabled": true,
                                "registration_mode": "open"
                            }).to_string()
                        } else if req.starts_with("POST /api/v1/auth/login") {
                            serde_json::json!({
                                "token": "p2-01-token",
                                "expires_at": "2099-01-01T00:00:00Z",
                                "user": { "id": "u-p2-01", "username": "p2-01-user" }
                            }).to_string()
                        } else if req.starts_with("POST /api/v1/devices/register") {
                            serde_json::json!({
                                "endpoint_id": local_ep,
                                "name": "Gui-Queued-Edit",
                                "os": "windows",
                                "role": "host",
                                "favorite": false,
                                "wol_mac": null,
                                "wol_broadcast": null,
                                "relay_url": "https://advertised-relay.example.com",
                                "direct_addrs": [],
                                "last_seen_at": "2026-01-01T00:00:00Z",
                                "online": true
                            }).to_string()
                        } else {
                            serde_json::json!({
                                "devices": [],
                                "controller_endpoint_ids": []
                            }).to_string()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        }
    });

    let (auto_start, entered_rx, release_tx) = ControlledFailingAutoStart::fail_after_gate();
    rt.prefs.set_auto_start_for_test(Arc::new(auto_start));

    let bridge_blocker = Arc::clone(&bridge);
    let mut blocker_draft = rt.cached_settings();
    blocker_draft.launch_on_startup = true;
    let blocker_thread = std::thread::spawn(move || {
        assert!(!is_real_gui_thread());
        bridge_blocker.save_settings(blocker_draft, 0)
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("off-GUI blocker holds settings_save_lock");

    let rt_login = Arc::clone(&rt);
    let url_for_login = server_url.clone();
    let login_task = tokio::spawn(async move {
        rt_login
            .account_sync
            .login(&url_for_login, "p2-01-user", "secret")
            .await
    });
    while !rt.account_sync.snapshot().signed_in {
        if login_task.is_finished() {
            let res = login_task.await.expect("join finished login");
            panic!("login unexpectedly finished before entering settings_save_lock: {res:?}");
        }
        tokio::task::yield_now().await;
    }
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(is_real_gui_thread());
        let mut draft = rt_gui.cached_settings();
        draft.device_name = "Gui-Queued-Edit".to_owned();
        let opt = bridge_gui
            .save_settings(draft, 0)
            .expect("GUI edit enqueues");
        assert_eq!(opt.revision, 1);
    })
    .join()
    .expect("join GUI enqueue thread");

    release_tx.send(()).expect("release blocker");
    let blocker_res = blocker_thread.join().expect("join blocker");
    assert!(blocker_res.is_err());

    login_task
        .await
        .expect("join login")
        .expect("login succeeds");
    rt.wait_for_settings_saves_idle().await;

    let final_disk = rt.settings_store.load().await.expect("load final settings");
    assert_eq!(
        final_disk.device_name, "Gui-Queued-Edit",
        "device name edit in GUI queue must never be lost due to CAS conflict"
    );
    assert_eq!(
        final_disk.relay_policy,
        RelayPolicy::Custom(vec!["https://advertised-relay.example.com".to_owned()]),
        "self-hosted relay auto-switch must continue applying on top of the latest revision after draining"
    );
    assert_eq!(final_disk.revision, 2);

    let _ = stop_tx.send(());
    let _ = srv_task.await;
    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_apply_advertised_relay_never_commits_optimistic_autostart_to_rollback_baseline() {
    use ghostdesk_application::ports::transport::TransportEndpoint;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout.clone(), true)
        .await
        .expect("start desktop runtime");
    rt.account_sync.attach_desktop_runtime(&rt);
    let bridge = rt.ui_bridge();

    assert!(
        !is_real_gui_thread(),
        "baseline setup must run on non-GUI thread"
    );
    let mut baseline = rt.cached_settings();
    baseline.relay_policy = RelayPolicy::DefaultN0;
    baseline.launch_on_startup = false;
    let baseline_revision = baseline.revision;
    let confirmed = bridge
        .save_settings(baseline, baseline_revision)
        .expect("confirmed baseline save");
    let confirmed_revision = confirmed.revision;
    let initial_launch_on_startup = confirmed.launch_on_startup;
    assert!(!initial_launch_on_startup);
    assert_eq!(confirmed.relay_policy, RelayPolicy::DefaultN0);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock auth server");
    let server_url = format!("http://{}", listener.local_addr().expect("server addr"));
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let local_ep_str = rt.endpoint.local_endpoint_id().as_str().to_owned();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                res = listener.accept() => {
                    let Ok((mut stream, _)) = res else { break; };
                    let local_ep = local_ep_str.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let body = if req.starts_with("GET /api/v1/health") {
                            serde_json::json!({
                                "status": "ok",
                                "version": "1.0.0",
                                "relay_url": "https://p2-autostart-relay.example.com",
                                "embedded_relay_enabled": true,
                                "registration_mode": "open"
                            }).to_string()
                        } else if req.starts_with("POST /api/v1/auth/login") {
                            serde_json::json!({
                                "token": "p2-autostart-token",
                                "expires_at": "2099-01-01T00:00:00Z",
                                "user": { "id": "u-p2-autostart", "username": "p2-autostart-user" }
                            }).to_string()
                        } else if req.starts_with("POST /api/v1/devices/register") {
                            serde_json::json!({
                                "endpoint_id": local_ep,
                                "name": "P2-Autostart-Host",
                                "os": "windows",
                                "role": "host",
                                "favorite": false,
                                "wol_mac": null,
                                "wol_broadcast": null,
                                "relay_url": "https://p2-autostart-relay.example.com",
                                "direct_addrs": [],
                                "last_seen_at": "2026-01-01T00:00:00Z",
                                "online": true
                            }).to_string()
                        } else {
                            serde_json::json!({
                                "devices": [],
                                "controller_endpoint_ids": []
                            }).to_string()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        }
    });

    let (auto_start, autostart_entered_rx, release_autostart_tx) = GatedRecordingAutoStart::gated();
    let auto_start = Arc::new(auto_start);
    let auto_start_port: Arc<dyn AutoStartPort> = auto_start.clone();
    rt.prefs.set_auto_start_for_test(auto_start_port);

    let (relay_save_entered_tx, relay_save_entered_rx) = mpsc::channel();
    let (release_relay_save_tx, release_relay_save_rx) = mpsc::channel();
    let release_relay_save_rx = Mutex::new(release_relay_save_rx);
    rt.account_sync
        .set_advertised_relay_save_hook_for_test(Some(Arc::new(move || {
            relay_save_entered_tx
                .send(())
                .expect("notify relay save gate entered");
            release_relay_save_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recv_timeout(Duration::from_secs(5))
                .expect("release relay save gate");
        })));
    let _relay_hook_guard = AdvertisedRelaySaveHookGuard(Arc::clone(&rt));

    let rt_login = Arc::clone(&rt);
    let url_for_login = server_url.clone();
    let login_task = tokio::spawn(async move {
        rt_login
            .account_sync
            .login(&url_for_login, "p2-autostart-user", "secret")
            .await
    });
    relay_save_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("relay save pauses after draining the settings queue");

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "autostart toggle must use real GUI optimistic path"
        );
        let mut draft = rt_gui.cached_settings();
        assert_eq!(draft.revision, confirmed_revision);
        assert_eq!(draft.relay_policy, RelayPolicy::DefaultN0);
        draft.launch_on_startup = !initial_launch_on_startup;
        let optimistic = bridge_gui
            .save_settings(draft, confirmed_revision)
            .expect("optimistic GUI autostart toggle enqueues");
        assert_eq!(optimistic.revision, confirmed_revision + 1);
        assert_eq!(optimistic.launch_on_startup, !initial_launch_on_startup);
    })
    .join()
    .expect("join GUI autostart toggle");
    assert_eq!(
        rt.cached_settings().launch_on_startup,
        !initial_launch_on_startup
    );
    assert_eq!(
        rt.last_confirmed_settings().launch_on_startup,
        initial_launch_on_startup,
        "GUI enqueue must not overwrite pre-toggle confirmed baseline"
    );

    release_relay_save_tx
        .send(())
        .expect("release relay disk save");
    autostart_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("queued GUI save pauses before its disk write");
    let relay_saved = rt
        .settings_store
        .load()
        .await
        .expect("load successfully saved relay settings");
    let settings_path = layout.settings_path();
    let backup_toml = std::fs::read(&settings_path).expect("backup relay-saved settings.toml");

    std::fs::remove_file(&settings_path).expect("remove relay-saved settings.toml");
    std::fs::create_dir(&settings_path).expect("block settings.toml with dir");
    release_autostart_tx
        .send(())
        .expect("release queued GUI autostart apply");
    tokio::time::timeout(Duration::from_secs(10), rt.wait_for_settings_saves_idle())
        .await
        .expect("queued GUI failure and rollback settle");

    std::fs::remove_dir(&settings_path).expect("remove blocking dir");
    std::fs::write(&settings_path, backup_toml).expect("restore relay-saved settings.toml");
    login_task
        .await
        .expect("join login")
        .expect("login succeeds");
    let _ = stop_tx.send(());
    let _ = srv_task.await;

    let expected_relay_policy =
        RelayPolicy::Custom(vec!["https://p2-autostart-relay.example.com".to_owned()]);
    assert_eq!(relay_saved.revision, confirmed_revision + 1);
    assert_eq!(relay_saved.relay_policy, expected_relay_policy);
    assert_eq!(
        relay_saved.launch_on_startup, initial_launch_on_startup,
        "relay flush ack must preserve confirmed autostart value"
    );

    let cached = rt.cached_settings();
    assert_eq!(
        cached.launch_on_startup, initial_launch_on_startup,
        "double-failure rollback must not restore failed GUI optimistic autostart toggle"
    );
    assert_eq!(cached.relay_policy, expected_relay_policy);
    assert_eq!(cached.revision, relay_saved.revision);
    let last_confirmed = rt.last_confirmed_settings();
    assert_eq!(
        last_confirmed.launch_on_startup, initial_launch_on_startup,
        "relay commit must never promote optimistic autostart draft to last_confirmed"
    );
    assert_eq!(last_confirmed.relay_policy, expected_relay_policy);
    assert!(
        !auto_start
            .is_enabled()
            .expect("read recorded auto_start state"),
        "OS autostart state must be rolled back after GUI disk write fails"
    );

    rt.account_sync
        .set_advertised_relay_save_hook_for_test(None);
    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn double_persistence_failure_rolls_back_cache_and_runtime_to_last_confirmed() {
    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout.clone(), true)
        .await
        .expect("start desktop runtime");
    let cmd_rx = rt.take_window_command_receiver().expect("window cmd rx");
    let bridge = rt.ui_bridge();

    assert!(
        !is_real_gui_thread(),
        "baseline setup must run on non-GUI thread"
    );
    let mut base = rt.cached_settings();
    base.device_name = "Confirmed-Host".to_owned();
    base.access_policy.allow_incoming = false;
    base.theme = ThemePreference::Light;
    base.launch_on_startup = false;
    let base_saved = bridge
        .save_settings(base, 0)
        .expect("baseline save succeeds");
    assert_eq!(base_saved.revision, 1);
    let confirmed = rt.cached_settings();
    assert_eq!(confirmed.revision, 1);
    assert_eq!(confirmed.device_name, "Confirmed-Host");
    assert!(!confirmed.access_policy.allow_incoming);
    assert_eq!(confirmed.theme, ThemePreference::Light);
    assert_eq!(rt.host_orchestrator.host_name(), "Confirmed-Host");
    assert!(!rt.host_orchestrator.access_policy().allow_incoming);
    while cmd_rx.try_recv().is_ok() {}

    let (auto_start, entered_rx, release_tx) = ControlledFailingAutoStart::fail_after_gate();
    rt.prefs.set_auto_start_for_test(Arc::new(auto_start));
    let bridge_blocker = Arc::clone(&bridge);
    let mut blocker_draft = rt.cached_settings();
    blocker_draft.launch_on_startup = true;
    let blocker_thread = std::thread::spawn(move || {
        assert!(!is_real_gui_thread());
        bridge_blocker.save_settings(blocker_draft, 1)
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("off-GUI blocker holds settings_save_lock");

    let settings_path = layout.settings_path();
    let backup_toml = std::fs::read(&settings_path).expect("backup settings.toml");
    std::fs::remove_file(&settings_path).expect("remove settings.toml");
    std::fs::create_dir(&settings_path).expect("block settings.toml with dir");

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "failure rollback test must use GUI path"
        );
        let mut draft = rt_gui.cached_settings();
        draft.device_name = "Failed-Draft-Host".to_owned();
        draft.access_policy.allow_incoming = true;
        draft.theme = ThemePreference::Dark;
        let optimistic = bridge_gui
            .save_settings(draft, 1)
            .expect("optimistic GUI save enqueues");
        assert_eq!(optimistic.revision, 2);
    })
    .join()
    .expect("join GUI enqueue thread");

    assert_eq!(rt.cached_settings().revision, 2);
    assert_eq!(rt.cached_settings().device_name, "Failed-Draft-Host");
    assert!(rt.cached_settings().access_policy.allow_incoming);
    assert!(rt.host_orchestrator.access_policy().allow_incoming);
    assert_eq!(rt.host_orchestrator.host_name(), "Failed-Draft-Host");

    release_tx.send(()).expect("release blocker autostart gate");
    let blocker_res = blocker_thread.join().expect("join blocker");
    assert!(
        blocker_res.is_err(),
        "blocker autostart failure should return an error"
    );

    rt.wait_for_settings_saves_idle().await;

    let rolled_back = rt.cached_settings();
    assert_eq!(
        rolled_back, confirmed,
        "cached AppSettings must fully roll back to last_confirmed"
    );
    assert_eq!(rolled_back.revision, 1);
    assert_eq!(rolled_back.device_name, "Confirmed-Host");
    assert!(!rolled_back.access_policy.allow_incoming);
    assert_eq!(rolled_back.theme, ThemePreference::Light);
    assert_eq!(rt.host_orchestrator.host_name(), "Confirmed-Host");
    assert!(
        !rt.host_orchestrator.access_policy().allow_incoming,
        "effective host policy must roll back to denying incoming connections"
    );

    let cmds: Vec<_> = cmd_rx.try_iter().collect();
    assert!(
        cmds.iter().any(|cmd| matches!(
            cmd,
            WindowCommand::RefreshAllThemes {
                preference: ThemePreference::Light,
                reduce_motion: false,
            }
        )),
        "must broadcast last_confirmed Light theme after double-failure rollback"
    );
    assert!(
        cmds.iter()
            .any(|cmd| matches!(cmd, WindowCommand::RefreshConsoleSnapshots)),
        "must notify UI to refresh snapshots after double-failure rollback"
    );
    assert!(
        cmds.iter()
            .any(|cmd| matches!(cmd, WindowCommand::SettingsSaveFailed(_))),
        "must report real save failure reason to console after double-failure rollback"
    );

    std::fs::remove_dir(&settings_path).expect("remove blocking dir");
    std::fs::write(&settings_path, &backup_toml).expect("restore settings.toml");

    assert!(
        !is_real_gui_thread(),
        "subsequent save after disk recovery must run on non-GUI thread"
    );
    let mut next = rt.cached_settings();
    assert_eq!(next.revision, 1);
    next.theme = ThemePreference::Dark;
    let after_failure = bridge
        .save_settings(next, 1)
        .expect("subsequent save succeeds after full rollback");
    assert_eq!(after_failure.revision, 2);
    assert_eq!(after_failure.device_name, "Confirmed-Host");
    assert!(!after_failure.access_policy.allow_incoming);
    assert_eq!(after_failure.theme, ThemePreference::Dark);
    assert!(!rt.host_orchestrator.access_policy().allow_incoming);
    assert_eq!(rt.host_orchestrator.host_name(), "Confirmed-Host");

    let disk_final = rt.settings_store.load().await.expect("load final settings");
    assert_eq!(disk_final, after_failure);

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_rollback_and_gui_retry_never_resurrect_rejected_access_policy() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _gui_guard = GuiThreadTestGuard::acquire();
    let temp = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(temp.path().to_path_buf()).expect("layout");
    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout.clone(), true)
        .await
        .expect("start desktop runtime");
    let bridge = rt.ui_bridge();

    assert!(
        !is_real_gui_thread(),
        "baseline setup must run on non-GUI thread"
    );
    let mut baseline = rt.cached_settings();
    baseline.device_name = "Stale-Allowed-Host".to_owned();
    baseline.access_policy.allow_incoming = true;
    baseline.launch_on_startup = false;
    let baseline_saved = bridge
        .save_settings(baseline, 0)
        .expect("baseline save succeeds");
    assert_eq!(baseline_saved.revision, 1);

    let external_store = TomlSettingsStore::from_layout(&layout);
    let mut rejected_draft = rt
        .settings_store
        .load()
        .await
        .expect("load baseline from disk");
    rejected_draft.device_name = "Rejected-Host".to_owned();
    rejected_draft.access_policy.allow_incoming = false;
    let rejected = external_store
        .save_if_revision_matches(&rejected_draft, 1)
        .await
        .expect("external authoritative rejection");
    assert_eq!(rejected.revision, 2);
    assert!(!rejected.access_policy.allow_incoming);
    assert!(rt.cached_settings().access_policy.allow_incoming);

    let (auto_start, entered_rx, release_tx) = ControlledFailingAutoStart::fail_after_gate();
    rt.prefs.set_auto_start_for_test(Arc::new(auto_start));
    let bridge_blocker = Arc::clone(&bridge);
    let mut blocker_draft = rt.cached_settings();
    blocker_draft.launch_on_startup = true;
    let blocker_thread = std::thread::spawn(move || {
        assert!(!is_real_gui_thread());
        bridge_blocker.save_settings(blocker_draft, 1)
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("off-GUI blocker holds settings_save_lock");

    let rolled_back_during_gui = Arc::new(AtomicBool::new(false));
    let hook_rt = Arc::clone(&rt);
    let hook_rejected = rejected.clone();
    let hook_flag = Arc::clone(&rolled_back_during_gui);
    rt.set_gui_optimistic_transaction_hook_for_test(Some(Arc::new(move || {
        let restored = hook_rt.try_restore_confirmed_settings_for_test(hook_rejected.clone());
        hook_flag.store(restored, Ordering::SeqCst);
    })));
    let _hook_guard = GuiOptimisticHookGuard(Arc::clone(&rt));

    let rt_gui = Arc::clone(&rt);
    let bridge_gui = Arc::clone(&bridge);
    let gui_result = std::thread::spawn(move || {
        record_gui_thread();
        assert!(
            is_real_gui_thread(),
            "concurrent rollback test must use GUI path"
        );
        let mut draft = rt_gui.cached_settings();
        assert_eq!(draft.revision, 1);
        draft.device_name = "Gui-Draft-Host".to_owned();
        draft.access_policy.allow_incoming = true;
        bridge_gui.save_settings(draft, 1)
    })
    .join()
    .expect("join GUI optimistic transaction");
    rt.set_gui_optimistic_transaction_hook_for_test(None);

    let rolled_during_gui = rolled_back_during_gui.load(Ordering::SeqCst);
    let restored_after_save = if rolled_during_gui {
        true
    } else {
        rt.try_restore_confirmed_settings_for_test(rejected.clone())
    };

    let rt_retry = Arc::clone(&rt);
    let bridge_retry = Arc::clone(&bridge);
    let retry_result = std::thread::spawn(move || {
        record_gui_thread();
        assert!(is_real_gui_thread(), "conflict retry must use GUI path");
        let mut draft = rt_retry.cached_settings();
        draft.device_name = "Stale-Retry-Host".to_owned();
        draft.access_policy.allow_incoming = true;
        bridge_retry.save_settings(draft, 1)
    })
    .join()
    .expect("join GUI conflict retry");

    let cached_after_retry = rt.cached_settings();
    let policy_after_retry = rt.host_orchestrator.access_policy();
    let host_after_retry = rt.host_orchestrator.host_name();

    release_tx.send(()).expect("release blocker autostart gate");
    let blocker_result = blocker_thread.join().expect("join blocker");
    rt.wait_for_settings_saves_idle().await;

    assert!(
        !rolled_during_gui,
        "rollback must not interleave between GUI revision check and optimistic enqueue"
    );
    assert!(
        restored_after_save,
        "test must complete one authoritative rollback orchestration"
    );
    assert!(
        gui_result.is_ok(),
        "continuously locked GUI optimistic transaction should finish enqueueing before rollback"
    );
    assert!(
        retry_result.is_err(),
        "stale retry based on rolled-back revision must be rejected by revision check"
    );
    assert_eq!(cached_after_retry.revision, 2);
    assert_eq!(cached_after_retry.device_name, "Rejected-Host");
    assert!(!cached_after_retry.access_policy.allow_incoming);
    assert!(
        !policy_after_retry.allow_incoming,
        "conflict retry must never restore rejected allow_incoming = true using stale prev_cached"
    );
    assert_eq!(host_after_retry, "Rejected-Host");
    assert!(blocker_result.is_err());

    drop(bridge);
    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown desktop runtime");
}
