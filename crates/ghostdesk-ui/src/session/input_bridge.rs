//! @author kongweiguang

use std::collections::HashMap;

use ghostdesk_application::{
    KeyState, MacKeyMapping, ModifierMappingPolicy, MouseButton as ProtocolMouseButton,
    NormalizedCoord, ReliableInputEvent, hid,
};
use ghostdesk_domain::{AccessMode, DeviceOs};
use gpui_kit::{Keystroke, Modifiers};

#[path = "input_gesture.rs"]
mod gesture;
#[path = "input_keymap.rs"]
mod keymap;
pub use gesture::{MAX_PINCH_STEPS_PER_EVENT, PINCH_MICRO_STEPS_PER_UNIT};
pub use keymap::{
    LOCAL_CAPTURE_KEY_CONTEXT, REMOTE_APP_CAPTURED_KEY_CONTEXT, REMOTE_APP_KEY_CONTEXT,
    REMOTE_CANVAS_CAPTURED_KEY_CONTEXT, REMOTE_CANVAS_KEY_CONTEXT, REMOTE_TERMINAL_KEY_CONTEXT,
    bind_remote_passthrough_keys, current_local_os, format_local_shortcut, format_shortcut_for_os,
    hid_to_wire_scancode, is_modifier_hid, key_name_to_scancode, map_mouse_button,
    remote_passthrough_key_bindings, resolve_key_name_to_hid, settings_shortcut_labels_for_os,
    to_modifier_flags,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum LocalShortcutAction {
    ToggleFullscreen,
    PrevDisplay,
    NextDisplay,
    ToggleControlCenter,
    ToggleCursorMode,
    ToggleHideFullscreenStrip,
    ToggleTelemetryHud,
    SendCtrlAltDel,
    ToggleMiniWindow,
    OpenRemoteTerminal,
    ToggleViewOnly,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyDispatchOutcome {
    LocalShortcut {
        action: LocalShortcutAction,
        pre_events: Vec<ReliableInputEvent>,
    },
    RemoteEvents(Vec<ReliableInputEvent>),
    Ignored,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TrackedKey {
    pub(super) scancode: u32,
    pub(super) hid_usage: u16,
}

const MOD_SLOT_CTRL: usize = 0;
const MOD_SLOT_ALT: usize = 1;
const MOD_SLOT_SHIFT: usize = 2;
const MOD_SLOT_META: usize = 3;

#[derive(Clone, Debug)]
pub struct InputBridge {
    pub(super) capturing: bool,
    pub(super) local_os: DeviceOs,
    pub(super) remote_os: DeviceOs,
    pub(super) mac_key_mapping: MacKeyMapping,
    pub(super) modifiers: Modifiers,
    pub(super) pressed_modifier_hids: [Option<TrackedKey>; 4],
    pub(super) pressed_keys: HashMap<u16, TrackedKey>,
    pub(super) cmd_held_keys: Vec<u16>,
    pub(super) pressed_mouse_buttons: HashMap<ProtocolMouseButton, u16>,
    pub(super) last_pointer: Option<NormalizedCoord>,
    pub(super) last_window_cursor: Option<(f32, f32)>,
    pub(super) pinch_accumulator: f32,
    pub(super) synthetic_pinch_modifier: Option<TrackedKey>,
    pub(super) wheel_accumulator: crate::WheelDeltaAccumulator,
}

impl Default for InputBridge {
    fn default() -> Self {
        Self::with_local_os(current_local_os())
    }
}

impl InputBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_local_os(local_os: DeviceOs) -> Self {
        Self {
            capturing: false,
            local_os,
            remote_os: DeviceOs::Unknown,
            mac_key_mapping: MacKeyMapping::default(),
            modifiers: Modifiers::none(),
            pressed_modifier_hids: [None; 4],
            pressed_keys: HashMap::new(),
            cmd_held_keys: Vec::new(),
            pressed_mouse_buttons: HashMap::new(),
            last_pointer: None,
            last_window_cursor: None,
            pinch_accumulator: 0.0,
            synthetic_pinch_modifier: None,
            wheel_accumulator: crate::WheelDeltaAccumulator::new(),
        }
    }

    pub fn set_capturing(&mut self, capturing: bool) {
        self.capturing = capturing;
    }

    pub const fn is_capturing(&self) -> bool {
        self.capturing
    }

    pub const fn should_forward_system_shortcuts(&self) -> bool {
        self.capturing
    }

    pub const fn local_os(&self) -> DeviceOs {
        self.local_os
    }

    pub fn set_remote_os(&mut self, remote_os: Option<DeviceOs>) {
        self.remote_os = remote_os.unwrap_or(DeviceOs::Unknown);
    }

    pub const fn remote_os(&self) -> DeviceOs {
        self.remote_os
    }

    pub fn set_mac_key_mapping(&mut self, mapping: MacKeyMapping) {
        self.mac_key_mapping = mapping;
    }

    pub const fn mac_key_mapping(&self) -> MacKeyMapping {
        self.mac_key_mapping
    }

    pub const fn modifier_policy(&self) -> ModifierMappingPolicy {
        ModifierMappingPolicy::for_os_pair(self.local_os, self.remote_os, self.mac_key_mapping)
    }

    pub const fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    pub fn tracked_key_count(&self) -> usize {
        self.pressed_keys.len()
    }

    pub const fn last_pointer(&self) -> Option<NormalizedCoord> {
        self.last_pointer
    }

    pub fn match_local_shortcut(keystroke: &Keystroke) -> Option<LocalShortcutAction> {
        let m = keystroke.modifiers;
        let raw_hid = resolve_key_name_to_hid(&keystroke.key)?;
        if !m.control && m.alt && m.shift && !m.platform && !m.function {
            return (raw_hid == 0x19).then_some(LocalShortcutAction::ToggleViewOnly);
        }
        if !(m.control && m.alt && !m.shift && !m.platform && !m.function) {
            return None;
        }
        Self::ctrl_alt_action_for_hid(raw_hid)
    }

    pub const fn ctrl_alt_action_for_hid(raw_hid: u16) -> Option<LocalShortcutAction> {
        match raw_hid {
            0x09 | 0x44 => Some(LocalShortcutAction::ToggleFullscreen), // F / F11
            0x50 | 0x2F => Some(LocalShortcutAction::PrevDisplay),      // Left / [
            0x4F | 0x30 => Some(LocalShortcutAction::NextDisplay),      // Right / ]
            0x10 => Some(LocalShortcutAction::ToggleControlCenter),     // M
            0x28 | 0x58 => Some(LocalShortcutAction::ToggleCursorMode), // Enter / NumpadEnter
            0x0A => Some(LocalShortcutAction::ToggleHideFullscreenStrip), // G
            0x0B => Some(LocalShortcutAction::ToggleTelemetryHud),      // H
            0x18 => Some(LocalShortcutAction::ToggleMiniWindow),        // U
            0x17 => Some(LocalShortcutAction::OpenRemoteTerminal),      // T
            0x4D | 0x48 | 0x2A | 0x4C => Some(LocalShortcutAction::SendCtrlAltDel), // End / Pause / Backspace / Delete
            _ => None,
        }
    }

    pub fn match_remote_app_local_shortcut(keystroke: &Keystroke) -> Option<LocalShortcutAction> {
        let m = keystroke.modifiers;
        if !(m.control && m.alt && !m.shift && !m.platform && !m.function) {
            return None;
        }
        let raw_hid = resolve_key_name_to_hid(&keystroke.key)?;
        match raw_hid {
            0x10 => Some(LocalShortcutAction::ToggleControlCenter),
            0x09 | 0x44 => Some(LocalShortcutAction::ToggleFullscreen),
            _ => None,
        }
    }

    pub fn release_for_local_shortcut(
        &mut self,
        access_mode: AccessMode,
        streaming: bool,
    ) -> Vec<ReliableInputEvent> {
        if streaming && access_mode == AccessMode::FullControl {
            self.release_all_for_guard()
        } else {
            self.clear_local_tracking();
            Vec::new()
        }
    }

    pub fn on_key_down(
        &mut self,
        keystroke: &Keystroke,
        access_mode: AccessMode,
        streaming: bool,
        prefer_character_input: bool,
    ) -> KeyDispatchOutcome {
        self.on_key_down_inner(
            keystroke,
            access_mode,
            streaming,
            prefer_character_input,
            true,
        )
    }

    pub fn on_key_down_remote_app(
        &mut self,
        keystroke: &Keystroke,
        access_mode: AccessMode,
        streaming: bool,
        prefer_character_input: bool,
    ) -> KeyDispatchOutcome {
        self.on_key_down_inner(
            keystroke,
            access_mode,
            streaming,
            prefer_character_input,
            false,
        )
    }

    fn on_key_down_inner(
        &mut self,
        keystroke: &Keystroke,
        access_mode: AccessMode,
        streaming: bool,
        prefer_character_input: bool,
        allow_desktop_local_shortcuts: bool,
    ) -> KeyDispatchOutcome {
        if allow_desktop_local_shortcuts && let Some(action) = Self::match_local_shortcut(keystroke)
        {
            let pre_events = self.release_for_local_shortcut(access_mode, streaming);
            return KeyDispatchOutcome::LocalShortcut { action, pre_events };
        }

        if !streaming || access_mode == AccessMode::ViewOnly {
            return KeyDispatchOutcome::Ignored;
        }

        if prefer_character_input
            && let Some(text) = keystroke.key_char.as_deref()
            && !text.is_empty()
        {
            let mut events = self.drain_synthetic_pinch_modifier();
            events.push(ReliableInputEvent::UnicodeText {
                text: text.to_owned(),
            });
            return KeyDispatchOutcome::RemoteEvents(events);
        }

        let Some(raw_hid) = resolve_key_name_to_hid(&keystroke.key) else {
            let m = keystroke.modifiers;
            if !m.control && !m.alt && !m.platform && !m.function {
                let fallback_text = keystroke
                    .key_char
                    .as_deref()
                    .filter(|s| {
                        !s.is_empty() && !s.is_ascii() && s.chars().all(|ch| !ch.is_control())
                    })
                    .or_else(|| {
                        let mut chars = keystroke.key.chars();
                        match (chars.next(), chars.next()) {
                            (Some(ch), None) if !ch.is_ascii() && !ch.is_control() => {
                                Some(keystroke.key.as_str())
                            }
                            _ => None,
                        }
                    });
                if let Some(text) = fallback_text {
                    let mut events = self.drain_synthetic_pinch_modifier();
                    events.push(ReliableInputEvent::UnicodeText {
                        text: text.to_owned(),
                    });
                    return KeyDispatchOutcome::RemoteEvents(events);
                }
            }
            return KeyDispatchOutcome::Ignored;
        };
        let mut events = self.drain_synthetic_pinch_modifier();
        let policy = self.modifier_policy();
        let mapped_hid = policy.remap_hid_usage(raw_hid);
        let scancode = hid_to_wire_scancode(mapped_hid);
        let mapped_flags = self.effective_mapped_flags(keystroke.modifiers, policy);

        self.pressed_keys.insert(
            raw_hid,
            TrackedKey {
                scancode,
                hid_usage: mapped_hid,
            },
        );

        if self.local_os == DeviceOs::MacOs
            && (keystroke.modifiers.platform || self.modifiers.platform)
            && !is_modifier_hid(raw_hid)
            && !self.cmd_held_keys.contains(&raw_hid)
        {
            self.cmd_held_keys.push(raw_hid);
        }

        events.push(ReliableInputEvent::Key {
            scancode,
            hid_usage: Some(mapped_hid),
            state: KeyState::Pressed,
            modifiers: mapped_flags,
        });
        KeyDispatchOutcome::RemoteEvents(events)
    }

    pub fn on_key_up(
        &mut self,
        keystroke: &Keystroke,
        access_mode: AccessMode,
    ) -> Option<ReliableInputEvent> {
        let raw_hid = resolve_key_name_to_hid(&keystroke.key)?;
        self.cmd_held_keys.retain(|&h| h != raw_hid);
        let tracked = self.pressed_keys.remove(&raw_hid)?;
        if access_mode == AccessMode::ViewOnly {
            return None;
        }
        let policy = self.modifier_policy();
        let mapped_flags = self.effective_mapped_flags(keystroke.modifiers, policy);
        Some(ReliableInputEvent::Key {
            scancode: tracked.scancode,
            hid_usage: Some(tracked.hid_usage),
            state: KeyState::Released,
            modifiers: mapped_flags,
        })
    }

    pub fn on_modifiers_changed(
        &mut self,
        next: Modifiers,
        access_mode: AccessMode,
    ) -> Vec<ReliableInputEvent> {
        self.on_modifiers_changed_inner(next, access_mode, true)
    }

    pub fn on_modifiers_changed_release_only(
        &mut self,
        next: Modifiers,
        access_mode: AccessMode,
    ) -> Vec<ReliableInputEvent> {
        self.on_modifiers_changed_inner(next, access_mode, false)
    }

    fn on_modifiers_changed_inner(
        &mut self,
        next: Modifiers,
        access_mode: AccessMode,
        allow_press: bool,
    ) -> Vec<ReliableInputEvent> {
        let old = self.modifiers;
        self.modifiers = next;

        if access_mode == AccessMode::ViewOnly {
            if !next.platform {
                self.cmd_held_keys.clear();
            }
            self.pinch_accumulator = 0.0;
            self.synthetic_pinch_modifier = None;
            return Vec::new();
        }

        let policy = self.modifier_policy();
        let mut events = Vec::new();

        if self.synthetic_pinch_modifier.is_some() && next.control != old.control {
            if next.control {
                self.synthetic_pinch_modifier = None;
            } else {
                events.extend(self.release_synthetic_pinch_modifier());
            }
        }

        if self.local_os == DeviceOs::MacOs
            && old.platform
            && !next.platform
            && !self.cmd_held_keys.is_empty()
        {
            let release_flags = self.effective_mapped_flags(next, policy);
            let pending: Vec<u16> = self.cmd_held_keys.drain(..).rev().collect();
            for raw_hid in pending {
                if let Some(tracked) = self.pressed_keys.remove(&raw_hid) {
                    events.push(ReliableInputEvent::Key {
                        scancode: tracked.scancode,
                        hid_usage: Some(tracked.hid_usage),
                        state: KeyState::Released,
                        modifiers: release_flags,
                    });
                }
            }
        }

        let mapped_flags = self.effective_mapped_flags(next, policy);

        let release_slots = [
            (
                MOD_SLOT_META,
                old.platform,
                next.platform,
                hid::usage::META_LEFT,
            ),
            (
                MOD_SLOT_SHIFT,
                old.shift,
                next.shift,
                hid::usage::SHIFT_LEFT,
            ),
            (MOD_SLOT_ALT, old.alt, next.alt, hid::usage::ALT_LEFT),
            (
                MOD_SLOT_CTRL,
                old.control,
                next.control,
                hid::usage::CONTROL_LEFT,
            ),
        ];
        for (slot, was, is, raw_hid) in release_slots {
            if was && !is {
                self.push_modifier_release(slot, raw_hid, policy, mapped_flags, &mut events);
            }
        }

        let press_slots = [
            (
                MOD_SLOT_CTRL,
                old.control,
                next.control,
                hid::usage::CONTROL_LEFT,
            ),
            (MOD_SLOT_ALT, old.alt, next.alt, hid::usage::ALT_LEFT),
            (
                MOD_SLOT_SHIFT,
                old.shift,
                next.shift,
                hid::usage::SHIFT_LEFT,
            ),
            (
                MOD_SLOT_META,
                old.platform,
                next.platform,
                hid::usage::META_LEFT,
            ),
        ];
        if allow_press {
            for (slot, was, is, raw_hid) in press_slots {
                if !was && is {
                    self.push_modifier_press(slot, raw_hid, policy, mapped_flags, &mut events);
                }
            }
        }

        events
    }

    pub fn on_focus_lost(&mut self, access_mode: AccessMode) -> Vec<ReliableInputEvent> {
        self.capturing = false;
        self.last_window_cursor = None;
        self.wheel_accumulator.reset();
        if access_mode == AccessMode::ViewOnly {
            self.clear_local_tracking();
            return Vec::new();
        }
        self.release_all_for_guard()
    }

    pub fn reset_wheel_accumulator(&mut self) {
        self.wheel_accumulator.reset();
    }
}
