//! @author kongweiguang

#![cfg(windows)]

use std::ptr;

use windows::{
    Win32::{
        Media::Audio::{
            ERole, Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator,
            eConsole, eMultimedia, eRender,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::PCWSTR,
};

use super::win_power_win32::{ComInitGuard, OwnedCoTaskMem, to_wide_null};
use crate::{
    error::InfraError,
    platform::win_power_backend::{
        HostAudioMuteBaseline, apply_host_mute_endpoints, dedup_host_audio_endpoints,
    },
};

struct RenderEndpointTarget {
    endpoint_id: String,
    volume: IAudioEndpointVolume,
    original_muted: bool,
}

fn resolve_render_role_endpoint(
    enumerator: &IMMDeviceEnumerator,
    role: ERole,
    role_label: &'static str,
) -> Result<RenderEndpointTarget, InfraError> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) }.map_err(|err| {
        InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!("Failed to get the {role_label} default audio output device: {err}"),
        }
    })?;
    let id_ptr = unsafe { device.GetId() }.map_err(|err| InfraError::SystemControl {
        action: "host_audio_mute",
        reason: format!("Failed to read the {role_label} default audio output device ID: {err}"),
    })?;
    let id_guard = OwnedCoTaskMem(id_ptr);
    let endpoint_id =
        unsafe { id_guard.0.to_string() }.map_err(|err| InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!("Failed to parse the {role_label} audio endpoint ID string: {err}"),
        })?;
    if endpoint_id.trim().is_empty() {
        return Err(InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!("The {role_label} default audio output endpoint ID is empty"),
        });
    }
    let volume: IAudioEndpointVolume =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|err| InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!("Failed to activate the {role_label} IAudioEndpointVolume: {err}"),
        })?;
    let original_muted = unsafe { volume.GetMute() }
        .map_err(|err| InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!("Failed to read the {role_label} speaker mute state: {err}"),
        })?
        .as_bool();
    Ok(RenderEndpointTarget {
        endpoint_id,
        volume,
        original_muted,
    })
}

fn collect_render_endpoint_targets(
    enumerator: &IMMDeviceEnumerator,
) -> Result<Vec<RenderEndpointTarget>, InfraError> {
    let mut targets: Vec<RenderEndpointTarget> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for (role, label) in [(eConsole, "eConsole"), (eMultimedia, "eMultimedia")] {
        match resolve_render_role_endpoint(enumerator, role, label) {
            Ok(target) => {
                if !targets
                    .iter()
                    .any(|existing| existing.endpoint_id == target.endpoint_id)
                {
                    targets.push(target);
                }
            }
            Err(err) => errors.push(err.to_string()),
        }
    }
    if !errors.is_empty() {
        return Err(InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!(
                "The default render audio endpoint baseline is incomplete: {}",
                errors.join("; ")
            ),
        });
    }
    if targets.is_empty() {
        return Err(InfraError::SystemControl {
            action: "host_audio_mute",
            reason: "No usable default audio output endpoint was found".to_owned(),
        });
    }
    Ok(targets)
}

struct RenderEndpointSnapshot {
    targets: Vec<RenderEndpointTarget>,
    _enumerator: IMMDeviceEnumerator,
    _com_guard: ComInitGuard,
}

fn capture_render_endpoint_snapshot() -> Result<RenderEndpointSnapshot, InfraError> {
    let com_guard = ComInitGuard::init_mta()?;
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }
    .map_err(|err| InfraError::SystemControl {
        action: "host_audio_mute",
        reason: format!("Failed to create IMMDeviceEnumerator: {err}"),
    })?;
    let targets = collect_render_endpoint_targets(&enumerator)?;
    Ok(RenderEndpointSnapshot {
        targets,
        _enumerator: enumerator,
        _com_guard: com_guard,
    })
}

pub(crate) fn capture_default_render_audio_baseline() -> Result<HostAudioMuteBaseline, InfraError> {
    let snapshot = capture_render_endpoint_snapshot()?;
    let originals: Vec<(String, bool)> = snapshot
        .targets
        .iter()
        .map(|target| (target.endpoint_id.clone(), target.original_muted))
        .collect();
    Ok(HostAudioMuteBaseline::Endpoints(
        dedup_host_audio_endpoints(originals),
    ))
}

pub(crate) fn capture_and_mute_default_render_audio(
    muted: bool,
) -> Result<HostAudioMuteBaseline, InfraError> {
    let snapshot = capture_render_endpoint_snapshot()?;
    let originals: Vec<(String, bool)> = snapshot
        .targets
        .iter()
        .map(|target| (target.endpoint_id.clone(), target.original_muted))
        .collect();
    apply_host_mute_endpoints(&originals, muted, |endpoint_id, target_muted| {
        let Some(target) = snapshot
            .targets
            .iter()
            .find(|target| target.endpoint_id == endpoint_id)
        else {
            return Err(InfraError::SystemControl {
                action: "host_audio_mute",
                reason: format!("Endpoint {endpoint_id} is not in this takeover set"),
            });
        };
        unsafe { target.volume.SetMute(target_muted, ptr::null()) }.map_err(|err| {
            InfraError::SystemControl {
                action: "host_audio_mute",
                reason: format!("Failed to mute endpoint {endpoint_id}: {err}"),
            }
        })
    })
}

fn resolve_saved_render_endpoint(
    enumerator: &IMMDeviceEnumerator,
    endpoint_id: &str,
) -> Result<RenderEndpointTarget, InfraError> {
    let wide = to_wide_null(endpoint_id);
    let device = unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }.map_err(|err| {
        InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!("Failed to resolve device {endpoint_id} by endpoint identifier: {err}"),
        }
    })?;
    let volume: IAudioEndpointVolume =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|err| InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!(
                "Failed to activate IAudioEndpointVolume for endpoint {endpoint_id}: {err}"
            ),
        })?;
    let original_muted = unsafe { volume.GetMute() }
        .map_err(|err| InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!(
                "Failed to read the current mute state of endpoint {endpoint_id}: {err}"
            ),
        })?
        .as_bool();
    Ok(RenderEndpointTarget {
        endpoint_id: endpoint_id.to_owned(),
        volume,
        original_muted,
    })
}

pub(crate) fn apply_saved_render_audio_endpoints(
    endpoints: &[(String, bool)],
    muted: bool,
) -> Result<bool, InfraError> {
    if endpoints.is_empty() {
        return Err(InfraError::SystemControl {
            action: "host_audio_mute",
            reason: "The saved Windows audio endpoint baseline is empty".to_owned(),
        });
    }
    let _com_guard = ComInitGuard::init_mta()?;
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }
    .map_err(|err| InfraError::SystemControl {
        action: "host_audio_mute",
        reason: format!("Failed to create IMMDeviceEnumerator: {err}"),
    })?;
    let targets = endpoints
        .iter()
        .map(|(endpoint_id, _)| resolve_saved_render_endpoint(&enumerator, endpoint_id))
        .collect::<Result<Vec<_>, _>>()?;
    let current: Vec<(String, bool)> = targets
        .iter()
        .map(|target| (target.endpoint_id.clone(), target.original_muted))
        .collect();
    let previous = current.first().map(|(_, muted)| *muted).unwrap_or(false);
    apply_host_mute_endpoints(&current, muted, |endpoint_id, target_muted| {
        let Some(target) = targets
            .iter()
            .find(|target| target.endpoint_id == endpoint_id)
        else {
            return Err(InfraError::SystemControl {
                action: "host_audio_mute",
                reason: format!("Endpoint {endpoint_id} is not in this takeover set"),
            });
        };
        unsafe { target.volume.SetMute(target_muted, ptr::null()) }.map_err(|err| {
            InfraError::SystemControl {
                action: "host_audio_mute",
                reason: format!("Failed to mute endpoint {endpoint_id}: {err}"),
            }
        })
    })?;
    Ok(previous)
}

pub(crate) fn restore_default_render_audio_endpoints(
    endpoints: &[(String, bool)],
) -> Result<(), InfraError> {
    if endpoints.is_empty() {
        return Ok(());
    }
    let _com_guard = ComInitGuard::init_mta()?;
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }
    .map_err(|err| InfraError::SystemControl {
        action: "host_audio_mute",
        reason: format!("Failed to create IMMDeviceEnumerator: {err}"),
    })?;
    let mut failures = Vec::new();
    for (endpoint_id, original_muted) in endpoints {
        let result = (|| -> Result<(), InfraError> {
            let target = resolve_saved_render_endpoint(&enumerator, endpoint_id)?;
            unsafe { target.volume.SetMute(*original_muted, ptr::null()) }.map_err(|err| {
                InfraError::SystemControl {
                    action: "host_audio_mute",
                    reason: format!(
                        "Restoring the original mute state {original_muted} of endpoint {endpoint_id} failed: {err}"
                    ),
                }
            })
        })();
        if let Err(err) = result {
            failures.push(err.to_string());
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(InfraError::SystemControl {
            action: "host_audio_mute",
            reason: format!(
                "Restoring the Windows output endpoint mute baseline failed: {}",
                failures.join("; ")
            ),
        })
    }
}

pub(crate) fn set_default_render_audio_muted(muted: bool) -> Result<bool, InfraError> {
    let baseline = capture_and_mute_default_render_audio(muted)?;
    Ok(baseline.primary_muted().unwrap_or(false))
}
