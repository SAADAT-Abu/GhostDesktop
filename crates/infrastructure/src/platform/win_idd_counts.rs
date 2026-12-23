//! @author kongweiguang

use super::{
    ControllerInner, IddDriverController, IddDriverProtocol, InfraError,
    MAX_EXTENDED_VIRTUAL_DISPLAYS, PluggedIddSlot, VirtualDisplayDiagKind,
    VirtualDisplayDiagnostic,
};
use crate::platform::virtual_display::{DisplayTopologySnapshot, VirtualDisplayDriverKind};

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum MttInventory {
    #[default]
    Matched,
    Missing,
    Unidentified,
}

pub(super) fn same_mtt(left: &PluggedIddSlot, right: &PluggedIddSlot) -> bool {
    left.protocol == IddDriverProtocol::MttVdd
        && right.protocol == left.protocol
        && left.slot == right.slot
        && left
            .device_name
            .trim()
            .eq_ignore_ascii_case(right.device_name.trim())
}

pub(super) fn unsafe_count() -> VirtualDisplayDiagnostic {
    VirtualDisplayDiagnostic {
        kind: VirtualDisplayDiagKind::DisplayModeRejected,
        message: "Cannot confirm the MttVDD display count; the existing displays were kept"
            .to_owned(),
        user_action_hint:
            "Refresh the display list or restore the virtual displays first, then try again"
                .to_owned(),
    }
}

impl ControllerInner {
    pub(super) fn tracked_mtt_outputs(&self, excluding_slot: Option<u8>) -> Vec<String> {
        let mut names = Vec::new();
        for entry in self.active_slots.iter().chain(self.protected_mtt.iter()) {
            if entry.protocol != IddDriverProtocol::MttVdd || Some(entry.slot) == excluding_slot {
                continue;
            }
            let name = entry.device_name.trim();
            if !name.is_empty()
                && !names
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(name))
            {
                names.push(name.to_owned());
            }
        }
        names
    }

    pub(super) fn mtt_count_after(&self, removing: Option<u8>) -> Option<u8> {
        if self.mtt_inventory == MttInventory::Unidentified {
            return None;
        }
        let owned = self
            .active_slots
            .iter()
            .filter(|entry| {
                entry.protocol == IddDriverProtocol::MttVdd && Some(entry.slot) != removing
            })
            .count();
        let count = match removing {
            None if self.mtt_inventory == MttInventory::Matched => {
                self.protected_mtt.len() + owned + 1
            }
            None => return None,
            Some(_) => self.mtt_live_protected.len() + owned,
        };
        (count <= MAX_EXTENDED_VIRTUAL_DISPLAYS).then_some(count as u8)
    }
}

impl IddDriverController {
    pub fn observe_idd_slots(
        &self,
        records: &[PluggedIddSlot],
        live: &DisplayTopologySnapshot,
    ) -> Result<bool, InfraError> {
        let mut state = self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The IddCx driver controller state lock is poisoned".to_owned(),
        })?;
        let mut protected = Vec::new();
        for record in records
            .iter()
            .filter(|entry| entry.protocol == IddDriverProtocol::MttVdd)
        {
            let name = record.device_name.trim();
            if let Some(bound) = state.active_slots.iter().chain(&protected).find(|entry| {
                entry.slot == record.slot
                    || (!name.is_empty() && entry.device_name.trim().eq_ignore_ascii_case(name))
            }) {
                if !same_mtt(record, bound) {
                    return Err(InfraError::Conflict {
                        reason: "The restore record conflicts with the current virtual display binding; the current device was kept".to_owned(),
                    });
                }
                continue;
            }
            protected.push(record.clone());
        }
        let mut inventory = MttInventory::Matched;
        let mut live_protected = Vec::new();
        for record in &protected {
            let name = record.device_name.trim();
            let mut matches = live
                .entries
                .iter()
                .filter(|entry| entry.device_name.eq_ignore_ascii_case(name));
            let current = matches.next();
            if name.is_empty() || matches.next().is_some() {
                inventory = MttInventory::Unidentified;
                break;
            }
            let Some(entry) = current.filter(|entry| entry.active) else {
                inventory = MttInventory::Missing;
                continue;
            };
            if entry.width == 0
                || entry.height == 0
                || entry.detected_virtual_driver
                    != Some(VirtualDisplayDriverKind::IddSampleOrMttVdd)
            {
                inventory = MttInventory::Unidentified;
                break;
            }
            live_protected.push(record.slot);
        }
        if live.entries.iter().any(|entry| {
            entry.active
                && entry.detected_virtual_driver
                    == Some(VirtualDisplayDriverKind::IddSampleOrMttVdd)
                && !state.active_slots.iter().chain(&protected).any(|record| {
                    record.protocol == IddDriverProtocol::MttVdd
                        && record
                            .device_name
                            .trim()
                            .eq_ignore_ascii_case(&entry.device_name)
                })
        }) {
            inventory = MttInventory::Unidentified;
        }
        state.protected_mtt = protected;
        state.mtt_inventory = inventory;
        state.mtt_live_protected = live_protected;
        Ok(inventory != MttInventory::Unidentified)
    }
}
