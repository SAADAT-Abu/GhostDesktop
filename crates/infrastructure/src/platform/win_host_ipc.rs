//! @author kongweiguang

#[cfg(windows)]
#[path = "win_host_ipc_win.rs"]
mod win_impl;

#[cfg(windows)]
pub use win_impl::{
    create_host_control_pipe_server, verify_host_control_pipe_client,
    verify_host_control_pipe_server,
};

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use ghostdesk_application::ports::transport::RelayPolicy;
use ghostdesk_domain::{AccessMode, AccessPolicy, DeviceOs, EndpointIdentity, SessionId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::InfraError;

pub const HOST_CONTROL_PIPE_NAME: &str = r"\\.\pipe\ghostdesk-host-ctrl-v1";

pub const HOST_CONTROL_PIPE_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;IU)";

pub const MAX_HOST_CONTROL_IPC_FRAME_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostAssistAuthModeDto {
    PinOnly,
    UnattendedOnly,
    Both,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostIncomingControllerDto {
    pub session_id: SessionId,
    pub peer_endpoint: EndpointIdentity,
    pub client_name: String,
    pub client_os: DeviceOs,
    pub access_mode: AccessMode,
    pub same_account: bool,
    pub connected_secs: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostHardwareCodecModeDto {
    Active,
    SoftwareOnlyNoHardware,
    DisabledByUser,
    DisabledByEnvOrCli,
    DisabledByPolicy,
    DriverFaultFallback,
    ProbeUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostHardwareCodecDto {
    pub mode: HostHardwareCodecModeDto,
    pub user_enabled: bool,
    pub hw_encoder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_code_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_recorded_at_unix: Option<u64>,
    #[serde(default)]
    pub freshly_tripped_fault: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_unsupported: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostServiceSnapshot {
    pub endpoint_id: EndpointIdentity,
    #[serde(default)]
    pub direct_addrs: Vec<String>,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub relay_connected: bool,
    #[serde(default)]
    pub observed_public_addrs: usize,
    #[serde(default)]
    pub relay_last_error: Option<String>,
    pub host_name: String,
    pub current_pin: String,
    pub allow_incoming: bool,
    pub allow_file_transfer: bool,
    pub identity_adopted: bool,
    #[serde(default)]
    pub incoming_controllers: Vec<HostIncomingControllerDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_codec: Option<HostHardwareCodecDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assist_auth_mode: Option<HostAssistAuthModeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_same_account: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended_password_configured: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum PatchValue<T> {
    #[default]
    Unchanged,
    Clear,
    Set(T),
}

impl<T> PatchValue<T> {
    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    pub fn is_clear(&self) -> bool {
        matches!(self, Self::Clear)
    }

    pub fn as_set(&self) -> Option<&T> {
        match self {
            Self::Set(value) => Some(value),
            _ => None,
        }
    }

    pub fn into_set(self) -> Option<T> {
        match self {
            Self::Set(value) => Some(value),
            _ => None,
        }
    }

    pub fn from_clearable(option: Option<T>) -> Self {
        match option {
            Some(value) => Self::Set(value),
            None => Self::Clear,
        }
    }
}

impl<T> From<Option<T>> for PatchValue<T> {
    fn from(option: Option<T>) -> Self {
        Self::from_clearable(option)
    }
}

impl<T: Serialize> Serialize for PatchValue<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unchanged | Self::Clear => serializer.serialize_none(),
            Self::Set(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for PatchValue<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let option = Option::<T>::deserialize(deserializer)?;
        Ok(match option {
            None => Self::Clear,
            Some(value) => Self::Set(value),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostServiceConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_policy: Option<RelayPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_policy: Option<AccessPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_lan_discovery: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assist_auth_mode: Option<HostAssistAuthModeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_file_transfer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_same_account: Option<bool>,
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub unattended_secret_b64: PatchValue<String>,
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub account_session_json: PatchValue<String>,
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub preferred_virtual_display: PatchValue<String>,
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub preferred_virtual_audio: PatchValue<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_codec_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_virtual_displays_on_disconnect: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<u64>,
}

impl HostServiceConfigPatch {
    pub fn is_complete_config_snapshot(&self) -> bool {
        self.device_name.is_some()
            && self.relay_policy.is_some()
            && self.access_policy.is_some()
            && self.enable_lan_discovery.is_some()
            && self.assist_auth_mode.is_some()
            && self.allow_file_transfer.is_some()
            && self.allow_same_account.is_some()
            && !self.preferred_virtual_display.is_unchanged()
            && !self.preferred_virtual_audio.is_unchanged()
            && self.hardware_codec_enabled.is_some()
            && self.keep_virtual_displays_on_disconnect.is_some()
    }

    pub fn into_legacy_clear_compatible(mut self) -> Self {
        if self.unattended_secret_b64.is_clear() {
            self.unattended_secret_b64 = PatchValue::Set(String::new());
        }
        if self.account_session_json.is_clear() {
            self.account_session_json = PatchValue::Set(String::new());
        }
        if self.preferred_virtual_display.is_clear() {
            self.preferred_virtual_display = PatchValue::Set(String::new());
        }
        if self.preferred_virtual_audio.is_clear() {
            self.preferred_virtual_audio = PatchValue::Set(String::new());
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostServiceAdoptPayload {
    pub node_seed_b64: String,
    #[serde(default)]
    pub config: HostServiceConfigPatch,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HostServiceRequest {
    GetSnapshot,
    AdoptAndSync(HostServiceAdoptPayload),
    UpdateConfig(HostServiceConfigPatch),
    RotatePin,
    KickSession { session_id: SessionId },
    KickAllSessions,
    RefreshDriversAndBroadcast,
    ReprobeHardwareCodecs,
    AwaitHardwareCodecProbe,
    ClearCloudSession,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HostServiceResponse {
    Snapshot(Box<HostServiceSnapshot>),
    PinRotated { pin: String },
    AdoptedRestarting,
    Ok,
    Error { message: String },
}

pub fn encode_host_secret_b64(bytes: &[u8]) -> String {
    STANDARD_NO_PAD.encode(bytes)
}

pub fn decode_host_secret_b64(encoded: &str) -> Result<Vec<u8>, InfraError> {
    STANDARD_NO_PAD
        .decode(encoded.trim())
        .map_err(|err| InfraError::InvalidInput {
            field: "secret_b64",
            reason: format!("Failed to decode the control plane Base64 payload: {err}"),
        })
}

pub fn endpoint_id_from_ed25519_seed(seed: &[u8; 32]) -> Result<EndpointIdentity, InfraError> {
    let verifying = ed25519_dalek::SigningKey::from_bytes(seed).verifying_key();
    let mut hex = String::with_capacity(64);
    for byte in verifying.to_bytes() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    EndpointIdentity::parse(hex).map_err(|err| InfraError::InvalidInput {
        field: "ed25519_seed",
        reason: format!("Failed to derive the node EndpointIdentity: {err}"),
    })
}

pub fn encode_host_ipc_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, InfraError> {
    let payload = serde_json::to_vec(msg).map_err(|err| InfraError::InvalidInput {
        field: "ipc_frame",
        reason: format!("Failed to serialize the control plane message: {err}"),
    })?;
    if payload.is_empty() || payload.len() > MAX_HOST_CONTROL_IPC_FRAME_BYTES {
        return Err(InfraError::InvalidInput {
            field: "ipc_frame",
            reason: format!(
                "The control plane frame length is out of the safe range: {} bytes (limit {} bytes)",
                payload.len(),
                MAX_HOST_CONTROL_IPC_FRAME_BYTES
            ),
        });
    }
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    framed.extend_from_slice(&payload);
    Ok(framed)
}

pub fn decode_host_ipc_frame<T: DeserializeOwned>(framed: &[u8]) -> Result<T, InfraError> {
    if framed.len() < 4 {
        return Err(InfraError::InvalidInput {
            field: "ipc_frame",
            reason: "The control plane frame is shorter than the 4-byte frame header".to_owned(),
        });
    }
    let len = u32::from_le_bytes([framed[0], framed[1], framed[2], framed[3]]) as usize;
    if len == 0 || len > MAX_HOST_CONTROL_IPC_FRAME_BYTES {
        return Err(InfraError::InvalidInput {
            field: "ipc_frame",
            reason: format!("Invalid control plane frame length: {len}"),
        });
    }
    if framed.len() != 4 + len {
        return Err(InfraError::InvalidInput {
            field: "ipc_frame",
            reason: format!(
                "Control plane frame payload length mismatch: declared {len} bytes, actual {} bytes",
                framed.len().saturating_sub(4)
            ),
        });
    }
    serde_json::from_slice(&framed[4..]).map_err(|err| InfraError::InvalidInput {
        field: "ipc_frame",
        reason: format!("Failed to deserialize the control plane message: {err}"),
    })
}

pub async fn write_host_ipc_frame<W, T>(writer: &mut W, msg: &T) -> Result<(), InfraError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let framed = encode_host_ipc_frame(msg)?;
    writer
        .write_all(&framed)
        .await
        .map_err(|err| InfraError::storage_io("Writing the control plane named pipe frame", err))?;
    writer
        .flush()
        .await
        .map_err(|err| InfraError::storage_io("Flushing the control plane named pipe buffer", err))
}

pub async fn read_host_ipc_frame<R, T>(reader: &mut R) -> Result<Option<T>, InfraError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let len = match reader.read_u32_le().await {
        Ok(n) => n as usize,
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => {
            return Err(InfraError::storage_io(
                "Reading the control plane named pipe frame length",
                err,
            ));
        }
    };
    if len == 0 || len > MAX_HOST_CONTROL_IPC_FRAME_BYTES {
        return Err(InfraError::InvalidInput {
            field: "ipc_frame",
            reason: format!("Invalid control plane frame length: {len}"),
        });
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await.map_err(|err| {
        InfraError::storage_io("Reading the control plane named pipe payload", err)
    })?;
    serde_json::from_slice(&buf)
        .map(Some)
        .map_err(|err| InfraError::InvalidInput {
            field: "ipc_frame",
            reason: format!("Failed to deserialize the control plane message: {err}"),
        })
}

pub async fn send_host_control_request(
    pipe_name: &str,
    request: &HostServiceRequest,
    timeout: Duration,
) -> Result<HostServiceResponse, InfraError> {
    #[cfg(windows)]
    {
        win_impl::send_host_control_request_win(pipe_name, request, timeout).await
    }
    #[cfg(not(windows))]
    {
        let _ = (pipe_name, request, timeout);
        Err(InfraError::Unsupported {
            feature: "send_host_control_request",
            reason: "This platform does not support the Windows background system service control plane named pipe".to_owned(),
        })
    }
}
