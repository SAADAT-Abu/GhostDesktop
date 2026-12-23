//! @author kongweiguang

use std::collections::{HashMap, HashSet};

use ghostdesk_protocol::{
    KeyState, ModifierFlags, ReliableInputEvent,
    hid::{self, ModifierMappingPolicy, usage},
};
use ghostdesk_ui::{InputBridge, LocalShortcutAction};

use super::HookPhysicalModifiers;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum KeyboardCaptureMode {
    Desktop,
    RemoteApp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyboardCaptureTarget {
    pub registration_id: u64,
    pub foreground_hwnd: isize,
    pub generation: u64,
    pub mode: KeyboardCaptureMode,
    pub enabled: bool,
    pub capture_system_combos: bool,
}

impl KeyboardCaptureTarget {
    pub const fn matches_foreground(&self, foreground_hwnd: isize) -> bool {
        self.enabled && self.foreground_hwnd != 0 && self.foreground_hwnd == foreground_hwnd
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookLocalAction {
    LocalShortcut(LocalShortcutAction),
    ToggleAppMenu,
    DetachWindow,
    ToggleAppFullscreen,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookCaptureDecision {
    PassThrough,
    Remote,
    LocalAction(HookLocalAction),
    Suppress,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookKeyDelivery {
    pub owner: u64,
    pub event: ReliableInputEvent,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HookKeyRoute {
    pub suppress_local: bool,
    pub deliveries: Vec<HookKeyDelivery>,
    pub local_action: Option<HookLocalAction>,
    pub local_action_owner: Option<u64>,
}

impl HookKeyRoute {
    fn suppressed() -> Self {
        Self {
            suppress_local: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug)]
struct OwnedPhysicalKey {
    owner: u64,
    hid_usage: u16,
    scancode: u32,
    modifiers: ModifierFlags,
    is_modifier: bool,
    local_down_suppressed: bool,
}

#[derive(Debug, Default)]
pub struct HookCaptureState {
    owned_down: HashMap<u32, OwnedPhysicalKey>,
    suppressed_until_up: HashSet<u32>,
    pseudo_altgr_ctrl_vk: Option<u32>,
}

impl HookCaptureState {
    pub fn normalize_scan_code(scan_code: u32, extended: bool) -> u32 {
        normalize_hook_scancode(scan_code, extended)
    }

    pub fn resolve_hid_usage(vk_code: u32, scan_code: u32, extended: bool) -> Option<u16> {
        let normalized = normalize_hook_scancode(scan_code, extended);
        hid::win_scancode_to_hid(normalized).or_else(|| vk_code_to_hid_usage(vk_code))
    }

    pub fn owned_count(&self) -> usize {
        self.owned_down.len()
    }

    pub fn has_owned_for(&self, owner: u64) -> bool {
        self.owned_down.values().any(|key| key.owner == owner)
    }

    pub fn has_pending_hook_state(&self) -> bool {
        !self.owned_down.is_empty()
            || !self.suppressed_until_up.is_empty()
            || self.pseudo_altgr_ctrl_vk.is_some()
    }

    pub fn release_owner(&mut self, owner: u64) -> Vec<HookKeyDelivery> {
        let keys: Vec<(u32, OwnedPhysicalKey)> = self
            .owned_down
            .iter()
            .filter(|(_, key)| key.owner == owner)
            .map(|(vk, key)| (*vk, key.clone()))
            .collect();
        for (vk, owned) in &keys {
            self.owned_down.remove(vk);
            if owned.local_down_suppressed {
                self.suppressed_until_up.insert(*vk);
            }
        }
        self.build_release_deliveries(keys, Some(owner))
    }

    pub fn release_owners_except(&mut self, keep_owner: u64) -> Vec<HookKeyDelivery> {
        let keys: Vec<(u32, OwnedPhysicalKey)> = self
            .owned_down
            .iter()
            .filter(|(_, key)| key.owner != keep_owner)
            .map(|(vk, key)| (*vk, key.clone()))
            .collect();
        for (vk, owned) in &keys {
            self.owned_down.remove(vk);
            if owned.local_down_suppressed {
                self.suppressed_until_up.insert(*vk);
            }
        }
        let owners: HashSet<u64> = keys.iter().map(|(_, key)| key.owner).collect();
        self.build_release_deliveries_with_owners(keys, owners)
    }

    pub fn release_all(&mut self) -> Vec<HookKeyDelivery> {
        let keys: Vec<(u32, OwnedPhysicalKey)> = self.owned_down.drain().collect::<Vec<_>>();
        let owners: HashSet<u64> = keys.iter().map(|(_, key)| key.owner).collect();
        for (vk, owned) in &keys {
            if owned.local_down_suppressed {
                self.suppressed_until_up.insert(*vk);
            }
        }
        let deliveries = self.build_release_deliveries_with_owners(keys, owners);
        self.pseudo_altgr_ctrl_vk = None;
        deliveries
    }

    pub fn route(
        &mut self,
        target: Option<&KeyboardCaptureTarget>,
        vk_code: u32,
        scan_code_raw: u32,
        extended: bool,
        is_key_down: bool,
        phys: HookPhysicalModifiers,
    ) -> HookKeyRoute {
        let normalized_scan = normalize_hook_scancode(scan_code_raw, extended);
        let resolved_hid =
            hid::win_scancode_to_hid(normalized_scan).or_else(|| vk_code_to_hid_usage(vk_code));
        if !is_key_down {
            if self.pseudo_altgr_ctrl_vk == Some(vk_code) {
                self.pseudo_altgr_ctrl_vk = None;
                return HookKeyRoute::suppressed();
            }
            if self.suppressed_until_up.remove(&vk_code) {
                return HookKeyRoute::suppressed();
            }
            if let Some(owned) = self.owned_down.remove(&vk_code) {
                let modifiers = release_modifier_flags(owned.modifiers, owned.hid_usage);
                return HookKeyRoute {
                    suppress_local: owned.local_down_suppressed,
                    deliveries: vec![HookKeyDelivery {
                        owner: owned.owner,
                        event: ReliableInputEvent::Key {
                            scancode: owned.scancode,
                            hid_usage: Some(owned.hid_usage),
                            state: KeyState::Released,
                            modifiers,
                        },
                    }],
                    local_action: None,
                    local_action_owner: None,
                };
            }
            return HookKeyRoute::default();
        }

        if self.suppressed_until_up.contains(&vk_code) {
            return HookKeyRoute::suppressed();
        }
        if let Some(existing) = self.owned_down.get(&vk_code) {
            let Some(active_target) = target else {
                return HookKeyRoute::suppressed();
            };
            if !active_target.enabled {
                return HookKeyRoute::suppressed();
            }
            if existing.is_modifier {
                if is_win_modifier(existing.hid_usage)
                    && !(active_target.mode == KeyboardCaptureMode::Desktop
                        && active_target.capture_system_combos)
                {
                    return HookKeyRoute::suppressed();
                }
            } else if existing.owner != active_target.registration_id
                || existing.hid_usage == usage::CAPS_LOCK
            {
                return HookKeyRoute::suppressed();
            }
        }
        let Some(target) = target else {
            return HookKeyRoute::default();
        };
        if !target.enabled {
            return HookKeyRoute::default();
        }
        let Some(hid_usage) = resolved_hid else {
            return HookKeyRoute::default();
        };

        if is_modifier_hid(hid_usage) {
            if is_win_modifier(hid_usage)
                && !(target.mode == KeyboardCaptureMode::Desktop && target.capture_system_combos)
            {
                return HookKeyRoute::default();
            }
            let effective_phys = self.effective_modifiers_input(phys);
            if hid_usage == usage::CONTROL_LEFT
                && effective_phys.ralt
                && !self.owned_has_hid(usage::CONTROL_LEFT)
            {
                self.pseudo_altgr_ctrl_vk = Some(vk_code);
                return HookKeyRoute::suppressed();
            }
            if let Some(existing) = self.owned_down.get(&vk_code).cloned() {
                if existing.owner == target.registration_id {
                    return HookKeyRoute::suppressed();
                }
                let local_down_suppressed = existing.local_down_suppressed;
                let mut route = self.release_single_owned(vk_code, existing);
                let mut fresh =
                    self.synthesize_missing_modifiers(target, effective_phys, Some(hid_usage));
                route.deliveries.append(&mut fresh.deliveries);
                route.suppress_local = true;
                self.push_modifier_press(
                    &mut route,
                    target,
                    (vk_code, normalized_scan),
                    hid_usage,
                    effective_phys,
                    local_down_suppressed,
                );
                return route;
            }
            let mut route =
                self.synthesize_missing_modifiers(target, effective_phys, Some(hid_usage));
            route.suppress_local = true;
            self.push_modifier_press(
                &mut route,
                target,
                (vk_code, normalized_scan),
                hid_usage,
                effective_phys,
                true,
            );
            return route;
        }

        if let Some(existing) = self.owned_down.get(&vk_code).cloned() {
            if existing.owner != target.registration_id {
                return HookKeyRoute::suppressed();
            }
            let modifiers = self.effective_modifiers(phys);
            return HookKeyRoute {
                suppress_local: true,
                deliveries: vec![HookKeyDelivery {
                    owner: existing.owner,
                    event: ReliableInputEvent::Key {
                        scancode: existing.scancode,
                        hid_usage: Some(existing.hid_usage),
                        state: KeyState::Pressed,
                        modifiers,
                    },
                }],
                local_action: None,
                local_action_owner: None,
            };
        }

        let effective_phys = self.effective_modifiers_input(phys);
        let decision = classify_captured_key(target, vk_code, hid_usage, &effective_phys);
        match decision {
            HookCaptureDecision::PassThrough => HookKeyRoute::default(),
            HookCaptureDecision::Suppress => HookKeyRoute::suppressed(),
            HookCaptureDecision::Remote => {
                let mut route = self.synthesize_missing_modifiers(target, effective_phys, None);
                let flags = modifier_flags_from_phys(&effective_phys);
                self.owned_down.insert(
                    vk_code,
                    OwnedPhysicalKey {
                        owner: target.registration_id,
                        hid_usage,
                        scancode: normalized_scan,
                        modifiers: flags,
                        is_modifier: false,
                        local_down_suppressed: true,
                    },
                );
                route.suppress_local = true;
                route.deliveries.push(HookKeyDelivery {
                    owner: target.registration_id,
                    event: ReliableInputEvent::Key {
                        scancode: normalized_scan,
                        hid_usage: Some(hid_usage),
                        state: KeyState::Pressed,
                        modifiers: flags,
                    },
                });
                route
            }
            HookCaptureDecision::LocalAction(action) => {
                let mut route = self.release_owned_for_local_action(target.registration_id);
                self.suppressed_until_up.insert(vk_code);
                route.suppress_local = true;
                route.local_action = Some(action);
                route.local_action_owner = Some(target.registration_id);
                route
            }
        }
    }

    fn push_modifier_press(
        &mut self,
        route: &mut HookKeyRoute,
        target: &KeyboardCaptureTarget,
        physical_key: (u32, u32),
        hid_usage: u16,
        effective_phys: HookPhysicalModifiers,
        local_down_suppressed: bool,
    ) {
        let (vk_code, scancode) = physical_key;
        let mut flags = modifier_flags_from_phys(&effective_phys);
        let self_bit = match hid_usage {
            usage::SHIFT_LEFT | usage::SHIFT_RIGHT => Some(ModifierFlags::SHIFT),
            usage::CONTROL_LEFT | usage::CONTROL_RIGHT => Some(ModifierFlags::CTRL),
            usage::ALT_LEFT | usage::ALT_RIGHT => Some(ModifierFlags::ALT),
            usage::META_LEFT | usage::META_RIGHT => Some(ModifierFlags::META),
            _ => None,
        };
        if let Some(bit) = self_bit {
            flags = flags.with(bit);
        }
        self.owned_down.insert(
            vk_code,
            OwnedPhysicalKey {
                owner: target.registration_id,
                hid_usage,
                scancode,
                modifiers: flags,
                is_modifier: true,
                local_down_suppressed,
            },
        );
        route.deliveries.push(HookKeyDelivery {
            owner: target.registration_id,
            event: ReliableInputEvent::Key {
                scancode,
                hid_usage: Some(hid_usage),
                state: KeyState::Pressed,
                modifiers: flags,
            },
        });
    }

    fn synthesize_missing_modifiers(
        &mut self,
        target: &KeyboardCaptureTarget,
        phys: HookPhysicalModifiers,
        exclude_hid: Option<u16>,
    ) -> HookKeyRoute {
        let effective = self.effective_modifiers_input(phys);
        let mut candidates = Vec::new();
        let allow_win = target.mode == KeyboardCaptureMode::Desktop && target.capture_system_combos;
        for (present, vk, hid) in [
            (effective.lctrl, 0xA2u32, usage::CONTROL_LEFT),
            (effective.rctrl, 0xA3, usage::CONTROL_RIGHT),
            (effective.lalt, 0xA4, usage::ALT_LEFT),
            (effective.ralt, 0xA5, usage::ALT_RIGHT),
            (effective.lshift, 0xA0, usage::SHIFT_LEFT),
            (effective.rshift, 0xA1, usage::SHIFT_RIGHT),
            (allow_win && effective.lwin, 0x5B, usage::META_LEFT),
            (allow_win && effective.rwin, 0x5C, usage::META_RIGHT),
        ] {
            if !present || exclude_hid == Some(hid) {
                continue;
            }
            if self.suppressed_until_up.contains(&vk)
                || self
                    .owned_down
                    .values()
                    .any(|key| key.owner == target.registration_id && key.hid_usage == hid)
            {
                continue;
            }
            candidates.push((vk, hid));
        }
        let mut route = HookKeyRoute::default();
        for (vk, hid) in candidates {
            let flags = modifier_flags_from_phys(&effective);
            let local_down_suppressed = match self.owned_down.get(&vk).cloned() {
                Some(existing) if existing.owner != target.registration_id => {
                    let suppressed = existing.local_down_suppressed;
                    let released = self.release_single_owned(vk, existing);
                    route.deliveries.extend(released.deliveries);
                    suppressed
                }
                Some(existing) => existing.local_down_suppressed,
                None => false,
            };
            self.owned_down.insert(
                vk,
                OwnedPhysicalKey {
                    owner: target.registration_id,
                    hid_usage: hid,
                    scancode: 0,
                    modifiers: flags,
                    is_modifier: true,
                    local_down_suppressed,
                },
            );
            route.deliveries.push(HookKeyDelivery {
                owner: target.registration_id,
                event: ReliableInputEvent::Key {
                    scancode: 0,
                    hid_usage: Some(hid),
                    state: KeyState::Pressed,
                    modifiers: flags,
                },
            });
        }
        route
    }

    fn release_owned_for_local_action(&mut self, active_owner: u64) -> HookKeyRoute {
        let keys: Vec<(u32, OwnedPhysicalKey)> = self.owned_down.drain().collect();
        for (vk, key) in &keys {
            if key.local_down_suppressed {
                self.suppressed_until_up.insert(*vk);
            }
        }
        let mut owners: HashSet<u64> = keys.iter().map(|(_, key)| key.owner).collect();
        owners.insert(active_owner);
        HookKeyRoute {
            suppress_local: true,
            deliveries: self.build_release_deliveries_with_owners(keys, owners),
            local_action: None,
            local_action_owner: None,
        }
    }

    fn release_single_owned(&mut self, vk: u32, owned: OwnedPhysicalKey) -> HookKeyRoute {
        self.owned_down.remove(&vk);
        HookKeyRoute {
            suppress_local: true,
            deliveries: vec![HookKeyDelivery {
                owner: owned.owner,
                event: ReliableInputEvent::Key {
                    scancode: owned.scancode,
                    hid_usage: Some(owned.hid_usage),
                    state: KeyState::Released,
                    modifiers: release_modifier_flags(owned.modifiers, owned.hid_usage),
                },
            }],
            local_action: None,
            local_action_owner: None,
        }
    }

    fn build_release_deliveries(
        &self,
        keys: Vec<(u32, OwnedPhysicalKey)>,
        active_owner: Option<u64>,
    ) -> Vec<HookKeyDelivery> {
        let mut owners: HashSet<u64> = keys.iter().map(|(_, key)| key.owner).collect();
        if let Some(owner) = active_owner {
            owners.insert(owner);
        }
        self.build_release_deliveries_with_owners(keys, owners)
    }

    fn build_release_deliveries_with_owners(
        &self,
        mut keys: Vec<(u32, OwnedPhysicalKey)>,
        owners: HashSet<u64>,
    ) -> Vec<HookKeyDelivery> {
        keys.sort_by_key(|(_, key)| (key.is_modifier, key.hid_usage));
        let mut deliveries = Vec::with_capacity(keys.len() + owners.len());
        for (_, key) in keys {
            deliveries.push(HookKeyDelivery {
                owner: key.owner,
                event: ReliableInputEvent::Key {
                    scancode: key.scancode,
                    hid_usage: Some(key.hid_usage),
                    state: KeyState::Released,
                    modifiers: release_modifier_flags(key.modifiers, key.hid_usage),
                },
            });
        }
        for owner in owners {
            deliveries.push(HookKeyDelivery {
                owner,
                event: ReliableInputEvent::ReleaseAllModifiers,
            });
        }
        deliveries
    }

    fn owned_has_hid(&self, hid_usage: u16) -> bool {
        self.owned_down
            .values()
            .any(|key| key.hid_usage == hid_usage)
    }

    fn effective_modifiers_input(&self, sampled: HookPhysicalModifiers) -> HookPhysicalModifiers {
        let side = |hid_usage: u16, vk_code: u32| self.observed_modifier_side(hid_usage, vk_code);
        let mut phys = HookPhysicalModifiers {
            lctrl: side(usage::CONTROL_LEFT, 0xA2).unwrap_or(sampled.lctrl),
            rctrl: side(usage::CONTROL_RIGHT, 0xA3).unwrap_or(sampled.rctrl),
            lalt: side(usage::ALT_LEFT, 0xA4).unwrap_or(sampled.lalt),
            ralt: side(usage::ALT_RIGHT, 0xA5).unwrap_or(sampled.ralt),
            lshift: side(usage::SHIFT_LEFT, 0xA0).unwrap_or(sampled.lshift),
            rshift: side(usage::SHIFT_RIGHT, 0xA1).unwrap_or(sampled.rshift),
            lwin: side(usage::META_LEFT, 0x5B).unwrap_or(sampled.lwin),
            rwin: side(usage::META_RIGHT, 0x5C).unwrap_or(sampled.rwin),
            ..HookPhysicalModifiers::default()
        };
        phys.ctrl = phys.lctrl || phys.rctrl;
        phys.alt = phys.lalt || phys.ralt;
        phys.shift = phys.lshift || phys.rshift;
        if self.pseudo_altgr_ctrl_vk.is_some() {
            phys.ctrl = false;
            phys.lctrl = false;
            phys.rctrl = false;
        }
        phys
    }

    fn observed_modifier_side(&self, hid_usage: u16, vk_code: u32) -> Option<bool> {
        if self.owned_has_hid(hid_usage) {
            Some(true)
        } else if self.suppressed_until_up.contains(&vk_code) {
            Some(false)
        } else {
            None
        }
    }

    fn effective_modifiers(&self, phys: HookPhysicalModifiers) -> ModifierFlags {
        let effective = self.effective_modifiers_input(phys);
        modifier_flags_from_phys(&effective)
    }
}

pub fn normalize_hook_scancode(scan_code: u32, extended: bool) -> u32 {
    let low = scan_code & 0xFF;
    if low == 0 {
        return 0;
    }
    let prefix = (scan_code >> 8) & 0xFF;
    if prefix == 0xE1 {
        return scan_code & 0xFFFF;
    }
    if extended || prefix == 0xE0 || (scan_code & 0x0100_0000) != 0 {
        0xE000 | low
    } else {
        low
    }
}

pub fn is_modifier_hid(hid_usage: u16) -> bool {
    (0xE0..=0xE7).contains(&hid_usage)
}

pub fn is_win_modifier(hid_usage: u16) -> bool {
    matches!(hid_usage, usage::META_LEFT | usage::META_RIGHT)
}

pub fn vk_code_to_hid_usage(vk_code: u32) -> Option<u16> {
    match vk_code {
        0x41..=0x5A => Some(0x04 + (vk_code - 0x41) as u16),
        0x31..=0x39 => Some(0x1E + (vk_code - 0x31) as u16),
        0x30 => Some(0x27),
        0x70..=0x87 => Some(0x3A + (vk_code - 0x70) as u16),
        0xA0 => Some(usage::SHIFT_LEFT),
        0xA1 => Some(usage::SHIFT_RIGHT),
        0xA2 | 0x11 => Some(usage::CONTROL_LEFT),
        0xA3 => Some(usage::CONTROL_RIGHT),
        0xA4 | 0x12 => Some(usage::ALT_LEFT),
        0xA5 => Some(usage::ALT_RIGHT),
        0x10 => Some(usage::SHIFT_LEFT),
        0x5B => Some(usage::META_LEFT),
        0x5C => Some(usage::META_RIGHT),
        0x1B => Some(usage::ESCAPE),
        0x09 => Some(usage::TAB),
        0x0D => Some(usage::ENTER),
        0x20 => Some(usage::SPACE),
        0x08 => Some(0x2A),
        0x2E => Some(0x4C),
        0x2D => Some(0x49),
        0x24 => Some(0x4A),
        0x23 => Some(0x4D),
        0x21 => Some(0x4B),
        0x22 => Some(0x4E),
        0x25 => Some(usage::ARROW_LEFT),
        0x26 => Some(usage::ARROW_UP),
        0x27 => Some(usage::ARROW_RIGHT),
        0x28 => Some(usage::ARROW_DOWN),
        0x2C => Some(0x46),
        0x13 => Some(0x48),
        0x90 => Some(0x53),
        0x91 => Some(0x47),
        0x14 => Some(0x39),
        _ => None,
    }
}

pub fn modifier_flags_from_phys(phys: &HookPhysicalModifiers) -> ModifierFlags {
    let mut flags = ModifierFlags::default();
    if phys.shift || phys.lshift || phys.rshift {
        flags = flags.with(ModifierFlags::SHIFT);
    }
    if phys.ctrl || phys.lctrl || phys.rctrl {
        flags = flags.with(ModifierFlags::CTRL);
    }
    if phys.alt || phys.lalt || phys.ralt {
        flags = flags.with(ModifierFlags::ALT);
    }
    if phys.lwin || phys.rwin {
        flags = flags.with(ModifierFlags::META);
    }
    flags
}

fn release_modifier_flags(mut flags: ModifierFlags, hid_usage: u16) -> ModifierFlags {
    let clear = match hid_usage {
        usage::SHIFT_LEFT | usage::SHIFT_RIGHT => Some(ModifierFlags::SHIFT),
        usage::CONTROL_LEFT | usage::CONTROL_RIGHT => Some(ModifierFlags::CTRL),
        usage::ALT_LEFT | usage::ALT_RIGHT => Some(ModifierFlags::ALT),
        usage::META_LEFT | usage::META_RIGHT => Some(ModifierFlags::META),
        _ => None,
    };
    if let Some(bit) = clear {
        flags = ModifierFlags(flags.0 & !bit);
    }
    flags
}

pub fn classify_captured_key(
    target: &KeyboardCaptureTarget,
    vk_code: u32,
    hid_usage: u16,
    phys: &HookPhysicalModifiers,
) -> HookCaptureDecision {
    let ctrl = phys.ctrl || phys.lctrl || phys.rctrl;
    let alt = phys.alt || phys.lalt || phys.ralt;
    let shift = phys.shift || phys.lshift || phys.rshift;
    let meta = phys.lwin || phys.rwin;

    match target.mode {
        KeyboardCaptureMode::Desktop => {
            if ctrl
                && alt
                && !shift
                && !meta
                && let Some(action) = InputBridge::ctrl_alt_action_for_hid(hid_usage)
            {
                return HookCaptureDecision::LocalAction(HookLocalAction::LocalShortcut(action));
            }
            if !ctrl && alt && shift && !meta && hid_usage == 0x19 {
                return HookCaptureDecision::LocalAction(HookLocalAction::LocalShortcut(
                    LocalShortcutAction::ToggleViewOnly,
                ));
            }
            if meta {
                return if target.capture_system_combos {
                    HookCaptureDecision::Remote
                } else {
                    HookCaptureDecision::PassThrough
                };
            }
            if hid_usage == usage::TAB && alt {
                return if target.capture_system_combos {
                    HookCaptureDecision::Remote
                } else {
                    HookCaptureDecision::PassThrough
                };
            }
            if hid_usage == 0x3D && alt {
                return if target.capture_system_combos {
                    HookCaptureDecision::Remote
                } else {
                    HookCaptureDecision::PassThrough
                };
            }
            if hid_usage == usage::ESCAPE && (alt || ctrl) {
                return if target.capture_system_combos {
                    HookCaptureDecision::Remote
                } else {
                    HookCaptureDecision::PassThrough
                };
            }
            if hid_usage == 0x46 {
                return if target.capture_system_combos {
                    HookCaptureDecision::Remote
                } else {
                    HookCaptureDecision::PassThrough
                };
            }
            if ctrl || alt {
                return HookCaptureDecision::Remote;
            }
        }
        KeyboardCaptureMode::RemoteApp => {
            if ctrl && alt && !shift && !meta {
                match hid_usage {
                    0x10 => {
                        return HookCaptureDecision::LocalAction(HookLocalAction::ToggleAppMenu);
                    }
                    0x09 | 0x44 => {
                        return HookCaptureDecision::LocalAction(
                            HookLocalAction::ToggleAppFullscreen,
                        );
                    }
                    _ => return HookCaptureDecision::Remote,
                }
            }
            if hid_usage == 0x3D && alt && !ctrl && !meta {
                return HookCaptureDecision::LocalAction(HookLocalAction::DetachWindow);
            }
            if meta {
                return HookCaptureDecision::PassThrough;
            }
            if (hid_usage == usage::TAB || hid_usage == usage::ESCAPE) && alt {
                return HookCaptureDecision::PassThrough;
            }
            if hid_usage == 0x46 {
                return HookCaptureDecision::Remote;
            }
            if ctrl || alt {
                return HookCaptureDecision::Remote;
            }
        }
    }

    if hid_usage == usage::CAPS_LOCK || vk_code == 0x14 {
        return HookCaptureDecision::Remote;
    }

    if (0x70..=0x87).contains(&vk_code) {
        HookCaptureDecision::Remote
    } else {
        HookCaptureDecision::PassThrough
    }
}

pub const fn is_paste_key_hid(hid_usage: u16) -> bool {
    hid_usage == 0x19
}

pub fn is_paste_forward_event(event: &ReliableInputEvent) -> bool {
    is_paste_forward_event_for_policy(event, ModifierMappingPolicy::Identity)
}

pub fn remap_hook_event_for_policy(
    event: ReliableInputEvent,
    policy: ModifierMappingPolicy,
) -> ReliableInputEvent {
    match event {
        ReliableInputEvent::Key {
            scancode,
            hid_usage,
            state,
            modifiers,
        } => {
            let mapped_hid = hid_usage.map(|hid| policy.remap_hid_usage(hid));
            ReliableInputEvent::Key {
                scancode: match (hid_usage, mapped_hid) {
                    (Some(raw), Some(mapped)) if raw != mapped => {
                        ghostdesk_ui::hid_to_wire_scancode(mapped)
                    }
                    _ => scancode,
                },
                hid_usage: mapped_hid,
                state,
                modifiers: policy.remap_modifier_flags(modifiers),
            }
        }
        other => other,
    }
}

pub fn is_paste_forward_event_for_policy(
    event: &ReliableInputEvent,
    policy: ModifierMappingPolicy,
) -> bool {
    matches!(
        event,
        ReliableInputEvent::Key {
            hid_usage: Some(hid),
            state: KeyState::Pressed,
            modifiers,
            ..
        } if is_paste_key_hid(*hid)
            && {
                let mapped = policy.remap_modifier_flags(*modifiers);
                mapped.contains(ModifierFlags::CTRL) || mapped.contains(ModifierFlags::META)
            }
    )
}

pub fn prepare_hook_event_for_policy(
    event: ReliableInputEvent,
    policy: ModifierMappingPolicy,
) -> (ReliableInputEvent, bool) {
    let pre_paste = is_paste_forward_event_for_policy(&event, policy);
    (remap_hook_event_for_policy(event, policy), pre_paste)
}
