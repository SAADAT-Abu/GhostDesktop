//! @author kongweiguang

use ghostdesk_application::{LinkDiagReport, PeerNetEnvSnapshot, RemoteFsEntry, SystemControlKind};
use ghostdesk_domain::{
    AccessMode, DeviceId, DeviceOs, EndpointIdentity, PortMappingRule, SessionId, StreamProfile,
    TransferTask, TransportPathKind,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLaunchRequest {
    pub device_id: Option<DeviceId>,
    pub target_input: String,
    pub credential: Option<String>,
    pub access_mode: AccessMode,
    pub profile: StreamProfile,
    pub preferred_display_id: Option<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalNodeStatus {
    pub ready: bool,
    pub path_summary: String,
    pub detail_tooltip: String,
    pub endpoint_id: EndpointIdentity,
}

impl LocalNodeStatus {
    pub fn ready_direct(endpoint_id: EndpointIdentity) -> Self {
        Self {
            ready: true,
            path_summary: "P2P ready · direct first".to_owned(),
            detail_tooltip: format!(
                "Click to copy this computer's EndpointId: {} (UDP direct first, falling back to an encrypted relay)",
                endpoint_id.as_str()
            ),
            endpoint_id,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncomingControllerSession {
    pub session_id: SessionId,
    pub peer_endpoint: EndpointIdentity,
    pub client_name: String,
    pub client_os: DeviceOs,
    pub access_mode: AccessMode,
    pub same_account: bool,
    pub connected_secs: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FsDirectoryListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<RemoteFsEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransferProgressItem {
    pub task: TransferTask,
    pub throughput_bytes_per_sec: u64,
    pub path_kind: TransportPathKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortForwardRuleView {
    pub rule: PortMappingRule,
    pub active_local_addr: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountSessionSnapshot {
    pub signed_in: bool,
    pub username: Option<String>,
    pub server_url: String,
    pub sync_summary: String,
    pub last_synced_at: Option<String>,
    pub advertised_relay_url: Option<String>,
    pub relay_quic_port: Option<u16>,
}

impl Default for AccountSessionSnapshot {
    fn default() -> Self {
        Self {
            signed_in: false,
            username: None,
            server_url: String::new(),
            sync_summary: "Not signed in (running in LAN / P2P only mode)".to_owned(),
            last_synced_at: None,
            advertised_relay_url: None,
            relay_quic_port: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RegistrationMode {
    Open,
    Invite,
    Closed,
    #[default]
    Unknown,
}

impl RegistrationMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Self::Open,
            "invite" => Self::Invite,
            "closed" => Self::Closed,
            _ => Self::Unknown,
        }
    }

    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Invite => "invite",
            Self::Closed => "closed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ServerProbeResult {
    pub latency_ms: u32,
    pub relay_status: String,
    pub relay_url: Option<String>,
    pub relay_quic_port: Option<u16>,
    pub registration_mode: RegistrationMode,
    pub embedded_relay_enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AssistAuthMode {
    #[default]
    PinOnly,
    UnattendedOnly,
    Both,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemControlAck {
    pub action: SystemControlKind,
    pub accepted: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiExtraPreferences {
    pub prevent_sleep: bool,
    pub clipboard_assist_auto_detect: bool,
    pub allow_same_account_control: bool,
    pub assist_auth_mode: AssistAuthMode,
    pub allow_assist_file_transfer: bool,
    pub mac_key_mapping: ghostdesk_application::MacKeyMapping,
    pub server_url: String,
    pub preferred_virtual_display_driver: Option<String>,
    pub preferred_virtual_audio_driver: Option<String>,
    pub hardware_codec_enabled: bool,
    pub keep_virtual_displays_on_disconnect: bool,
}

impl Default for UiExtraPreferences {
    fn default() -> Self {
        Self {
            prevent_sleep: false,
            clipboard_assist_auto_detect: true,
            allow_same_account_control: true,
            assist_auth_mode: AssistAuthMode::PinOnly,
            allow_assist_file_transfer: true,
            mac_key_mapping: ghostdesk_application::MacKeyMapping::default(),
            server_url: String::new(),
            preferred_virtual_display_driver: None,
            preferred_virtual_audio_driver: None,
            hardware_codec_enabled: true,
            keep_virtual_displays_on_disconnect: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HardwareCodecSettingError {
    pub message: String,
    pub config_revision: Option<u64>,
}

impl HardwareCodecSettingError {
    pub fn local(message: String) -> Self {
        Self {
            message,
            config_revision: None,
        }
    }

    pub fn service(config_revision: u64, message: String) -> Self {
        Self {
            message,
            config_revision: Some(config_revision),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HardwareCodecMode {
    #[default]
    Active,
    NoHardwareDetected,
    PlatformUnsupported,
    DisabledByUser,
    DisabledByEnvOrCli,
    DisabledByPolicy,
    DriverFaultFallback,
    ProbeUnavailable,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HardwareCodecSource {
    #[default]
    Local,
    HostService,
    Both,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HardwareCodecStatusSnapshot {
    pub mode: HardwareCodecMode,
    pub hw_encoder: bool,
    pub hw_decoder: bool,
    pub fault_code_hex: Option<String>,
    pub fault_reason: Option<String>,
    pub freshly_tripped_fault: bool,
    pub source: HardwareCodecSource,
    pub service_delegated: bool,
    pub service_connected: bool,
    pub service_legacy_no_codec_dto: bool,
    pub fault_recorded_at_unix: Option<u64>,
}

impl Default for HardwareCodecStatusSnapshot {
    fn default() -> Self {
        Self {
            mode: HardwareCodecMode::Active,
            hw_encoder: true,
            hw_decoder: true,
            fault_code_hex: None,
            fault_reason: None,
            freshly_tripped_fault: false,
            source: HardwareCodecSource::Local,
            service_delegated: false,
            service_connected: false,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DriverReadiness {
    Ready,
    #[default]
    NeedsInstall,
    ActionAvailable,
    Unsupported,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriverChoiceOption {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub ready: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VirtualDisplayDriverSummary {
    pub readiness: DriverReadiness,
    pub driver_label: String,
    pub detail: String,
    pub can_install_bundled: bool,
    pub download_url: Option<String>,
    pub available_drivers: Vec<DriverChoiceOption>,
    pub managed_vdd_installed: bool,
}

impl Default for VirtualDisplayDriverSummary {
    fn default() -> Self {
        Self {
            readiness: DriverReadiness::NeedsInstall,
            driver_label: "Not installed".to_owned(),
            detail: "Enables dedicated virtual displays and headless remote control".to_owned(),
            can_install_bundled: false,
            download_url: Some(
                "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest"
                    .to_owned(),
            ),
            available_drivers: Vec::new(),
            managed_vdd_installed: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VirtualAudioDriverSummary {
    pub readiness: DriverReadiness,
    pub driver_label: String,
    pub detail: String,
    pub can_enable_steam_audio: bool,
    pub vb_cable_url: Option<String>,
    pub available_drivers: Vec<DriverChoiceOption>,
}

impl Default for VirtualAudioDriverSummary {
    fn default() -> Self {
        Self {
            readiness: DriverReadiness::NeedsInstall,
            driver_label: "Not configured".to_owned(),
            detail: "Speaker-only voice chat available".to_owned(),
            can_enable_steam_audio: false,
            vb_cable_url: Some("https://vb-audio.com/Cable/".to_owned()),
            available_drivers: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PeripheralDriverSnapshot {
    pub virtual_display: VirtualDisplayDriverSummary,
    pub virtual_audio: VirtualAudioDriverSummary,
    pub busy_action: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostServiceStatusSnapshot {
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
    pub delegated_active: bool,
    pub ipc_online: bool,
    pub starting: bool,
    pub stopping: bool,
    pub ipc_connection_failed: bool,
    pub desired_config_revision: u64,
    pub synced_config_revision: u64,
}

/// Access to this computer before anybody has signed in, through a system service.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LoginScreenAccess {
    pub supported: bool,
    pub enabled: bool,
    /// Known when this app set the service up; then it uses the unattended password.
    pub ticket: Option<String>,
    pub min_password_chars: usize,
}

impl LoginScreenAccess {
    /// Shortest unattended password allowed while this state lasts.
    pub fn min_unattended_password_chars(&self) -> usize {
        const MIN_UNATTENDED_PASSWORD_CHARS: usize = 6;
        if self.enabled && self.ticket.is_some() {
            self.min_password_chars.max(MIN_UNATTENDED_PASSWORD_CHARS)
        } else {
            MIN_UNATTENDED_PASSWORD_CHARS
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalNetProbeSnapshot {
    pub env: PeerNetEnvSnapshot,
    pub probed: bool,
    pub probe_elapsed_ms: Option<u32>,
    pub reflexive_addr: Option<String>,
    pub checked_at_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConsoleLinkDiagOutcome {
    ActiveSession(LinkDiagReport),
    LocalOnly(LocalNetProbeSnapshot),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OfferedRemoteFilesSummary {
    pub offer_id: u64,
    pub file_count: usize,
    pub primary_file_name: String,
    pub total_bytes: u64,
}

pub(crate) fn recommend_nonprivileged_port(
    preferred: u16,
    mut is_available: impl FnMut(u16) -> bool,
) -> u16 {
    let base = if preferred < 1024 {
        preferred.saturating_add(10_000)
    } else {
        preferred
    };
    for offset in 0..=200u16 {
        let candidate = base.saturating_add(offset);
        if candidate >= 1024 && is_available(candidate) {
            return candidate;
        }
    }
    18080
}
