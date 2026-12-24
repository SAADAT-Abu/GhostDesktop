//! @author kongweiguang

use std::time::Instant;

use ghostdesk_application::{KeyState, ModifierFlags, NormalizedCoord, ReliableInputEvent, hid};
use ghostdesk_domain::AccessMode;
use gpui_kit::{Modifiers, MouseButton as GpuiMouseButton, ScrollDelta, TouchPhase};

use super::{InputBridge, TrackedKey, hid_to_wire_scancode, map_mouse_button};
use crate::WheelSystemScrollScale;

pub const PINCH_MICRO_STEPS_PER_UNIT: f32 = 600.0;

pub const MAX_PINCH_STEPS_PER_EVENT: i16 = 360;

impl InputBridge {
    pub fn on_mouse_move(
        &mut self,
        coord: NormalizedCoord,
        access_mode: AccessMode,
    ) -> Option<NormalizedCoord> {
        self.last_pointer = Some(coord);
        if access_mode == AccessMode::ViewOnly {
            return None;
        }
        Some(coord)
    }

    pub fn reset_relative_anchor(&mut self) {
        self.last_window_cursor = None;
    }

    pub fn on_relative_mouse_move(
        &mut self,
        x: f32,
        y: f32,
        access_mode: AccessMode,
    ) -> Option<(i16, i16)> {
        if access_mode == AccessMode::ViewOnly || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let Some((prev_x, prev_y)) = self.last_window_cursor else {
            self.last_window_cursor = Some((x, y));
            return None;
        };
        self.last_window_cursor = Some((x, y));
        let dx = (x - prev_x)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        let dy = (y - prev_y)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        if dx == 0 && dy == 0 {
            return None;
        }
        Some((dx, dy))
    }

    pub fn on_mouse_button(
        &mut self,
        button: GpuiMouseButton,
        state: KeyState,
        display_id: u16,
        coord: Option<NormalizedCoord>,
        access_mode: AccessMode,
    ) -> Option<ReliableInputEvent> {
        if let Some(pos) = coord {
            self.last_pointer = Some(pos);
        }
        let proto_button = map_mouse_button(button);
        if access_mode == AccessMode::ViewOnly {
            if state == KeyState::Released {
                self.pressed_mouse_buttons.remove(&proto_button);
            }
            return None;
        }
        let (effective_display_id, effective_pos) = match state {
            KeyState::Pressed => {
                let pos = coord?;
                self.pressed_mouse_buttons.insert(proto_button, display_id);
                (display_id, pos)
            }
            KeyState::Released => {
                let pressed_display = self.pressed_mouse_buttons.remove(&proto_button)?;
                (pressed_display, coord.or(self.last_pointer)?)
            }
        };
        Some(ReliableInputEvent::MouseButton {
            button: proto_button,
            state,
            display_id: effective_display_id,
            pos: Some(effective_pos),
        })
    }

    pub fn on_pinch(
        &mut self,
        delta: f32,
        phase: TouchPhase,
        access_mode: AccessMode,
        streaming: bool,
    ) -> Vec<ReliableInputEvent> {
        if !streaming || access_mode == AccessMode::ViewOnly {
            self.pinch_accumulator = 0.0;
            self.synthetic_pinch_modifier = None;
            return Vec::new();
        }

        match phase {
            TouchPhase::Started => {
                self.pinch_accumulator = 0.0;
                self.release_synthetic_pinch_modifier()
            }
            TouchPhase::Moved => {
                if !delta.is_finite() || delta == 0.0 {
                    return Vec::new();
                }
                self.pinch_accumulator += delta * PINCH_MICRO_STEPS_PER_UNIT;
                let whole = self.pinch_accumulator.trunc();
                if whole == 0.0 {
                    return Vec::new();
                }
                self.pinch_accumulator -= whole;
                let steps = whole.clamp(
                    -f32::from(MAX_PINCH_STEPS_PER_EVENT),
                    f32::from(MAX_PINCH_STEPS_PER_EVENT),
                ) as i16;
                if steps == 0 {
                    return Vec::new();
                }

                let mut events = Vec::with_capacity(2);
                let ctrl_held_physically = self.modifiers.control;
                if !ctrl_held_physically && self.synthetic_pinch_modifier.is_none() {
                    let tracked = self.build_pinch_zoom_modifier_key();
                    self.synthetic_pinch_modifier = Some(tracked);
                    events.push(ReliableInputEvent::Key {
                        scancode: tracked.scancode,
                        hid_usage: Some(tracked.hid_usage),
                        state: KeyState::Pressed,
                        modifiers: self.pinch_zoom_modifier_flags(),
                    });
                }
                events.push(ReliableInputEvent::MouseWheel {
                    delta_x: 0,
                    delta_y: steps,
                    high_resolution: true,
                });
                events
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.pinch_accumulator = 0.0;
                self.release_synthetic_pinch_modifier()
            }
        }
    }

    pub fn on_scroll(
        &mut self,
        delta: ScrollDelta,
        event_modifiers: Modifiers,
        access_mode: AccessMode,
        streaming: bool,
    ) -> Vec<ReliableInputEvent> {
        self.on_scroll_with_scale(
            delta,
            event_modifiers,
            access_mode,
            streaming,
            WheelSystemScrollScale::identity(),
        )
    }

    pub fn on_scroll_with_scale(
        &mut self,
        delta: ScrollDelta,
        event_modifiers: Modifiers,
        access_mode: AccessMode,
        streaming: bool,
        scale: WheelSystemScrollScale,
    ) -> Vec<ReliableInputEvent> {
        self.on_scroll_with_scale_at(
            delta,
            event_modifiers,
            access_mode,
            streaming,
            scale,
            Instant::now(),
        )
    }

    pub fn on_scroll_with_scale_at(
        &mut self,
        delta: ScrollDelta,
        event_modifiers: Modifiers,
        access_mode: AccessMode,
        streaming: bool,
        scale: WheelSystemScrollScale,
        now: Instant,
    ) -> Vec<ReliableInputEvent> {
        if !streaming || access_mode == AccessMode::ViewOnly {
            self.wheel_accumulator.reset();
            return Vec::new();
        }
        let Some(wheel) = self.wheel_accumulator.push_at(delta, scale, now) else {
            return Vec::new();
        };

        let needs_synthetic_ctrl = event_modifiers.control
            && !self.modifiers.control
            && self.synthetic_pinch_modifier.is_none();
        if !needs_synthetic_ctrl {
            return vec![wheel];
        }

        let tracked = self.build_pinch_zoom_modifier_key();
        let down_flags = self.pinch_zoom_modifier_flags();
        let policy = self.modifier_policy();
        let up_flags = self.effective_mapped_flags(self.modifiers, policy);
        vec![
            ReliableInputEvent::Key {
                scancode: tracked.scancode,
                hid_usage: Some(tracked.hid_usage),
                state: KeyState::Pressed,
                modifiers: down_flags,
            },
            wheel,
            ReliableInputEvent::Key {
                scancode: tracked.scancode,
                hid_usage: Some(tracked.hid_usage),
                state: KeyState::Released,
                modifiers: up_flags,
            },
        ]
    }

    pub fn drain_synthetic_pinch_modifier(&mut self) -> Vec<ReliableInputEvent> {
        self.pinch_accumulator = 0.0;
        self.release_synthetic_pinch_modifier()
    }

    pub(super) fn release_synthetic_pinch_modifier(&mut self) -> Vec<ReliableInputEvent> {
        let Some(tracked) = self.synthetic_pinch_modifier.take() else {
            return Vec::new();
        };
        if self.modifiers.control {
            return Vec::new();
        }
        let policy = self.modifier_policy();
        let release_flags = self.effective_mapped_flags(self.modifiers, policy);
        vec![ReliableInputEvent::Key {
            scancode: tracked.scancode,
            hid_usage: Some(tracked.hid_usage),
            state: KeyState::Released,
            modifiers: release_flags,
        }]
    }

    pub const fn is_pinch_zoom_modifier_active(&self) -> bool {
        self.synthetic_pinch_modifier.is_some()
    }

    fn build_pinch_zoom_modifier_key(&self) -> TrackedKey {
        let hid_usage = hid::usage::CONTROL_LEFT;
        TrackedKey {
            scancode: hid_to_wire_scancode(hid_usage),
            hid_usage,
        }
    }

    fn pinch_zoom_modifier_flags(&self) -> ModifierFlags {
        let policy = self.modifier_policy();
        self.effective_mapped_flags(self.modifiers, policy)
            .with(ModifierFlags::CTRL)
    }
}
