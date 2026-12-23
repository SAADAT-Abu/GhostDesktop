//! @author kongweiguang

use ghostdesk_application::{
    AppError,
    ports::{
        audio::AudioEndpointPort,
        system::{
            AutoStartPort, HostPlatformCapabilities, HostPowerControlPort, PermissionStatus,
            PlatformPermissionPort, PlatformPermissionState, RemotePowerAction, SleepInhibitPort,
        },
    },
};
use ghostdesk_domain::AudioDeviceBrief;

use crate::error::InfraError;

#[derive(Clone, Copy, Debug, Default)]
pub struct UnsupportedHostPlatformAdapter;

impl UnsupportedHostPlatformAdapter {
    pub const fn new() -> Self {
        Self
    }
}

fn unsupported_error(feature: &'static str, detail: &str) -> AppError {
    AppError::from(InfraError::Unsupported {
        feature,
        reason: detail.to_owned(),
    })
}

impl HostPowerControlPort for UnsupportedHostPlatformAdapter {
    fn capabilities(&self) -> HostPlatformCapabilities {
        HostPlatformCapabilities {
            supports_privacy_screen: false,
            supports_lock_input: false,
            supports_host_mute: false,
            supports_virtual_display: false,
            supports_ctrl_alt_del: false,
            supports_system_audio: false,
            supports_clipboard: false,
            supports_mic_passthrough: false,
            supports_voice_intercom: false,
            supports_display_mode_switch: false,
            supports_display_scale_switch: false,
            supports_quick_launch: false,
            supports_remote_terminal: false,
            missing_permissions: vec![
                "This target platform cannot run as a desktop host".to_owned(),
            ],
        }
    }

    fn execute_power_action(&self, _action: RemotePowerAction) -> Result<(), AppError> {
        Err(unsupported_error(
            "host_power_control",
            "This target platform does not support host power or security key combination control",
        ))
    }

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), AppError> {
        Err(unsupported_error(
            "privacy_screen",
            "This target platform does not support the desktop host privacy screen",
        ))
    }

    fn set_input_locked(&self, _locked: bool) -> Result<(), AppError> {
        Err(unsupported_error(
            "lock_remote_input",
            "This target platform does not support locking physical keyboard and mouse input",
        ))
    }

    fn set_host_audio_muted(&self, _muted: bool) -> Result<(), AppError> {
        Err(unsupported_error(
            "host_audio_mute",
            "This target platform does not support muting the host's physical speakers",
        ))
    }

    fn restore_host_audio_state(&self) -> Result<(), AppError> {
        Ok(())
    }
}

impl AutoStartPort for UnsupportedHostPlatformAdapter {
    fn is_enabled(&self) -> Result<bool, AppError> {
        Ok(false)
    }

    fn set_enabled(&self, _enabled: bool) -> Result<(), AppError> {
        Err(unsupported_error(
            "auto_start",
            "This target platform does not support desktop launch-at-login configuration",
        ))
    }
}

impl SleepInhibitPort for UnsupportedHostPlatformAdapter {
    fn set_inhibited(&self, inhibited: bool, _reason: &str) -> Result<(), AppError> {
        if inhibited {
            Err(unsupported_error(
                "sleep_inhibit",
                "This target platform does not support a desktop-level sleep prevention adapter",
            ))
        } else {
            Ok(())
        }
    }

    fn is_inhibited(&self) -> bool {
        false
    }
}

impl PlatformPermissionPort for UnsupportedHostPlatformAdapter {
    fn check_permissions(&self) -> PlatformPermissionState {
        PlatformPermissionState {
            screen_capture: PermissionStatus::Unsupported,
            input_injection: PermissionStatus::Unsupported,
            audio_capture: PermissionStatus::Unsupported,
            missing_permissions: vec!["This target platform does not support the desktop host permission probe".to_owned()],
            guidance: Some("This operating system only runs as a controller and does not support desktop host screen capture and injection".to_owned()),
        }
    }

    fn request_missing_permissions(&self) -> Result<PlatformPermissionState, AppError> {
        Err(unsupported_error(
            "platform_permissions",
            "This target platform does not support requesting desktop host screen recording or accessibility permissions",
        ))
    }

    fn open_permission_settings(&self, _permission: &str) -> Result<(), AppError> {
        Err(unsupported_error(
            "platform_permissions",
            "This target platform has no matching desktop host permission settings panel",
        ))
    }
}

impl AudioEndpointPort for UnsupportedHostPlatformAdapter {
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceBrief>, AppError> {
        Ok(Vec::new())
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceBrief>, AppError> {
        Ok(Vec::new())
    }

    fn activate_virtual_mic_as_default(
        &self,
        _preferred_device_id: Option<&str>,
    ) -> Result<Option<AudioDeviceBrief>, AppError> {
        Err(unsupported_error(
            "virtual_mic_routing",
            "This target platform does not support routing the virtual microphone as the default recording endpoint",
        ))
    }

    fn restore_original_default_mic(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}
