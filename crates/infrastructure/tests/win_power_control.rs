//! @author kongweiguang

use std::{
    error::Error,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use ghostdesk_application::{AppError, RemotePowerAction, ports::system::HostPowerControlPort};
use ghostdesk_domain::PrivacyScreenMode;
use ghostdesk_infrastructure::{
    InfraError, SystemControlAdapter, SystemControlBackend, build_windows_autostart_command,
    evaluate_windows_permissions, windows_host_capabilities,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct RecordingSystemControlBackend {
    events: Mutex<Vec<String>>,
    host_muted: AtomicBool,
    fail_lock_input_enable: bool,
    fail_lock_input_disable: bool,
    fail_send_sas: bool,
    fail_shutdown: bool,
    fail_host_audio_mute: bool,
    reported_effective_mode: Option<PrivacyScreenMode>,
}

impl RecordingSystemControlBackend {
    fn record(&self, event: impl Into<String>) -> Result<(), InfraError> {
        let mut guard = self.events.lock().map_err(|_| InfraError::SystemControl {
            action: "mock_lock",
            reason: "test recording lock poisoned".to_owned(),
        })?;
        guard.push(event.into());
        Ok(())
    }

    fn snapshot(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let guard = self.events.lock().map_err(|_| "mock lock poisoned")?;
        Ok(guard.clone())
    }
}

impl SystemControlBackend for RecordingSystemControlBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
        self.record("lock_screen")
    }

    fn sign_out(&self) -> Result<(), InfraError> {
        self.record("sign_out")
    }

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        if self.fail_send_sas {
            return Err(InfraError::PermissionDenied {
                action: "send_ctrl_alt_del",
                reason: "simulated missing SendSAS permission outside system service context"
                    .to_owned(),
            });
        }
        self.record("send_ctrl_alt_del")
    }

    fn restart(&self) -> Result<(), InfraError> {
        self.record("restart")
    }

    fn shutdown(&self) -> Result<(), InfraError> {
        if self.fail_shutdown {
            return Err(InfraError::PermissionDenied {
                action: "shutdown",
                reason: "simulated missing SeShutdownPrivilege".to_owned(),
            });
        }
        self.record("shutdown")
    }

    fn set_remote_input_locked(&self, locked: bool) -> Result<(), InfraError> {
        if locked && self.fail_lock_input_enable {
            return Err(InfraError::PermissionDenied {
                action: "lock_remote_input",
                reason: "simulated BlockInput access denied".to_owned(),
            });
        }
        if !locked && self.fail_lock_input_disable {
            return Err(InfraError::SystemControl {
                action: "lock_remote_input",
                reason: "simulated input unlock failure".to_owned(),
            });
        }
        self.record(format!("input_locked:{locked}"))
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        self.record(format!("privacy_screen:{enabled}"))
    }

    fn effective_privacy_mode(&self, state_mode: PrivacyScreenMode) -> PrivacyScreenMode {
        self.reported_effective_mode.unwrap_or(state_mode)
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<bool, InfraError> {
        if self.fail_host_audio_mute {
            return Err(InfraError::Unsupported {
                feature: "host_audio_mute",
                reason: "simulated platform without speaker mute control support".to_owned(),
            });
        }
        let previous = self.host_muted.swap(muted, Ordering::SeqCst);
        self.record(format!("host_audio_muted:{muted}"))?;
        Ok(previous)
    }
}

#[test]
fn system_control_dispatches_all_power_actions_and_propagates_errors() -> TestResult {
    let backend = Arc::new(RecordingSystemControlBackend::default());
    let adapter = SystemControlAdapter::with_backend(backend.clone());

    adapter.execute_power_action(RemotePowerAction::LockScreen)?;
    adapter.execute_power_action(RemotePowerAction::SignOut)?;
    adapter.execute_power_action(RemotePowerAction::SendCtrlAltDel)?;
    adapter.execute_power_action(RemotePowerAction::Restart)?;
    adapter.execute_power_action(RemotePowerAction::Shutdown)?;

    assert_eq!(
        backend.snapshot()?,
        vec![
            "lock_screen",
            "sign_out",
            "send_ctrl_alt_del",
            "restart",
            "shutdown",
        ]
    );

    let denied_backend = Arc::new(RecordingSystemControlBackend {
        fail_send_sas: true,
        fail_shutdown: true,
        ..Default::default()
    });
    let denied_adapter = SystemControlAdapter::with_backend(denied_backend);
    let sas_err = denied_adapter
        .send_ctrl_alt_del()
        .err()
        .ok_or("must return error when SendSAS permission is missing")?;
    assert!(matches!(
        AppError::from(sas_err),
        AppError::PermissionDenied(_)
    ));

    let shutdown_err = denied_adapter
        .shutdown()
        .err()
        .ok_or("must return error when SeShutdownPrivilege is missing")?;
    assert!(matches!(
        AppError::from(shutdown_err),
        AppError::PermissionDenied(_)
    ));
    Ok(())
}

#[test]
fn fallback_privacy_mode_reports_actual_effective_mode_not_requested_target() -> TestResult {
    let backend = Arc::new(RecordingSystemControlBackend {
        reported_effective_mode: Some(PrivacyScreenMode::BlackoutCurtain),
        ..Default::default()
    });
    let adapter = SystemControlAdapter::with_backend(backend);
    adapter.set_privacy_mode(PrivacyScreenMode::MonitorPowerOff)?;
    assert_eq!(
        adapter.privacy_screen_mode(),
        PrivacyScreenMode::BlackoutCurtain,
        "must report actual effective mode when MonitorPowerOff degrades to BlackoutCurtain"
    );
    assert!(adapter.is_privacy_screen_enabled());
    assert_eq!(
        adapter.effective_privacy_mode(),
        PrivacyScreenMode::BlackoutCurtain
    );
    Ok(())
}

#[test]
fn input_lock_guard_auto_unlocks_on_drop_and_explicit_release() -> TestResult {
    let backend = Arc::new(RecordingSystemControlBackend::default());
    let adapter = SystemControlAdapter::with_backend(backend.clone());

    {
        let _guard = adapter.acquire_input_lock_guard()?;
        assert!(adapter.is_remote_input_locked());
    }
    assert!(!adapter.is_remote_input_locked());
    assert_eq!(
        backend.snapshot()?,
        vec!["input_locked:true", "input_locked:false"]
    );

    let guard = adapter.acquire_input_lock_guard()?;
    assert!(adapter.is_remote_input_locked());
    guard.release()?;
    assert!(!adapter.is_remote_input_locked());
    assert_eq!(
        backend.snapshot()?,
        vec![
            "input_locked:true",
            "input_locked:false",
            "input_locked:true",
            "input_locked:false",
        ]
    );

    let failing = Arc::new(RecordingSystemControlBackend {
        fail_lock_input_enable: true,
        ..Default::default()
    });
    let fail_adapter = SystemControlAdapter::with_backend(failing);
    assert!(fail_adapter.acquire_input_lock_guard().is_err());
    assert!(!fail_adapter.is_remote_input_locked());
    Ok(())
}

#[test]
fn session_control_guard_restores_input_lock_and_privacy_screen_resiliently() -> TestResult {
    let backend = Arc::new(RecordingSystemControlBackend::default());
    let adapter = SystemControlAdapter::with_backend(backend.clone());

    {
        let _guard = adapter.session_guard();
        adapter.set_remote_input_locked(true)?;
        adapter.set_privacy_screen(true)?;
        assert!(adapter.is_remote_input_locked());
        assert!(adapter.is_privacy_screen_enabled());
    }

    assert!(!adapter.is_remote_input_locked());
    assert!(!adapter.is_privacy_screen_enabled());
    assert_eq!(
        backend.snapshot()?,
        vec![
            "input_locked:true",
            "privacy_screen:true",
            "input_locked:false",
            "privacy_screen:false",
        ]
    );

    adapter.restore_safe_defaults()?;
    assert_eq!(backend.snapshot()?.len(), 4);

    let partial_backend = Arc::new(RecordingSystemControlBackend {
        fail_lock_input_disable: true,
        ..Default::default()
    });
    let partial_adapter = SystemControlAdapter::with_backend(partial_backend.clone());
    partial_adapter.set_remote_input_locked(true)?;
    partial_adapter.set_privacy_screen(true)?;
    let err = partial_adapter
        .restore_safe_defaults()
        .err()
        .ok_or("single item restore failure must report error upward")?;
    assert!(matches!(AppError::from(err), AppError::Internal(_)));
    assert!(!partial_adapter.is_privacy_screen_enabled());
    assert_eq!(
        partial_backend.snapshot()?,
        vec![
            "input_locked:true",
            "privacy_screen:true",
            "privacy_screen:false",
        ]
    );
    Ok(())
}

#[test]
fn host_audio_mute_remembers_original_is_idempotent_and_unmutes_cleanly() -> TestResult {
    let backend = Arc::new(RecordingSystemControlBackend::default());
    let adapter = SystemControlAdapter::with_backend(backend.clone());

    assert!(!adapter.set_host_audio_muted(true)?);
    assert!(adapter.is_host_audio_muted());
    assert_eq!(adapter.original_host_audio_muted(), Some(false));
    assert!(backend.host_muted.load(Ordering::SeqCst));

    assert!(adapter.set_host_audio_muted(true)?);
    assert_eq!(adapter.original_host_audio_muted(), Some(false));
    assert_eq!(backend.snapshot()?, vec!["host_audio_muted:true"]);

    assert!(adapter.set_host_audio_muted(false)?);
    assert!(!adapter.is_host_audio_muted());
    assert_eq!(adapter.original_host_audio_muted(), None);
    assert!(!backend.host_muted.load(Ordering::SeqCst));

    assert!(!adapter.set_host_audio_muted(false)?);
    assert_eq!(
        backend.snapshot()?,
        vec!["host_audio_muted:true", "host_audio_muted:false"]
    );

    let unsupported_backend = Arc::new(RecordingSystemControlBackend {
        fail_host_audio_mute: true,
        ..Default::default()
    });
    let unsupported_adapter = SystemControlAdapter::with_backend(unsupported_backend);
    let err = unsupported_adapter
        .set_host_audio_muted(true)
        .err()
        .ok_or("unsupported backend must return an error")?;
    assert!(matches!(err, InfraError::Unsupported { .. }));
    assert!(!unsupported_adapter.is_host_audio_muted());
    assert_eq!(unsupported_adapter.original_host_audio_muted(), None);
    Ok(())
}

#[test]
fn host_audio_mute_drop_guard_restores_original_state_on_exit() -> TestResult {
    let unmuted_backend = Arc::new(RecordingSystemControlBackend::default());
    let unmuted_adapter = SystemControlAdapter::with_backend(unmuted_backend.clone());
    {
        let _guard = unmuted_adapter.session_guard();
        assert!(!unmuted_adapter.set_host_audio_muted(true)?);
        assert!(unmuted_adapter.set_host_audio_muted(true)?);
        assert!(unmuted_backend.host_muted.load(Ordering::SeqCst));
    }
    assert!(!unmuted_backend.host_muted.load(Ordering::SeqCst));
    assert!(!unmuted_adapter.is_host_audio_muted());
    assert_eq!(unmuted_adapter.original_host_audio_muted(), None);
    assert_eq!(
        unmuted_backend.snapshot()?,
        vec!["host_audio_muted:true", "host_audio_muted:false"]
    );
    unmuted_adapter.restore_safe_defaults()?;
    assert_eq!(unmuted_backend.snapshot()?.len(), 2);

    let premuted_backend = Arc::new(RecordingSystemControlBackend {
        host_muted: AtomicBool::new(true),
        ..Default::default()
    });
    let premuted_adapter = SystemControlAdapter::with_backend(premuted_backend.clone());
    {
        let _guard = premuted_adapter.session_guard();
        assert!(premuted_adapter.set_host_audio_muted(true)?);
        assert_eq!(premuted_adapter.original_host_audio_muted(), Some(true));
        assert!(premuted_adapter.set_host_audio_muted(false)?);
        assert!(!premuted_backend.host_muted.load(Ordering::SeqCst));
    }
    assert!(premuted_backend.host_muted.load(Ordering::SeqCst));
    assert!(!premuted_adapter.is_host_audio_muted());
    assert_eq!(premuted_adapter.original_host_audio_muted(), None);
    assert_eq!(
        premuted_backend.snapshot()?,
        vec![
            "host_audio_muted:true",
            "host_audio_muted:false",
            "host_audio_muted:true",
        ]
    );
    Ok(())
}

#[test]
fn restore_safe_defaults_still_restores_host_audio_mute_on_partial_failure() -> TestResult {
    let backend = Arc::new(RecordingSystemControlBackend {
        fail_lock_input_disable: true,
        ..Default::default()
    });
    let adapter = SystemControlAdapter::with_backend(backend.clone());
    adapter.set_remote_input_locked(true)?;
    adapter.set_privacy_screen(true)?;
    adapter.set_host_audio_muted(true)?;

    let err = adapter
        .restore_safe_defaults()
        .err()
        .ok_or("should report aggregated error when input unlock fails")?;
    assert!(matches!(AppError::from(err), AppError::Internal(_)));
    assert!(!backend.host_muted.load(Ordering::SeqCst));
    assert!(!adapter.is_host_audio_muted());
    assert_eq!(adapter.original_host_audio_muted(), None);
    assert!(!adapter.is_privacy_screen_enabled());
    Ok(())
}

#[test]
fn windows_ports_capabilities_and_mock_dispatch() -> TestResult {
    let std_caps = windows_host_capabilities(false, false);
    assert!(std_caps.supports_privacy_screen);
    assert!(std_caps.supports_host_mute);
    assert!(!std_caps.supports_lock_input);
    assert!(!std_caps.supports_ctrl_alt_del);
    assert!(!std_caps.supports_virtual_display);

    let admin_caps = windows_host_capabilities(true, true);
    assert!(admin_caps.supports_lock_input);
    assert!(admin_caps.supports_ctrl_alt_del);
    assert!(admin_caps.supports_virtual_display);

    let std_perms = evaluate_windows_permissions(false);
    assert!(std_perms.is_ready_for_host());
    assert!(std_perms.guidance.is_some());
    let admin_perms = evaluate_windows_permissions(true);
    assert!(admin_perms.is_ready_for_host());
    assert!(admin_perms.guidance.is_none());

    let cmd = build_windows_autostart_command(
        Path::new(r"C:\Program Files\GhostDesk\ghostdesk-desktop.exe"),
        &[
            "--minimized".to_owned(),
            "--profile".to_owned(),
            "my work".to_owned(),
        ],
    )?;
    assert_eq!(
        cmd,
        "\"C:\\Program Files\\GhostDesk\\ghostdesk-desktop.exe\" --minimized --profile \"my work\""
    );

    let backend = Arc::new(RecordingSystemControlBackend::default());
    let port: Arc<dyn HostPowerControlPort> =
        Arc::new(SystemControlAdapter::with_backend(backend.clone()));
    port.execute_power_action(RemotePowerAction::LockScreen)?;
    port.set_privacy_screen(true)?;
    port.set_input_locked(true)?;
    port.set_host_audio_muted(true)?;
    assert_eq!(
        backend.snapshot()?,
        vec![
            "lock_screen",
            "privacy_screen:true",
            "input_locked:true",
            "host_audio_muted:true",
        ]
    );

    Ok(())
}

#[test]
fn software_sas_generation_policy_enables_service_bit_idempotently_without_downgrading() {
    use ghostdesk_infrastructure::platform::win_power::{
        SOFTWARE_SAS_ALLOW_ALL, SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS, SOFTWARE_SAS_ALLOW_SERVICES,
        SOFTWARE_SAS_GENERATION_VALUE, WINDOWS_POLICIES_SYSTEM_SUBKEY,
        plan_software_sas_generation_update,
    };

    assert_eq!(
        WINDOWS_POLICIES_SYSTEM_SUBKEY,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"
    );
    assert_eq!(SOFTWARE_SAS_GENERATION_VALUE, "SoftwareSASGeneration");
    assert_eq!(SOFTWARE_SAS_ALLOW_SERVICES, 1);
    assert_eq!(SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS, 2);
    assert_eq!(SOFTWARE_SAS_ALLOW_ALL, 3);

    assert_eq!(
        plan_software_sas_generation_update(None),
        Some(SOFTWARE_SAS_ALLOW_SERVICES)
    );
    assert_eq!(
        plan_software_sas_generation_update(Some(0)),
        Some(SOFTWARE_SAS_ALLOW_SERVICES)
    );
    assert_eq!(
        plan_software_sas_generation_update(Some(SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS)),
        Some(SOFTWARE_SAS_ALLOW_ALL)
    );
    assert_eq!(
        plan_software_sas_generation_update(Some(SOFTWARE_SAS_ALLOW_SERVICES)),
        None
    );
    assert_eq!(
        plan_software_sas_generation_update(Some(SOFTWARE_SAS_ALLOW_ALL)),
        None
    );
    for invalid in [4, 5, u32::MAX] {
        assert_eq!(
            plan_software_sas_generation_update(Some(invalid)),
            Some(SOFTWARE_SAS_ALLOW_SERVICES),
            "corrupted policy {invalid} must self-heal to a valid service authorization value"
        );
    }
}
