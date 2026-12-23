//! @author kongweiguang

use std::{
    error::Error,
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use ghostdesk_application::ports::system::{
    DisplayModeDescriptor, HostPowerControlPort, InstalledAppDescriptor,
};
use ghostdesk_domain::PrivacyScreenMode;
use ghostdesk_infrastructure::{
    DisplayModeCandidate, DisplayRestoreTracker, InfraError, MAX_DISCOVERED_APPS,
    SystemControlAdapter, SystemControlBackend, compute_relative_dpi_scale,
    discover_apps_from_dirs, filter_and_sort_display_modes, infer_app_icon_key,
    linux_host_capabilities, mac_host_capabilities, select_closest_physical_mode,
    validate_launch_path, windows_host_capabilities,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct ModeRecordingBackend {
    privacy_modes: Mutex<Vec<PrivacyScreenMode>>,
    mute_calls: Mutex<Vec<bool>>,
    host_muted: AtomicBool,
}

impl ModeRecordingBackend {
    fn privacy_history(&self) -> Result<Vec<PrivacyScreenMode>, Box<dyn Error>> {
        let guard = self.privacy_modes.lock().map_err(|_| "lock poisoned")?;
        Ok(guard.clone())
    }

    fn mute_history(&self) -> Result<Vec<bool>, Box<dyn Error>> {
        let guard = self.mute_calls.lock().map_err(|_| "lock poisoned")?;
        Ok(guard.clone())
    }
}

impl SystemControlBackend for ModeRecordingBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn sign_out(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn restart(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn shutdown(&self) -> Result<(), InfraError> {
        Ok(())
    }

    fn set_remote_input_locked(&self, _locked: bool) -> Result<(), InfraError> {
        Ok(())
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        let mode = if enabled {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        };
        self.set_privacy_mode(mode)
    }

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), InfraError> {
        let mut guard = self
            .privacy_modes
            .lock()
            .map_err(|_| InfraError::SystemControl {
                action: "privacy_screen",
                reason: "mock lock poisoned".to_owned(),
            })?;
        guard.push(mode);
        Ok(())
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<bool, InfraError> {
        let prev = self.host_muted.swap(muted, Ordering::SeqCst);
        let mut guard = self
            .mute_calls
            .lock()
            .map_err(|_| InfraError::SystemControl {
                action: "host_audio_mute",
                reason: "mock lock poisoned".to_owned(),
            })?;
        guard.push(muted);
        Ok(prev)
    }
}

#[test]
fn privacy_screen_mode_transitions_and_default_blackout_curtain_delegation() -> TestResult {
    let backend = Arc::new(ModeRecordingBackend::default());
    let adapter = SystemControlAdapter::with_backend(backend.clone());
    let port: Arc<dyn HostPowerControlPort> = Arc::new(adapter.clone());

    {
        let _guard = adapter.session_guard();
        assert_eq!(adapter.privacy_screen_mode(), PrivacyScreenMode::Off);

        port.set_privacy_screen(true)?;
        assert_eq!(
            adapter.privacy_screen_mode(),
            PrivacyScreenMode::BlackoutCurtain
        );
        assert!(adapter.is_privacy_screen_enabled());

        port.set_privacy_mode(PrivacyScreenMode::MonitorPowerOff)?;
        assert_eq!(
            adapter.privacy_screen_mode(),
            PrivacyScreenMode::MonitorPowerOff
        );
    }

    assert_eq!(adapter.privacy_screen_mode(), PrivacyScreenMode::Off);
    assert!(!adapter.is_privacy_screen_enabled());
    assert_eq!(
        backend.privacy_history()?,
        vec![
            PrivacyScreenMode::BlackoutCurtain,
            PrivacyScreenMode::MonitorPowerOff,
            PrivacyScreenMode::Off,
        ]
    );
    Ok(())
}

#[test]
fn restore_host_audio_state_preserves_pre_session_muted_host() -> TestResult {
    let premuted_backend = Arc::new(ModeRecordingBackend {
        host_muted: AtomicBool::new(true),
        ..Default::default()
    });
    let premuted_adapter = SystemControlAdapter::with_backend(premuted_backend.clone());
    let premuted_port: Arc<dyn HostPowerControlPort> = Arc::new(premuted_adapter.clone());

    premuted_port.set_host_audio_muted(true)?;
    assert_eq!(premuted_adapter.original_host_audio_muted(), Some(true));
    premuted_port.restore_host_audio_state()?;
    assert!(premuted_backend.host_muted.load(Ordering::SeqCst));
    assert_eq!(premuted_adapter.original_host_audio_muted(), None);
    assert_eq!(premuted_backend.mute_history()?, vec![true, true]);

    premuted_port.restore_host_audio_state()?;
    assert_eq!(premuted_backend.mute_history()?.len(), 2);

    let unmuted_backend = Arc::new(ModeRecordingBackend::default());
    let unmuted_adapter = SystemControlAdapter::with_backend(unmuted_backend.clone());
    let unmuted_port: Arc<dyn HostPowerControlPort> = Arc::new(unmuted_adapter.clone());

    unmuted_port.set_host_audio_muted(true)?;
    assert_eq!(unmuted_adapter.original_host_audio_muted(), Some(false));
    assert!(unmuted_backend.host_muted.load(Ordering::SeqCst));

    unmuted_port.restore_host_audio_state()?;
    assert!(!unmuted_backend.host_muted.load(Ordering::SeqCst));
    assert_eq!(unmuted_adapter.original_host_audio_muted(), None);
    assert_eq!(unmuted_backend.mute_history()?, vec![true, false]);

    let untouched_backend = Arc::new(ModeRecordingBackend {
        host_muted: AtomicBool::new(true),
        ..Default::default()
    });
    let untouched_port: Arc<dyn HostPowerControlPort> = Arc::new(
        SystemControlAdapter::with_backend(untouched_backend.clone()),
    );
    untouched_port.restore_host_audio_state()?;
    assert!(untouched_backend.mute_history()?.is_empty());
    assert!(untouched_backend.host_muted.load(Ordering::SeqCst));
    Ok(())
}

#[test]
fn platform_capabilities_expose_accurate_new_feature_flags() {
    let win_caps = windows_host_capabilities(false, false);
    assert!(win_caps.supports_mic_passthrough);
    assert!(win_caps.supports_display_mode_switch);
    assert!(win_caps.supports_display_scale_switch);
    assert!(win_caps.supports_quick_launch);

    let mac_caps = mac_host_capabilities(Vec::new());
    assert!(!mac_caps.supports_mic_passthrough);
    assert!(!mac_caps.supports_display_mode_switch);
    assert!(!mac_caps.supports_display_scale_switch);
    assert!(mac_caps.supports_quick_launch);

    let linux_caps = linux_host_capabilities(Vec::new());
    assert!(!linux_caps.supports_mic_passthrough);
    assert!(!linux_caps.supports_display_mode_switch);
    assert!(!linux_caps.supports_display_scale_switch);
    assert!(linux_caps.supports_quick_launch);
}

#[test]
fn display_mode_filtering_closest_match_and_dpi_scale_mapping() -> TestResult {
    let raw = vec![
        DisplayModeCandidate {
            width: 640,
            height: 480,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 16,
        },
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            refresh_hz: 144,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            refresh_hz: 120,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1600,
            height: 1200,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
    ];

    let listed = filter_and_sort_display_modes(&raw);
    assert_eq!(
        listed,
        vec![
            DisplayModeDescriptor {
                width: 2560,
                height: 1440,
                refresh_hz: 120
            },
            DisplayModeDescriptor {
                width: 1920,
                height: 1080,
                refresh_hz: 144
            },
            DisplayModeDescriptor {
                width: 1920,
                height: 1080,
                refresh_hz: 60
            },
            DisplayModeDescriptor {
                width: 1600,
                height: 1200,
                refresh_hz: 60
            },
        ]
    );

    let snapped =
        select_closest_physical_mode(&raw, 1850, 1040, 0).ok_or("should match closest mode")?;
    assert_eq!(snapped.width, 1920);
    assert_eq!(snapped.height, 1080);
    assert_eq!(snapped.refresh_hz, 144);

    assert_eq!(compute_relative_dpi_scale(100, -2, 2)?, -2);
    assert_eq!(compute_relative_dpi_scale(125, -2, 2)?, -1);
    assert_eq!(compute_relative_dpi_scale(150, -2, 2)?, 0);
    assert_eq!(compute_relative_dpi_scale(175, -2, 2)?, 1);
    assert_eq!(compute_relative_dpi_scale(200, -2, 2)?, 2);
    assert!(compute_relative_dpi_scale(250, -2, 2).is_err());
    assert!(compute_relative_dpi_scale(133, -2, 2).is_err());
    Ok(())
}

#[test]
fn installed_app_discovery_filters_noise_dedupes_and_caps_at_500() -> TestResult {
    let temp = tempfile::tempdir()?;
    let menu_dir = temp.path().join("Programs");
    let sub_dir = menu_dir.join("DevTools");
    fs::create_dir_all(&sub_dir)?;

    fs::write(menu_dir.join("Uninstall MyTool.lnk"), b"")?;
    fs::write(menu_dir.join("User Manual.lnk"), b"")?;
    fs::write(menu_dir.join("Readme.lnk"), b"")?;
    fs::write(menu_dir.join("not_a_shortcut.txt"), b"")?;

    fs::write(menu_dir.join("Google Chrome.lnk"), b"")?;
    fs::write(sub_dir.join("google chrome.lnk"), b"")?;
    fs::write(sub_dir.join("Visual Studio Code.lnk"), b"")?;

    assert_eq!(MAX_DISCOVERED_APPS, 500);
    for idx in 0..MAX_DISCOVERED_APPS + 15 {
        fs::write(sub_dir.join(format!("SampleApp-{idx:03}.lnk")), b"")?;
    }

    let builtins = vec![InstalledAppDescriptor {
        name: "Notepad".to_owned(),
        executable_path: r"C:\Windows\System32\notepad.exe".to_owned(),
        icon_key: infer_app_icon_key("Notepad", r"C:\Windows\System32\notepad.exe"),
    }];
    let discovered = discover_apps_from_dirs(&[menu_dir], builtins);
    assert_eq!(discovered.len(), MAX_DISCOVERED_APPS);
    assert!(discovered.iter().any(|app| app.name == "Notepad"));
    assert!(
        discovered
            .iter()
            .all(|app| !app.name.to_ascii_lowercase().contains("uninstall")
                && !app.name.to_ascii_lowercase().contains("manual")
                && !app.name.to_ascii_lowercase().contains("readme"))
    );
    let chrome_count = discovered
        .iter()
        .filter(|app| app.name.eq_ignore_ascii_case("google chrome"))
        .count();
    assert_eq!(chrome_count, 1);

    assert!(validate_launch_path("   ").is_err());
    assert!(validate_launch_path("bad\0path.exe").is_err());
    assert_eq!(
        validate_launch_path("  C:\\Windows\\notepad.exe  ")?,
        "C:\\Windows\\notepad.exe"
    );
    Ok(())
}

#[test]
fn display_restore_tracker_records_only_after_success_and_retains_failed_entries() {
    let mut tracker: DisplayRestoreTracker<(u32, u32), i32> = DisplayRestoreTracker::new();
    assert!(tracker.is_empty());

    let fail_res: Result<(), &str> =
        tracker.apply_and_record_resolution("\\\\.\\DISPLAY1", (2560, 1440), || Err("bad mode"));
    assert!(fail_res.is_err());
    assert!(tracker.is_empty());

    let fail_dpi: Result<(), &str> =
        tracker.apply_and_record_dpi_scale("\\\\.\\DISPLAY1", 0, || Err("ccd failed"));
    assert!(fail_dpi.is_err());
    assert!(tracker.is_empty());

    assert!(
        tracker
            .apply_and_record_resolution("\\\\.\\DISPLAY1", (2560, 1440), || Ok::<(), &str>(()))
            .is_ok()
    );
    assert!(
        tracker
            .apply_and_record_resolution("\\\\.\\DISPLAY1", (1920, 1080), || Ok::<(), &str>(()))
            .is_ok()
    );
    assert!(
        tracker
            .apply_and_record_resolution("\\\\.\\DISPLAY2", (3840, 2160), || Ok::<(), &str>(()))
            .is_ok()
    );
    assert!(
        tracker
            .apply_and_record_dpi_scale("\\\\.\\DISPLAY1", -2, || Ok::<(), &str>(()))
            .is_ok()
    );
    assert!(
        tracker
            .apply_and_record_dpi_scale("\\\\.\\DISPLAY1", 1, || Ok::<(), &str>(()))
            .is_ok()
    );
    assert_eq!(tracker.resolution("\\\\.\\DISPLAY1"), Some(&(2560, 1440)));
    assert_eq!(tracker.resolution("\\\\.\\DISPLAY2"), Some(&(3840, 2160)));
    assert_eq!(tracker.dpi_scale("\\\\.\\DISPLAY1"), Some(&-2));

    let failures = tracker.restore_with(
        |dev, _| {
            if dev == "\\\\.\\DISPLAY2" {
                Ok(())
            } else {
                Err(format!("transient failure on {dev}"))
            }
        },
        |dev, _| Err(format!("dpi retry needed on {dev}")),
    );
    assert_eq!(failures.len(), 2);
    assert_eq!(tracker.resolution("\\\\.\\DISPLAY2"), None);
    assert_eq!(tracker.resolution("\\\\.\\DISPLAY1"), Some(&(2560, 1440)));
    assert_eq!(tracker.dpi_scale("\\\\.\\DISPLAY1"), Some(&-2));
    assert!(!tracker.is_empty());

    let retry_failures = tracker.restore_with(|_, _| Ok(()), |_, _| Ok(()));
    assert!(retry_failures.is_empty());
    assert!(tracker.is_empty());
    assert!(
        tracker
            .restore_with(|_, _| Ok(()), |_, _| Ok(()))
            .is_empty()
    );
}
