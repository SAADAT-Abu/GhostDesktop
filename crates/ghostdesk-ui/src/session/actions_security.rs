//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_domain::{AccessMode, CursorMode, PrivacyScreenMode};
use gpui_kit::{Context, Window};
use uuid::Uuid;

use crate::{
    console::{
        NoticeKind,
        port_forward_drawer::{
            resolve_port_forward_add_feedback, resolve_port_forward_toggle_feedback,
        },
    },
    session::{
        RemoteSessionView,
        actions_controls::close_blocking_popovers_for_mini_mode,
        capabilities::{BannerTone, SessionFeature},
        control_center_security::{
            evaluate_host_audio_switch_gates_with_confirmation, restore_host_audio_switch_disabled,
        },
        input_bridge::{LocalShortcutAction, format_local_shortcut},
        security_popover::next_input_lock_toggle_target,
    },
};

const fn notice_to_banner_tone(kind: NoticeKind) -> BannerTone {
    match kind {
        NoticeKind::Success => BannerTone::Success,
        NoticeKind::Error => BannerTone::Error,
        NoticeKind::Info => BannerTone::Info,
    }
}

impl RemoteSessionView {
    pub(crate) fn set_lock_on_disconnect(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.lock_on_disconnect = enabled;
        self.bridge.set_lock_on_disconnect(enabled);
        self.show_banner_note(
            if enabled {
                "Auto lock after remote session ends enabled"
            } else {
                "Auto lock after remote session ends disabled"
            },
            cx,
        );
    }

    pub(crate) fn set_restore_host_audio(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let control_ack = self.control_ack_snapshot();
        let mute_cap = self.feature_capability(SessionFeature::HostMute);
        let gate = evaluate_host_audio_switch_gates_with_confirmation(
            self.is_streaming(),
            self.effective_access_mode() == AccessMode::FullControl,
            mute_cap.enabled,
            control_ack.pending_host_mute.is_some(),
            control_ack.pending_host_mute.is_some(),
            self.snapshot.remote_capabilities.is_some(),
        );
        if restore_host_audio_switch_disabled(&gate, control_ack.restore_host_audio) {
            let reason = gate
                .restore_disabled_reason
                .or(gate.disabled_reason)
                .or(mute_cap.disabled_reason)
                .unwrap_or_else(|| {
                    "Restoring remote sound after disconnect cannot be set right now".to_owned()
                });
            self.show_error_banner(reason, cx);
            return;
        }
        match self.bridge.set_restore_host_audio(enabled) {
            Ok(()) => {
                self.with_control_ack(|ack| ack.restore_host_audio = enabled);
                self.show_banner_note(
                    if enabled {
                        "The host sound settings will be restored automatically after the remote session ends"
                    } else {
                        "The host's current sound settings will be kept after the remote session ends"
                    },
                    cx,
                );
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_host_muted(&mut self, cx: &mut Context<Self>) {
        let control_ack = self.control_ack_snapshot();
        if control_ack.pending_host_mute.is_some() {
            return;
        }
        let decision = self.feature_capability(SessionFeature::HostMute);
        let gate = evaluate_host_audio_switch_gates_with_confirmation(
            self.is_streaming(),
            self.effective_access_mode() == AccessMode::FullControl,
            decision.enabled,
            false,
            control_ack.pending_host_mute.is_some(),
            self.snapshot.remote_capabilities.is_some(),
        );
        if !gate.mute_enabled {
            self.show_error_banner(
                gate.disabled_reason
                    .or(decision.disabled_reason)
                    .unwrap_or_else(|| {
                        "The remote speaker mute cannot be toggled right now".to_owned()
                    }),
                cx,
            );
            return;
        }
        let next = !control_ack.host_muted;
        match self.bridge.set_host_muted(next) {
            Ok(()) => {
                let note = self.with_control_ack(|ack| ack.begin_host_mute(next));
                self.schedule_pending_ack_timeout_check(cx);
                self.show_banner_with_tone(BannerTone::Info, note, cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn set_privacy_mode(&mut self, mode: PrivacyScreenMode, cx: &mut Context<Self>) {
        let control_ack = self.control_ack_snapshot();
        if control_ack.pending_privacy_screen.is_some() {
            return;
        }
        let decision = self.feature_capability(SessionFeature::PrivacyScreen);
        if !decision.enabled {
            self.show_error_banner(
                decision.disabled_reason.unwrap_or_else(|| {
                    "The remote does not support the privacy black screen".to_owned()
                }),
                cx,
            );
            return;
        }
        if (control_ack.privacy_reconcile_required() || control_ack.privacy_recovery_pending)
            && mode != PrivacyScreenMode::Off
        {
            let msg = if control_ack.privacy_recovery_pending {
                "The host's privacy resource recovery has not finished; only an explicit privacy screen turn off (Off) is allowed to recover"
            } else {
                "The host's previous privacy request needs reconciling; only an explicit privacy screen turn off (Off) is allowed to recover"
            };
            self.show_error_banner(msg.to_owned(), cx);
            return;
        }
        if !control_ack.should_send_privacy_mode(mode) {
            return;
        }
        let tracked = self.bridge.supports_tracked_system_control();
        let (note, request_seq) = self.with_control_ack(|ack| {
            ack.set_tracked_protocol(tracked);
            let note = ack.begin_privacy_mode(mode);
            (note, ack.pending_privacy_request_seq())
        });
        let seq = tracked.then_some(request_seq).flatten();
        match self.bridge.set_privacy_mode_request(mode, seq) {
            Ok(()) => {
                self.schedule_pending_ack_timeout_check(cx);
                self.show_banner_with_tone(BannerTone::Info, note, cx);
            }
            Err(err) => {
                self.with_control_ack(|ack| {
                    ack.withdraw_pending_privacy_request(seq);
                });
                self.show_error_banner(err, cx);
            }
        }
    }

    pub(crate) fn toggle_lock_remote_input(&mut self, cx: &mut Context<Self>) {
        let control_ack = self.control_ack_snapshot();
        if control_ack.pending_remote_input_lock.is_some() {
            return;
        }
        let decision = self.feature_capability(SessionFeature::LockRemoteInput);
        if !decision.enabled {
            self.show_error_banner(
                decision.disabled_reason.unwrap_or_else(|| {
                    "The remote does not support locking its local keyboard & mouse".to_owned()
                }),
                cx,
            );
            return;
        }
        let next = next_input_lock_toggle_target(
            control_ack.remote_input_locked,
            control_ack.input_lock_reconcile_required(),
            control_ack.input_lock_recovery_pending,
        );
        let tracked = self.bridge.supports_tracked_system_control();
        let (note, request_seq) = self.with_control_ack(|ack| {
            ack.set_tracked_protocol(tracked);
            let note = ack.begin_lock_remote_input(next);
            (note, ack.pending_input_lock_request_seq())
        });
        let seq = tracked.then_some(request_seq).flatten();
        match self.bridge.set_lock_remote_input_request(next, seq) {
            Ok(()) => {
                self.schedule_pending_ack_timeout_check(cx);
                self.show_banner_with_tone(BannerTone::Info, note, cx);
            }
            Err(err) => {
                self.with_control_ack(|ack| {
                    ack.withdraw_pending_input_lock_request(seq);
                });
                self.show_error_banner(err, cx);
            }
        }
    }

    pub(crate) fn set_desktop_pointer_mode(
        &mut self,
        mode: CursorMode,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.preferred_desktop_cursor_mode = mode;
        let note = match mode {
            CursorMode::Smart => "Mouse mode: auto",
            CursorMode::RemoteRendered => "Mouse mode: remote cursor",
            CursorMode::DesktopLocal | CursorMode::GameRelativeLocked => "Mouse mode: local cursor",
        };
        let mut next = self.snapshot.profile.clone();
        next.cursor_mode = mode;
        self.apply_profile_with_note(next, note, cx);
        if let Some(window) = window {
            self.sync_os_input_hooks(window);
        }
    }

    pub(crate) fn toggle_game_pointer_lock(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let unlocking = self.snapshot.profile.cursor_mode == CursorMode::GameRelativeLocked;
        let next_mode = if unlocking {
            self.preferred_desktop_cursor_mode
        } else {
            self.preferred_desktop_cursor_mode = self.snapshot.profile.cursor_mode;
            CursorMode::GameRelativeLocked
        };
        let mut next = self.snapshot.profile.clone();
        next.cursor_mode = next_mode;
        let note = if next_mode == CursorMode::GameRelativeLocked {
            format!(
                "Relative mouse lock for games enabled (press {} to unlock)",
                format_local_shortcut(LocalShortcutAction::ToggleCursorMode)
            )
        } else {
            "Game mouse unlocked; desktop cursor restored".to_owned()
        };
        self.apply_profile_with_note(next, note, cx);
        if unlocking && self.snapshot.profile.cursor_mode != CursorMode::GameRelativeLocked {
            self.game_mode_active = false;
        }
        if let Some(window) = window {
            self.sync_os_input_hooks(window);
        }
    }

    pub(crate) fn open_session_port_forward_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::session::capture_policy::can_open_session_topbar_popovers(self.snapshot.phase) {
            return;
        }
        self.close_control_center(cx);
        self.close_topbar_popovers();
        self.release_input_guard(cx);
        self.port_forward_modal_open = true;
        self.port_forward_error = None;
        self.port_forward_rules = self.bridge.port_forward_rules();
        self.sync_local_cursor_visibility();
        self.sync_os_input_hooks(window);
        cx.notify();
    }

    pub(crate) fn close_session_port_forward_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.port_forward_modal_open = false;
        self.port_forward_error = None;
        self.restore_canvas_capture_state(window, cx);
    }

    pub(crate) fn submit_session_port_forward(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.port_forward_busy {
            return;
        }
        let name_raw = self.pf_name_input.read(cx).value().trim().to_owned();
        let local_raw = self.pf_local_port_input.read(cx).value().trim().to_owned();
        let host_raw = self.pf_remote_host_input.read(cx).value().trim().to_owned();
        let remote_raw = self.pf_remote_port_input.read(cx).value().trim().to_owned();

        let Ok(local_port) = local_raw.parse::<u16>() else {
            self.port_forward_error =
                Some("Please enter a valid local port number (1~65535)".to_owned());
            cx.notify();
            return;
        };
        if local_port == 0 {
            self.port_forward_error = Some("The local port cannot be 0".to_owned());
            cx.notify();
            return;
        }
        let remote_host = if host_raw.is_empty() {
            "127.0.0.1".to_owned()
        } else {
            host_raw
        };
        let Ok(remote_port) = remote_raw.parse::<u16>() else {
            self.port_forward_error =
                Some("Please enter a valid remote port number (1~65535)".to_owned());
            cx.notify();
            return;
        };
        if remote_port == 0 {
            self.port_forward_error = Some("The remote port cannot be 0".to_owned());
            cx.notify();
            return;
        }
        let optional_name = (!name_raw.is_empty()).then_some(name_raw);

        self.port_forward_busy = true;
        self.port_forward_error = None;
        cx.notify();

        let bridge = Arc::clone(&self.bridge);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let created = bridge.add_port_forward_rule(
                        optional_name,
                        local_port,
                        remote_host,
                        remote_port,
                    )?;
                    let rules = bridge.port_forward_rules();
                    Ok::<_, String>((created, rules))
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.port_forward_busy = false;
                match result {
                    Ok((created, rules)) => {
                        view.port_forward_rules = rules;
                        view.port_forward_error = None;
                        view.pf_name_input
                            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        view.pf_local_port_input
                            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        view.pf_remote_port_input
                            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        let (kind, msg) = resolve_port_forward_add_feedback(&created);
                        view.show_banner_with_tone(notice_to_banner_tone(kind), msg, cx);
                    }
                    Err(err) => {
                        view.port_forward_error = Some(err);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_session_port_forward_async(
        &mut self,
        rule_id: Uuid,
        next_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.port_forward_busy {
            return;
        }
        self.port_forward_busy = true;
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let updated = bridge.toggle_port_forward_rule(rule_id, next_enabled)?;
                    let rules = bridge.port_forward_rules();
                    Ok::<_, String>((updated, rules))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.port_forward_busy = false;
                match res {
                    Ok((updated, rules)) => {
                        view.port_forward_rules = rules;
                        view.port_forward_error = None;
                        let (kind, msg) =
                            resolve_port_forward_toggle_feedback(&updated, next_enabled);
                        view.show_banner_with_tone(notice_to_banner_tone(kind), msg, cx);
                    }
                    Err(err) => {
                        view.port_forward_error = Some(err.clone());
                        view.show_error_banner(err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn remove_session_port_forward_async(
        &mut self,
        rule_id: Uuid,
        cx: &mut Context<Self>,
    ) {
        if self.port_forward_busy {
            return;
        }
        self.port_forward_busy = true;
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    bridge.remove_port_forward_rule(rule_id)?;
                    Ok::<_, String>(bridge.port_forward_rules())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.port_forward_busy = false;
                match res {
                    Ok(rules) => {
                        view.port_forward_rules = rules;
                        view.port_forward_error = None;
                        view.show_banner_with_tone(
                            BannerTone::Info,
                            "Port forwarding rule removed",
                            cx,
                        );
                    }
                    Err(err) => {
                        view.port_forward_error = Some(err.clone());
                        view.show_error_banner(err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_always_on_top(&mut self, cx: &mut Context<Self>) {
        let next = !self.always_on_top;
        match self.bridge.set_always_on_top(next) {
            Ok(()) => {
                self.always_on_top = next;
                self.show_banner_note(
                    if next {
                        "Always on top enabled"
                    } else {
                        "Always on top disabled"
                    },
                    cx,
                );
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_mini_window_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = !self.mini_window_mode;
        match self.bridge.set_mini_window_mode(next) {
            Ok(()) => {
                self.mini_window_mode = next;
                if next {
                    self.pre_mini_always_on_top = Some(self.always_on_top);
                    self.always_on_top = true;
                } else {
                    let restore_top = self.pre_mini_always_on_top.take().unwrap_or(false);
                    self.always_on_top = restore_top && self.bridge.set_always_on_top(true).is_ok();
                }
                close_blocking_popovers_for_mini_mode(
                    &mut self.control_center,
                    &mut self.active_topbar_popover,
                );
                self.close_control_center(cx);
                self.restore_canvas_capture_state(window, cx);
                self.show_banner_note(
                    if next {
                        "Switched to mini window mode"
                    } else {
                        "Exited mini window mode"
                    },
                    cx,
                );
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn set_window_opacity(&mut self, opacity: f32, cx: &mut Context<Self>) {
        let clamped = opacity.clamp(0.4, 1.0);
        match self.bridge.set_window_opacity(clamped) {
            Ok(()) => {
                self.window_opacity = clamped;
                let pct = (clamped * 100.0).round() as u8;
                self.show_banner_note(format!("Mini window opacity: {pct}%"), cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }
}
