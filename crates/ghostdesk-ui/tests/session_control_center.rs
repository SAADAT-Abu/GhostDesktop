//! @author kongweiguang

use std::{
    sync::{Arc, Barrier, Mutex},
    time::{Duration, Instant},
};

use ghostdesk_application::{HostPlatformCapabilities, SystemControlKind};
use ghostdesk_domain::{
    ChromaSubsampling, ColorDepth, DeviceOs, PrivacyScreenMode, QualityPreset, StreamProfile,
};
use ghostdesk_ui::{
    BannerTone, InputBridge, SessionFeature, SystemControlAck, SystemControlAckTracker,
    TrackedSystemControlAck, evaluate_feature_capability,
    session::{
        BitrateChoice,
        capabilities::{SYSTEM_CONTROL_ACK_TIMEOUT, compute_adaptive_resolution_target},
        format_privacy_mode_hint,
    },
};

#[test]
fn exclusive_virtual_display_ack_does_not_wait_for_topology() {
    let mut tracker = SystemControlAckTracker::default();
    let start = Instant::now();
    tracker.begin_virtual_display_at(start);
    tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VirtualDisplay,
        accepted: true,
        detail: None,
    });
    assert!(!tracker.has_any_pending());
    assert!(
        tracker
            .expire_stale_pending(start + SYSTEM_CONTROL_ACK_TIMEOUT)
            .is_empty()
    );
}

#[test]
fn ack_tracker_expires_stale_pending_after_eight_seconds_without_inverting_state() {
    assert_eq!(SYSTEM_CONTROL_ACK_TIMEOUT, Duration::from_secs(8));

    let mut tracker = SystemControlAckTracker::default();
    assert!(tracker.restore_host_audio);
    assert!(tracker.hardware_codec_enabled);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(!tracker.has_any_pending());

    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let _ = tracker.begin_host_mute_at(true, t0);
    let _ = tracker.begin_mic_passthrough_at(true, t0);
    let _ = tracker.begin_hardware_codec_at(false, t0);
    tracker.begin_display_mode_at(t0);
    tracker.begin_display_scale_at(t0);
    assert!(tracker.has_any_pending());

    let before_timeout = tracker.expire_stale_pending(t0 + Duration::from_secs(7));
    assert!(before_timeout.is_empty());
    assert!(tracker.pending_privacy_screen.is_some());
    assert!(tracker.pending_host_mute.is_some());
    assert!(tracker.pending_mic_passthrough.is_some());
    assert!(!tracker.privacy_screen_enabled);
    assert!(!tracker.host_muted);
    assert!(!tracker.mic_passthrough_enabled);
    assert!(tracker.hardware_codec_enabled);

    let expired = tracker.expire_stale_pending(t0 + Duration::from_secs(8));
    assert_eq!(expired.len(), 6);
    assert!(expired.iter().all(|o| o.tone == BannerTone::Error));
    assert!(expired.iter().all(|o| o.message.contains("timed out")));
    assert!(!tracker.has_any_pending());
    assert!(!tracker.privacy_screen_enabled);
    assert!(!tracker.host_muted);
    assert!(!tracker.mic_passthrough_enabled);
    assert!(tracker.hardware_codec_enabled);
}

#[test]
fn ack_tracker_commits_all_extended_control_kinds_and_prevents_in_flight_inversion() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    assert_eq!(
        tracker.pending_privacy_screen.map(|op| op.target),
        Some(PrivacyScreenMode::BlackoutCurtain)
    );
    let ok_curtain = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: None,
    });
    assert_eq!(ok_curtain.tone, BannerTone::Success);
    assert!(tracker.privacy_screen_enabled);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.pending_privacy_screen.is_none());

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::MonitorPowerOff, t0);
    let fail_power = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: false,
        detail: Some("Monitor does not support DDC/CI power-off".to_owned()),
    });
    assert_eq!(fail_power.tone, BannerTone::Error);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.pending_privacy_screen.is_none());

    let _ = tracker.begin_mic_passthrough_at(true, t0);
    let ok_mic = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: true,
        detail: None,
    });
    assert_eq!(ok_mic.tone, BannerTone::Success);
    assert!(tracker.mic_passthrough_enabled);

    let _ = tracker.begin_hardware_codec_at(false, t0);
    let ok_hw = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::HardwareCodec,
        accepted: true,
        detail: None,
    });
    assert_eq!(ok_hw.tone, BannerTone::Success);
    assert!(!tracker.hardware_codec_enabled);

    tracker.begin_display_mode_at(t0);
    let ok_mode = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::DisplayMode,
        accepted: true,
        detail: Some("Switched to 1920×1080 @ 60Hz".to_owned()),
    });
    assert_eq!(ok_mode.tone, BannerTone::Success);
    assert!(tracker.pending_display_mode.is_none());

    tracker.begin_display_scale_at(t0);
    let err_scale = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::DisplayScale,
        accepted: false,
        detail: Some("Wayland does not support dynamic scaling yet".to_owned()),
    });
    assert_eq!(err_scale.tone, BannerTone::Error);
    assert!(tracker.pending_display_scale.is_none());

    let ok_launch = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::LaunchApp,
        accepted: true,
        detail: None,
    });
    assert_eq!(ok_launch.tone, BannerTone::Success);
}

#[test]
fn bitrate_choice_auto_highlight_survives_fps_and_chroma_changes_and_custom_clamps() {
    let mut choice = BitrateChoice::default();
    assert!(choice.is_auto());
    assert_eq!(choice.max_bitrate_kbps(), 45_000);

    let mut profile = StreamProfile::balanced();
    choice.apply_to_profile(&mut profile);
    assert_eq!(profile.quality_preset, QualityPreset::Balanced);

    profile.target_fps = 144;
    profile.chroma = ChromaSubsampling::Yuv444;
    profile.color_depth = ColorDepth::Bit10;
    profile.quality_preset = QualityPreset::Custom;
    assert!(
        choice.is_auto(),
        "changing frame rate or 4:4:4 must never break the Auto bitrate highlight"
    );

    let preset_30m = BitrateChoice::Preset(BitrateChoice::ORIGINAL_KBPS);
    preset_30m.apply_to_profile(&mut profile);
    assert_eq!(profile.max_bitrate_kbps, 30_000);
    assert!(!preset_30m.is_auto());

    choice = BitrateChoice::Custom(1_000).step_custom(-10);
    assert_eq!(choice, BitrateChoice::Custom(1_000));
    choice = BitrateChoice::Custom(496_000).step_custom(10);
    assert_eq!(choice, BitrateChoice::Custom(500_000));
    assert_eq!(choice.display_mbps(), 500);
}

#[test]
fn adaptive_window_resolution_target_clamps_even_min_size_and_hysteresis() {
    assert_eq!(
        compute_adaptive_resolution_target(1281.0, 721.0, 1.5, None),
        Some((1922, 1082))
    );
    assert_eq!(
        compute_adaptive_resolution_target(300.0, 200.0, 1.0, None),
        Some((640, 480))
    );
    assert_eq!(
        compute_adaptive_resolution_target(1285.0, 725.0, 1.0, Some((1280, 720))),
        None
    );
    assert_eq!(
        compute_adaptive_resolution_target(1300.0, 720.0, 1.0, Some((1280, 720))),
        Some((1300, 720))
    );
    assert_eq!(
        compute_adaptive_resolution_target(f32::NAN, 720.0, 1.0, None),
        None
    );
}

#[test]
fn new_platform_capabilities_and_input_capture_forwarding_work() {
    let caps = HostPlatformCapabilities {
        supports_privacy_screen: true,
        supports_lock_input: true,
        supports_host_mute: true,
        supports_virtual_display: true,
        supports_ctrl_alt_del: true,
        supports_system_audio: true,
        supports_clipboard: true,
        supports_mic_passthrough: false,
        supports_voice_intercom: true,
        supports_display_mode_switch: false,
        supports_display_scale_switch: false,
        supports_quick_launch: false,
        supports_remote_terminal: false,
        missing_permissions: Vec::new(),
    };

    assert!(
        !evaluate_feature_capability(
            SessionFeature::MicPassthrough,
            Some(DeviceOs::Windows),
            Some(&caps)
        )
        .enabled
    );
    assert!(
        !evaluate_feature_capability(
            SessionFeature::DisplayModeSwitch,
            Some(DeviceOs::Linux),
            Some(&caps)
        )
        .enabled
    );
    assert!(
        !evaluate_feature_capability(
            SessionFeature::DisplayScaleSwitch,
            Some(DeviceOs::MacOs),
            Some(&caps)
        )
        .enabled
    );

    let mut bridge = InputBridge::with_local_os(DeviceOs::Windows);
    assert!(!bridge.should_forward_system_shortcuts());
    bridge.set_capturing(true);
    assert!(bridge.should_forward_system_shortcuts());
}

#[test]
fn ack_tracker_reset_for_new_session_clears_committed_and_pending_states() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::MonitorPowerOff, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: None,
    });
    let _ = tracker.begin_host_mute_at(true, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MuteHostAudio,
        accepted: true,
        detail: None,
    });
    let _ = tracker.begin_lock_remote_input_at(true, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::LockRemoteInput,
        accepted: true,
        detail: None,
    });
    let _ = tracker.begin_mic_passthrough_at(true, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: true,
        detail: None,
    });
    let _ = tracker.begin_hardware_codec_at(false, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::HardwareCodec,
        accepted: true,
        detail: None,
    });
    tracker.restore_host_audio = false;

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::Off, t0);
    let _ = tracker.begin_host_mute_at(false, t0);
    tracker.begin_virtual_display_at(t0);
    tracker.begin_restore_displays_at(t0);
    tracker.begin_display_mode_at(t0);
    tracker.begin_display_scale_at(t0);
    assert!(tracker.has_any_pending());
    assert!(tracker.privacy_screen_enabled);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::MonitorPowerOff);
    assert!(tracker.host_muted);
    assert!(tracker.remote_input_locked);
    assert!(tracker.mic_passthrough_enabled);
    assert!(!tracker.hardware_codec_enabled);
    assert!(!tracker.restore_host_audio);

    tracker.reset_for_new_session();

    assert!(!tracker.has_any_pending());
    assert!(!tracker.privacy_screen_enabled);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(!tracker.host_muted);
    assert!(!tracker.remote_input_locked);
    assert!(!tracker.mic_passthrough_enabled);
    assert!(tracker.hardware_codec_enabled);
    assert!(tracker.restore_host_audio);
}

#[test]
fn video_frame_store_push_owned_zero_copy_preserves_bgra_pixels_for_screenshot() {
    use ghostdesk_application::ports::media::{DecodedFrame, PixelFormat};
    use ghostdesk_ui::VideoFrameStore;

    let mut store = VideoFrameStore::default();
    let pixels = vec![
        10u8, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
    ];
    let frame = DecodedFrame {
        frame_seq: 7,
        capture_timestamp_us: 100_000,
        decode_time_us: 500,
        width: 2,
        height: 2,
        stride: 8,
        pixel_format: PixelFormat::Bgra8,
        data: pixels.clone(),
    };
    let rendered = store
        .push_decoded_frame_owned(frame)
        .expect("owned push must succeed");
    assert_eq!(store.resolution(), (2, 2));
    assert_eq!(store.last_frame_seq(), 7);
    assert_eq!(rendered.as_bytes(0), Some(pixels.as_slice()));
}

#[test]
fn control_center_panel_geometry_tab_state_and_volume_auto_unmute_work() {
    use ghostdesk_ui::session::{
        CONTROL_CENTER_PANEL_MIN_WIDTH_PX, CONTROL_CENTER_PANEL_WIDTH_PX, ControlCenterTab,
        capture_policy::should_auto_unmute_on_volume_change, compute_control_center_panel_geometry,
        control_center::ControlCenterState,
    };

    let regular = compute_control_center_panel_geometry(1280.0, 800.0, 36.0, false);
    assert_eq!(regular.width_px, CONTROL_CENTER_PANEL_WIDTH_PX);
    assert_eq!(regular.top_offset_px, 40.0);
    assert_eq!(regular.max_height_px, 740.0);

    let mini = compute_control_center_panel_geometry(520.0, 340.0, 36.0, false);
    assert_eq!(mini.width_px, CONTROL_CENTER_PANEL_WIDTH_PX);
    assert_eq!(mini.max_height_px, 280.0);

    let ultra_narrow = compute_control_center_panel_geometry(320.0, 160.0, 36.0, false);
    assert!(
        ultra_narrow.width_px >= CONTROL_CENTER_PANEL_MIN_WIDTH_PX
            && ultra_narrow.width_px <= 304.0
    );
    let snapped_top = ultra_narrow
        .top_offset_px
        .min(160.0 - 8.0 - ultra_narrow.max_height_px);
    assert!(
        snapped_top >= 40.0,
        "control center on a short viewport must never intrude into the 36px topbar: y={snapped_top}"
    );

    let mut cc = ControlCenterState::default();
    cc.open_menu();
    assert!(cc.open);
    assert_eq!(cc.active_tab, ControlCenterTab::Quality);
    assert!(cc.select_tab(ControlCenterTab::Display));
    cc.show_more_resolutions = true;
    cc.show_more_scales = true;
    assert!(cc.step_tab(1));
    assert_eq!(cc.active_tab, ControlCenterTab::Audio);
    assert!(!cc.show_more_resolutions && !cc.show_more_scales);
    assert!(cc.step_tab(-1));
    assert_eq!(cc.active_tab, ControlCenterTab::Display);
    assert!(cc.step_tab(-2));
    assert_eq!(cc.active_tab, ControlCenterTab::Tools);

    assert!(should_auto_unmute_on_volume_change(false, 0.35, true));
    assert!(!should_auto_unmute_on_volume_change(false, 0.0, true));
    assert!(!should_auto_unmute_on_volume_change(true, 0.5, true));
    assert!(!should_auto_unmute_on_volume_change(false, 0.5, false));
}

#[test]
fn other_resolutions_flyout_marks_active_resolution_while_keeping_level2_modes_exclusive() {
    use ghostdesk_ui::session::{
        DisplayResolutionMode, is_flyout_resolution_selected, resolve_resolution_menu_selection,
    };

    let follow_remote_sel = resolve_resolution_menu_selection(DisplayResolutionMode::FollowRemote);
    assert!(follow_remote_sel.follow_remote_checked);
    assert!(!follow_remote_sel.follow_local_checked);
    assert!(!follow_remote_sel.adaptive_window_checked);
    assert_eq!(follow_remote_sel.custom_selected, None);

    assert!(is_flyout_resolution_selected(
        follow_remote_sel.custom_selected,
        false,
        (3840, 2160),
        (3840, 2160),
    ));
    assert!(!is_flyout_resolution_selected(
        follow_remote_sel.custom_selected,
        false,
        (3840, 2160),
        (1920, 1080),
    ));

    assert!(is_flyout_resolution_selected(
        Some((1920, 1080)),
        false,
        (3840, 2160),
        (1920, 1080),
    ));
    assert!(!is_flyout_resolution_selected(
        Some((1920, 1080)),
        false,
        (3840, 2160),
        (3840, 2160),
    ));

    assert!(!is_flyout_resolution_selected(
        None,
        true,
        (1920, 1080),
        (1920, 1080),
    ));
}

#[test]
fn detach_virtual_display_ack_formats_destroy_message_without_affecting_attach_ack() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();

    tracker.begin_virtual_display_at(t0);
    let detach_err = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::DetachVirtualDisplay,
        accepted: false,
        detail: Some("Active virtual display #1 not found".to_owned()),
    });
    assert_eq!(detach_err.tone, BannerTone::Error);
    assert!(
        detach_err
            .message
            .contains("Failed to remove the virtual display")
    );
    assert!(
        !detach_err
            .message
            .contains("Failed to enable the virtual display")
    );
    assert!(!tracker.has_any_pending());

    tracker.begin_virtual_display_at(t0);
    let detach_ok = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::DetachVirtualDisplay,
        accepted: true,
        detail: None,
    });
    assert_eq!(detach_ok.tone, BannerTone::Success);
    assert_eq!(detach_ok.message, "Removed the selected virtual display");
    assert!(!detach_ok.virtual_display_accepted);

    tracker.begin_virtual_display_at(t0);
    let attach_ok = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VirtualDisplay,
        accepted: true,
        detail: None,
    });
    assert_eq!(attach_ok.tone, BannerTone::Success);
    assert_eq!(attach_ok.message, "Virtual display enabled");
    assert!(attach_ok.virtual_display_accepted);
}

#[test]
fn privacy_screen_duplicate_and_unsolicited_acks_never_flip_committed_mode() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();
    let privacy_ack = |accepted: bool, detail: Option<&str>| SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted,
        detail: detail.map(str::to_owned),
    };

    let unsolicited = tracker.apply_ack(&privacy_ack(true, None));
    assert_eq!(unsolicited.tone, BannerTone::Info);
    assert!(unsolicited.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(!tracker.privacy_screen_enabled);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let on = tracker.apply_ack(&privacy_ack(true, None));
    assert_eq!(on.tone, BannerTone::Success);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.privacy_screen_enabled);
    assert_eq!(tracker.next_privacy_toggle_target(), PrivacyScreenMode::Off);

    let duplicate_on = tracker.apply_ack(&privacy_ack(true, Some("Late duplicate receipt")));
    assert_eq!(duplicate_on.tone, BannerTone::Info);
    assert!(duplicate_on.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.privacy_screen_enabled);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::MonitorPowerOff, t0);
    let power_on = tracker.apply_ack(&privacy_ack(true, None));
    assert_eq!(power_on.tone, BannerTone::Success);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::MonitorPowerOff);
    assert!(tracker.privacy_screen_enabled);
    let duplicate_power = tracker.apply_ack(&privacy_ack(true, None));
    assert!(duplicate_power.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::MonitorPowerOff);
    assert!(tracker.privacy_screen_enabled);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::Off, t0);
    let off = tracker.apply_ack(&privacy_ack(true, None));
    assert_eq!(off.tone, BannerTone::Success);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(!tracker.privacy_screen_enabled);
    assert_eq!(
        tracker.next_privacy_toggle_target(),
        PrivacyScreenMode::BlackoutCurtain
    );
    let duplicate_off = tracker.apply_ack(&privacy_ack(true, None));
    assert!(duplicate_off.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(!tracker.privacy_screen_enabled);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let _ = tracker.apply_ack(&privacy_ack(true, None));
    let unsolicited_after_on = tracker.apply_ack(&privacy_ack(true, None));
    assert!(unsolicited_after_on.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.privacy_screen_enabled);
}

#[test]
fn rejected_privacy_off_preserves_active_committed_mode() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: None,
    });
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::Off, t0);
    let rejected = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: false,
        detail: Some("Restore failed".to_owned()),
    });
    assert_eq!(rejected.tone, BannerTone::Error);
    assert!(
        rejected.message.contains("Restore failed"),
        "{}",
        rejected.message
    );
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.privacy_screen_enabled);
    assert!(tracker.pending_privacy_screen.is_none());
}

#[test]
fn explicit_privacy_off_is_always_allowed_even_when_tracker_reads_off() {
    let mut tracker = SystemControlAckTracker::default();
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(
        tracker.should_send_privacy_mode(PrivacyScreenMode::Off),
        "after remote state drift or timeout, explicit Off must always be allowed as a safe recovery request"
    );
    assert!(tracker.should_send_privacy_mode(PrivacyScreenMode::BlackoutCurtain));
    assert!(tracker.should_send_privacy_mode(PrivacyScreenMode::MonitorPowerOff));

    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: None,
    });
    assert!(
        tracker.should_send_privacy_mode(PrivacyScreenMode::Off),
        "switching Off from an enabled state must be allowed"
    );
    assert!(
        !tracker.should_send_privacy_mode(PrivacyScreenMode::BlackoutCurtain),
        "duplicate non-Off requests matching the confirmed mode must be suppressed"
    );
    assert!(tracker.should_send_privacy_mode(PrivacyScreenMode::MonitorPowerOff));
}

#[test]
fn unsolicited_success_acks_for_other_switches_never_invert_state() {
    let mut tracker = SystemControlAckTracker::default();
    for action in [
        SystemControlKind::LockRemoteInput,
        SystemControlKind::MuteHostAudio,
        SystemControlKind::HardwareCodec,
    ] {
        let outcome = tracker.apply_ack(&SystemControlAck {
            action,
            accepted: true,
            detail: None,
        });
        assert_eq!(outcome.tone, BannerTone::Info);
        assert!(outcome.message.is_empty());
    }
    assert!(!tracker.remote_input_locked);
    assert!(!tracker.host_muted);
    assert!(tracker.hardware_codec_enabled);
}

#[test]
fn macos_blackout_hint_never_promises_workstation_locking() {
    let hint = format_privacy_mode_hint(
        PrivacyScreenMode::BlackoutCurtain,
        Some(DeviceOs::MacOs),
        true,
        true,
        false,
        None,
    );
    assert!(
        hint.contains("⌃⌥P"),
        "must preserve the macOS physical emergency exit shortcut hint"
    );
    assert!(
        hint.contains("exit privacy mode in an emergency"),
        "should accurately describe emergency exit from privacy mode only"
    );
    assert!(
        !hint.contains("Lock screen"),
        "macOS ⌃⌥P does not lock the remote desktop; copy must not falsely promise screen lock"
    );
}

#[test]
fn tracked_ack_matches_request_sequence_and_commits_actual_effective_mode() {
    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::MonitorPowerOff, t0);
    let seq = tracker
        .pending_privacy_request_seq()
        .expect("must assign a request sequence");
    assert!(tracker.pending_privacy_screen.is_some_and(|op| op.tracked));

    let legacy = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: Some("Late receipt from legacy peer".to_owned()),
    });
    assert_eq!(legacy.tone, BannerTone::Info);
    assert!(legacy.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(tracker.pending_privacy_screen.is_some());

    let wrong = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: seq + 99,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::MonitorPowerOff,
        input_locked: false,
        recovery_pending: false,
        detail: None,
    });
    assert!(wrong.message.is_empty());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(tracker.pending_privacy_screen.is_some());

    let applied = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        recovery_pending: false,
        detail: None,
    });
    assert_eq!(applied.tone, BannerTone::Success);
    assert!(
        applied.message.contains("Privacy black screen"),
        "success message must state the actual effective mode: {}",
        applied.message
    );
    assert!(!applied.message.contains("Turn off remote physical screen"));
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.privacy_screen_enabled);
    assert!(!tracker.privacy_recovery_pending);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::Off, t0);
    let off_seq = tracker
        .pending_privacy_request_seq()
        .expect("Off must assign a sequence");
    let pending_recovery = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: off_seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        recovery_pending: true,
        detail: None,
    });
    assert_eq!(pending_recovery.tone, BannerTone::Error);
    assert!(pending_recovery.message.contains("restore responsibility"));
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.privacy_recovery_pending);
}

#[test]
fn tracked_input_lock_ack_reports_actual_lock_and_recovery_state() {
    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let t0 = Instant::now();
    let _ = tracker.begin_lock_remote_input_at(true, t0);
    let seq = tracker
        .pending_input_lock_request_seq()
        .expect("must assign a sequence");

    let mismatch = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::LockRemoteInput,
        request_seq: seq + 1,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: true,
        recovery_pending: false,
        detail: None,
    });
    assert!(mismatch.message.is_empty());
    assert!(!tracker.remote_input_locked);
    assert!(tracker.pending_remote_input_lock.is_some());

    let ack = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::LockRemoteInput,
        request_seq: seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        recovery_pending: true,
        detail: Some("Unlock failed with recovery pending".to_owned()),
    });
    assert_eq!(ack.tone, BannerTone::Error);
    assert!(
        !tracker.remote_input_locked,
        "must commit the actual reported lock state"
    );
    assert!(tracker.input_lock_recovery_pending);
    assert!(tracker.pending_remote_input_lock.is_none());
}

#[test]
fn legacy_peer_timeout_marks_uncertain_and_late_ack_never_commits_new_request() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let expired = tracker.expire_stale_pending(t0 + Duration::from_secs(8));
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].tone, BannerTone::Error);
    assert!(tracker.legacy_privacy_uncertain);
    assert!(tracker.privacy_reconcile_required());
    assert!(tracker.pending_privacy_screen.is_none());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let late = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        accepted: true,
        detail: Some("Late legacy receipt".to_owned()),
    });
    assert_eq!(late.tone, BannerTone::Error);
    assert!(
        late.message.contains("uncertain"),
        "late legacy ACK must indicate reconciliation is required instead of committing a new request"
    );
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(!tracker.privacy_screen_enabled);

    tracker.reset_for_new_session();
    assert!(!tracker.legacy_privacy_uncertain);
    assert!(!tracker.privacy_reconcile_required());
}

#[test]
fn tracked_timeout_allows_explicit_safe_recovery_and_late_ack_reconciles() {
    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::MonitorPowerOff, t0);
    let stale_seq = tracker
        .pending_privacy_request_seq()
        .expect("should assign privacy request sequence");
    let expired = tracker.expire_stale_pending(t0 + Duration::from_secs(8));
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].tone, BannerTone::Error);
    assert!(tracker.privacy_outcome_unknown);
    assert!(tracker.privacy_reconcile_required());
    assert!(tracker.pending_privacy_screen.is_none());
    assert!(tracker.should_send_privacy_mode(PrivacyScreenMode::Off));

    let late = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: stale_seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::MonitorPowerOff,
        input_locked: false,
        recovery_pending: false,
        detail: None,
    });
    assert_eq!(late.tone, BannerTone::Info);
    assert!(late.message.contains("reconciled"), "{}", late.message);
    assert!(!tracker.privacy_outcome_unknown);
    assert!(!tracker.privacy_reconcile_required());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::MonitorPowerOff);

    let _ = tracker.begin_lock_remote_input_at(true, t0);
    let lock_seq = tracker
        .pending_input_lock_request_seq()
        .expect("should assign input lock sequence");
    let expired_lock = tracker.expire_stale_pending(t0 + Duration::from_secs(16));
    assert_eq!(expired_lock.len(), 1);
    assert!(tracker.input_lock_outcome_unknown);
    assert!(tracker.input_lock_reconcile_required());
    let _ = tracker.begin_lock_remote_input_at(false, t0 + Duration::from_secs(17));
    let unlock_seq = tracker
        .pending_input_lock_request_seq()
        .expect("explicit unlock must assign a new sequence");
    assert_ne!(unlock_seq, lock_seq);
    let unlock = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::LockRemoteInput,
        request_seq: unlock_seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::MonitorPowerOff,
        input_locked: false,
        recovery_pending: false,
        detail: None,
    });
    assert_eq!(unlock.tone, BannerTone::Success);
    assert!(!tracker.input_lock_outcome_unknown);
    assert!(!tracker.input_lock_reconcile_required());
    assert!(!tracker.remote_input_locked);
}

#[test]
fn proactive_authoritative_status_does_not_consume_pending_requests() {
    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let privacy_seq = tracker
        .pending_privacy_request_seq()
        .expect("privacy request sequence");
    let _ = tracker.begin_lock_remote_input_at(true, t0);
    let lock_seq = tracker
        .pending_input_lock_request_seq()
        .expect("input lock request sequence");

    let proactive = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: 0,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        recovery_pending: true,
        detail: Some("Host emergency-exited privacy mode".to_owned()),
    });
    assert_eq!(proactive.tone, BannerTone::Info);
    assert!(
        proactive.message.contains("emergency-exited"),
        "{}",
        proactive.message
    );
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
    assert!(tracker.privacy_recovery_pending);
    assert_eq!(
        tracker.pending_privacy_request_seq(),
        Some(privacy_seq),
        "proactive status push must not clear an in-flight privacy request"
    );
    assert_eq!(tracker.pending_input_lock_request_seq(), Some(lock_seq));

    let proactive_lock = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::LockRemoteInput,
        request_seq: 0,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        recovery_pending: false,
        detail: Some("Host keyboard & mouse lock restored".to_owned()),
    });
    assert_eq!(proactive_lock.tone, BannerTone::Info);
    assert!(!tracker.remote_input_locked);
    assert!(!tracker.input_lock_recovery_pending);
    assert_eq!(tracker.pending_input_lock_request_seq(), Some(lock_seq));

    let confirmed = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: privacy_seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        recovery_pending: false,
        detail: None,
    });
    assert_eq!(confirmed.tone, BannerTone::Success);
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.pending_privacy_screen.is_none());
}

#[test]
fn tracked_send_failure_clears_pending_immediately_without_fake_state_change() {
    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let t0 = Instant::now();
    tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: 0,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        recovery_pending: false,
        detail: Some("Initial authoritative state".to_owned()),
    });
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::MonitorPowerOff, t0);
    let seq = tracker
        .pending_privacy_request_seq()
        .expect("request sequence");
    let failed = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: seq,
        accepted: false,
        effective_privacy_mode: tracker.privacy_mode,
        input_locked: false,
        recovery_pending: false,
        detail: Some("Command send failed: simulated disconnect".to_owned()),
    });
    assert_eq!(failed.tone, BannerTone::Error);
    assert!(failed.message.contains("simulated disconnect"));
    assert!(tracker.pending_privacy_screen.is_none());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
}

#[test]
fn concurrent_background_ack_and_ui_virtual_refresh_preserve_both_fields() {
    let shared = Arc::new(Mutex::new(SystemControlAckTracker::default()));
    let privacy_seq = {
        let mut tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
        tracker.set_tracked_protocol(true);
        let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, Instant::now());
        tracker
            .pending_privacy_request_seq()
            .expect("request sequence")
    };
    let barrier = Arc::new(Barrier::new(2));
    let ack_shared = Arc::clone(&shared);
    let ack_barrier = Arc::clone(&barrier);
    let background = std::thread::spawn(move || {
        ack_barrier.wait();
        let mut tracker = ack_shared.lock().unwrap_or_else(|p| p.into_inner());
        tracker.apply_tracked_ack(&TrackedSystemControlAck {
            action: SystemControlKind::PrivacyScreen,
            request_seq: privacy_seq,
            accepted: true,
            effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
            input_locked: false,
            recovery_pending: false,
            detail: None,
        });
    });
    let ui_shared = Arc::clone(&shared);
    let ui_barrier = Arc::clone(&barrier);
    let ui = std::thread::spawn(move || {
        ui_barrier.wait();
        let now = Instant::now();
        let mut tracker = ui_shared.lock().unwrap_or_else(|p| p.into_inner());
        tracker.begin_virtual_display_at(now);
        tracker.begin_display_mode_at(now);
    });
    background.join().expect("background ACK thread");
    ui.join().expect("UI refresh thread");
    let tracker = shared.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::BlackoutCurtain);
    assert!(tracker.pending_privacy_screen.is_none());
    assert!(tracker.pending_virtual_display.is_some());
    assert!(tracker.pending_display_mode.is_some());
}

#[test]
fn local_send_failure_withdraws_only_matching_request_sequence() {
    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, Instant::now());
    let seq = tracker
        .pending_privacy_request_seq()
        .expect("request sequence");
    assert!(!tracker.withdraw_pending_privacy_request(Some(seq.saturating_add(1))));
    assert_eq!(tracker.pending_privacy_request_seq(), Some(seq));
    let failed = tracker.apply_local_tracked_send_failure(
        SystemControlKind::PrivacyScreen,
        seq,
        "simulated disconnect",
    );
    assert_eq!(failed.tone, BannerTone::Error);
    assert!(failed.message.contains("simulated disconnect"));
    assert!(tracker.pending_privacy_screen.is_none());
    assert_eq!(tracker.privacy_mode, PrivacyScreenMode::Off);
}

#[test]
fn security_shield_and_quick_popover_honor_reconcile_and_recovery_pending_states() {
    use ghostdesk_ui::session::security_popover::{
        PrivacyPopoverSubtitleInput, SecurityStatusLevel, format_input_lock_popover_subtitle,
        format_privacy_popover_subtitle, next_input_lock_toggle_target,
        resolve_privacy_popover_click_target, resolve_security_status_from_tracker,
    };
    use gpui_kit::assets::IconName;

    let mut tracker = SystemControlAckTracker::default();
    tracker.set_tracked_protocol(true);
    let t0 = Instant::now();
    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::BlackoutCurtain, t0);
    let seq = tracker
        .pending_privacy_request_seq()
        .expect("should assign sequence");
    let _ = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        recovery_pending: false,
        detail: None,
    });
    assert_eq!(
        resolve_security_status_from_tracker(&tracker, true, true).level,
        SecurityStatusLevel::Protected
    );

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::Off, t0 + Duration::from_secs(1));
    let expired = tracker.expire_stale_pending(t0 + Duration::from_secs(10));
    assert_eq!(expired.len(), 1);
    assert!(tracker.privacy_reconcile_required());

    let reconcile_status = resolve_security_status_from_tracker(&tracker, true, true);
    assert_eq!(reconcile_status.level, SecurityStatusLevel::Attention);
    assert_eq!(reconcile_status.icon, IconName::ShieldAlert);
    assert_eq!(reconcile_status.badge_label, "State unconfirmed");
    assert!(
        reconcile_status.tooltip.contains("unconfirmed"),
        "{}",
        reconcile_status.tooltip
    );
    assert_ne!(reconcile_status.badge_label, "Protected");

    assert_eq!(
        resolve_privacy_popover_click_target(true, tracker.privacy_reconcile_required(), false),
        PrivacyScreenMode::Off
    );
    assert_eq!(
        resolve_privacy_popover_click_target(false, tracker.privacy_reconcile_required(), false),
        PrivacyScreenMode::Off
    );
    let reconcile_sub = format_privacy_popover_subtitle(PrivacyPopoverSubtitleInput {
        privacy_supported: true,
        privacy_pending: false,
        reconcile_required: tracker.privacy_reconcile_required(),
        recovery_pending: tracker.privacy_recovery_pending,
        privacy_mode: tracker.privacy_mode,
        remote_os: Some(DeviceOs::Windows),
        vd_supported: true,
        disabled_reason: None,
    });
    assert!(reconcile_sub.contains("State unconfirmed"));
    assert!(reconcile_sub.contains("turning off to recover"));

    let _ = tracker.begin_privacy_mode_at(PrivacyScreenMode::Off, t0 + Duration::from_secs(11));
    let off_seq = tracker
        .pending_privacy_request_seq()
        .expect("should assign sequence");
    let _ = tracker.apply_tracked_ack(&TrackedSystemControlAck {
        action: SystemControlKind::PrivacyScreen,
        request_seq: off_seq,
        accepted: true,
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        recovery_pending: true,
        detail: None,
    });
    assert!(tracker.privacy_recovery_pending);
    let recovery_status = resolve_security_status_from_tracker(&tracker, true, true);
    assert_eq!(recovery_status.level, SecurityStatusLevel::Attention);
    assert_eq!(recovery_status.icon, IconName::ShieldAlert);
    assert_eq!(recovery_status.badge_label, "Recovery not finished");
    assert!(recovery_status.tooltip.contains("recovery did not finish"));
    assert_eq!(
        resolve_privacy_popover_click_target(true, false, tracker.privacy_recovery_pending),
        PrivacyScreenMode::Off
    );
    let recovery_sub = format_privacy_popover_subtitle(PrivacyPopoverSubtitleInput {
        privacy_supported: true,
        privacy_pending: false,
        reconcile_required: tracker.privacy_reconcile_required(),
        recovery_pending: tracker.privacy_recovery_pending,
        privacy_mode: tracker.privacy_mode,
        remote_os: Some(DeviceOs::Windows),
        vd_supported: true,
        disabled_reason: None,
    });
    assert!(recovery_sub.contains("Recovery not finished"));

    tracker.reset_for_new_session();
    let _ = tracker.begin_lock_remote_input_at(true, t0);
    let _ = tracker.expire_stale_pending(t0 + Duration::from_secs(8));
    let lock_reconcile = resolve_security_status_from_tracker(&tracker, true, false);
    assert_eq!(lock_reconcile.level, SecurityStatusLevel::Attention);
    assert_eq!(lock_reconcile.badge_label, "State unconfirmed");
    assert!(!next_input_lock_toggle_target(false, true, false));
    assert!(
        format_input_lock_popover_subtitle(true, false, true, false, false, None)
            .contains("State unconfirmed")
    );

    tracker.reset_for_new_session();
    tracker.input_lock_recovery_pending = true;
    let lock_recovery = resolve_security_status_from_tracker(&tracker, true, false);
    assert_eq!(lock_recovery.level, SecurityStatusLevel::Attention);
    assert_eq!(lock_recovery.badge_label, "Recovery not finished");
    assert!(!next_input_lock_toggle_target(false, false, true));
    assert!(
        format_input_lock_popover_subtitle(true, false, false, true, false, None)
            .contains("Recovery not finished")
    );
}
