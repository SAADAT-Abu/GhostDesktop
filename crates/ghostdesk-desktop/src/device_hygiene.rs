//! @author kongweiguang

use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
};

use ghostdesk_application::is_placeholder_device_name;
use ghostdesk_domain::{Device, DeviceOs, DeviceStatus, EndpointIdentity};

pub fn parse_host_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    trimmed.parse::<IpAddr>().ok()
}

pub fn is_physical_host_unicast_ip(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_broadcast() || v4.is_link_local() || v4.is_documentation() {
                return false;
            }
            let [a, b, _c, d] = v4.octets();
            if a == 198 && (b == 18 || b == 19) {
                return false;
            }
            if matches!(d, 0 | 1 | 255) {
                return false;
            }
            true
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            let is_doc = segs[0] == 0x2001 && segs[1] == 0x0db8;
            let is_ula_gateway =
                (segs[0] & 0xfe00) == 0xfc00 && segs[1..7].iter().all(|&s| s == 0) && segs[7] == 1;
            !is_link_local && !is_doc && !is_ula_gateway
        }
    }
}

pub fn is_global_unicast_ip(ip: IpAddr) -> bool {
    if !is_physical_host_unicast_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_private() {
                return false;
            }
            let [a, b, c, _] = v4.octets();
            let is_cgnat = a == 100 && (64..=127).contains(&b);
            let is_ietf_protocol = a == 192 && b == 0 && c == 0;
            let is_reserved = a >= 240;
            !is_cgnat && !is_ietf_protocol && !is_reserved
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let is_ula = (segs[0] & 0xfe00) == 0xfc00;
            !is_ula
        }
    }
}

pub fn extract_local_physical_unicast_ips(direct_addrs: &[String]) -> HashSet<IpAddr> {
    direct_addrs
        .iter()
        .filter_map(|raw| parse_host_ip(raw))
        .filter(|ip| is_physical_host_unicast_ip(*ip))
        .collect()
}

pub fn is_ghost_local_device(
    dev: &Device,
    local_id: &EndpointIdentity,
    local_os: DeviceOs,
    local_device_name: &str,
    local_unicast_ips: &HashSet<IpAddr>,
) -> bool {
    if dev.endpoint_id == *local_id || dev.os != local_os || local_unicast_ips.is_empty() {
        return false;
    }
    if dev.status == DeviceStatus::Online {
        return false;
    }
    if dev.favorite || dev.notes.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        return false;
    }
    let dev_name = dev.name.trim();
    let local_trimmed = local_device_name.trim();
    let is_raw_default_name = dev_name.eq_ignore_ascii_case("GhostDesk-Host")
        || dev_name.eq_ignore_ascii_case("GhostDesk");
    let exact_real_local_name = !local_trimmed.is_empty()
        && !is_placeholder_device_name(local_trimmed)
        && (dev_name.eq_ignore_ascii_case(local_trimmed)
            || dev_name.to_lowercase() == local_trimmed.to_lowercase());
    if !is_raw_default_name && !exact_real_local_name {
        return false;
    }

    let matched_ips: HashSet<IpAddr> = dev
        .lan_addresses
        .iter()
        .filter_map(|raw| parse_host_ip(raw))
        .filter(|ip| local_unicast_ips.contains(ip))
        .collect();
    if matched_ips.is_empty() {
        return false;
    }
    matched_ips.iter().any(|ip| is_global_unicast_ip(*ip))
        || matched_ips.len() >= 2
        || exact_real_local_name
}
