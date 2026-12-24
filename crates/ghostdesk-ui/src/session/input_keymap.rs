//! @author kongweiguang

use ghostdesk_application::{
    KeyState, ModifierFlags, ModifierMappingPolicy, MouseButton as ProtocolMouseButton,
    ReliableInputEvent, hid,
};
use ghostdesk_domain::DeviceOs;
use gpui_kit::{Modifiers, MouseButton as GpuiMouseButton, NavigationDirection};

use super::{InputBridge, LocalShortcutAction, TrackedKey};

pub const LOCAL_CAPTURE_KEY_CONTEXT: &str = "GhostDeskRemoteCaptured";
pub const REMOTE_CANVAS_KEY_CONTEXT: &str = "GhostDeskRemoteCanvas";
pub const REMOTE_CANVAS_CAPTURED_KEY_CONTEXT: &str =
    "GhostDeskRemoteCanvas GhostDeskRemoteCaptured";
pub const REMOTE_APP_KEY_CONTEXT: &str = "GhostDeskRemoteAppCanvas";
pub const REMOTE_APP_CAPTURED_KEY_CONTEXT: &str =
    "GhostDeskRemoteAppCanvas GhostDeskRemoteCaptured";
pub const REMOTE_TERMINAL_KEY_CONTEXT: &str = "GhostDeskRemoteTerminal";

pub fn remote_passthrough_key_bindings() -> Vec<gpui_pre::KeyBinding> {
    use gpui_pre::{KeyBinding, NoAction};
    #[cfg(target_os = "macos")]
    let copy_key = "cmd-c";
    #[cfg(not(target_os = "macos"))]
    let copy_key = "ctrl-c";
    [
        REMOTE_CANVAS_KEY_CONTEXT,
        REMOTE_TERMINAL_KEY_CONTEXT,
        REMOTE_APP_KEY_CONTEXT,
    ]
    .into_iter()
    .flat_map(|context| {
        ["tab", "shift-tab", copy_key].map(|key| KeyBinding::new(key, NoAction, Some(context)))
    })
    .collect()
}

pub fn bind_remote_passthrough_keys(cx: &mut gpui_pre::App) {
    cx.bind_keys(remote_passthrough_key_bindings());
}

pub const fn current_local_os() -> DeviceOs {
    #[cfg(target_os = "windows")]
    {
        DeviceOs::Windows
    }
    #[cfg(target_os = "macos")]
    {
        DeviceOs::MacOs
    }
    #[cfg(target_os = "linux")]
    {
        DeviceOs::Linux
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        DeviceOs::Unknown
    }
}

pub const fn format_shortcut_for_os(action: LocalShortcutAction, os: DeviceOs) -> &'static str {
    match (os, action) {
        (DeviceOs::MacOs, LocalShortcutAction::ToggleFullscreen) => "⌃⌥F",
        (DeviceOs::MacOs, LocalShortcutAction::PrevDisplay) => "⌃⌥←",
        (DeviceOs::MacOs, LocalShortcutAction::NextDisplay) => "⌃⌥→",
        (DeviceOs::MacOs, LocalShortcutAction::ToggleControlCenter) => "⌃⌥M",
        (DeviceOs::MacOs, LocalShortcutAction::ToggleCursorMode) => "⌃⌥↩",
        (DeviceOs::MacOs, LocalShortcutAction::ToggleHideFullscreenStrip) => "⌃⌥G",
        (DeviceOs::MacOs, LocalShortcutAction::ToggleTelemetryHud) => "⌃⌥H",
        (DeviceOs::MacOs, LocalShortcutAction::SendCtrlAltDel) => "⌃⌥⌫",
        (DeviceOs::MacOs, LocalShortcutAction::ToggleMiniWindow) => "⌃⌥U",
        (DeviceOs::MacOs, LocalShortcutAction::OpenRemoteTerminal) => "⌃⌥T",
        (DeviceOs::MacOs, LocalShortcutAction::ToggleViewOnly) => "⌥⇧V",
        (DeviceOs::Linux, LocalShortcutAction::PrevDisplay) => "Ctrl+Alt+← / [",
        (DeviceOs::Linux, LocalShortcutAction::NextDisplay) => "Ctrl+Alt+→ / ]",
        (_, LocalShortcutAction::ToggleFullscreen) => "Ctrl+Alt+F",
        (_, LocalShortcutAction::PrevDisplay) => "Ctrl+Alt+←",
        (_, LocalShortcutAction::NextDisplay) => "Ctrl+Alt+→",
        (_, LocalShortcutAction::ToggleControlCenter) => "Ctrl+Alt+M",
        (_, LocalShortcutAction::ToggleCursorMode) => "Ctrl+Alt+Enter",
        (_, LocalShortcutAction::ToggleHideFullscreenStrip) => "Ctrl+Alt+G",
        (_, LocalShortcutAction::ToggleTelemetryHud) => "Ctrl+Alt+H",
        (_, LocalShortcutAction::SendCtrlAltDel) => "Ctrl+Alt+End",
        (_, LocalShortcutAction::ToggleMiniWindow) => "Ctrl+Alt+U",
        (_, LocalShortcutAction::OpenRemoteTerminal) => "Ctrl+Alt+T",
        (_, LocalShortcutAction::ToggleViewOnly) => "Alt+Shift+V",
    }
}

pub const fn format_local_shortcut(action: LocalShortcutAction) -> &'static str {
    format_shortcut_for_os(action, current_local_os())
}

pub const fn settings_shortcut_labels_for_os(os: DeviceOs) -> [(&'static str, &'static str); 10] {
    match os {
        DeviceOs::MacOs => [
            ("Open / close control center", "⌃⌥M"),
            ("Lock / unlock game mouse", "⌃⌥↩"),
            ("Switch to previous / next screen", "⌃⌥← / →"),
            ("Compact mini window mode", "⌃⌥U"),
            ("Open remote terminal", "⌃⌥T"),
            ("Read-only view mode", "⌥⇧V"),
            ("Show / hide performance overlay", "⌃⌥H"),
            ("Hide the full-screen top bar", "⌃⌥G"),
            ("Send Ctrl+Alt+Del", "⌃⌥⌫"),
            ("Toggle exclusive full screen", "⌃⌥F / F11"),
        ],
        DeviceOs::Linux => [
            ("Open / close control center", "Ctrl + Alt + M"),
            ("Lock / unlock game mouse", "Ctrl + Alt + Enter"),
            (
                "Switch to previous / next screen",
                "Ctrl + Alt + ← / → or [ / ]",
            ),
            ("Compact mini window mode", "Ctrl + Alt + U"),
            ("Open remote terminal", "Ctrl + Alt + T"),
            ("Read-only view mode", "Alt + Shift + V"),
            ("Show / hide performance overlay", "Ctrl + Alt + H"),
            ("Hide the full-screen top bar", "Ctrl + Alt + G"),
            ("Send Ctrl+Alt+Del", "Ctrl + Alt + End"),
            ("Toggle exclusive full screen", "Ctrl + Alt + F / F11"),
        ],
        DeviceOs::Windows | DeviceOs::Unknown => [
            ("Open / close control center", "Ctrl + Alt + M"),
            ("Lock / unlock game mouse", "Ctrl + Alt + Enter"),
            ("Switch to previous / next screen", "Ctrl + Alt + ← / →"),
            ("Compact mini window mode", "Ctrl + Alt + U"),
            ("Open remote terminal", "Ctrl + Alt + T"),
            ("Read-only view mode", "Alt + Shift + V"),
            ("Show / hide performance overlay", "Ctrl + Alt + H"),
            ("Hide the full-screen top bar", "Ctrl + Alt + G"),
            ("Send Ctrl+Alt+Del", "Ctrl + Alt + End"),
            ("Toggle exclusive full screen", "Ctrl + Alt + F / F11"),
        ],
    }
}

pub fn to_modifier_flags(modifiers: Modifiers) -> ModifierFlags {
    let mut flags = ModifierFlags::default();
    if modifiers.shift {
        flags = flags.with(ModifierFlags::SHIFT);
    }
    if modifiers.control {
        flags = flags.with(ModifierFlags::CTRL);
    }
    if modifiers.alt {
        flags = flags.with(ModifierFlags::ALT);
    }
    if modifiers.platform {
        flags = flags.with(ModifierFlags::META);
    }
    flags
}

pub const fn map_mouse_button(button: GpuiMouseButton) -> ProtocolMouseButton {
    match button {
        GpuiMouseButton::Left => ProtocolMouseButton::Left,
        GpuiMouseButton::Right => ProtocolMouseButton::Right,
        GpuiMouseButton::Middle => ProtocolMouseButton::Middle,
        GpuiMouseButton::Navigate(NavigationDirection::Back) => ProtocolMouseButton::Back,
        GpuiMouseButton::Navigate(NavigationDirection::Forward) => ProtocolMouseButton::Forward,
    }
}

pub const fn is_modifier_hid(hid_usage: u16) -> bool {
    hid_usage >= hid::usage::CONTROL_LEFT && hid_usage <= hid::usage::META_RIGHT
}

pub fn hid_to_wire_scancode(hid_usage: u16) -> u32 {
    hid::hid_to_win_scancode(hid_usage)
        .map(|sc| sc.to_wire_scancode())
        .unwrap_or(0)
}

pub fn resolve_key_name_to_hid(key_name: &str) -> Option<u16> {
    if let Some(code) = hid::key_name_to_hid(key_name) {
        return Some(code);
    }
    let compact: String = key_name
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-' && !ch.is_ascii_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    if let Some(code) = hid::key_name_to_hid(&compact) {
        return Some(code);
    }
    let extra = match compact.as_str() {
        "leftcontrol" | "leftctrl" => hid::usage::CONTROL_LEFT,
        "rightcontrol" | "rightctrl" => hid::usage::CONTROL_RIGHT,
        "leftshift" => hid::usage::SHIFT_LEFT,
        "rightshift" => hid::usage::SHIFT_RIGHT,
        "leftalt" | "leftoption" => hid::usage::ALT_LEFT,
        "rightalt" | "rightoption" => hid::usage::ALT_RIGHT,
        "leftmeta" | "leftwin" | "leftsuper" | "leftcommand" | "leftcmd" => hid::usage::META_LEFT,
        "rightmeta" | "rightwin" | "rightsuper" | "rightcommand" | "rightcmd" => {
            hid::usage::META_RIGHT
        }
        "pausebreak" => hid::usage::PAUSE,
        "numpaddot" => 0x63,
        "numpadplus" => 0x57,
        "numpadminus" => 0x56,
        "numpadstar" => 0x55,
        "numpadslash" => 0x54,
        _ => return None,
    };
    Some(extra)
}

pub fn key_name_to_scancode(key_name: &str) -> Option<u32> {
    let hid_usage = resolve_key_name_to_hid(key_name)?;
    hid::hid_to_win_scancode(hid_usage).map(|sc| sc.to_wire_scancode())
}

impl InputBridge {
    pub(super) fn effective_mapped_flags(
        &self,
        modifiers: Modifiers,
        policy: ModifierMappingPolicy,
    ) -> ModifierFlags {
        policy.remap_modifier_flags(to_modifier_flags(modifiers))
    }

    pub(super) fn push_modifier_press(
        &mut self,
        slot: usize,
        raw_hid: u16,
        policy: ModifierMappingPolicy,
        mapped_flags: ModifierFlags,
        events: &mut Vec<ReliableInputEvent>,
    ) {
        let mapped_hid = policy.remap_hid_usage(raw_hid);
        let scancode = hid_to_wire_scancode(mapped_hid);
        self.pressed_modifier_hids[slot] = Some(TrackedKey {
            scancode,
            hid_usage: mapped_hid,
        });
        events.push(ReliableInputEvent::Key {
            scancode,
            hid_usage: Some(mapped_hid),
            state: KeyState::Pressed,
            modifiers: mapped_flags,
        });
    }

    pub(super) fn push_modifier_release(
        &mut self,
        slot: usize,
        fallback_raw_hid: u16,
        policy: ModifierMappingPolicy,
        mapped_flags: ModifierFlags,
        events: &mut Vec<ReliableInputEvent>,
    ) {
        let tracked = self.pressed_modifier_hids[slot].take().unwrap_or_else(|| {
            let mapped_hid = policy.remap_hid_usage(fallback_raw_hid);
            TrackedKey {
                scancode: hid_to_wire_scancode(mapped_hid),
                hid_usage: mapped_hid,
            }
        });
        events.push(ReliableInputEvent::Key {
            scancode: tracked.scancode,
            hid_usage: Some(tracked.hid_usage),
            state: KeyState::Released,
            modifiers: mapped_flags,
        });
    }

    pub(super) fn clear_local_tracking(&mut self) {
        self.pressed_keys.clear();
        self.pressed_mouse_buttons.clear();
        self.cmd_held_keys.clear();
        self.pressed_modifier_hids = [None; 4];
        self.modifiers = Modifiers::none();
        self.pinch_accumulator = 0.0;
        self.synthetic_pinch_modifier = None;
        self.wheel_accumulator.reset();
    }

    pub(super) fn release_all_for_guard(&mut self) -> Vec<ReliableInputEvent> {
        let mut mouse_held: Vec<(ProtocolMouseButton, u16)> =
            self.pressed_mouse_buttons.drain().collect();
        mouse_held.sort_by_key(|(btn, _)| *btn as u8);
        let mut tracked: Vec<(u16, TrackedKey)> = self.pressed_keys.drain().collect();
        tracked.sort_by(|(hid_a, key_a), (hid_b, key_b)| {
            is_modifier_hid(key_a.hid_usage)
                .cmp(&is_modifier_hid(key_b.hid_usage))
                .then_with(|| hid_a.cmp(hid_b))
        });
        let mut events = Vec::with_capacity(mouse_held.len() + tracked.len() + 1);
        for (button, display_id) in mouse_held {
            events.push(ReliableInputEvent::MouseButton {
                button,
                state: KeyState::Released,
                display_id,
                pos: self.last_pointer,
            });
        }
        for (_, key) in tracked {
            events.push(ReliableInputEvent::Key {
                scancode: key.scancode,
                hid_usage: Some(key.hid_usage),
                state: KeyState::Released,
                modifiers: ModifierFlags::default(),
            });
        }
        self.cmd_held_keys.clear();
        self.pressed_modifier_hids = [None; 4];
        self.modifiers = Modifiers::none();
        self.pinch_accumulator = 0.0;
        self.synthetic_pinch_modifier = None;
        self.wheel_accumulator.reset();
        events.push(ReliableInputEvent::ReleaseAllModifiers);
        events
    }
}
