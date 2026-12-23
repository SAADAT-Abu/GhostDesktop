//! @author kongweiguang

use std::{net::SocketAddr, process::Command, sync::Arc, time::Instant};

pub use crate::device_hygiene::extract_local_physical_unicast_ips;
use ghostdesk_application::{
    AppError, BulkChannelKind, ControlMessage, DisplayDescriptor,
    ports::{
        media::DisplayInfo,
        transport::{
            BulkStream, IncomingVideoFrame, PeerAddress, PeerConnectionStats, PeerPathIdentity,
            PeerTransport, TransportEndpoint,
        },
    },
};
use ghostdesk_domain::{DeviceOs, EndpointIdentity};
use ghostdesk_protocol::{DatagramPacket, VideoFrameHeader};
use ghostdesk_transport::{EndpointConfig, IrohPeerTransport, IrohTransportEndpoint};

#[derive(Clone)]
pub struct SharedPeerTransport {
    inner: Arc<IrohPeerTransport>,
}

impl SharedPeerTransport {
    pub fn new(inner: Arc<IrohPeerTransport>) -> Self {
        Self { inner }
    }

    pub fn inner(&self) -> &Arc<IrohPeerTransport> {
        &self.inner
    }
}

#[async_trait::async_trait]
impl PeerTransport for SharedPeerTransport {
    fn connection_purpose(&self) -> ghostdesk_application::ports::transport::ConnectionPurpose {
        self.inner.connection_purpose()
    }

    fn set_p2p_force_relay(&self, enabled: bool) {
        self.inner.set_p2p_force_relay(enabled);
    }
    fn configure_p2p_upgrade(&self, bits: u64) {
        self.inner.configure_p2p_upgrade(bits);
    }
    fn handle_p2p_upgrade_signal(&self, msg: ghostdesk_protocol::P2pUpgradeMessage) {
        self.inner.handle_p2p_upgrade_signal(msg);
    }
    fn p2p_upgrade_phase(&self) -> ghostdesk_application::P2pUpgradePhase {
        self.inner.p2p_upgrade_phase()
    }

    fn trigger_p2p_upgrade(&self) -> bool {
        self.inner.trigger_p2p_upgrade()
    }

    fn remote_endpoint_id(&self) -> EndpointIdentity {
        self.inner.remote_endpoint_id()
    }

    fn stats(&self) -> PeerConnectionStats {
        self.inner.stats()
    }

    fn active_path_identity(&self) -> PeerPathIdentity {
        self.inner.active_path_identity()
    }

    async fn send_control(&self, message: &ControlMessage) -> Result<(), AppError> {
        self.inner.send_control(message).await
    }

    async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
        self.inner.recv_control().await
    }

    async fn send_datagram(&self, packet: &DatagramPacket) -> Result<(), AppError> {
        self.inner.send_datagram(packet).await
    }

    async fn recv_datagram(&self) -> Result<Option<DatagramPacket>, AppError> {
        self.inner.recv_datagram().await
    }

    async fn send_video_frame(
        &self,
        header: &VideoFrameHeader,
        payload: &[u8],
    ) -> Result<(), AppError> {
        self.inner.send_video_frame(header, payload).await
    }

    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        self.inner.recv_video_frame().await
    }

    async fn open_bulk_stream(
        &self,
        kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        self.inner.open_bulk_stream(kind).await
    }

    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        self.inner.accept_bulk_stream().await
    }

    async fn close(&self, reason: &str, deadline: Instant) -> Result<(), AppError> {
        self.inner.close(reason, deadline).await
    }
}

pub fn current_device_os() -> DeviceOs {
    #[cfg(target_os = "windows")]
    {
        DeviceOs::Windows
    }
    #[cfg(target_os = "macos")]
    {
        DeviceOs::MacOs
    }
    #[cfg(target_os = "linux")]
    {
        DeviceOs::Linux
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        DeviceOs::Unknown
    }
}

pub fn generate_pin_entropy() -> Result<[u8; 8], AppError> {
    let mut entropy = [0u8; 8];
    getrandom::fill(&mut entropy).map_err(|err| {
        AppError::Internal(format!(
            "Failed to read the system random entropy source: {err}"
        ))
    })?;
    Ok(entropy)
}

pub fn display_infos_to_descriptors(infos: &[DisplayInfo]) -> Vec<DisplayDescriptor> {
    if infos.is_empty() {
        return vec![DisplayInfo::default().to_descriptor()];
    }
    infos.iter().map(DisplayInfo::to_descriptor).collect()
}

pub fn now_unix_us() -> u64 {
    crate::viewer_clock_sync::monotonic_unix_us()
}

pub fn is_access_denied_or_uac_reason(reason: &str) -> bool {
    ghostdesk_application::is_windows_access_denied_reason(reason)
}

pub fn format_media_start_failure(err: &AppError) -> String {
    ghostdesk_application::format_host_media_start_failure(err)
}

pub fn detect_os_hostname() -> Option<String> {
    for key in ["COMPUTERNAME", "HOSTNAME", "HOST"] {
        if let Ok(val) = std::env::var(key)
            && let Some(clean) = sanitize_hostname(&val)
        {
            return Some(clean);
        }
    }
    #[cfg(unix)]
    if let Ok(raw) = std::fs::read_to_string("/etc/hostname")
        && let Some(clean) = sanitize_hostname(&raw)
    {
        return Some(clean);
    }
    if let Ok(output) = Command::new("hostname").output()
        && output.status.success()
        && let Some(clean) = sanitize_hostname(&String::from_utf8_lossy(&output.stdout))
    {
        return Some(clean);
    }
    None
}

use tracing::warn;

pub fn resolve_effective_device_name(configured: &str) -> String {
    let trimmed = configured.trim();
    if !ghostdesk_application::is_placeholder_device_name(trimmed) {
        return trimmed.chars().take(64).collect();
    }
    detect_os_hostname().unwrap_or_else(|| "GhostDesk-Host".to_owned())
}

fn sanitize_hostname(raw: &str) -> Option<String> {
    let first_line = raw.lines().next().unwrap_or(raw).trim();
    let stripped = first_line
        .strip_suffix(".local")
        .unwrap_or(first_line)
        .trim();
    if stripped.is_empty() {
        return None;
    }
    Some(stripped.chars().take(64).collect())
}

pub fn enrich_peer_address_with_hints(
    address: &mut PeerAddress,
    cloud_hint: Option<&PeerAddress>,
    mdns_lan_addrs: &[String],
) {
    let mut lan_bucket: Vec<String> = Vec::new();
    let mut wan_bucket: Vec<String> = Vec::new();
    let push_unique = |bucket: &mut Vec<String>, other: &[String], raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && !bucket.iter().any(|existing| existing == trimmed)
            && !other.iter().any(|existing| existing == trimmed)
        {
            bucket.push(trimmed.to_owned());
        }
    };

    for addr in mdns_lan_addrs {
        push_unique(&mut lan_bucket, &wan_bucket, addr);
    }
    let secondary_iter = address
        .direct_addrs
        .iter()
        .chain(cloud_hint.into_iter().flat_map(|h| h.direct_addrs.iter()));
    for addr in secondary_iter {
        let is_lan = ghostdesk_transport::has_lan_direct_addr(std::slice::from_ref(addr));
        if is_lan {
            push_unique(&mut lan_bucket, &wan_bucket, addr);
        } else {
            push_unique(&mut wan_bucket, &lan_bucket, addr);
        }
    }
    if let Some(hint) = cloud_hint {
        let missing_relay = address
            .relay_url
            .as_deref()
            .is_none_or(|raw| raw.trim().is_empty());
        if missing_relay {
            address.relay_url = hint.relay_url.clone();
        }
    }
    lan_bucket.extend(wan_bucket);
    address.direct_addrs = lan_bucket;
}

pub fn build_self_loopback_target(
    mut target: PeerAddress,
    local_addr: Option<PeerAddress>,
) -> PeerAddress {
    let mut ipv4_loopbacks = Vec::new();
    let mut ipv6_loopbacks = Vec::new();
    let mut originals = Vec::new();

    for raw in local_addr
        .iter()
        .flat_map(|addr| addr.direct_addrs.iter())
        .chain(target.direct_addrs.iter())
    {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(sock) = trimmed.parse::<SocketAddr>() {
            let port = sock.port();
            if port > 0 {
                match sock {
                    SocketAddr::V4(_) => {
                        let lo = format!("127.0.0.1:{port}");
                        if !ipv4_loopbacks.contains(&lo) {
                            ipv4_loopbacks.push(lo);
                        }
                    }
                    SocketAddr::V6(_) => {
                        let lo6 = format!("[::1]:{port}");
                        if !ipv6_loopbacks.contains(&lo6) {
                            ipv6_loopbacks.push(lo6);
                        }
                    }
                }
            }
        }
        let owned = trimmed.to_owned();
        if !originals.contains(&owned) {
            originals.push(owned);
        }
    }

    let mut merged = ipv4_loopbacks;
    for addr in ipv6_loopbacks.into_iter().chain(originals) {
        if !merged.contains(&addr) {
            merged.push(addr);
        }
    }
    target.direct_addrs = merged;
    target.relay_url = None;
    target
}

pub struct SelfLoopbackPeerTransport {
    inner: SharedPeerTransport,
    client_endpoint: Arc<IrohTransportEndpoint>,
}

impl SelfLoopbackPeerTransport {
    pub async fn connect_to_local(
        server_endpoint: &IrohTransportEndpoint,
        target: PeerAddress,
        deadline: Instant,
    ) -> Result<(Self, Arc<IrohPeerTransport>), AppError> {
        let local_addr = server_endpoint.local_peer_address().ok();
        let loopback_target = build_self_loopback_target(target, local_addr);

        let mut client_cfg = EndpointConfig::loopback();
        client_cfg.accept_incoming = false;
        client_cfg.bind_loopback_only = false;
        let client_endpoint = Arc::new(IrohTransportEndpoint::bind(client_cfg).await?);

        let peer = match client_endpoint
            .connect_peer(loopback_target, deadline)
            .await
        {
            Ok(peer) => Arc::new(peer),
            Err(err) => {
                warn!(error = %err, "Failed to connect the local loopback session");
                let _ = client_endpoint.shutdown(deadline).await;
                return Err(AppError::Transport(
                    "Failed to connect the local loopback session. Please make sure the local remote control service is listening and retry".to_owned(),
                ));
            }
        };
        let transport = Self {
            inner: SharedPeerTransport::new(Arc::clone(&peer)),
            client_endpoint,
        };
        Ok((transport, peer))
    }
}

#[async_trait::async_trait]
impl PeerTransport for SelfLoopbackPeerTransport {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        self.inner.remote_endpoint_id()
    }

    fn stats(&self) -> PeerConnectionStats {
        self.inner.stats()
    }

    fn active_path_identity(&self) -> PeerPathIdentity {
        self.inner.active_path_identity()
    }

    async fn send_control(&self, message: &ControlMessage) -> Result<(), AppError> {
        self.inner.send_control(message).await
    }

    async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
        self.inner.recv_control().await
    }

    async fn send_datagram(&self, packet: &DatagramPacket) -> Result<(), AppError> {
        self.inner.send_datagram(packet).await
    }

    async fn recv_datagram(&self) -> Result<Option<DatagramPacket>, AppError> {
        self.inner.recv_datagram().await
    }

    async fn send_video_frame(
        &self,
        header: &VideoFrameHeader,
        payload: &[u8],
    ) -> Result<(), AppError> {
        self.inner.send_video_frame(header, payload).await
    }

    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        self.inner.recv_video_frame().await
    }

    async fn open_bulk_stream(
        &self,
        kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        self.inner.open_bulk_stream(kind).await
    }

    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        self.inner.accept_bulk_stream().await
    }

    async fn close(&self, reason: &str, deadline: Instant) -> Result<(), AppError> {
        let res = self.inner.close(reason, deadline).await;
        let _ = self.client_endpoint.shutdown(deadline).await;
        res
    }
}
