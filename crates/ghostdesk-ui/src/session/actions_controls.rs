//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_domain::{ChromaSubsampling, ColorDepth, StreamProfile, VideoCodecKind};
use gpui_kit::{Context, Window};

use crate::session::{
    RemoteSessionView, TopbarPopover,
    capabilities::{BannerTone, SYSTEM_CONTROL_ACK_TIMEOUT, SessionFeature},
    capture_policy::should_auto_unmute_on_volume_change,
    control_center::ControlCenterState,
    control_center_quality::BitrateChoice,
};

pub fn close_blocking_popovers_for_mini_mode(
    control_center: &mut ControlCenterState,
    active_topbar_popover: &mut Option<TopbarPopover>,
) {
    control_center.close_menu();
    *active_topbar_popover = None;
}

impl RemoteSessionView {
    pub(crate) fn schedule_pending_ack_timeout_check(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SYSTEM_CONTROL_ACK_TIMEOUT + Duration::from_millis(50))
                .await;
            let _ = this.update(cx, |view, cx| {
                view.expire_stale_pending_acks(cx);
            });
        })
        .detach();
    }

    pub(crate) fn expire_stale_pending_acks(&mut self, cx: &mut Context<Self>) {
        let before = self.control_ack_snapshot();
        if !before.has_any_pending() {
            return;
        }
        let had_pending_mic = before.pending_mic_passthrough.is_some();
        let had_pending_intercom = before.pending_voice_intercom.is_some();
        let had_pending_virtual = before.pending_virtual_display.is_some();
        let (expired, after) = self.with_control_ack(|ack| {
            let expired = ack.expire_stale_pending(Instant::now());
            (expired, ack.clone())
        });
        if expired.is_empty() {
            return;
        }
        let voice_timed_out = (had_pending_mic && after.pending_mic_passthrough.is_none())
            || (had_pending_intercom && after.pending_voice_intercom.is_none());
        if voice_timed_out {
            self.bridge.clear_pending_voice_requests();
        }
        if had_pending_virtual && after.pending_virtual_display.is_none() {
            self.pending_virtual_display_preset = None;
        }
        for outcome in expired {
            self.show_banner_with_tone(outcome.tone, outcome.message, cx);
        }
    }

    pub(crate) fn apply_profile_with_note(
        &mut self,
        profile: StreamProfile,
        success_note: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let cursor_changed = self.snapshot.profile.cursor_mode != profile.cursor_mode;
        match self.bridge.update_profile(profile.clone()) {
            Ok(()) => {
                self.snapshot.profile = profile;
                if cursor_changed {
                    self.input_bridge.reset_relative_anchor();
                    self.sync_local_cursor_visibility();
                }
                self.show_banner_note(success_note, cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn select_bitrate_choice(
        &mut self,
        choice: BitrateChoice,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut next = self.snapshot.profile.clone();
        choice.apply_to_profile(&mut next);
        let note = match choice {
            BitrateChoice::Auto => "Bitrate policy: auto adaptive".to_owned(),
            BitrateChoice::Preset(kbps) => format!("Bitrate policy: {} Mbps", kbps / 1_000),
            BitrateChoice::Custom(kbps) => format!("Custom bitrate applied: {} Mbps", kbps / 1_000),
        };
        let cursor_changed = self.snapshot.profile.cursor_mode != next.cursor_mode;
        match self.bridge.update_profile(next.clone()) {
            Ok(()) => {
                self.bitrate_choice = choice;
                self.custom_bitrate_enabled = matches!(choice, BitrateChoice::Custom(_));
                self.custom_bitrate_preview_mbps = choice.display_mbps();
                self.snapshot.profile = next;
                if cursor_changed {
                    self.input_bridge.reset_relative_anchor();
                    self.sync_local_cursor_visibility();
                }
                self.show_banner_note(note, cx);
                true
            }
            Err(err) => {
                self.show_error_banner(err, cx);
                false
            }
        }
    }

    pub(crate) fn toggle_custom_bitrate_mode(
        &mut self,
        enabled: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let mbps = self.custom_bitrate_preview_mbps.clamp(
            BitrateChoice::MIN_CUSTOM_MBPS,
            BitrateChoice::MAX_CUSTOM_MBPS,
        );
        let target = if enabled {
            BitrateChoice::Custom(mbps * 1_000)
        } else {
            BitrateChoice::Auto
        };
        if self.select_bitrate_choice(target, cx)
            && let Some(window) = window
        {
            let synced_mbps = self.bitrate_choice.display_mbps() as f32;
            self.custom_bitrate_slider.update(cx, |s, cx| {
                s.set_value(synced_mbps, window, cx);
            });
        }
    }

    pub(crate) fn toggle_force_relay(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.force_relay_pending.is_some() {
            return;
        }
        match self.bridge.set_force_relay(enabled) {
            Ok(()) => {
                self.force_relay_enabled = enabled;
                self.force_relay_pending = Some(enabled);
                self.show_banner_note(
                    if enabled {
                        "Switching to the encrypted relay…"
                    } else {
                        "Restoring direct-first mode…"
                    },
                    cx,
                );
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_game_mode(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if !self.game_mode_active {
            let prev = (self.snapshot.profile.clone(), self.bitrate_choice);
            let mut game = StreamProfile::high_refresh_game();
            if !self.control_ack_snapshot().hardware_codec_enabled {
                game.preferred_codec = VideoCodecKind::H264;
                game.chroma = ChromaSubsampling::Yuv420;
                game.color_depth = ColorDepth::Bit8;
            }
            match self.bridge.update_profile(game.clone()) {
                Ok(()) => {
                    self.pre_game_profile = Some(prev);
                    self.game_mode_active = true;
                    let game_choice = BitrateChoice::Custom(game.max_bitrate_kbps);
                    self.bitrate_choice = game_choice;
                    self.custom_bitrate_enabled = true;
                    self.custom_bitrate_preview_mbps = game_choice.display_mbps();
                    self.snapshot.profile = game;
                    self.input_bridge.reset_relative_anchor();
                    self.sync_local_cursor_visibility();
                    if let Some(window) = window {
                        let mbps = self.custom_bitrate_preview_mbps as f32;
                        self.custom_bitrate_slider.update(cx, |s, cx| {
                            s.set_value(mbps, window, cx);
                        });
                        self.sync_os_input_hooks(window);
                    }
                    self.show_banner_note(
                        "High refresh game mode enabled (144 fps · relative mouse lock for games)",
                        cx,
                    );
                }
                Err(err) => self.show_error_banner(err, cx),
            }
        } else {
            let (restored_profile, restored_bitrate) = self
                .pre_game_profile
                .clone()
                .unwrap_or_else(|| (StreamProfile::balanced(), BitrateChoice::Auto));
            match self.bridge.update_profile(restored_profile.clone()) {
                Ok(()) => {
                    self.pre_game_profile = None;
                    self.game_mode_active = false;
                    self.bitrate_choice = restored_bitrate;
                    self.custom_bitrate_enabled =
                        matches!(restored_bitrate, BitrateChoice::Custom(_));
                    self.custom_bitrate_preview_mbps = restored_bitrate.display_mbps();
                    self.snapshot.profile = restored_profile;
                    self.input_bridge.reset_relative_anchor();
                    self.sync_local_cursor_visibility();
                    if let Some(window) = window {
                        let mbps = self.custom_bitrate_preview_mbps as f32;
                        self.custom_bitrate_slider.update(cx, |s, cx| {
                            s.set_value(mbps, window, cx);
                        });
                        self.sync_os_input_hooks(window);
                    }
                    self.show_banner_note(
                        "Exited high refresh game mode; normal streaming config restored",
                        cx,
                    );
                }
                Err(err) => self.show_error_banner(err, cx),
            }
        }
    }

    pub(crate) fn toggle_hardware_codec(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.control_ack_snapshot().pending_hardware_codec.is_some() {
            return;
        }
        match self.bridge.set_hardware_codec(enabled) {
            Ok(()) => {
                let note = self.with_control_ack(|ack| ack.begin_hardware_codec(enabled));
                self.schedule_pending_ack_timeout_check(cx);
                self.show_banner_with_tone(BannerTone::Info, note, cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_remote_audio(&mut self, cx: &mut Context<Self>) {
        let next = !self.snapshot.profile.audio_enabled;
        self.set_remote_audio_enabled(next, cx);
    }

    pub(crate) fn set_remote_audio_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let decision = self.feature_capability(SessionFeature::SystemAudio);
        if !decision.enabled {
            self.show_error_banner(
                decision.disabled_reason.unwrap_or_else(|| {
                    "System audio capture is not ready on the remote".to_owned()
                }),
                cx,
            );
            return;
        }
        let mut next = self.snapshot.profile.clone();
        next.audio_enabled = enabled;
        self.apply_profile_with_note(
            next,
            if enabled {
                "Playing host audio"
            } else {
                "Local playback muted"
            },
            cx,
        );
    }

    pub(crate) fn set_audio_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        let clamped = volume.clamp(0.0, 1.0);
        match self.bridge.set_audio_volume(clamped) {
            Ok(()) => {
                self.audio_volume = clamped;
                if clamped > 0.0 {
                    self.last_nonzero_volume = clamped;
                }
                let audio_supported = self.feature_capability(SessionFeature::SystemAudio).enabled;
                if should_auto_unmute_on_volume_change(
                    self.snapshot.profile.audio_enabled,
                    clamped,
                    audio_supported,
                ) {
                    let mut next = self.snapshot.profile.clone();
                    next.audio_enabled = true;
                    if self.bridge.update_profile(next.clone()).is_ok() {
                        self.snapshot.profile = next;
                    }
                }
                cx.notify();
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_audio_mute_quick(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let audio_enabled = self.snapshot.profile.audio_enabled;
        let vol_pct = (self.audio_volume * 100.0).round().clamp(0.0, 100.0) as u8;
        let restored = if self.last_nonzero_volume > 0.0 {
            self.last_nonzero_volume.clamp(0.01, 1.0)
        } else {
            0.5
        };

        if audio_enabled && vol_pct == 0 {
            self.set_audio_volume(restored, cx);
            if let Some(window) = window {
                self.volume_slider.update(cx, |s, cx| {
                    s.set_value((restored * 100.0).round(), window, cx);
                });
            }
        } else if !audio_enabled && vol_pct == 0 {
            self.set_remote_audio_enabled(true, cx);
            if self.snapshot.profile.audio_enabled {
                self.set_audio_volume(restored, cx);
                if let Some(window) = window {
                    self.volume_slider.update(cx, |s, cx| {
                        s.set_value((restored * 100.0).round(), window, cx);
                    });
                }
            }
        } else {
            if audio_enabled && self.audio_volume > 0.0 {
                self.last_nonzero_volume = self.audio_volume;
            }
            self.toggle_remote_audio(cx);
        }
    }

    pub(crate) fn select_audio_output_device(
        &mut self,
        device_id: Option<String>,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        match self.bridge.select_audio_output_device(device_id.clone()) {
            Ok(()) => {
                self.selected_output_device = device_id;
                self.show_banner_note(format!("Playback output device switched to: {label}"), cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn select_audio_input_device(
        &mut self,
        device_id: Option<String>,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        match self.bridge.select_audio_input_device(device_id.clone()) {
            Ok(()) => {
                self.selected_input_device = device_id;
                self.show_banner_note(format!("Microphone input device switched to: {label}"), cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_mic_passthrough(&mut self, cx: &mut Context<Self>) {
        let control_ack = self.control_ack_snapshot();
        if control_ack.pending_mic_passthrough.is_some()
            || control_ack.pending_voice_intercom.is_some()
        {
            return;
        }
        let next = !control_ack.mic_passthrough_enabled;
        if next {
            let decision = self.feature_capability(SessionFeature::MicPassthrough);
            if !decision.enabled {
                self.show_error_banner(
                    decision.disabled_reason.unwrap_or_else(|| {
                        "The host has no virtual microphone sound card configured. Configure it in “Settings → Drivers” on the host".to_owned()
                    }),
                    cx,
                );
                return;
            }
        }
        match self.bridge.set_mic_passthrough(next) {
            Ok(()) => {
                let note = self.with_control_ack(|ack| ack.begin_mic_passthrough(next));
                self.schedule_pending_ack_timeout_check(cx);
                self.show_banner_with_tone(BannerTone::Info, note, cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn toggle_voice_intercom(&mut self, cx: &mut Context<Self>) {
        let control_ack = self.control_ack_snapshot();
        if control_ack.pending_voice_intercom.is_some()
            || control_ack.pending_mic_passthrough.is_some()
        {
            return;
        }
        let next = !control_ack.voice_intercom_enabled;
        if next {
            let decision = self.feature_capability(SessionFeature::VoiceIntercom);
            if !decision.enabled {
                self.show_error_banner(
                    decision.disabled_reason.unwrap_or_else(|| {
                        "The host detected no usable speaker output device, so voice chat is not supported".to_owned()
                    }),
                    cx,
                );
                return;
            }
        }
        match self.bridge.set_voice_intercom(next) {
            Ok(()) => {
                let note = self.with_control_ack(|ack| ack.begin_voice_intercom(next));
                self.schedule_pending_ack_timeout_check(cx);
                self.show_banner_with_tone(BannerTone::Info, note, cx);
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }
}
