//! @author kongweiguang

use std::{
    future::Future,
    pin::Pin,
    process::Command,
    sync::{Arc, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use ghostdesk_application::{
    AppError, BulkChannelKind, ControlMessage, DisplayDescriptor,
    ports::{
        media::DisplayInfo,
        transport::{
            BulkStream, IncomingVideoFrame, PeerConnectionStats, PeerPathIdentity, PeerTransport,
        },
    },
};
use ghostdesk_domain::{DeviceOs, EndpointIdentity};
use ghostdesk_protocol::{DatagramPacket, VideoFrameHeader};
use ghostdesk_transport::IrohPeerTransport;

type BoxedPeerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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

    fn send_control<'life0, 'life1, 'async_trait>(
        &'life0 self,
        message: &'life1 ControlMessage,
    ) -> BoxedPeerFuture<'async_trait, Result<(), AppError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.send_control(message).await })
    }

    fn recv_control<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxedPeerFuture<'async_trait, Result<Option<ControlMessage>, AppError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.recv_control().await })
    }

    fn send_datagram<'life0, 'life1, 'async_trait>(
        &'life0 self,
        packet: &'life1 DatagramPacket,
    ) -> BoxedPeerFuture<'async_trait, Result<(), AppError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.send_datagram(packet).await })
    }

    fn recv_datagram<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxedPeerFuture<'async_trait, Result<Option<DatagramPacket>, AppError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.recv_datagram().await })
    }

    fn send_video_frame<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        header: &'life1 VideoFrameHeader,
        payload: &'life2 [u8],
    ) -> BoxedPeerFuture<'async_trait, Result<(), AppError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.send_video_frame(header, payload).await })
    }

    fn recv_video_frame<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxedPeerFuture<'async_trait, Result<Option<IncomingVideoFrame>, AppError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.recv_video_frame().await })
    }

    fn open_bulk_stream<'life0, 'async_trait>(
        &'life0 self,
        kind: BulkChannelKind,
    ) -> BoxedPeerFuture<'async_trait, Result<Box<dyn BulkStream>, AppError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.open_bulk_stream(kind).await })
    }

    fn accept_bulk_stream<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxedPeerFuture<
        'async_trait,
        Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.accept_bulk_stream().await })
    }

    fn close<'life0, 'life1, 'async_trait>(
        &'life0 self,
        reason: &'life1 str,
        deadline: Instant,
    ) -> BoxedPeerFuture<'async_trait, Result<(), AppError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.inner.close(reason, deadline).await })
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
    static ANCHOR: OnceLock<(Instant, u64)> = OnceLock::new();
    let &(base_instant, base_unix_us) = ANCHOR.get_or_init(|| {
        let now_inst = Instant::now();
        let unix_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|dur| dur.as_micros().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(1_700_000_000_000_000);
        (now_inst, unix_us)
    });
    let elapsed_us = base_instant.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    base_unix_us.saturating_add(elapsed_us)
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

pub fn resolve_effective_device_name(configured: &str) -> String {
    let trimmed = configured.trim();
    if !ghostdesk_application::is_placeholder_device_name(trimmed) {
        return trimmed.chars().take(64).collect();
    }
    detect_os_hostname().unwrap_or_else(|| "GhostDesk-Host".to_owned())
}

pub fn format_media_start_failure(err: &AppError) -> String {
    ghostdesk_application::format_host_media_start_failure(err)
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
