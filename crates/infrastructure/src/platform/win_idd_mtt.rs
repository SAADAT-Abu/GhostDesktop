//! @author kongweiguang

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::InfraError;

pub const MTT_VDD_PIPE_PATH: &str = r"\\.\pipe\MttVirtualDisplayPipe";

pub const MTT_VDD_DEFAULT_XML_PATH: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";

pub const MTT_VDD_DEFAULT_RESOLUTION: (u32, u32, u16) = (1920, 1080, 60);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HardwareEncodeGpuBinding {
    pub friendly_name: String,
    pub luid_high: i32,
    pub luid_low: u32,
    pub dedicated_vram_bytes: u64,
}

impl HardwareEncodeGpuBinding {
    pub fn format_luid(&self) -> String {
        format!("{:08x}:{:08x}", self.luid_high as u32, self.luid_low)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MttVddOpError {
    Busy(String),
    WouldBlackout(String),
    ElevationRequired(String),
    PipeUnavailable(String),
    PnpFailed(String),
    Timeout(String),
    RollbackPending(String),
    IoFailure(String),
}

impl std::fmt::Display for MttVddOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy(reason)
            | Self::WouldBlackout(reason)
            | Self::ElevationRequired(reason)
            | Self::PipeUnavailable(reason)
            | Self::PnpFailed(reason)
            | Self::Timeout(reason)
            | Self::RollbackPending(reason)
            | Self::IoFailure(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for MttVddOpError {}

impl MttVddOpError {
    pub fn into_infra_error(self) -> InfraError {
        match self {
            Self::Busy(reason) => InfraError::Conflict { reason },
            Self::WouldBlackout(reason) => InfraError::WouldBlackout { reason },
            Self::ElevationRequired(reason) => InfraError::PermissionDenied {
                action: "virtual_display_idd",
                reason,
            },
            Self::PipeUnavailable(reason)
            | Self::PnpFailed(reason)
            | Self::Timeout(reason)
            | Self::RollbackPending(reason)
            | Self::IoFailure(reason) => InfraError::VirtualDisplay { reason },
        }
    }
}

pub fn select_preferred_encode_gpu(
    candidates: &[HardwareEncodeGpuBinding],
) -> Option<HardwareEncodeGpuBinding> {
    const DISCRETE_VRAM_THRESHOLD: u64 = 512 * 1024 * 1024;
    candidates
        .iter()
        .filter(|gpu| {
            let lower = gpu.friendly_name.to_ascii_lowercase();
            !lower.is_empty()
                && !lower.contains("microsoft basic render")
                && !lower.contains("virtual display")
                && !lower.contains("iddsample")
                && !lower.contains("parsec")
                && !lower.contains("gameviewer")
                && !lower.contains("todesk")
                && !lower.contains("oray")
                && !lower.contains("spacedesk")
                && !lower.contains("amyuni")
        })
        .max_by_key(|gpu| {
            let is_discrete = u8::from(gpu.dedicated_vram_bytes >= DISCRETE_VRAM_THRESHOLD);
            let vendor_rank = {
                let lower = gpu.friendly_name.to_ascii_lowercase();
                if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("rtx") {
                    3u8
                } else if lower.contains("radeon") || lower.contains("amd") {
                    2u8
                } else if lower.contains("arc") || lower.contains("intel") {
                    1u8
                } else {
                    0u8
                }
            };
            (is_discrete, gpu.dedicated_vram_bytes, vendor_rank)
        })
        .cloned()
}

#[cfg(windows)]
pub fn probe_primary_hardware_encode_gpu() -> Option<HardwareEncodeGpuBinding> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIAdapter1,
        IDXGIFactory1,
    };

    let mut gpus = Vec::new();
    // SAFETY: Read-only enumeration of DXGI adapters and LUIDs; no D3D device is created and the
    // display is untouched.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut idx = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(idx) {
                Ok(item) => item,
                Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => break,
            };
            if let Ok(desc) = adapter.GetDesc1() {
                let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
                if !is_software {
                    let end = desc
                        .Description
                        .iter()
                        .position(|&ch| ch == 0)
                        .unwrap_or(desc.Description.len());
                    let friendly_name = String::from_utf16_lossy(&desc.Description[..end])
                        .trim()
                        .to_owned();
                    gpus.push(HardwareEncodeGpuBinding {
                        friendly_name,
                        luid_high: desc.AdapterLuid.HighPart,
                        luid_low: desc.AdapterLuid.LowPart,
                        dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
                    });
                }
            }
            idx += 1;
        }
    }
    select_preferred_encode_gpu(&gpus)
}

#[cfg(not(windows))]
pub fn probe_primary_hardware_encode_gpu() -> Option<HardwareEncodeGpuBinding> {
    None
}

pub fn render_mtt_vdd_settings_xml(
    monitor_count: u8,
    gpu: Option<&HardwareEncodeGpuBinding>,
    requested_mode: Option<(u32, u32, u16)>,
) -> String {
    let gpu_name = gpu
        .map(|g| escape_xml_text(&g.friendly_name))
        .unwrap_or_else(|| "default".to_owned());
    let gpu_luid = gpu
        .map(HardwareEncodeGpuBinding::format_luid)
        .unwrap_or_else(|| "00000000:00000000".to_owned());

    let mut base_modes: Vec<(u32, u32, u16)> = vec![
        (1920, 1080, 60),
        (1920, 1080, 120),
        (1920, 1080, 144),
        (2560, 1440, 60),
        (2560, 1440, 90),
        (2560, 1440, 120),
        (2560, 1440, 144),
        (2560, 1600, 60),
        (2560, 1600, 120),
        (3840, 2160, 60),
        (3840, 2160, 120),
        (3840, 2160, 144),
    ];
    if let Some((w, h, hz)) = requested_mode
        && w >= 640
        && h >= 480
    {
        let hz = hz.clamp(30, 240);
        base_modes.retain(|&m| m != (w, h, hz));
        base_modes.insert(0, (w, h, hz));
        if hz != 60 && !base_modes.contains(&(w, h, 60)) {
            base_modes.insert(1, (w, h, 60));
        }
    }

    let mut resolutions_xml = String::new();
    for (w, h, hz) in base_modes {
        resolutions_xml.push_str(&format!(
            "    <resolution>\n      <width>{w}</width>\n      <height>{h}</height>\n      <refresh_rate>{hz}</refresh_rate>\n    </resolution>\n"
        ));
    }

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<vdd_settings>\n\
  <monitors>\n\
    <count>{monitor_count}</count>\n\
  </monitors>\n\
  <gpu>\n\
    <friendlyname>{gpu_name}</friendlyname>\n\
    <luid>{gpu_luid}</luid>\n\
  </gpu>\n\
  <global>\n\
    <g_refresh_rate>60</g_refresh_rate>\n\
    <g_refresh_rate>90</g_refresh_rate>\n\
    <g_refresh_rate>120</g_refresh_rate>\n\
    <g_refresh_rate>144</g_refresh_rate>\n\
  </global>\n\
  <resolutions>\n\
{resolutions_xml}  </resolutions>\n\
  <options>\n\
    <CustomEdid>false</CustomEdid>\n\
    <HardwareCursor>true</HardwareCursor>\n\
    <SDR10bit>true</SDR10bit>\n\
    <HDRPlus>false</HDRPlus>\n\
  </options>\n\
</vdd_settings>\n"
    )
}

pub fn write_mtt_vdd_settings_xml(
    xml_path: &Path,
    monitor_count: u8,
    gpu: Option<&HardwareEncodeGpuBinding>,
    requested_mode: Option<(u32, u32, u16)>,
) -> Result<(), MttVddOpError> {
    let prepared = (|| -> Result<String, InfraError> {
        match crate::platform::win_mtt_settings::read_mtt_vdd_settings_xml(xml_path)? {
            Some(existing) => {
                crate::platform::win_mtt_settings::patch_mtt_vdd_settings_xml_with_mode(
                    &existing,
                    monitor_count,
                    requested_mode,
                )
            }
            None => {
                let rendered = render_mtt_vdd_settings_xml(monitor_count, gpu, requested_mode);
                crate::platform::win_mtt_settings::patch_mtt_vdd_settings_xml_with_mode(
                    &rendered,
                    monitor_count,
                    requested_mode,
                )
            }
        }
    })()
    .map_err(|err| crate::platform::win_mtt_settings::map_mtt_settings_io_error(xml_path, err))?;
    crate::platform::win_mtt_settings::atomic_write_mtt_vdd_settings_xml(xml_path, &prepared)
}

fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}
