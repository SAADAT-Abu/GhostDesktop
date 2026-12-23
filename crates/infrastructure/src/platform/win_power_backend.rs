//! @author kongweiguang

use std::collections::HashSet;

use ghostdesk_application::ports::system::HostPlatformCapabilities;
use ghostdesk_domain::PrivacyScreenMode;

use crate::error::InfraError;

pub const WINDOWS_POLICIES_SYSTEM_SUBKEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
pub const SOFTWARE_SAS_GENERATION_VALUE: &str = "SoftwareSASGeneration";
pub const SOFTWARE_SAS_ALLOW_SERVICES: u32 = 1;
pub const SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS: u32 = 2;
pub const SOFTWARE_SAS_ALLOW_ALL: u32 =
    SOFTWARE_SAS_ALLOW_SERVICES | SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS;

pub const fn plan_software_sas_generation_update(current: Option<u32>) -> Option<u32> {
    match current {
        Some(SOFTWARE_SAS_ALLOW_SERVICES | SOFTWARE_SAS_ALLOW_ALL) => None,
        Some(SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS) => Some(SOFTWARE_SAS_ALLOW_ALL),
        _ => Some(SOFTWARE_SAS_ALLOW_SERVICES),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostAudioMuteBaseline {
    Bool(bool),
    Endpoints(Vec<(String, bool)>),
}

impl HostAudioMuteBaseline {
    pub fn primary_muted(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::Endpoints(list) => list.first().map(|(_, muted)| *muted),
        }
    }

    pub fn is_unmuted_baseline(&self) -> bool {
        match self {
            Self::Bool(value) => !*value,
            Self::Endpoints(list) => list.iter().all(|(_, muted)| !*muted),
        }
    }
}

pub fn dedup_host_audio_endpoints(endpoints: Vec<(String, bool)>) -> Vec<(String, bool)> {
    let mut seen = HashSet::new();
    endpoints
        .into_iter()
        .filter(|(endpoint_id, _)| seen.insert(endpoint_id.clone()))
        .collect()
}

pub fn apply_host_mute_endpoints(
    endpoints: &[(String, bool)],
    muted: bool,
    mut write: impl FnMut(&str, bool) -> Result<(), InfraError>,
) -> Result<HostAudioMuteBaseline, InfraError> {
    let unique = dedup_host_audio_endpoints(endpoints.to_vec());
    if unique.is_empty() {
        return Err(InfraError::SystemControl {
            action: "host_audio_mute",
            reason: "No usable default audio output endpoint was found".to_owned(),
        });
    }
    let mut applied: Vec<(String, bool)> = Vec::with_capacity(unique.len());
    for (endpoint_id, original_muted) in &unique {
        match write(endpoint_id, muted) {
            Ok(()) => applied.push((endpoint_id.clone(), *original_muted)),
            Err(write_err) => {
                let mut rollback_errors = Vec::new();
                if *original_muted != muted
                    && let Err(err) = write(endpoint_id, *original_muted)
                {
                    rollback_errors.push(format!("{endpoint_id}: {err}"));
                }
                for (applied_id, applied_original) in applied.iter().rev() {
                    if let Err(err) = write(applied_id, *applied_original) {
                        rollback_errors.push(format!("{applied_id}: {err}"));
                    }
                }
                let reason = if rollback_errors.is_empty() {
                    format!(
                        "Failed to mute endpoint {endpoint_id}: {write_err} (endpoints written earlier were rolled back)"
                    )
                } else {
                    format!(
                        "Failed to mute endpoint {endpoint_id}: {write_err}; rolling back some endpoints also failed: {}",
                        rollback_errors.join("; ")
                    )
                };
                return Err(InfraError::SystemControl {
                    action: "host_audio_mute",
                    reason,
                });
            }
        }
    }
    Ok(HostAudioMuteBaseline::Endpoints(applied))
}

pub trait SystemControlBackend: Send + Sync {
    fn lock_screen(&self) -> Result<(), InfraError>;

    fn sign_out(&self) -> Result<(), InfraError>;

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError>;

    fn restart(&self) -> Result<(), InfraError>;

    fn shutdown(&self) -> Result<(), InfraError>;

    fn set_remote_input_locked(&self, locked: bool) -> Result<(), InfraError>;

    fn set_remote_input_locked_for_owner(
        &self,
        locked: bool,
        _owner: &str,
    ) -> Result<(), InfraError> {
        self.set_remote_input_locked(locked)
    }

    fn set_remote_input_locked_for_owner_with_ticket(
        &self,
        locked: bool,
        owner: &str,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(ticket_generation_error)?;
        self.set_remote_input_locked_for_owner(locked, owner)
    }

    fn force_release_remote_input_lock(&self) -> Result<(), InfraError> {
        self.set_remote_input_locked(false)
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError>;

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), InfraError> {
        self.set_privacy_screen(mode != PrivacyScreenMode::Off)
    }

    fn set_privacy_mode_with_ticket(
        &self,
        mode: PrivacyScreenMode,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(ticket_generation_error)?;
        self.set_privacy_mode(mode)
    }

    fn set_privacy_screen_with_ticket(
        &self,
        enabled: bool,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(ticket_generation_error)?;
        self.set_privacy_screen(enabled)
    }

    fn effective_privacy_mode(&self, state_mode: PrivacyScreenMode) -> PrivacyScreenMode {
        state_mode
    }

    fn set_host_audio_muted(&self, _muted: bool) -> Result<bool, InfraError> {
        Err(InfraError::Unsupported {
            feature: "host_audio_mute",
            reason:
                "The current system control backend does not implement host speaker mute control"
                    .to_owned(),
        })
    }

    fn capture_host_audio_mute_baseline(
        &self,
        muted: bool,
    ) -> Result<HostAudioMuteBaseline, InfraError> {
        let previous = self.set_host_audio_muted(muted)?;
        Ok(HostAudioMuteBaseline::Bool(previous))
    }

    fn capture_host_audio_mute_baseline_read_only(
        &self,
    ) -> Result<Option<HostAudioMuteBaseline>, InfraError> {
        Ok(None)
    }

    fn apply_host_audio_baseline_target(
        &self,
        baseline: &HostAudioMuteBaseline,
        muted: bool,
    ) -> Result<bool, InfraError> {
        match baseline {
            HostAudioMuteBaseline::Bool(_) => self.set_host_audio_muted(muted),
            HostAudioMuteBaseline::Endpoints(_) => Err(InfraError::SystemControl {
                action: "host_audio_mute",
                reason: "The current system control backend does not support toggling host audio mute again by endpoint identifier".to_owned(),
            }),
        }
    }

    fn restore_host_audio_baseline(
        &self,
        baseline: &HostAudioMuteBaseline,
    ) -> Result<(), InfraError> {
        match baseline {
            HostAudioMuteBaseline::Bool(previous) => {
                self.set_host_audio_muted(*previous).map(|_| ())
            }
            HostAudioMuteBaseline::Endpoints(_) => Err(InfraError::SystemControl {
                action: "host_audio_mute",
                reason: "The current system control backend does not support restoring the host audio baseline by endpoint".to_owned(),
            }),
        }
    }
}

pub fn windows_host_capabilities(
    is_elevated: bool,
    has_virtual_display: bool,
) -> HostPlatformCapabilities {
    HostPlatformCapabilities {
        supports_privacy_screen: true,
        supports_lock_input: is_elevated,
        supports_host_mute: true,
        supports_virtual_display: has_virtual_display,
        supports_ctrl_alt_del: is_elevated,
        supports_system_audio: true,
        supports_clipboard: true,
        supports_mic_passthrough: true,
        supports_voice_intercom: true,
        supports_display_mode_switch: true,
        supports_display_scale_switch: true,
        supports_quick_launch: true,
        supports_remote_terminal: true,
        missing_permissions: Vec::new(),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsSystemControlBackend;

#[cfg(windows)]
impl SystemControlBackend for WindowsSystemControlBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
        crate::platform::win_power_win32::lock_workstation()
    }

    fn sign_out(&self) -> Result<(), InfraError> {
        crate::platform::win_power_win32::sign_out_session()
    }

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        crate::platform::win_power_win32::send_sas_ctrl_alt_del()
    }

    fn restart(&self) -> Result<(), InfraError> {
        crate::platform::win_power_win32::initiate_power_transition(true)
    }

    fn shutdown(&self) -> Result<(), InfraError> {
        crate::platform::win_power_win32::initiate_power_transition(false)
    }

    fn set_remote_input_locked(&self, locked: bool) -> Result<(), InfraError> {
        crate::platform::physical_input_lock::set_locked(locked)
    }

    fn set_remote_input_locked_for_owner(
        &self,
        locked: bool,
        owner: &str,
    ) -> Result<(), InfraError> {
        crate::platform::physical_input_lock::set_locked_for_owner(locked, owner)
    }

    fn set_remote_input_locked_for_owner_with_ticket(
        &self,
        locked: bool,
        owner: &str,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(ticket_generation_error)?;
        crate::platform::physical_input_lock::set_locked_for_owner_with_ticket(
            locked, owner, ticket,
        )
    }

    fn force_release_remote_input_lock(&self) -> Result<(), InfraError> {
        crate::platform::physical_input_lock::force_unlock_all()
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        self.set_privacy_mode(if enabled {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        })
    }

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), InfraError> {
        crate::platform::win_privacy_curtain::set_windows_privacy_mode(mode)
    }

    fn set_privacy_mode_with_ticket(
        &self,
        mode: PrivacyScreenMode,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(ticket_generation_error)?;
        crate::platform::win_privacy_curtain::set_windows_privacy_mode_with_ticket(mode, ticket)
    }

    fn effective_privacy_mode(&self, _state_mode: PrivacyScreenMode) -> PrivacyScreenMode {
        crate::platform::win_privacy_curtain::current_windows_privacy_mode()
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<bool, InfraError> {
        crate::platform::win_power_audio::set_default_render_audio_muted(muted)
    }

    fn capture_host_audio_mute_baseline(
        &self,
        muted: bool,
    ) -> Result<HostAudioMuteBaseline, InfraError> {
        crate::platform::win_power_audio::capture_and_mute_default_render_audio(muted)
    }

    fn capture_host_audio_mute_baseline_read_only(
        &self,
    ) -> Result<Option<HostAudioMuteBaseline>, InfraError> {
        crate::platform::win_power_audio::capture_default_render_audio_baseline().map(Some)
    }

    fn apply_host_audio_baseline_target(
        &self,
        baseline: &HostAudioMuteBaseline,
        muted: bool,
    ) -> Result<bool, InfraError> {
        match baseline {
            HostAudioMuteBaseline::Endpoints(endpoints) => {
                crate::platform::win_power_audio::apply_saved_render_audio_endpoints(
                    endpoints, muted,
                )
            }
            HostAudioMuteBaseline::Bool(_) => self.set_host_audio_muted(muted),
        }
    }

    fn restore_host_audio_baseline(
        &self,
        baseline: &HostAudioMuteBaseline,
    ) -> Result<(), InfraError> {
        match baseline {
            HostAudioMuteBaseline::Endpoints(endpoints) => {
                crate::platform::win_power_audio::restore_default_render_audio_endpoints(endpoints)
            }
            HostAudioMuteBaseline::Bool(previous) => {
                self.set_host_audio_muted(*previous).map(|_| ())
            }
        }
    }
}

#[cfg(not(windows))]
impl SystemControlBackend for WindowsSystemControlBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
        Err(unsupported_platform_error("lock_screen"))
    }

    fn sign_out(&self) -> Result<(), InfraError> {
        Err(unsupported_platform_error("sign_out"))
    }

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        Err(unsupported_platform_error("send_ctrl_alt_del"))
    }

    fn restart(&self) -> Result<(), InfraError> {
        Err(unsupported_platform_error("restart"))
    }

    fn shutdown(&self) -> Result<(), InfraError> {
        Err(unsupported_platform_error("shutdown"))
    }

    fn set_remote_input_locked(&self, _locked: bool) -> Result<(), InfraError> {
        Err(unsupported_platform_error("lock_remote_input"))
    }

    fn set_remote_input_locked_for_owner(
        &self,
        _locked: bool,
        _owner: &str,
    ) -> Result<(), InfraError> {
        Err(unsupported_platform_error("lock_remote_input"))
    }

    fn force_release_remote_input_lock(&self) -> Result<(), InfraError> {
        Err(unsupported_platform_error("lock_remote_input"))
    }

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), InfraError> {
        Err(unsupported_platform_error("privacy_screen"))
    }
}

fn ticket_generation_error(err: ghostdesk_application::AppError) -> InfraError {
    InfraError::InvalidInput {
        field: "security_command_generation",
        reason: err.to_string(),
    }
}

#[cfg(not(windows))]
fn unsupported_platform_error(action: &'static str) -> InfraError {
    InfraError::SystemControl {
        action,
        reason: "This remote power/security system control operation is not supported on non-Windows platforms yet".to_owned(),
    }
}
