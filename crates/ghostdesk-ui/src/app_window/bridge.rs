//! @author kongweiguang

use ghostdesk_application::{KeyState, ModifierFlags, MouseButton, NormalizedCoord};

use super::AppWindowQualityPreset;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppWindowInputEvent {
    Pointer {
        pos: NormalizedCoord,
    },
    Button {
        pos: NormalizedCoord,
        button: MouseButton,
        state: KeyState,
    },
    Wheel {
        pos: NormalizedCoord,
        delta_x: i16,
        delta_y: i16,
        high_resolution: bool,
    },
    Key {
        scancode: u32,
        hid_usage: Option<u16>,
        state: KeyState,
        modifiers: ModifierFlags,
    },
    Text {
        text: String,
    },
    ReleaseAllModifiers,
}

pub trait StandaloneAppWindowBridge: Send + Sync + 'static {
    fn send_input(&self, event: AppWindowInputEvent);
    fn request_resize(&self, width: u32, height: u32, commit: bool);
    fn request_focus(&self);
    fn request_keyframe(&self);
    fn request_restore_window(&self);
    fn request_restore_original_bounds(&self);
    fn set_quality_preset(&self, preset: AppWindowQualityPreset);
    fn set_clipboard_enabled(&self, enabled: bool);
    fn reconnect(&self);
    fn relaunch(&self);
    fn select_candidate(&self, window_id: u64);
    fn cancel_launch(&self);
    fn detach_and_close(&self);
    fn wheel_system_scroll_scale(&self) -> crate::WheelSystemScrollScale {
        crate::WheelSystemScrollScale::identity()
    }
}
