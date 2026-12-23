//! @author kongweiguang

use ghostdesk_application::KeyState;
use ghostdesk_domain::{AccessMode, CursorMode};
use gpui_kit::{
    Context, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, MouseButton, Pixels, Point, Window,
};

use crate::LocalShortcutAction;

use crate::session::{
    RemoteSessionView, WAITING_FIRST_FRAME_DISCONNECT_REASON, WaitingOverlayKeyAction,
    capture_policy::{
        OverlayKeyDecision, resolve_overlay_key_decision,
        should_forward_remote_pointer_or_modifiers,
    },
    input_bridge::{KeyDispatchOutcome, current_local_os},
    paste_and_drag_out::is_remote_paste_keystroke,
    resolve_waiting_overlay_key_action,
    video_canvas::map_window_point,
};

impl RemoteSessionView {
    pub(crate) fn handle_canvas_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if !hovered && self.local_pointer_canvas.take().is_some() {
            self.sync_local_cursor_visibility();
            cx.notify();
        }
    }

    pub(crate) fn handle_mouse_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(bounds) = self.canvas_bounds {
            self.local_pointer_canvas = Some((
                f32::from(position.x - bounds.origin.x),
                f32::from(position.y - bounds.origin.y),
            ));
        }
        self.sync_local_cursor_visibility();
        if self.should_render_custom_cursor() {
            cx.notify();
        }

        if !should_forward_remote_pointer_or_modifiers(
            self.is_streaming(),
            self.has_blocking_overlay(),
        ) {
            return;
        }
        if self.snapshot.profile.cursor_mode == CursorMode::GameRelativeLocked {
            if let Some((dx, dy)) = self.input_bridge.on_relative_mouse_move(
                f32::from(position.x),
                f32::from(position.y),
                self.snapshot.access_mode,
            ) {
                let _ = self.bridge.send_mouse_relative(dx, dy);
            }
            return;
        }
        let Some(coord) = map_window_point(self, position) else {
            return;
        };
        if let Some(allowed) = self
            .input_bridge
            .on_mouse_move(coord, self.snapshot.access_mode)
        {
            let display_id = self.snapshot.active_display_id.unwrap_or(0);
            let _ = self
                .bridge
                .send_mouse_move(display_id, allowed.x, allowed.y);
        }
    }

    pub(crate) fn handle_mouse_button(
        &mut self,
        button: MouseButton,
        state: KeyState,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if state == KeyState::Pressed && self.close_topbar_popovers() {
            self.sync_local_cursor_visibility();
            cx.notify();
            return;
        }
        if !self.is_streaming() {
            return;
        }
        let coord = map_window_point(self, position);
        let display_id = self.snapshot.active_display_id.unwrap_or(0);
        if state == KeyState::Pressed && self.snapshot.access_mode == AccessMode::FullControl {
            for pre in self.input_bridge.drain_synthetic_pinch_modifier() {
                let _ = self.bridge.send_reliable_input(pre);
            }
        }
        if let Some(event) = self.input_bridge.on_mouse_button(
            button,
            state,
            display_id,
            coord,
            self.snapshot.access_mode,
        ) {
            let _ = self.bridge.send_reliable_input(event);
            cx.stop_propagation();
        }
    }

    pub(crate) fn handle_mouse_button_out(
        &mut self,
        button: MouseButton,
        position: Point<Pixels>,
        _cx: &mut Context<Self>,
    ) {
        if !self.is_streaming() {
            return;
        }
        let coord = map_window_point(self, position);
        let display_id = self.snapshot.active_display_id.unwrap_or(0);
        if let Some(event) = self.input_bridge.on_mouse_button(
            button,
            KeyState::Released,
            display_id,
            coord,
            self.snapshot.access_mode,
        ) {
            let _ = self.bridge.send_reliable_input(event);
        }
    }

    pub(crate) fn dismiss_open_menus_with_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let closed_cc = self.control_center.open;
        if closed_cc {
            self.control_center.close_menu();
            self.fullscreen_hud.set_menu_open(false);
        }
        let closed_topbar = self.close_topbar_popovers();
        if closed_cc || closed_topbar {
            self.restore_canvas_capture_state(window, cx);
            return true;
        }
        false
    }

    pub(crate) fn dismiss_top_overlay_on_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_power_confirm.take().is_some() {
            self.restore_canvas_capture_state(window, cx);
            return true;
        }
        if self.port_forward_modal_open {
            self.close_session_port_forward_modal(window, cx);
            return true;
        }
        if self.control_center.dismiss_top_layer() {
            if !self.control_center.open {
                self.fullscreen_hud.set_menu_open(false);
                self.restore_canvas_capture_state(window, cx);
            } else {
                cx.notify();
            }
            return true;
        }
        if self.close_topbar_popovers() {
            self.restore_canvas_capture_state(window, cx);
            return true;
        }
        false
    }

    pub(crate) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_esc = matches!(
            event.keystroke.key.to_ascii_lowercase().as_str(),
            "escape" | "esc"
        );
        if is_esc && self.dismiss_top_overlay_on_escape(window, cx) {
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if self.is_waiting_first_frame_overlay_visible() {
            let stage = self.waiting_frame_overlay_model().stage;
            match resolve_waiting_overlay_key_action(stage, &event.keystroke, event.is_held) {
                WaitingOverlayKeyAction::Disconnect => {
                    self.disconnect_session(WAITING_FIRST_FRAME_DISCONNECT_REASON, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                WaitingOverlayKeyAction::RequestFrame => {
                    self.request_waiting_frame_refresh(cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                WaitingOverlayKeyAction::AllowFocusTraversal => {
                    return;
                }
                WaitingOverlayKeyAction::BlockRemote => {}
            }
        }
        match resolve_overlay_key_decision(
            &event.keystroke,
            self.has_blocking_overlay(),
            self.has_modal_dialog(),
        ) {
            OverlayKeyDecision::ExecuteLocalShortcut(action) => {
                if !event.is_held {
                    if self.can_control_remote() && !self.has_blocking_overlay() {
                        self.release_input_guard(cx);
                    }
                    self.execute_local_shortcut(action, window, cx);
                }
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            OverlayKeyDecision::BlockRemoteInOverlay => {
                if self.control_center.open && self.handle_control_center_key(event, window, cx) {
                    return;
                }
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            OverlayKeyDecision::ForwardToInputBridge => {}
        }
        match self.input_bridge.on_key_down(
            &event.keystroke,
            self.snapshot.access_mode,
            self.is_streaming(),
            event.prefer_character_input,
        ) {
            KeyDispatchOutcome::LocalShortcut { action, pre_events } => {
                for pre in pre_events {
                    let _ = self.bridge.send_reliable_input(pre);
                }
                if !event.is_held {
                    self.execute_local_shortcut(action, window, cx);
                }
                cx.stop_propagation();
                window.prevent_default();
            }
            KeyDispatchOutcome::RemoteEvents(events) => {
                if self.is_streaming() {
                    if !event.is_held
                        && self.snapshot.profile.clipboard_sync
                        && self.snapshot.access_mode == AccessMode::FullControl
                        && is_remote_paste_keystroke(
                            &event.keystroke,
                            self.snapshot.remote_os,
                            current_local_os(),
                            self.input_bridge.mac_key_mapping(),
                        )
                    {
                        self.bridge.pre_paste_clipboard_sync();
                    }
                    for item in events {
                        let _ = self.bridge.send_reliable_input(item);
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }
            KeyDispatchOutcome::Ignored => {}
        }
    }

    pub fn apply_local_shortcut_from_hook(
        &mut self,
        action: LocalShortcutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.execute_local_shortcut(action, window, cx);
        cx.notify();
    }

    pub(crate) fn handle_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_streaming() || self.has_blocking_overlay() {
            return;
        }
        if let Some(released) = self
            .input_bridge
            .on_key_up(&event.keystroke, self.snapshot.access_mode)
        {
            let _ = self.bridge.send_reliable_input(released);
            cx.stop_propagation();
            window.prevent_default();
        }
    }

    pub(crate) fn handle_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if !should_forward_remote_pointer_or_modifiers(
            self.is_streaming(),
            self.has_blocking_overlay(),
        ) {
            return;
        }
        let events = self
            .input_bridge
            .on_modifiers_changed(event.modifiers, self.snapshot.access_mode);
        for item in events {
            let _ = self.bridge.send_reliable_input(item);
        }
        if self.is_canvas_input_active(window) {
            window.prevent_default();
        }
    }
}
