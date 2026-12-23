//! @author kongweiguang

use ghostdesk_application::RemotePowerAction;
use ghostdesk_domain::{AccessMode, SessionPhase};
use gpui_kit::{Context, Keystroke, Window};

use crate::session::{
    RemoteSessionView, TopbarPopover,
    control_center::ControlCenterState,
    fullscreen_hud::FullscreenHudState,
    input_bridge::{InputBridge, LocalShortcutAction},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct CanvasCaptureInput {
    pub capture_system_combos: bool,
    pub is_streaming: bool,
    pub full_control: bool,
    pub has_blocking_overlay: bool,
}

impl CanvasCaptureInput {
    pub fn new(
        capture_system_combos: bool,
        is_streaming: bool,
        full_control: bool,
        has_blocking_overlay: bool,
    ) -> Self {
        Self {
            capture_system_combos,
            is_streaming,
            full_control,
            has_blocking_overlay,
        }
    }
}

pub fn resolve_canvas_capture(input: CanvasCaptureInput) -> bool {
    input.capture_system_combos
        && input.is_streaming
        && input.full_control
        && !input.has_blocking_overlay
}

pub const fn should_forward_remote_pointer_or_modifiers(
    is_streaming: bool,
    has_blocking_overlay: bool,
) -> bool {
    is_streaming && !has_blocking_overlay
}

pub const fn is_waiting_first_frame_blocking_input(
    is_streaming: bool,
    has_first_frame: bool,
) -> bool {
    is_streaming && !has_first_frame
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlayKeyDecision {
    ExecuteLocalShortcut(LocalShortcutAction),
    BlockRemoteInOverlay,
    ForwardToInputBridge,
}

pub fn resolve_overlay_key_decision(
    keystroke: &Keystroke,
    has_blocking_overlay: bool,
    has_modal_dialog: bool,
) -> OverlayKeyDecision {
    if has_modal_dialog {
        return OverlayKeyDecision::BlockRemoteInOverlay;
    }
    if let Some(action) = InputBridge::match_local_shortcut(keystroke) {
        return OverlayKeyDecision::ExecuteLocalShortcut(action);
    }
    if has_blocking_overlay {
        OverlayKeyDecision::BlockRemoteInOverlay
    } else {
        OverlayKeyDecision::ForwardToInputBridge
    }
}

pub fn can_open_session_topbar_popovers(phase: SessionPhase) -> bool {
    !phase.is_terminal()
}

pub const fn should_auto_unmute_on_volume_change(
    audio_enabled: bool,
    new_volume: f32,
    system_audio_supported: bool,
) -> bool {
    !audio_enabled && new_volume > 0.0 && system_audio_supported
}

pub const fn can_restore_physical_displays(
    virtual_display_supported: bool,
    has_virtual_display: bool,
) -> bool {
    virtual_display_supported || has_virtual_display
}

pub fn clear_all_session_overlays(
    control_center: &mut ControlCenterState,
    fullscreen_hud: &mut FullscreenHudState,
    active_topbar_popover: &mut Option<TopbarPopover>,
    pending_power_confirm: &mut Option<RemotePowerAction>,
    port_forward_modal_open: &mut bool,
    port_forward_error: &mut Option<String>,
) -> bool {
    let mut changed = false;
    if control_center.open {
        control_center.close_menu();
        fullscreen_hud.set_menu_open(false);
        changed = true;
    }
    if active_topbar_popover.take().is_some() {
        changed = true;
    }
    if pending_power_confirm.take().is_some() {
        changed = true;
    }
    if *port_forward_modal_open {
        *port_forward_modal_open = false;
        *port_forward_error = None;
        changed = true;
    }
    changed
}

impl RemoteSessionView {
    pub(crate) fn restore_canvas_capture_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let should_capture = resolve_canvas_capture(CanvasCaptureInput {
            capture_system_combos: self.capture_system_combos,
            is_streaming: self.is_streaming(),
            full_control: self.snapshot.access_mode == AccessMode::FullControl,
            has_blocking_overlay: self.has_blocking_overlay(),
        });
        self.input_bridge.set_capturing(should_capture);
        window.focus(&self.focus_handle, cx);
        self.sync_local_cursor_visibility();
        self.sync_os_input_hooks(window);
        cx.notify();
    }

    pub(crate) fn close_topbar_popovers(&mut self) -> bool {
        self.active_topbar_popover.take().is_some()
    }

    pub(crate) fn dismiss_menus_restoring_capture(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dismiss_open_menus_with_focus(window, cx) {
            self.restore_canvas_capture_state(window, cx);
        }
    }
}
