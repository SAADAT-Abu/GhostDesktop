//! @author kongweiguang

use ghostdesk_application::{
    CursorBitmap, DisplayModeDescriptor, IdrReason, LinkDiagReport, MacKeyMapping,
    ModifierMappingPolicy, PeerNetEnvSnapshot, ReliableInputEvent, RemotePowerAction,
    ports::media::VirtualDisplaySpec,
};
use std::sync::{Arc, Mutex};

use ghostdesk_domain::{
    CursorCaptureMode, CursorFallbackReason, CursorPresentation, PrivacyScreenMode, StreamProfile,
};
use uuid::Uuid;

use super::{OfferedRemoteFilesSummary, PortForwardRuleView, SystemControlAck};
use crate::{AckOutcome, SystemControlAckTracker, TrackedSystemControlAck};

#[derive(Clone, Debug, Default)]
pub struct ViewerCursorSnapshot {
    pub capture_mode: CursorCaptureMode,
    pub confirmed_presentation: CursorPresentation,
    pub remote_visible: Option<bool>,
    pub remote_position_norm: Option<(u16, u16)>,
    pub active_shape: Option<Arc<CursorBitmap>>,
    pub fallback_reason: Option<CursorFallbackReason>,
    pub generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioDeviceItem {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

impl AudioDeviceItem {
    pub fn system_default(label: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            name: label.into(),
            is_default: true,
        }
    }
}

pub trait SessionCommandBridge: Send + Sync {
    fn send_reliable_input(&self, event: ReliableInputEvent) -> Result<(), String>;

    fn send_mouse_move(&self, display_id: u16, x_norm: u16, y_norm: u16) -> Result<(), String>;

    fn send_mouse_relative(&self, dx: i16, dy: i16) -> Result<(), String>;

    fn release_all_modifiers(&self) -> Result<(), String>;

    fn switch_display(&self, display_id: u16) -> Result<(), String>;

    fn request_virtual_display(&self, spec: VirtualDisplaySpec) -> Result<(), String>;

    fn attach_virtual_display(
        &self,
        slot: u8,
        width: u32,
        height: u32,
        refresh_hz: u32,
    ) -> Result<(), String> {
        self.request_virtual_display(VirtualDisplaySpec::extend(
            slot,
            width,
            height,
            refresh_hz.clamp(30, 360) as u16,
        ))
    }

    fn detach_virtual_display(&self, _display_id: u16) -> Result<(), String> {
        self.restore_physical_displays()
    }

    fn restore_physical_displays(&self) -> Result<(), String>;

    fn detach_display_window(&self, _display_id: u16) -> Result<(), String> {
        Err("This host does not support splitting displays into separate windows yet".to_owned())
    }

    fn merge_display_window(&self, _display_id: u16) -> Result<(), String> {
        Err("No separate secondary display window to merge was found".to_owned())
    }

    fn detached_display_ids(&self) -> Vec<u16> {
        Vec::new()
    }

    fn is_secondary_display_window(&self) -> bool {
        false
    }

    fn active_port_forward_count(&self) -> usize {
        0
    }

    fn port_forward_rules(&self) -> Vec<PortForwardRuleView> {
        Vec::new()
    }

    fn is_local_port_available(&self, local_port: u16) -> bool {
        if local_port < 1024 {
            return false;
        }
        !self
            .port_forward_rules()
            .iter()
            .any(|item| item.rule.bind_port == local_port && item.rule.enabled)
    }

    fn recommend_available_local_port(&self, preferred: u16) -> u16 {
        super::types::recommend_nonprivileged_port(preferred, |p| self.is_local_port_available(p))
    }

    fn add_port_forward_rule(
        &self,
        _name: Option<String>,
        _local_port: u16,
        _remote_host: String,
        _remote_port: u16,
    ) -> Result<PortForwardRuleView, String> {
        Err(
            "This session does not have the embedded port forwarding management service yet"
                .to_owned(),
        )
    }

    fn toggle_port_forward_rule(
        &self,
        _rule_id: Uuid,
        _enabled: bool,
    ) -> Result<PortForwardRuleView, String> {
        Err(
            "This session does not have the embedded port forwarding management service yet"
                .to_owned(),
        )
    }

    fn remove_port_forward_rule(&self, _rule_id: Uuid) -> Result<(), String> {
        Err(
            "This session does not have the embedded port forwarding management service yet"
                .to_owned(),
        )
    }

    fn copy_to_clipboard(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }

    fn update_profile(&self, profile: StreamProfile) -> Result<(), String>;

    fn trigger_p2p_upgrade(&self) -> bool {
        false
    }

    fn set_force_relay(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn is_force_relay_enabled(&self) -> bool {
        false
    }

    fn take_force_relay_error(&self) -> Option<String> {
        None
    }

    fn take_reconnect_error(&self) -> Option<String> {
        None
    }

    fn request_idr(&self, reason: IdrReason) -> Result<(), String>;

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), String>;

    fn set_lock_remote_input(&self, locked: bool) -> Result<(), String>;

    fn set_host_muted(&self, muted: bool) -> Result<(), String>;

    fn set_mic_passthrough(&self, enabled: bool) -> Result<(), String>;

    fn set_voice_intercom(&self, _enabled: bool) -> Result<(), String> {
        Err("This session does not support voice chat".to_owned())
    }

    fn clear_pending_voice_requests(&self) {}

    fn set_always_on_top(&self, enabled: bool) -> Result<(), String>;

    fn send_power_action(&self, action: RemotePowerAction) -> Result<(), String>;

    fn capture_screenshot(&self) -> Result<String, String>;

    fn export_diagnostics(&self) -> Result<String, String>;

    fn upload_dropped_files(&self, paths: Vec<String>) -> Result<(), String>;

    fn upload_dropped_files_at(
        &self,
        paths: Vec<String>,
        _drop_target: Option<(u16, u16, u16)>,
    ) -> Result<(), String> {
        self.upload_dropped_files(paths)
    }

    fn open_file_transfer(&self) -> Result<(), String>;

    fn open_port_forward(&self) -> Result<(), String>;

    fn open_remote_terminal(&self) -> Result<(), String> {
        Err("The session channel is not ready for a separate remote terminal window".to_owned())
    }

    fn open_shortcut_settings(&self) -> Result<(), String> {
        Ok(())
    }

    fn reconnect(&self) -> Result<(), String>;

    fn disconnect(&self, reason: &str) -> Result<(), String>;

    fn disconnect_with_auto_lock(&self, lock_before_disconnect: bool) -> Result<(), String> {
        if lock_before_disconnect {
            let _ = self.send_power_action(RemotePowerAction::LockScreen);
        }
        self.disconnect(if lock_before_disconnect {
            "User disconnected the session and locked the screen automatically"
        } else {
            "User exited remote control"
        })
    }

    fn local_display_spec(&self) -> Option<VirtualDisplaySpec> {
        None
    }

    fn mac_key_mapping(&self) -> MacKeyMapping {
        MacKeyMapping::default()
    }

    fn wheel_system_scroll_scale(&self) -> crate::WheelSystemScrollScale {
        crate::WheelSystemScrollScale::identity()
    }

    fn supports_local_cursor_hiding(&self) -> bool {
        #[cfg(any(windows, target_os = "macos"))]
        {
            true
        }
        #[cfg(target_os = "linux")]
        {
            std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            false
        }
    }

    fn set_local_cursor_hidden(&self, _hidden: bool) -> bool {
        true
    }

    fn native_hide_failed(&self) -> bool {
        false
    }

    fn poll_viewer_cursor_snapshot(&self, _display_id: u16) -> Option<ViewerCursorSnapshot> {
        None
    }

    fn poll_system_control_acks(&self) -> Vec<SystemControlAck> {
        Vec::new()
    }

    fn poll_tracked_system_control_acks(&self) -> Vec<TrackedSystemControlAck> {
        Vec::new()
    }

    fn poll_security_control_feedback(&self) -> Vec<AckOutcome> {
        Vec::new()
    }

    fn shared_control_ack_tracker(&self) -> Option<Arc<Mutex<SystemControlAckTracker>>> {
        None
    }

    fn supports_tracked_system_control(&self) -> bool {
        false
    }

    fn set_privacy_mode_request(
        &self,
        mode: PrivacyScreenMode,
        _request_seq: Option<u64>,
    ) -> Result<(), String> {
        self.set_privacy_mode(mode)
    }

    fn set_lock_remote_input_request(
        &self,
        locked: bool,
        _request_seq: Option<u64>,
    ) -> Result<(), String> {
        self.set_lock_remote_input(locked)
    }

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), String> {
        self.set_privacy_screen(mode != PrivacyScreenMode::Off)
    }

    fn set_lock_on_disconnect(&self, _enabled: bool) {}

    fn set_restore_host_audio(&self, _restore_on_disconnect: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_audio_volume(&self, _volume: f32) -> Result<(), String> {
        Ok(())
    }

    fn audio_volume(&self) -> f32 {
        1.0
    }

    fn audio_output_devices(&self) -> Vec<AudioDeviceItem> {
        vec![AudioDeviceItem::system_default(
            "System default output device",
        )]
    }

    fn selected_audio_output_device(&self) -> Option<String> {
        None
    }

    fn select_audio_output_device(&self, _device_id: Option<String>) -> Result<(), String> {
        Ok(())
    }

    fn audio_input_devices(&self) -> Vec<AudioDeviceItem> {
        vec![AudioDeviceItem::system_default("System default microphone")]
    }

    fn selected_audio_input_device(&self) -> Option<String> {
        None
    }

    fn select_audio_input_device(&self, _device_id: Option<String>) -> Result<(), String> {
        Ok(())
    }

    fn set_hardware_codec(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn request_display_modes(&self, _display_id: u16) -> Result<(), String> {
        Ok(())
    }

    fn available_display_modes(&self, _display_id: u16) -> Vec<DisplayModeDescriptor> {
        Vec::new()
    }

    fn set_display_mode(
        &self,
        _display_id: u16,
        _width: u32,
        _height: u32,
        _refresh_hz: u16,
    ) -> Result<(), String> {
        Err(
            "The session channel does not support changing the remote resolution dynamically"
                .to_owned(),
        )
    }

    fn set_display_scale(&self, _display_id: u16, _scale_percent: u16) -> Result<(), String> {
        Err("The session channel does not support changing the remote scaling".to_owned())
    }

    fn set_keyboard_hook_state(&self, _canvas_active: bool, _capture_system_combos: bool) {}

    fn set_hook_modifier_policy(&self, _policy: ModifierMappingPolicy) {}

    fn set_pointer_lock_active(&self, _active: bool) {}

    fn set_window_opacity(&self, _opacity: f32) -> Result<(), String> {
        Ok(())
    }

    fn set_mini_window_mode(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn request_input_elevation(&self) -> Result<(), String> {
        Err("This platform does not support requesting remote service elevation".to_owned())
    }

    fn local_net_env_snapshot(&self) -> PeerNetEnvSnapshot {
        PeerNetEnvSnapshot::default()
    }

    fn diagnostic_direct_endpoints(&self) -> Vec<String> {
        Vec::new()
    }

    fn run_link_diagnostics(&self) -> Result<LinkDiagReport, String> {
        Err("The session channel does not have the seamless link diagnostics probe yet".to_owned())
    }

    fn pre_paste_clipboard_sync(&self) {}

    fn offered_remote_files_summary(&self) -> Option<OfferedRemoteFilesSummary> {
        None
    }

    fn has_offered_remote_files(&self) -> bool {
        self.offered_remote_files_summary().is_some()
    }

    fn begin_virtual_file_drag_out(&self) -> Result<(), String> {
        Err("This platform does not support dragging out native virtual files. Click “Save to Downloads”".to_owned())
    }

    fn begin_edge_file_drag_out(&self) -> Result<(), String> {
        self.begin_virtual_file_drag_out()
    }

    fn save_offered_remote_files(&self) -> Result<String, String> {
        Err(
            "This session does not support streaming saves of remote clipboard files yet"
                .to_owned(),
        )
    }
}
