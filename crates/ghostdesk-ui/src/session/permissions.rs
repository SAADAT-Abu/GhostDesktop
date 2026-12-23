//! @author kongweiguang

use ghostdesk_application::ports::system::HostPlatformCapabilities;

use super::SessionFeature;

pub fn localize_permission_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Required system permissions".to_owned();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "input_injection" | "accessibility" | "ax" => {
            "Accessibility (input control) permission".to_owned()
        }
        "screen_recording" | "screen_capture" | "screencapture" | "screen recording" => {
            "Screen recording permission".to_owned()
        }
        "system_audio" | "audio_capture" | "audio" | "system audio" | "system audio recording" => {
            "System audio recording permission".to_owned()
        }
        "linux_display_session" => "Linux graphical desktop session".to_owned(),
        "wayland_screencast_portal" | "wayland_remote_desktop_portal" => {
            "Wayland screen sharing permission".to_owned()
        }
        "x11_display" => "X11 display connection permission".to_owned(),
        "uinput" => "Linux input injection permission (uinput)".to_owned(),
        "microphone" | "mic" => "Microphone permission".to_owned(),
        _ => {
            tracing::debug!(raw_permission = %trimmed, "Unknown permission keys are mapped to a generic hint");
            "Required system permissions".to_owned()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PermissionDomain {
    InputInjection,
    ScreenRecording,
    SystemAudio,
    LinuxDisplay,
    Microphone,
}

fn canonical_permission_domain(raw: &str) -> Option<PermissionDomain> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "input_injection" | "accessibility" | "ax" => Some(PermissionDomain::InputInjection),
        "screen_recording" | "screen_capture" | "screencapture" | "screen recording" => {
            Some(PermissionDomain::ScreenRecording)
        }
        "system_audio" | "audio_capture" | "audio" | "system audio" | "system audio recording" => {
            Some(PermissionDomain::SystemAudio)
        }
        "linux_display_session"
        | "wayland_screencast_portal"
        | "wayland_remote_desktop_portal"
        | "x11_display" => Some(PermissionDomain::LinuxDisplay),
        "microphone" | "mic" => Some(PermissionDomain::Microphone),
        _ => None,
    }
}

fn required_permission_domains(feature: SessionFeature) -> &'static [PermissionDomain] {
    const NONE: &[PermissionDomain] = &[];
    const INPUT: &[PermissionDomain] = &[PermissionDomain::InputInjection];
    const SCREEN: &[PermissionDomain] = &[PermissionDomain::ScreenRecording];
    const SYSTEM_AUDIO: &[PermissionDomain] = &[
        PermissionDomain::SystemAudio,
        PermissionDomain::ScreenRecording,
    ];
    const AUDIO_MIC: &[PermissionDomain] =
        &[PermissionDomain::SystemAudio, PermissionDomain::Microphone];
    match feature {
        SessionFeature::PrivacyScreen => SCREEN,
        SessionFeature::LockRemoteInput => INPUT,
        SessionFeature::HostMute => NONE,
        SessionFeature::VirtualDisplay | SessionFeature::CtrlAltDel | SessionFeature::Clipboard => {
            NONE
        }
        SessionFeature::SystemAudio | SessionFeature::VoiceIntercom => SYSTEM_AUDIO,
        SessionFeature::MicPassthrough => AUDIO_MIC,
        SessionFeature::DisplayModeSwitch
        | SessionFeature::DisplayScaleSwitch
        | SessionFeature::QuickLaunch
        | SessionFeature::RemoteTerminal => NONE,
    }
}

pub(super) fn format_missing_permission_hint(
    feature: SessionFeature,
    caps: &HostPlatformCapabilities,
) -> String {
    let required = required_permission_domains(feature);
    if required.is_empty() || caps.missing_permissions.is_empty() {
        return String::new();
    }
    tracing::debug!(
        ?feature,
        raw_missing = ?caps.missing_permissions,
        "Evaluate the permission hints needed for remote features"
    );
    let mut labels: Vec<String> = Vec::new();
    for raw in &caps.missing_permissions {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match canonical_permission_domain(trimmed) {
            Some(domain) if required.contains(&domain) => {
                let label = localize_permission_label(trimmed);
                if !labels.iter().any(|existing| existing == &label) {
                    labels.push(label);
                }
            }
            Some(_) => {}
            None => {
                tracing::debug!(
                    ?feature,
                    raw_permission = %trimmed,
                    "The unknown permission key did not match a known category; using a generic hint"
                );
                let generic = "Required system permissions".to_owned();
                if !labels.iter().any(|existing| existing == &generic) {
                    labels.push(generic);
                }
            }
        }
    }
    if labels.is_empty() {
        String::new()
    } else {
        format!(" (missing {})", labels.join(", "))
    }
}
