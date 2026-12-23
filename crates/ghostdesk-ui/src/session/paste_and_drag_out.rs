//! @author kongweiguang

use ghostdesk_application::{MacKeyMapping, ModifierFlags, ModifierMappingPolicy};
use ghostdesk_domain::DeviceOs;
use gpui_kit::Keystroke;

use crate::session::input_bridge::{resolve_key_name_to_hid, to_modifier_flags};

pub const EDGE_DRAG_OUT_BAND_PX: f32 = 8.0;

pub const MIN_DRAG_OUT_TRAVEL_PX: f32 = 18.0;

pub fn is_remote_paste_keystroke(
    keystroke: &Keystroke,
    remote_os: Option<DeviceOs>,
    local_os: DeviceOs,
    mac_mapping: MacKeyMapping,
) -> bool {
    if resolve_key_name_to_hid(&keystroke.key) != Some(0x19) || keystroke.modifiers.function {
        return false;
    }
    let target_os = remote_os.unwrap_or(DeviceOs::Windows);
    let policy = ModifierMappingPolicy::for_os_pair(local_os, target_os, mac_mapping);
    let remapped = policy.remap_modifier_flags(to_modifier_flags(keystroke.modifiers));
    let non_shift_bits = remapped.0 & !ModifierFlags::SHIFT;
    match target_os {
        DeviceOs::MacOs => non_shift_bits == ModifierFlags::META,
        DeviceOs::Windows | DeviceOs::Linux | DeviceOs::Unknown => {
            non_shift_bits == ModifierFlags::CTRL
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeDragOutCheck {
    pub has_offered_files: bool,
    pub left_button_dragging: bool,
    pub already_triggered_this_drag: bool,
    pub drag_origin: (f32, f32),
    pub current_pos: (f32, f32),
    pub canvas_size: (f32, f32),
}

pub fn should_trigger_edge_drag_out(check: EdgeDragOutCheck) -> bool {
    if !check.has_offered_files || !check.left_button_dragging || check.already_triggered_this_drag
    {
        return false;
    }
    let (w, h) = check.canvas_size;
    if w <= EDGE_DRAG_OUT_BAND_PX * 3.0 || h <= EDGE_DRAG_OUT_BAND_PX * 3.0 {
        return false;
    }
    let (ox, oy) = check.drag_origin;
    let origin_in_interior = ox > EDGE_DRAG_OUT_BAND_PX
        && ox < (w - EDGE_DRAG_OUT_BAND_PX)
        && oy > EDGE_DRAG_OUT_BAND_PX
        && oy < (h - EDGE_DRAG_OUT_BAND_PX);
    if !origin_in_interior {
        return false;
    }
    let (cx, cy) = check.current_pos;
    let dx = cx - ox;
    let dy = cy - oy;
    let travel_sq = dx * dx + dy * dy;
    if travel_sq < MIN_DRAG_OUT_TRAVEL_PX * MIN_DRAG_OUT_TRAVEL_PX {
        return false;
    }
    cx <= EDGE_DRAG_OUT_BAND_PX
        || cy <= EDGE_DRAG_OUT_BAND_PX
        || cx >= (w - EDGE_DRAG_OUT_BAND_PX)
        || cy >= (h - EDGE_DRAG_OUT_BAND_PX)
}
