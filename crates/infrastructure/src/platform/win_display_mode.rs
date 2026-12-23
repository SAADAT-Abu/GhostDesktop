//! @author kongweiguang

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use ghostdesk_application::ports::system::DisplayModeDescriptor;
use serde::{Deserialize, Serialize};

pub use crate::platform::{
    virtual_display_state::{DeviceSettingEntry, DisplayRestoreSnapshot, DisplayRestoreTracker},
    win_display_dpi_state::{
        PHYSICAL_DPI_STATE_FILENAME, PHYSICAL_DPI_STATE_SCHEMA_VERSION, PersistedPhysicalDpiEntry,
        PersistedPhysicalDpiState, PhysicalDpiRecoveryStore, PhysicalDpiRestoreReport,
        physical_display_dpi_state_path, resolve_default_physical_dpi_state_path,
    },
};
use crate::{
    error::InfraError,
    platform::virtual_display::DisplayModeCandidate,
    storage::atomic::{atomic_write_file, ensure_regular_or_missing},
};

const MIN_EXPOSED_DISPLAY_WIDTH: u32 = 800;
const MIN_EXPOSED_DISPLAY_HEIGHT: u32 = 600;

pub const PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE: &str = "physical_display_mode_mismatch";

pub const DISPLAY_DPI_MEMORY_FILENAME: &str = "display_dpi_memory.json";

pub const WINDOWS_DPI_SCALE_TABLE: [u16; 12] =
    [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

pub const COMMON_WINDOWS_DPI_SCALES: [u16; 5] = [100, 125, 150, 175, 200];

pub fn requires_virtual_display_fallback(err: &InfraError) -> bool {
    matches!(
        err,
        InfraError::Unsupported { feature, .. } if *feature == PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE
    )
}

pub const fn recommended_dpi_for_resolution(width: u32, height: u32) -> u16 {
    let (long_edge, short_edge) = if width >= height {
        (width, height)
    } else {
        (height, width)
    };
    if long_edge >= 5120 && short_edge >= 2880 {
        200
    } else if long_edge >= 3840 && short_edge >= 2160 {
        150
    } else if long_edge >= 2880 && short_edge >= 1800 {
        125
    } else {
        100
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResolutionDpiMemory {
    pub schema_version: u32,
    pub per_resolution_scale: BTreeMap<String, u16>,
}

impl ResolutionDpiMemory {
    pub fn new() -> Self {
        Self {
            schema_version: 1,
            per_resolution_scale: BTreeMap::new(),
        }
    }

    pub fn load_from_path(path: &Path) -> Result<Self, InfraError> {
        ensure_regular_or_missing(path)?;
        let raw = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::new()),
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Reading the resolution DPI memory table",
                    err,
                ));
            }
        };
        serde_json::from_str(&raw).map_err(|err| InfraError::CorruptConfiguration {
            path: path.display().to_string(),
            reason: format!("Failed to parse the resolution DPI memory table: {err}"),
        })
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), InfraError> {
        let mut normalized = self.clone();
        normalized.schema_version = 1;
        let bytes =
            serde_json::to_vec_pretty(&normalized).map_err(|err| InfraError::SystemControl {
                action: "save_dpi_memory",
                reason: format!("Failed to serialize the resolution DPI memory table: {err}"),
            })?;
        atomic_write_file(path, &bytes)
    }

    pub fn remember(
        &mut self,
        width: u32,
        height: u32,
        scale_percent: u16,
    ) -> Result<(), InfraError> {
        if width == 0 || height == 0 {
            return Err(InfraError::invalid_input(
                "resolution",
                "Resolution width and height cannot be 0",
            ));
        }
        if !WINDOWS_DPI_SCALE_TABLE.contains(&scale_percent) {
            return Err(InfraError::invalid_input(
                "scale_percent",
                format!("Unsupported system DPI scaling {scale_percent}%"),
            ));
        }
        self.per_resolution_scale
            .insert(Self::key(width, height), scale_percent);
        Ok(())
    }

    pub fn resolve_scale_for(&self, width: u32, height: u32) -> u16 {
        self.per_resolution_scale
            .get(&Self::key(width, height))
            .copied()
            .filter(|pct| WINDOWS_DPI_SCALE_TABLE.contains(pct))
            .unwrap_or_else(|| recommended_dpi_for_resolution(width, height))
    }

    fn key(width: u32, height: u32) -> String {
        format!("{width}x{height}")
    }
}

pub fn filter_and_sort_display_modes(
    candidates: &[DisplayModeCandidate],
) -> Vec<DisplayModeDescriptor> {
    let mut seen = BTreeSet::new();
    let mut modes = Vec::new();
    for item in candidates {
        let (long_edge, short_edge) = (item.width.max(item.height), item.width.min(item.height));
        if long_edge < MIN_EXPOSED_DISPLAY_WIDTH || short_edge < MIN_EXPOSED_DISPLAY_HEIGHT {
            continue;
        }
        let key = (item.width, item.height, item.refresh_hz);
        if seen.insert(key) {
            modes.push(DisplayModeDescriptor {
                width: item.width,
                height: item.height,
                refresh_hz: item.refresh_hz,
            });
        }
    }
    modes.sort_by(|a, b| {
        b.width
            .cmp(&a.width)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.refresh_hz.cmp(&a.refresh_hz))
    });
    modes
}

pub fn select_closest_physical_mode(
    candidates: &[DisplayModeCandidate],
    target_width: u32,
    target_height: u32,
    target_hz: u16,
) -> Option<DisplayModeCandidate> {
    if candidates.is_empty() || target_width == 0 || target_height == 0 {
        return None;
    }

    if target_hz > 0 {
        return candidates
            .iter()
            .copied()
            .filter(|m| m.width == target_width && m.height == target_height)
            .min_by_key(|m| {
                (
                    u8::from(m.bits_per_pel < 32),
                    m.refresh_hz.abs_diff(target_hz),
                )
            });
    }

    let unique_resolutions: BTreeSet<(u32, u32)> = candidates
        .iter()
        .filter(|m| m.width >= MIN_EXPOSED_DISPLAY_WIDTH && m.height >= MIN_EXPOSED_DISPLAY_HEIGHT)
        .map(|m| (m.width, m.height))
        .collect();
    let is_single_mode_panel = unique_resolutions.len() <= 1;

    candidates
        .iter()
        .copied()
        .filter(|mode| {
            if mode.width == target_width && mode.height == target_height {
                return true;
            }
            if is_single_mode_panel {
                return false;
            }
            let lhs = u128::from(mode.width).saturating_mul(u128::from(target_height));
            let rhs = u128::from(target_width).saturating_mul(u128::from(mode.height));
            let denom = lhs.saturating_add(rhs).max(1);
            let aspect_diff_bps = lhs.abs_diff(rhs).saturating_mul(10_000) / denom;
            let max_w_delta = (target_width / 12).max(1);
            let max_h_delta = (target_height / 12).max(1);
            aspect_diff_bps <= 150
                && mode.width.abs_diff(target_width) <= max_w_delta
                && mode.height.abs_diff(target_height) <= max_h_delta
        })
        .min_by_key(|mode| {
            let bpp_penalty = u8::from(mode.bits_per_pel < 32);
            let exact_res_penalty =
                u8::from(mode.width != target_width || mode.height != target_height);
            let manhattan = u64::from(mode.width.abs_diff(target_width))
                .saturating_add(u64::from(mode.height.abs_diff(target_height)));
            let hz_cost = u32::from(u16::MAX.saturating_sub(mode.refresh_hz));
            (bpp_penalty, exact_res_penalty, manhattan, hz_cost)
        })
}

pub fn compute_relative_dpi_scale(
    scale_percent: u16,
    min_scale_rel: i32,
    max_scale_rel: i32,
) -> Result<i32, InfraError> {
    let Some(target_idx) = WINDOWS_DPI_SCALE_TABLE
        .iter()
        .position(|&pct| pct == scale_percent)
    else {
        return Err(InfraError::invalid_input(
            "scale_percent",
            format!(
                "Unsupported system scaling {scale_percent}% (options include 100/125/150/175/200/225/250)"
            ),
        ));
    };
    if min_scale_rel > 0 || max_scale_rel < min_scale_rel {
        return Err(InfraError::SystemControl {
            action: "set_display_scale",
            reason: format!(
                "Windows CCD returned an abnormal DPI scaling range (min={min_scale_rel}, max={max_scale_rel})"
            ),
        });
    }

    let recommended_idx = min_scale_rel.unsigned_abs() as i32;
    let target_rel = (target_idx as i32) - recommended_idx;
    if target_rel < min_scale_rel || target_rel > max_scale_rel {
        let max_abs_idx = (recommended_idx + max_scale_rel)
            .clamp(0, (WINDOWS_DPI_SCALE_TABLE.len() - 1) as i32)
            as usize;
        let max_pct = WINDOWS_DPI_SCALE_TABLE[max_abs_idx];
        return Err(InfraError::invalid_input(
            "scale_percent",
            format!(
                "The target display does not support {scale_percent}% scaling (this screen allows 100%..={max_pct}%)"
            ),
        ));
    }
    Ok(target_rel)
}

pub fn ccd_relative_to_dpi_percent(min_scale_rel: i32, cur_scale_rel: i32) -> u16 {
    let recommended_idx = min_scale_rel.unsigned_abs() as i32;
    let abs_idx = (recommended_idx + cur_scale_rel)
        .clamp(0, (WINDOWS_DPI_SCALE_TABLE.len() - 1) as i32) as usize;
    WINDOWS_DPI_SCALE_TABLE[abs_idx]
}

#[cfg(not(windows))]
fn unsupported_win_display(feature: &'static str, reason: &str) -> InfraError {
    InfraError::Unsupported {
        feature,
        reason: reason.to_owned(),
    }
}

pub fn list_windows_display_modes(
    display_id: u16,
) -> Result<Vec<DisplayModeDescriptor>, InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_display_ccd_dpi::list_modes_entry(display_id)
    }
    #[cfg(not(windows))]
    {
        let _ = display_id;
        Err(unsupported_win_display(
            "display_mode_switch",
            "This is not Windows, so querying Windows display resolution options is not supported",
        ))
    }
}

pub fn set_windows_display_mode(
    display_id: u16,
    width: u32,
    height: u32,
    refresh_hz: u16,
) -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_display_ccd_dpi::set_mode_entry(display_id, width, height, refresh_hz)
    }
    #[cfg(not(windows))]
    {
        let _ = (display_id, width, height, refresh_hz);
        Err(unsupported_win_display(
            "display_mode_switch",
            "This is not Windows, so switching Windows display resolution is not supported",
        ))
    }
}

pub fn get_windows_display_scale(display_id: u16) -> Result<u16, InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_display_ccd_dpi::get_scale_entry(display_id)
    }
    #[cfg(not(windows))]
    {
        let _ = display_id;
        Err(unsupported_win_display(
            "display_scale_switch",
            "This is not Windows, so reading the Windows system DPI scaling is not supported",
        ))
    }
}

pub fn set_windows_display_scale(display_id: u16, scale_percent: u16) -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_display_ccd_dpi::set_scale_entry(display_id, scale_percent)
    }
    #[cfg(not(windows))]
    {
        let _ = (display_id, scale_percent);
        Err(unsupported_win_display(
            "display_scale_switch",
            "This is not Windows, so changing the Windows system DPI scaling is not supported",
        ))
    }
}

pub fn restore_windows_display_settings() -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_display_ccd_dpi::restore_all_entry()
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

pub fn recover_physical_display_dpi_on_startup(
    config_root: &Path,
) -> Result<PhysicalDpiRestoreReport, InfraError> {
    #[cfg(windows)]
    {
        crate::platform::win_display_ccd_dpi::recover_physical_dpi_entry(config_root)
    }
    #[cfg(not(windows))]
    {
        let _ = config_root;
        Ok(PhysicalDpiRestoreReport::default())
    }
}

pub fn display_dpi_memory_path(config_root: &Path) -> PathBuf {
    config_root.join(DISPLAY_DPI_MEMORY_FILENAME)
}
