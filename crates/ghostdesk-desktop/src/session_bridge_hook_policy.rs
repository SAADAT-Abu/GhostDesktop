//! @author kongweiguang

use std::sync::atomic::{AtomicU8, Ordering};

use ghostdesk_application::{MacKeyMapping, MacModifierTarget, ModifierMappingPolicy};
use ghostdesk_domain::DeviceOs;
use ghostdesk_ui::current_local_os;

use crate::viewer_session::LiveViewerSession;

const POLICY_DIRECTION_IDENTITY: u8 = 0;
const POLICY_DIRECTION_TO_MACOS: u8 = 1;
const POLICY_DIRECTION_FROM_MACOS: u8 = 2;

const MAC_MAPPING_BITS: u8 = 0b0011_1111;

const fn mac_target_code(target: MacModifierTarget) -> u8 {
    match target {
        MacModifierTarget::Command => 0,
        MacModifierTarget::Option => 1,
        MacModifierTarget::Control => 2,
    }
}

const fn mac_target_from_code(code: u8) -> MacModifierTarget {
    match code {
        1 => MacModifierTarget::Option,
        2 => MacModifierTarget::Control,
        _ => MacModifierTarget::Command,
    }
}

const fn encode_mac_key_mapping(mapping: MacKeyMapping) -> u8 {
    mac_target_code(mapping.win_key)
        | (mac_target_code(mapping.alt_key) << 2)
        | (mac_target_code(mapping.ctrl_key) << 4)
}

const fn decode_mac_key_mapping(bits: u8) -> MacKeyMapping {
    MacKeyMapping {
        win_key: mac_target_from_code(bits & 0b11),
        alt_key: mac_target_from_code((bits >> 2) & 0b11),
        ctrl_key: mac_target_from_code((bits >> 4) & 0b11),
    }
}

const fn encode_modifier_policy(policy: ModifierMappingPolicy) -> u8 {
    match policy {
        ModifierMappingPolicy::Identity => POLICY_DIRECTION_IDENTITY,
        ModifierMappingPolicy::ToMacOs(mapping) => {
            (POLICY_DIRECTION_TO_MACOS << 6) | encode_mac_key_mapping(mapping)
        }
        ModifierMappingPolicy::FromMacOs(mapping) => {
            (POLICY_DIRECTION_FROM_MACOS << 6) | encode_mac_key_mapping(mapping)
        }
    }
}

const fn decode_modifier_policy(code: u8) -> ModifierMappingPolicy {
    let mapping = decode_mac_key_mapping(code & MAC_MAPPING_BITS);
    match code >> 6 {
        POLICY_DIRECTION_TO_MACOS => ModifierMappingPolicy::ToMacOs(mapping),
        POLICY_DIRECTION_FROM_MACOS => ModifierMappingPolicy::FromMacOs(mapping),
        _ => ModifierMappingPolicy::Identity,
    }
}

pub fn session_modifier_policy(session: &LiveViewerSession) -> ModifierMappingPolicy {
    ModifierMappingPolicy::for_os_pair(
        current_local_os(),
        session.snapshot().remote_os.unwrap_or(DeviceOs::Unknown),
        session.mac_key_mapping(),
    )
}

#[derive(Debug)]
pub struct HookModifierPolicySnapshot {
    encoded: AtomicU8,
}

impl HookModifierPolicySnapshot {
    pub fn new(policy: ModifierMappingPolicy) -> Self {
        Self {
            encoded: AtomicU8::new(encode_modifier_policy(policy)),
        }
    }

    pub fn store(&self, policy: ModifierMappingPolicy) {
        self.encoded
            .store(encode_modifier_policy(policy), Ordering::Release);
    }

    pub fn load(&self) -> ModifierMappingPolicy {
        decode_modifier_policy(self.encoded.load(Ordering::Acquire))
    }
}
