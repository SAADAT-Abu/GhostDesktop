//! @author kongweiguang

use ghostdesk_application::ports::system::PlatformPermissionState;
use ghostdesk_domain::{DeviceOs, PinRotationPolicy};

use crate::{
    bridge::{AssistAuthMode, HostServiceStatusSnapshot},
    session::{capabilities::localize_permission_label, input_bridge::current_local_os},
};

const PAUSED_BANNER_TEXT: &str = "External temporary PINs and the unattended password are paused; only authorized trusted devices can connect to this computer. This computer's ticket only provides the direct address and node identity, with no access authorization";

pub const PAUSED_TICKET_COPY_SUCCESS_NOTICE: &str = "Copied this computer's ticket, only for addressing trusted/same-account devices; external access is currently paused";

pub(super) const CREDENTIAL_NOT_READY_NOTICE: &str =
    "The assist credentials are not ready yet, please wait";

const HOST_SERVICE_CONNECTING_NOTICE: &str = "The background system service is connecting or syncing its config; assist credentials are unavailable until it is ready";
const HOST_SERVICE_OFFLINE_NOTICE: &str =
    "The background system service is not running. Please restore the service first";
const HOST_SERVICE_DISCONNECTED_NOTICE: &str = "The background system service connection failed or endpoint verification did not pass. Wait for it to reconnect or retry in “Settings → General”";
const PAUSED_ACTION_NOTICE: &str =
    "External device access is paused, so assist credentials are unavailable";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalAssistStatusTone {
    Ready,
    Warning,
    Muted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelegatedHostReadiness {
    NotDelegated,
    Ready,
    Connecting,
    Offline,
    Disconnected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalAssistPrimaryAction {
    CopyShareBundle,
    CopyTicketOnly,
    GoToSecuritySettings,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalAssistCardPresentation {
    pub status_tag: &'static str,
    pub status_tone: LocalAssistStatusTone,
    pub host_service_ready: bool,
    pub host_service_banner_text: Option<&'static str>,
    pub show_paused_banner: bool,
    pub paused_banner_text: &'static str,
    pub show_temp_pin_block: bool,
    pub temp_pin_secondary_note: Option<&'static str>,
    pub show_unattended_only_slot: bool,
    pub unattended_only_ready: bool,
    pub show_credential_initializing_hint: bool,
    pub copy_ticket_disabled: bool,
    pub copy_pin_disabled: bool,
    pub refresh_pin_disabled: bool,
    pub primary_action: LocalAssistPrimaryAction,
    pub primary_button_label: &'static str,
    pub primary_button_disabled: bool,
}

pub fn classify_delegated_host_readiness(
    host_service: &HostServiceStatusSnapshot,
) -> DelegatedHostReadiness {
    if !host_service.delegated_active {
        return DelegatedHostReadiness::NotDelegated;
    }
    if host_service.stopping
        || (host_service.supported && !host_service.installed)
        || (!host_service.running && !host_service.starting)
    {
        return DelegatedHostReadiness::Offline;
    }
    if host_service.starting {
        return DelegatedHostReadiness::Connecting;
    }
    if !host_service.ipc_online {
        return if host_service.ipc_connection_failed {
            DelegatedHostReadiness::Disconnected
        } else {
            DelegatedHostReadiness::Connecting
        };
    }
    if host_service.desired_config_revision > host_service.synced_config_revision {
        return DelegatedHostReadiness::Connecting;
    }
    DelegatedHostReadiness::Ready
}

pub fn copy_guard_rejection_notice(
    allow_incoming: bool,
    host_service: &HostServiceStatusSnapshot,
) -> Option<&'static str> {
    if !allow_incoming {
        return Some(PAUSED_ACTION_NOTICE);
    }
    ticket_copy_guard_rejection_notice(host_service)
}

pub fn ticket_copy_guard_rejection_notice(
    host_service: &HostServiceStatusSnapshot,
) -> Option<&'static str> {
    match classify_delegated_host_readiness(host_service) {
        DelegatedHostReadiness::NotDelegated | DelegatedHostReadiness::Ready => None,
        DelegatedHostReadiness::Connecting => Some(HOST_SERVICE_CONNECTING_NOTICE),
        DelegatedHostReadiness::Offline => Some(HOST_SERVICE_OFFLINE_NOTICE),
        DelegatedHostReadiness::Disconnected => Some(HOST_SERVICE_DISCONNECTED_NOTICE),
    }
}

pub fn is_valid_temporary_pin(pin: &str) -> bool {
    pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_valid_share_ticket(ticket: &str) -> bool {
    let t = ticket.trim();
    let prefix = ghostdesk_application::directory::device_service::SHARE_TICKET_PREFIX;
    !t.is_empty()
        && !t.contains("...")
        && !t.contains('…')
        && !t.chars().all(|c| c == '-')
        && (t.starts_with(prefix) || t.len() >= 8)
}

pub fn describe_local_assist_card(
    allow_incoming: bool,
    auth_mode: AssistAuthMode,
    unattended_configured: bool,
    pin_ready: bool,
    ticket_ready: bool,
    host_service: &HostServiceStatusSnapshot,
) -> LocalAssistCardPresentation {
    let readiness = classify_delegated_host_readiness(host_service);
    let host_service_ready = matches!(
        readiness,
        DelegatedHostReadiness::NotDelegated | DelegatedHostReadiness::Ready
    );

    let (
        ready_status_tag,
        ready_status_tone,
        show_temp_pin_block,
        temp_pin_secondary_note,
        show_unattended_only_slot,
        unattended_only_ready,
        primary_action,
        primary_button_label,
    ) = match auth_mode {
        AssistAuthMode::PinOnly => (
            "Accepting connections",
            LocalAssistStatusTone::Ready,
            true,
            None,
            false,
            false,
            LocalAssistPrimaryAction::CopyShareBundle,
            "Copy share invite",
        ),
        AssistAuthMode::Both => (
            "Accepting connections",
            LocalAssistStatusTone::Ready,
            true,
            Some(if unattended_configured {
                "Unattended password also supported"
            } else {
                "No unattended password set"
            }),
            false,
            false,
            LocalAssistPrimaryAction::CopyShareBundle,
            "Copy share invite",
        ),
        AssistAuthMode::UnattendedOnly => {
            if unattended_configured {
                (
                    "Accepting connections",
                    LocalAssistStatusTone::Ready,
                    false,
                    None,
                    true,
                    true,
                    LocalAssistPrimaryAction::CopyTicketOnly,
                    "Copy assist ticket",
                )
            } else {
                (
                    "Password needed",
                    LocalAssistStatusTone::Warning,
                    false,
                    None,
                    true,
                    false,
                    LocalAssistPrimaryAction::GoToSecuritySettings,
                    "Go to security settings",
                )
            }
        }
    };

    let (status_tag, status_tone, host_service_banner_text) = if !allow_incoming {
        ("Paused", LocalAssistStatusTone::Muted, None)
    } else if !host_service_ready {
        match readiness {
            DelegatedHostReadiness::Connecting => {
                let banner = if host_service.starting {
                    "The background system service is starting; assist credentials cannot be copied or used until it is ready"
                } else if host_service.ipc_online
                    && host_service.desired_config_revision > host_service.synced_config_revision
                {
                    "The background system service is syncing the latest config; assist credentials cannot be copied or used until it is ready"
                } else {
                    "The background system service is establishing its control connection; assist credentials cannot be copied or used until it is ready"
                };
                (
                    "Connecting to service",
                    LocalAssistStatusTone::Muted,
                    Some(banner),
                )
            }
            DelegatedHostReadiness::Offline => {
                let banner = if host_service.stopping {
                    "The background system service is being disabled; external access and copying valid assist credentials are unavailable until it finishes"
                } else if host_service.supported && !host_service.installed {
                    "The background system service has been uninstalled. Restart GhostDesk to switch back to normal mode before sharing assist credentials"
                } else {
                    "The background system service is not running. Start the service in “Settings → General” before sharing assist credentials"
                };
                (
                    "Service offline",
                    LocalAssistStatusTone::Warning,
                    Some(banner),
                )
            }
            DelegatedHostReadiness::Disconnected => (
                "Service disconnected",
                LocalAssistStatusTone::Warning,
                Some(
                    "The background system service connection failed or endpoint verification did not pass. Wait for it to reconnect or retry the connection in “Settings → General”",
                ),
            ),
            DelegatedHostReadiness::NotDelegated | DelegatedHostReadiness::Ready => {
                unreachable!(
                    "host_service_ready == false only covers the not-ready delegated state"
                )
            }
        }
    } else {
        (ready_status_tag, ready_status_tone, None)
    };

    let (
        copy_ticket_disabled,
        copy_pin_disabled,
        refresh_pin_disabled,
        show_credential_initializing_hint,
        primary_button_disabled,
    ) = if !allow_incoming {
        (
            !host_service_ready || !ticket_ready,
            true,
            true,
            false,
            true,
        )
    } else if !host_service_ready {
        let primary_disabled = !matches!(
            primary_action,
            LocalAssistPrimaryAction::GoToSecuritySettings
        );
        (true, true, true, false, primary_disabled)
    } else {
        let needs_pin = show_temp_pin_block;
        let primary_disabled = match primary_action {
            LocalAssistPrimaryAction::CopyShareBundle => !ticket_ready || !pin_ready,
            LocalAssistPrimaryAction::CopyTicketOnly => !ticket_ready,
            LocalAssistPrimaryAction::GoToSecuritySettings => false,
        };
        (
            !ticket_ready,
            !needs_pin || !pin_ready,
            !needs_pin,
            needs_pin && !pin_ready,
            primary_disabled,
        )
    };

    LocalAssistCardPresentation {
        status_tag,
        status_tone,
        host_service_ready,
        host_service_banner_text,
        show_paused_banner: !allow_incoming,
        paused_banner_text: if allow_incoming {
            ""
        } else {
            PAUSED_BANNER_TEXT
        },
        show_temp_pin_block,
        temp_pin_secondary_note,
        show_unattended_only_slot,
        unattended_only_ready,
        show_credential_initializing_hint,
        copy_ticket_disabled,
        copy_pin_disabled,
        refresh_pin_disabled,
        primary_action,
        primary_button_label,
        primary_button_disabled,
    }
}

pub fn permission_banner_summary(state: &PlatformPermissionState) -> Option<(String, String)> {
    let primary = state
        .missing_permissions
        .iter()
        .find(|item| !item.trim().is_empty())?
        .trim()
        .to_owned();
    let mut labels: Vec<String> = Vec::new();
    for raw in &state.missing_permissions {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let label = localize_permission_label(trimmed);
        if !labels.iter().any(|existing| existing == &label) {
            labels.push(label);
        }
    }
    let summary = format!(
        "System permissions ({}) must be granted before this computer can be controlled",
        labels.join(", ")
    );
    Some((summary, primary))
}

pub fn permission_settings_opened_notice_for(os: DeviceOs) -> &'static str {
    match os {
        DeviceOs::MacOs => {
            "Opened the system permission settings. If the permission stops working after an upgrade, remove the old GhostDesk entry, add and authorize the current app again, then restart GhostDesk."
        }
        _ => {
            "Opened the system permission settings; it becomes ready automatically once authorized"
        }
    }
}

pub fn permission_settings_opened_notice() -> &'static str {
    permission_settings_opened_notice_for(current_local_os())
}

pub(super) fn temp_pin_header_note(
    policy: PinRotationPolicy,
    secondary_note: Option<&'static str>,
) -> String {
    let base = match policy {
        PinRotationPolicy::EveryMinutes(mins) => {
            format!("Rotates automatically every {mins} minutes · end-to-end encrypted")
        }
        PinRotationPolicy::PerSession => {
            "Rotates automatically after each connection · end-to-end encrypted".to_owned()
        }
        PinRotationPolicy::Disabled => "Rotated manually · end-to-end encrypted".to_owned(),
    };
    match secondary_note {
        Some(note) => format!("{base} · {note}"),
        None => base,
    }
}
