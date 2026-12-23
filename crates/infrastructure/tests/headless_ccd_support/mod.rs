//! @author kongweiguang

use std::sync::Mutex;

use ghostdesk_application::ports::media::{VirtualDisplayHandle, VirtualDisplaySpec};
use ghostdesk_domain::VirtualDisplayDriverKind;
use ghostdesk_infrastructure::{
    CcdActiveTopologySnapshot, CcdConfigApplier, CcdLuid, CcdPathValidationEntry, CcdRouteRecord,
    CcdRouteTriple, DisplayAdapterInfo, DisplayTopologyEntry, DisplayTopologySnapshot, InfraError,
    VirtualDisplayDriverBackend,
};

pub struct TieredApplier {
    pub fails: (bool, bool, bool),
    pub calls: Vec<(&'static str, Vec<String>)>,
}

impl TieredApplier {
    pub fn new(f1: bool, f2: bool, f3: bool) -> Self {
        Self {
            fails: (f1, f2, f3),
            calls: Vec::new(),
        }
    }

    fn rec(&mut self, tag: &'static str, fail: bool, p: &[String]) -> Result<(), InfraError> {
        self.calls.push((tag, p.to_vec()));
        (!fail)
            .then_some(())
            .ok_or_else(|| InfraError::VirtualDisplay { reason: tag.into() })
    }
}

impl CcdConfigApplier for TieredApplier {
    fn apply_exact_saved_buffers(
        &mut self,
        _: &CcdActiveTopologySnapshot,
        p: &[String],
    ) -> Result<(), InfraError> {
        self.rec("tier1", self.fails.0, p)
    }

    fn apply_database_current(&mut self) -> Result<(), InfraError> {
        self.rec("tier2", self.fails.1, &[])
    }

    fn apply_topology_extend(&mut self) -> Result<(), InfraError> {
        self.rec("tier3", self.fails.2, &[])
    }
}

pub fn mk_triple(low: u32, src: u32, dst: u32) -> CcdRouteTriple {
    let adapter_id = CcdLuid {
        low_part: low,
        high_part: 0,
    };
    CcdRouteTriple {
        adapter_id,
        source_id: src,
        target_id: dst,
    }
}

pub fn mk_path(low: u32, src: u32, dst: u32, sm: u32, tm: u32) -> CcdPathValidationEntry {
    CcdPathValidationEntry {
        triple: mk_triple(low, src, dst),
        active: true,
        source_mode_idx: sm,
        target_mode_idx: tm,
    }
}

pub fn mk_route(
    low: u32,
    src: u32,
    dst: u32,
    name: &str,
    virt: bool,
    x: i32,
    w: u32,
) -> CcdRouteRecord {
    CcdRouteRecord {
        triple: mk_triple(low, src, dst),
        gdi_device_name: name.to_owned(),
        is_virtual: virt,
        position_x: x,
        width: w,
        height: 1080,
        ..CcdRouteRecord::default()
    }
}

pub fn mk_topo(
    name: &str,
    active: bool,
    primary: bool,
    x: i32,
    w: u32,
    vk: Option<VirtualDisplayDriverKind>,
) -> DisplayTopologyEntry {
    let (ds, id) = if vk.is_some() {
        ("MttVDD", "ROOT\\MTTVDD")
    } else {
        ("RTX", "PCI\\1")
    };
    DisplayTopologyEntry {
        device_name: name.to_owned(),
        device_string: ds.to_owned(),
        device_id: id.to_owned(),
        active,
        primary,
        position_x: x,
        width: w,
        height: 1080,
        refresh_hz: 144,
        bits_per_pel: 32,
        detected_virtual_driver: vk,
        ..DisplayTopologyEntry::default()
    }
}

pub struct OwnershipBackend {
    pub phys_on: Mutex<bool>,
    pub events: Mutex<Vec<String>>,
}

impl OwnershipBackend {
    pub fn new(on: bool) -> Self {
        Self {
            phys_on: Mutex::new(on),
            events: Mutex::new(Vec::new()),
        }
    }

    fn log(&self, msg: String) {
        self.events.lock().unwrap().push(msg);
    }
}

impl VirtualDisplayDriverBackend for OwnershipBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(Vec::new())
    }

    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        let entries = if *self.phys_on.lock().unwrap() {
            vec![mk_topo(r"\\.\DISPLAY1", true, true, 0, 2560, None)]
        } else {
            Vec::new()
        };
        Ok(DisplayTopologySnapshot { entries })
    }

    fn blank_physical_displays_for_privacy(
        &self,
        p: &str,
        _: u32,
        keep: &[String],
    ) -> Result<(), InfraError> {
        *self.phys_on.lock().unwrap() = false;
        self.log(format!("blank:{p}:keep={}", keep.join(",")));
        Ok(())
    }

    fn restore_topology_preserving_virtuals(
        &self,
        _: &DisplayTopologySnapshot,
        _: Option<&CcdActiveTopologySnapshot>,
        keep: &[String],
    ) -> Result<(), InfraError> {
        *self.phys_on.lock().unwrap() = true;
        self.log(format!("restore:keep={}", keep.join(",")));
        Ok(())
    }

    fn create_virtual_display(
        &self,
        s: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        let tok = format!(r"slot={};device=\\.\DISPLAY{}", s.slot, s.slot + 10);
        self.log(format!("create:{}", s.slot));
        Ok(VirtualDisplayHandle::with_slot_mode(
            u16::from(s.slot) + 10,
            s.slot,
            s.mode,
            tok,
        ))
    }

    fn destroy_virtual_display(&self, h: &VirtualDisplayHandle) -> Result<(), InfraError> {
        self.log(format!("destroy:{}", h.slot));
        Ok(())
    }
}
