//! @author kongweiguang

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use ghostdesk_application::{AppError, ports::system::WakeOnLanPort};
use ghostdesk_domain::{MacAddress, WakeOnLanConfig};
use tokio::net::UdpSocket;

use crate::error::InfraError;

pub const MAGIC_PACKET_LEN: usize = 102;

pub fn build_magic_packet(mac: MacAddress) -> [u8; MAGIC_PACKET_LEN] {
    mac.magic_packet()
}

#[derive(Clone, Debug, Default)]
pub struct UdpWakeOnLanPort;

impl UdpWakeOnLanPort {
    pub fn new() -> Self {
        Self
    }

    pub fn resolve_target_addr(config: &WakeOnLanConfig) -> Result<SocketAddr, InfraError> {
        config
            .validate()
            .map_err(|err| InfraError::invalid_input("wol_config", err.to_string()))?;
        let host = config.broadcast_addr.trim();
        let ip: IpAddr = host.parse().map_err(|_| {
            InfraError::invalid_input(
                "broadcast_addr",
                format!("The broadcast address must be a valid IPv4 or IPv6 address: {host}"),
            )
        })?;
        if ip.is_unspecified() {
            return Err(InfraError::invalid_input(
                "broadcast_addr",
                "The broadcast address cannot be the unspecified address (0.0.0.0 / ::)",
            ));
        }
        Ok(SocketAddr::new(ip, config.port))
    }
}

#[async_trait::async_trait]
impl WakeOnLanPort for UdpWakeOnLanPort {
    async fn send_magic_packet(&self, config: &WakeOnLanConfig) -> Result<(), AppError> {
        let target = Self::resolve_target_addr(config)?;
        let packet = build_magic_packet(config.mac_address);

        let bind_addr = match target.ip() {
            IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        };
        let socket = UdpSocket::bind(bind_addr).await.map_err(|err| {
            AppError::from(InfraError::WakeOnLan {
                reason: format!("Failed to bind the local UDP socket: {err}"),
            })
        })?;

        if target.is_ipv4() {
            socket.set_broadcast(true).map_err(|err| {
                AppError::from(InfraError::WakeOnLan {
                    reason: format!("Failed to enable the UDP broadcast option: {err}"),
                })
            })?;
        }

        let sent = socket.send_to(&packet, target).await.map_err(|err| {
            AppError::from(InfraError::WakeOnLan {
                reason: format!("Failed to send the WoL magic packet to {target}: {err}"),
            })
        })?;
        if sent != MAGIC_PACKET_LEN {
            return Err(AppError::from(InfraError::WakeOnLan {
                reason: format!(
                    "The WoL magic packet was truncated: expected {MAGIC_PACKET_LEN} bytes, actually sent {sent} bytes"
                ),
            }));
        }

        tracing::debug!(
            target = %target,
            mac = %config.mac_address,
            bytes = sent,
            "Sent the Wake-on-LAN magic packet"
        );
        Ok(())
    }
}
