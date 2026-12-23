//! @author kongweiguang

use ghostdesk_domain::{
    ChromaSubsampling, ColorDepth, Device, DeviceDiscoverySource, DeviceOs, DeviceStatus,
    VideoCodecKind,
};

pub fn device_path_badge(device: &Device) -> String {
    if device.status != DeviceStatus::Online {
        return match device.last_seen_at {
            Some(ts) => format!("Last online {}", ts.format("%m-%d %H:%M")),
            None => "Currently offline".to_owned(),
        };
    }
    if device.discovery_source == DeviceDiscoverySource::LanMdns || !device.lan_addresses.is_empty()
    {
        "Iroh Direct · LAN".to_owned()
    } else {
        "Iroh P2P · direct first".to_owned()
    }
}

pub fn device_codec_badge(device: &Device) -> String {
    if device.status != DeviceStatus::Online {
        return if device.wol.is_some() {
            "Supports WoL wake-up".to_owned()
        } else {
            "WoL not configured".to_owned()
        };
    }
    let codec = match device.default_profile.preferred_codec {
        VideoCodecKind::Hevc => "HEVC",
        VideoCodecKind::Av1 => "AV1",
        VideoCodecKind::H264 => "H.264",
    };
    let depth = match device.default_profile.color_depth {
        ColorDepth::Bit10 => "10-bit",
        ColorDepth::Bit8 => "8-bit",
    };
    format!("{codec} {depth} · {}Hz", device.default_profile.target_fps)
}

pub fn device_spec_summary(device: &Device) -> String {
    if device.status != DeviceStatus::Online {
        return if let Some(wol) = &device.wol {
            format!("Device offline · WoL MAC {}", wol.mac_address)
        } else {
            "Device offline · Turn on the target host or configure Wake on LAN".to_owned()
        };
    }
    let os_label = match device.os {
        DeviceOs::Windows => "Windows",
        DeviceOs::MacOs => "macOS",
        DeviceOs::Linux => "Linux",
        DeviceOs::Unknown => "Remote Host",
    };
    let chroma = match device.default_profile.chroma {
        ChromaSubsampling::Yuv444 => "4:4:4",
        ChromaSubsampling::Yuv420 => "4:2:0",
    };
    format!(
        "{os_label} · {}Hz · {chroma} · {} Mbps",
        device.default_profile.target_fps,
        device.default_profile.max_bitrate_kbps / 1000
    )
}
