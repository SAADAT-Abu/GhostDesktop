//! @author kongweiguang

#[cfg(windows)]
#[path = "virtual_display_ccd_apply.rs"]
mod virtual_display_ccd_apply;

use serde::{Deserialize, Serialize};
#[cfg(windows)]
pub(crate) use virtual_display_ccd_apply::{
    apply_ccd_with_active_only_fallback, cached_physical_ccd_baseline, deactivate_ccd_path_entry,
    promote_virtual_to_primary_ccd, set_source_mode_position,
};

use crate::error::InfraError;

pub const CCD_MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

#[cfg(windows)]
pub(crate) const CCD_PATH_ACTIVE_BIT: u32 = 0x0000_0001;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct CcdLuid {
    pub low_part: u32,
    pub high_part: i32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct CcdRouteTriple {
    pub adapter_id: CcdLuid,
    pub source_id: u32,
    pub target_id: u32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CcdRouteRecord {
    pub triple: CcdRouteTriple,
    pub gdi_device_name: String,
    pub is_virtual: bool,
    pub position_x: i32,
    pub position_y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CcdActiveTopologySnapshot {
    pub path_struct_size: u32,
    pub mode_struct_size: u32,
    pub routes: Vec<CcdRouteRecord>,
    pub paths_b64: String,
    pub modes_b64: String,
}

impl CcdActiveTopologySnapshot {
    pub fn has_physical_or_raw_paths(&self) -> bool {
        self.routes.iter().any(|r| !r.is_virtual) || !self.paths_b64.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CcdPathValidationEntry {
    pub triple: CcdRouteTriple,
    pub active: bool,
    pub source_mode_idx: u32,
    pub target_mode_idx: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CcdRestoreTier {
    ExactSavedActiveBuffers,
    DatabaseCurrent,
    TopologyExtend,
}

pub trait CcdConfigApplier {
    fn apply_exact_saved_buffers(
        &mut self,
        snap: &CcdActiveTopologySnapshot,
        kept: &[String],
    ) -> Result<(), InfraError>;
    fn apply_database_current(&mut self) -> Result<(), InfraError>;
    fn apply_topology_extend(&mut self) -> Result<(), InfraError>;
}

pub(super) fn vdd_err(reason: impl Into<String>) -> InfraError {
    InfraError::VirtualDisplay {
        reason: reason.into(),
    }
}

pub fn pick_attachable_ccd_path_index(candidates: &[(bool, bool, bool, bool)]) -> Option<usize> {
    candidates
        .iter()
        .position(|&(active, avail, busy, gdi_ok)| !active && avail && !busy && gdi_ok)
}

pub fn validate_ccd_paths_before_apply(
    entries: &[CcdPathValidationEntry],
    mode_count: usize,
) -> Result<(), InfraError> {
    let (mut active_count, mut seen_src, mut seen_dst) = (0usize, Vec::new(), Vec::new());
    for (idx, item) in entries.iter().enumerate().filter(|(_, e)| e.active) {
        active_count += 1;
        let bad_src = item.source_mode_idx == CCD_MODE_IDX_INVALID
            || (item.source_mode_idx as usize) >= mode_count;
        let bad_dst = item.target_mode_idx != CCD_MODE_IDX_INVALID
            && (item.target_mode_idx as usize) >= mode_count;
        if bad_src || bad_dst {
            return Err(vdd_err(format!("CCD path #{idx} modeInfoIdx out of range")));
        }
        let sk = (item.triple.adapter_id, item.triple.source_id);
        let dk = (item.triple.adapter_id, item.triple.target_id);
        if seen_src.contains(&sk) || seen_dst.contains(&dk) {
            return Err(vdd_err(format!(
                "CCD path #{idx} has a duplicate sourceId/targetId"
            )));
        }
        seen_src.push(sk);
        seen_dst.push(dk);
    }
    (active_count > 0)
        .then_some(())
        .ok_or_else(|| vdd_err("Refusing to commit an empty CCD topology with zero active paths"))
}

pub fn merge_saved_physical_with_preserved_virtual_routes(
    saved_routes: &[CcdRouteRecord],
    live_routes: &[CcdRouteRecord],
    preserved_virtual_devices: &[String],
) -> Vec<CcdRouteRecord> {
    let is_kept = |d: &str| {
        preserved_virtual_devices
            .iter()
            .any(|k| k.eq_ignore_ascii_case(d))
    };
    let right_edge = |x: i32, w: u32| x.saturating_add(i32::try_from(w.max(1)).unwrap_or(1920));
    let mut merged: Vec<CcdRouteRecord> = saved_routes
        .iter()
        .filter(|r| !r.is_virtual || is_kept(&r.gdi_device_name))
        .cloned()
        .collect();
    let mut max_right = merged
        .iter()
        .map(|r| right_edge(r.position_x, r.width))
        .max()
        .unwrap_or(0);
    let conflict_with = |m: &CcdRouteRecord, l: &CcdRouteRecord| {
        m.triple == l.triple
            || m.gdi_device_name.eq_ignore_ascii_case(&l.gdi_device_name)
            || (m.triple.adapter_id == l.triple.adapter_id
                && m.triple.source_id == l.triple.source_id)
    };
    for live in live_routes
        .iter()
        .filter(|r| r.is_virtual && is_kept(&r.gdi_device_name))
    {
        if !merged.iter().any(|m| conflict_with(m, live)) {
            let mut item = live.clone();
            item.position_x = item.position_x.max(max_right);
            max_right = right_edge(item.position_x, item.width);
            merged.push(item);
        }
    }
    merged
}

pub fn execute_three_tier_ccd_restore<A: CcdConfigApplier>(
    applier: &mut A,
    saved: Option<&CcdActiveTopologySnapshot>,
    preserved: &[String],
) -> Result<CcdRestoreTier, InfraError> {
    let e1 = match saved.filter(|s| s.has_physical_or_raw_paths()) {
        Some(s) => match applier.apply_exact_saved_buffers(s, preserved) {
            Ok(()) => return Ok(CcdRestoreTier::ExactSavedActiveBuffers),
            Err(e) => e.to_string(),
        },
        None => "No snapshot".to_owned(),
    };
    let e2 = match applier.apply_database_current() {
        Ok(()) => return Ok(CcdRestoreTier::DatabaseCurrent),
        Err(e) => e.to_string(),
    };
    applier
        .apply_topology_extend()
        .map(|()| CcdRestoreTier::TopologyExtend)
        .map_err(|e3| {
            vdd_err(format!(
                "All three restore levels failed: {e1} -> {e2} -> {e3}"
            ))
        })
}

pub fn capture_active_ccd_topology_snapshot() -> Result<CcdActiveTopologySnapshot, InfraError> {
    #[cfg(not(windows))]
    {
        Ok(CcdActiveTopologySnapshot::default())
    }
    #[cfg(windows)]
    {
        virtual_display_ccd_apply::capture_windows_active_ccd_snapshot()
    }
}

pub fn restore_windows_ccd_with_three_tier_fallback(
    saved: Option<&CcdActiveTopologySnapshot>,
    kept: &[String],
) -> Result<CcdRestoreTier, InfraError> {
    #[cfg(not(windows))]
    {
        let _ = (saved, kept);
        Ok(CcdRestoreTier::ExactSavedActiveBuffers)
    }
    #[cfg(windows)]
    {
        virtual_display_ccd_apply::restore_windows_ccd_three_tier(saved, kept)
    }
}
