//! @author kongweiguang

use std::time::Duration;

use ghostdesk_application::RemotePowerAction;
use ghostdesk_domain::AccessMode;
use gpui_kit::{Context, KeyDownEvent, Window};

use crate::session::{
    RemoteSessionView, TopbarPopover,
    capabilities::{BannerTone, SessionFeature},
    capture_policy::can_open_session_topbar_popovers,
    control_center::ControlCenterTab,
    input_bridge::LocalShortcutAction,
    video_canvas::ScaleMode,
};

pub const RECONNECT_UI_GUARD_TIMEOUT: Duration = Duration::from_secs(30);

pub const RECONNECT_UI_TIMEOUT_MESSAGE: &str =
    "Reconnection timed out. Please check the network and retry";

pub fn apply_reconnect_bridge_feedback(
    reconnect_in_flight: &mut bool,
    bridge_error: Option<String>,
) -> Option<String> {
    let error = bridge_error?;
    *reconnect_in_flight = false;
    Some(error)
}

pub const fn should_finish_reconnect_guard(
    attempt_matches: bool,
    generation_matches: bool,
    in_flight: bool,
) -> bool {
    attempt_matches && generation_matches && in_flight
}

impl RemoteSessionView {
    pub(crate) fn toggle_control_center(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.control_center.open {
            if let Some(window) = window {
                self.close_control_center_with_focus(window, cx);
            } else {
                self.close_control_center(cx);
            }
        } else {
            if !can_open_session_topbar_popovers(self.snapshot.phase) {
                return;
            }
            self.close_topbar_popovers();
            self.release_input_guard(cx);
            self.refresh_cached_audio_devices();
            self.control_center.open_menu();
            self.fullscreen_hud.set_menu_open(true);
            self.sync_local_cursor_visibility();
            if let Some(window) = window {
                self.sync_os_input_hooks(window);
            }
            cx.notify();
        }
    }

    pub(crate) fn refresh_cached_audio_devices(&mut self) {
        self.cached_audio_output_devices = self.bridge.audio_output_devices();
        self.cached_audio_input_devices = self.bridge.audio_input_devices();
    }

    pub(crate) fn select_control_center_tab(
        &mut self,
        tab: ControlCenterTab,
        cx: &mut Context<Self>,
    ) {
        if self.control_center.select_tab(tab) {
            self.on_control_center_tab_changed(tab);
            cx.notify();
        }
    }

    pub(crate) fn on_control_center_tab_changed(&mut self, tab: ControlCenterTab) {
        match tab {
            ControlCenterTab::Display => self.request_display_modes_if_needed(),
            ControlCenterTab::Audio => self.refresh_cached_audio_devices(),
            _ => {}
        }
    }

    pub(crate) fn close_control_center(&mut self, cx: &mut Context<Self>) {
        self.control_center.close_menu();
        self.fullscreen_hud.set_menu_open(false);
        self.sync_local_cursor_visibility();
        cx.notify();
    }

    pub(crate) fn close_control_center_with_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_control_center(cx);
        self.restore_canvas_capture_state(window, cx);
    }

    pub(crate) fn toggle_topbar_popover(
        &mut self,
        target: TopbarPopover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_topbar_popover == Some(target) {
            self.active_topbar_popover = None;
            self.restore_canvas_capture_state(window, cx);
        } else {
            if !can_open_session_topbar_popovers(self.snapshot.phase) {
                return;
            }
            self.active_topbar_popover = Some(target);
            self.close_control_center(cx);
            self.release_input_guard(cx);
            self.sync_os_input_hooks(window);
            cx.notify();
        }
    }

    pub(crate) fn open_tab_context_menu(
        &mut self,
        display_id: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_topbar_popover(TopbarPopover::TabContext(display_id), window, cx);
    }

    pub(crate) fn toggle_display_picker_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_topbar_popover(TopbarPopover::DisplayPicker, window, cx);
    }

    pub(crate) fn toggle_security_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_topbar_popover(TopbarPopover::Security, window, cx);
    }

    pub(crate) fn toggle_network_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_topbar_popover(TopbarPopover::NetworkStats, window, cx);
    }

    pub(crate) fn trigger_reconnect_from_overlay(&mut self, cx: &mut Context<Self>) {
        if self.reconnect_in_flight {
            return;
        }
        self.reconnect_in_flight = true;
        self.reconnect_attempt_id = self.reconnect_attempt_id.wrapping_add(1);
        let attempt_id = self.reconnect_attempt_id;
        self.reconnect_guard_timer = None;
        cx.notify();
        if let Err(err) = self.bridge.reconnect() {
            self.reconnect_in_flight = false;
            self.show_error_banner(err, cx);
            return;
        }
        let generation = self.snapshot.generation;
        self.reconnect_guard_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(RECONNECT_UI_GUARD_TIMEOUT)
                .await;
            let _ = this.update(cx, |view, cx| {
                if !should_finish_reconnect_guard(
                    view.reconnect_attempt_id == attempt_id,
                    view.snapshot.generation == generation,
                    view.reconnect_in_flight,
                ) {
                    return;
                }
                view.reconnect_in_flight = false;
                view.reconnect_guard_timer = None;
                view.show_error_banner(RECONNECT_UI_TIMEOUT_MESSAGE, cx);
            });
        }));
    }

    pub(crate) fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .fullscreen_hud
            .request_toggle(window.is_fullscreen(), std::time::Instant::now())
        {
            return;
        }
        self.close_topbar_popovers();
        self.close_control_center(cx);
        window.toggle_fullscreen();
        self.restore_canvas_capture_state(window, cx);
    }

    pub(crate) fn toggle_hide_fullscreen_strip(&mut self, cx: &mut Context<Self>) {
        let hidden = self.fullscreen_hud.toggle_hide_trigger_strip();
        self.show_banner_note(
            if hidden {
                "Hid the full-screen top bar (move to the top edge or press the shortcut to show it again)"
            } else {
                "Showing the full-screen top bar again"
            },
            cx,
        );
    }

    pub(crate) fn open_remote_terminal_window(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let decision = self.feature_capability(SessionFeature::RemoteTerminal);
        if !decision.enabled {
            if let Some(window) = window {
                self.close_control_center_with_focus(window, cx);
            } else {
                self.close_control_center(cx);
            }
            self.show_error_banner(
                decision.disabled_reason.unwrap_or_else(|| {
                    "The remote host has not enabled the remote terminal yet".to_owned()
                }),
                cx,
            );
            return;
        }
        match self.bridge.open_remote_terminal() {
            Ok(()) => {
                self.close_control_center(cx);
                self.reset_os_input_hooks();
                self.show_banner_note("Opened the persistent remote terminal window", cx);
            }
            Err(err) => {
                if let Some(window) = window {
                    self.close_control_center_with_focus(window, cx);
                } else {
                    self.close_control_center(cx);
                }
                self.show_error_banner(err, cx);
            }
        }
    }

    pub(crate) fn open_shortcut_settings_from_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.bridge.open_shortcut_settings() {
            Ok(()) => {
                self.close_control_center(cx);
                self.reset_os_input_hooks();
                self.show_banner_note("Opened the console shortcut settings page", cx);
            }
            Err(err) => {
                self.close_control_center_with_focus(window, cx);
                self.show_error_banner(err, cx);
            }
        }
    }

    pub(crate) fn set_scale_mode(
        &mut self,
        mode: ScaleMode,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.scale_mode = mode;
        self.native_scroll = (0.0, 0.0);
        if let Some(window) = window {
            self.close_control_center_with_focus(window, cx);
        } else {
            self.close_control_center(cx);
        }
    }

    pub(crate) fn toggle_view_only_mode(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.granted_access_mode == AccessMode::ViewOnly {
            self.show_error_banner("The host limited this session to view only, so it cannot switch back to control mode", cx);
            return;
        }
        if self.snapshot.access_mode == AccessMode::FullControl {
            self.release_input_guard(cx);
            self.local_view_only_override = true;
            self.snapshot.access_mode = AccessMode::ViewOnly;
            if let Some(window) = window {
                self.sync_os_input_hooks(window);
            }
            self.show_banner_note(
                "View-only mode enabled (remote keyboard and mouse input blocked)",
                cx,
            );
        } else {
            self.local_view_only_override = false;
            self.snapshot.access_mode = self.granted_access_mode;
            self.input_bridge
                .set_capturing(self.capture_system_combos && self.is_streaming());
            if let Some(window) = window {
                self.sync_os_input_hooks(window);
            }
            self.show_banner_note("Exited view-only mode; full control restored", cx);
        }
    }

    pub(crate) fn toggle_capture_system_combos(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.capture_system_combos = !self.capture_system_combos;
        if !self.capture_system_combos {
            self.release_input_guard(cx);
        } else if self.can_control_remote() {
            self.input_bridge.set_capturing(true);
        }
        if let Some(window) = window {
            self.sync_os_input_hooks(window);
        }
        self.show_banner_note(
            if self.capture_system_combos {
                "Sending system shortcuts to the host enabled"
            } else {
                "Sending system shortcuts to the host disabled"
            },
            cx,
        );
    }

    pub(crate) fn toggle_telemetry_hud(&mut self, cx: &mut Context<Self>) {
        self.hud_visible = !self.hud_visible;
        cx.notify();
    }

    pub(crate) fn open_power_confirm(
        &mut self,
        action: RemotePowerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_topbar_popovers();
        self.close_control_center(cx);
        self.release_input_guard(cx);
        self.pending_power_confirm = Some(action);
        self.sync_local_cursor_visibility();
        self.sync_os_input_hooks(window);
        cx.notify();
    }

    pub(crate) fn send_ctrl_alt_del(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(window) = window {
            self.close_control_center_with_focus(window, cx);
        } else {
            self.close_control_center(cx);
        }
        let decision = self.feature_capability(SessionFeature::CtrlAltDel);
        if !decision.enabled {
            self.show_error_banner(
                decision.disabled_reason.unwrap_or_else(|| {
                    "The remote does not support the Ctrl+Alt+Del secure key combination".to_owned()
                }),
                cx,
            );
            return;
        }
        match self
            .bridge
            .send_power_action(RemotePowerAction::SendCtrlAltDel)
        {
            Ok(()) => self.show_banner_with_tone(
                BannerTone::Info,
                "Sent the Ctrl+Alt+Del secure key combination request, waiting for the host to confirm…",
                cx,
            ),
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn execute_confirmed_power_action(
        &mut self,
        action: RemotePowerAction,
        pending_msg: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_power_confirm = None;
        self.restore_canvas_capture_state(window, cx);
        match self.bridge.send_power_action(action) {
            Ok(()) => self.show_banner_with_tone(BannerTone::Info, pending_msg, cx),
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn handle_dropped_files_at(
        &mut self,
        paths: Vec<String>,
        drop_target: Option<(u16, u16, u16)>,
        cx: &mut Context<Self>,
    ) {
        let count = paths.len();
        match self.bridge.upload_dropped_files_at(paths, drop_target) {
            Ok(()) => self.show_banner_note(
                format!("Added {count} dragged files to the transfer queue"),
                cx,
            ),
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn disconnect_session(&mut self, _reason: &str, cx: &mut Context<Self>) {
        self.clear_waiting_frame_overlay_state();
        self.reconnect_in_flight = false;
        self.reconnect_guard_timer = None;
        self.close_topbar_popovers();
        self.local_pointer_canvas = None;
        self.sync_local_cursor_visibility();
        self.reset_os_input_hooks();
        self.release_input_guard(cx);
        let lock_before_disconnect = self.lock_on_disconnect && self.can_control_remote();
        if let Err(err) = self
            .bridge
            .disconnect_with_auto_lock(lock_before_disconnect)
        {
            self.show_error_banner(err, cx);
        }
    }

    pub(crate) fn handle_control_center_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = event.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return false;
        }
        match event.keystroke.key.to_ascii_lowercase().as_str() {
            "escape" | "esc" => {
                let _ = self.dismiss_top_overlay_on_escape(window, cx);
            }
            "left" | "arrowleft" => {
                if self.control_center.step_tab(-1) {
                    let tab = self.control_center.active_tab;
                    self.on_control_center_tab_changed(tab);
                    cx.notify();
                }
            }
            "right" | "arrowright" => {
                if self.control_center.step_tab(1) {
                    let tab = self.control_center.active_tab;
                    self.on_control_center_tab_changed(tab);
                    cx.notify();
                }
            }
            "1" => self.select_control_center_tab(ControlCenterTab::Quality, cx),
            "2" => self.select_control_center_tab(ControlCenterTab::Display, cx),
            "3" => self.select_control_center_tab(ControlCenterTab::Audio, cx),
            "4" => self.select_control_center_tab(ControlCenterTab::Security, cx),
            "5" => self.select_control_center_tab(ControlCenterTab::Tools, cx),
            _ => return false,
        }
        cx.stop_propagation();
        window.prevent_default();
        true
    }

    pub(crate) fn execute_local_shortcut(
        &mut self,
        action: LocalShortcutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            LocalShortcutAction::ToggleFullscreen => self.toggle_fullscreen(window, cx),
            LocalShortcutAction::PrevDisplay => self.switch_prev_display(cx),
            LocalShortcutAction::NextDisplay => self.switch_next_display(cx),
            LocalShortcutAction::ToggleControlCenter => {
                self.toggle_control_center(Some(window), cx)
            }
            LocalShortcutAction::ToggleCursorMode => {
                self.toggle_game_pointer_lock(Some(window), cx)
            }
            LocalShortcutAction::ToggleHideFullscreenStrip => self.toggle_hide_fullscreen_strip(cx),
            LocalShortcutAction::ToggleTelemetryHud => self.toggle_telemetry_hud(cx),
            LocalShortcutAction::SendCtrlAltDel => self.send_ctrl_alt_del(Some(window), cx),
            LocalShortcutAction::ToggleMiniWindow => self.toggle_mini_window_mode(window, cx),
            LocalShortcutAction::OpenRemoteTerminal => {
                self.open_remote_terminal_window(Some(window), cx)
            }
            LocalShortcutAction::ToggleViewOnly => self.toggle_view_only_mode(Some(window), cx),
        }
    }
}
