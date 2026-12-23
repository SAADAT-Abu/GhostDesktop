//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_application::{
    HostPlatformCapabilities, SystemControlKind, ports::storage::AppSettings,
};
use ghostdesk_domain::{DeviceOs, EndpointIdentity};
use ghostdesk_ui::{
    BannerTone, DriverChoiceOption, DriverReadiness, InMemoryUiBridge, PeripheralDriverSnapshot,
    SessionFeature, SystemControlAck, SystemControlAckTracker, UiAppBridge,
    VirtualAudioDriverSummary, VirtualDisplayDriverSummary,
    console::settings_drivers::{
        AudioDriverAction, DRIVER_AUTO_VALUE, DisplayDriverAction, DriverActionTarget,
        DriverBusyState, build_audio_driver_select_items, build_display_driver_select_items,
        format_virtual_audio_status, format_virtual_display_status, resolve_audio_driver_action,
        resolve_display_driver_action,
    },
    evaluate_feature_capability,
    session::topbar::{TopbarMicClickAction, resolve_topbar_mic_button_state},
};

#[test]
fn voice_capability_matrix_independently_gates_virtual_mic_and_voice_intercom() {
    let no_virtual_mic_caps = HostPlatformCapabilities {
        supports_mic_passthrough: false,
        supports_voice_intercom: true,
        supports_virtual_display: false,
        ..Default::default()
    };

    let mic_decision = evaluate_feature_capability(
        SessionFeature::MicPassthrough,
        Some(DeviceOs::Windows),
        Some(&no_virtual_mic_caps),
    );
    assert!(!mic_decision.enabled);
    assert_eq!(mic_decision.badge_or_default(), "Virtual sound card needed");
    let mic_reason = mic_decision.disabled_reason.as_deref().unwrap_or_default();
    assert!(
        mic_reason.contains("Settings → Drivers"),
        "virtual mic disabled reason should guide users to the host settings page: {mic_reason}"
    );

    let intercom_decision = evaluate_feature_capability(
        SessionFeature::VoiceIntercom,
        Some(DeviceOs::Windows),
        Some(&no_virtual_mic_caps),
    );
    assert!(
        intercom_decision.enabled,
        "speaker voice chat should still be allowed without a virtual sound card"
    );

    let vd_decision = evaluate_feature_capability(
        SessionFeature::VirtualDisplay,
        Some(DeviceOs::Windows),
        Some(&no_virtual_mic_caps),
    );
    assert!(!vd_decision.enabled);
    assert_eq!(
        vd_decision.badge_or_default(),
        "Virtual display driver needed"
    );
    let vd_reason = vd_decision.disabled_reason.as_deref().unwrap_or_default();
    assert!(vd_reason.contains("Settings → Drivers"));

    let no_speaker_caps = HostPlatformCapabilities {
        supports_mic_passthrough: true,
        supports_voice_intercom: false,
        ..Default::default()
    };
    assert!(
        evaluate_feature_capability(
            SessionFeature::MicPassthrough,
            Some(DeviceOs::Windows),
            Some(&no_speaker_caps)
        )
        .enabled
    );
    let disabled_intercom = evaluate_feature_capability(
        SessionFeature::VoiceIntercom,
        Some(DeviceOs::Windows),
        Some(&no_speaker_caps),
    );
    assert!(!disabled_intercom.enabled);
    assert_eq!(disabled_intercom.badge_or_default(), "Not supported");
}

#[test]
fn ack_tracker_voice_intercom_mutual_exclusion_timeout_and_reset() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();

    let _ = tracker.begin_mic_passthrough_at(true, t0);
    let mic_ok = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: true,
        detail: None,
    });
    assert_eq!(mic_ok.tone, BannerTone::Success);
    assert!(tracker.mic_passthrough_enabled);
    assert!(!tracker.voice_intercom_enabled);

    let _ = tracker.begin_voice_intercom_at(true, t0);
    assert!(tracker.pending_voice_intercom.is_some());
    assert!(tracker.mic_passthrough_enabled);
    let intercom_err = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VoiceIntercom,
        accepted: false,
        detail: Some("Host speaker device is busy".to_owned()),
    });
    assert_eq!(intercom_err.tone, BannerTone::Error);
    assert!(!tracker.voice_intercom_enabled);
    assert!(tracker.mic_passthrough_enabled);
    assert!(tracker.pending_voice_intercom.is_none());

    let _ = tracker.begin_voice_intercom_at(true, t0);
    let intercom_ok = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VoiceIntercom,
        accepted: true,
        detail: None,
    });
    assert_eq!(intercom_ok.tone, BannerTone::Success);
    assert!(tracker.voice_intercom_enabled);
    assert!(!tracker.mic_passthrough_enabled);

    let _ = tracker.begin_mic_passthrough_at(true, t0);
    let mic_again = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: true,
        detail: None,
    });
    assert_eq!(mic_again.tone, BannerTone::Success);
    assert!(tracker.mic_passthrough_enabled);
    assert!(!tracker.voice_intercom_enabled);

    let _ = tracker.begin_voice_intercom_at(true, t0);
    assert!(tracker.has_any_pending());
    let expired = tracker.expire_stale_pending(t0 + Duration::from_secs(8));
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].tone, BannerTone::Error);
    assert!(
        expired[0].message.contains("voice chat"),
        "{}",
        expired[0].message
    );
    assert!(!tracker.has_any_pending());
    assert!(!tracker.voice_intercom_enabled);
    assert!(tracker.mic_passthrough_enabled);

    let _ = tracker.begin_voice_intercom_at(true, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VoiceIntercom,
        accepted: true,
        detail: None,
    });
    assert!(tracker.voice_intercom_enabled);
    tracker.reset_for_new_session();
    assert!(!tracker.voice_intercom_enabled);
    assert!(!tracker.mic_passthrough_enabled);
    assert!(!tracker.has_any_pending());
}

#[test]
fn settings_drivers_snapshot_presentation_and_bridge_actions_closed_loop() {
    let endpoint = EndpointIdentity::parse("gd1drvtest01").expect("valid endpoint");
    let bridge = InMemoryUiBridge::new(endpoint, Vec::new(), Vec::new(), AppSettings::default());

    let initial = PeripheralDriverSnapshot {
        virtual_display: VirtualDisplayDriverSummary {
            readiness: DriverReadiness::NeedsInstall,
            driver_label: String::new(),
            detail: "Enables dedicated virtual displays and headless remote control".to_owned(),
            can_install_bundled: true,
            download_url: Some(
                "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest"
                    .to_owned(),
            ),
            available_drivers: Vec::new(),
            managed_vdd_installed: false,
        },
        virtual_audio: VirtualAudioDriverSummary {
            readiness: DriverReadiness::ActionAvailable,
            driver_label: "Steam virtual sound card".to_owned(),
            detail: "Steam driver detected on this computer · the virtual sound card can be enabled with one click".to_owned(),
            can_enable_steam_audio: true,
            vb_cable_url: Some("https://vb-audio.com/Cable/".to_owned()),
            available_drivers: Vec::new(),
        },
        busy_action: None,
        last_error: None,
    };
    bridge.set_peripheral_driver_snapshot(initial.clone());

    assert_eq!(
        format_virtual_display_status(&initial.virtual_display),
        "Not installed · Enables dedicated virtual displays and headless remote control"
    );
    assert!(
        VirtualDisplayDriverSummary::default()
            .detail
            .contains("dedicated virtual display")
    );
    assert!(
        !VirtualDisplayDriverSummary::default()
            .detail
            .contains("Super display")
    );
    assert_eq!(
        resolve_display_driver_action(&initial, None),
        DisplayDriverAction::InstallBundled
    );
    assert_eq!(
        resolve_audio_driver_action(&initial, None),
        AudioDriverAction::EnableSteamAudio
    );

    let vdd_busy = DriverBusyState::new(DriverActionTarget::VirtualDisplay, "Installing…");
    assert_eq!(
        resolve_display_driver_action(&initial, Some(&vdd_busy)),
        DisplayDriverAction::Busy("Installing…".to_owned())
    );
    assert_eq!(
        resolve_audio_driver_action(&initial, Some(&vdd_busy)),
        AudioDriverAction::EnableSteamAudio
    );

    let audio_busy = DriverBusyState::new(DriverActionTarget::VirtualAudio, "Enabling…");
    assert_eq!(
        resolve_display_driver_action(&initial, Some(&audio_busy)),
        DisplayDriverAction::InstallBundled
    );
    assert_eq!(
        resolve_audio_driver_action(&initial, Some(&audio_busy)),
        AudioDriverAction::Busy("Enabling…".to_owned())
    );

    let refresh_busy = DriverBusyState::new(DriverActionTarget::Refresh, "Refreshing…");
    assert_eq!(
        resolve_display_driver_action(&initial, Some(&refresh_busy)),
        DisplayDriverAction::Busy("Refreshing…".to_owned())
    );
    assert_eq!(
        resolve_audio_driver_action(&initial, Some(&refresh_busy)),
        AudioDriverAction::Busy("Refreshing…".to_owned())
    );

    let vdd_msg = bridge
        .install_virtual_display_driver()
        .expect("bundled vdd install succeeds");
    assert!(vdd_msg.contains("virtual display driver"));
    let audio_msg = bridge
        .enable_steam_virtual_audio()
        .expect("steam audio enable succeeds");
    assert!(audio_msg.contains("Steam virtual sound card"));

    let ready_snap = bridge.peripheral_driver_snapshot();
    assert_eq!(
        format_virtual_display_status(&ready_snap.virtual_display),
        "Ready · MttVDD"
    );
    assert_eq!(
        format_virtual_audio_status(&ready_snap.virtual_audio),
        "Ready · Steam virtual sound card"
    );
    assert_eq!(
        resolve_display_driver_action(&ready_snap, None),
        DisplayDriverAction::Refresh
    );
    assert_eq!(
        resolve_audio_driver_action(&ready_snap, None),
        AudioDriverAction::RefreshOnly
    );

    let vb_snap = PeripheralDriverSnapshot {
        virtual_display: VirtualDisplayDriverSummary {
            readiness: DriverReadiness::Unsupported,
            driver_label: String::new(),
            detail: "macOS uses native display APIs".to_owned(),
            can_install_bundled: false,
            download_url: None,
            available_drivers: Vec::new(),
            managed_vdd_installed: false,
        },
        virtual_audio: VirtualAudioDriverSummary {
            readiness: DriverReadiness::NeedsInstall,
            driver_label: "Not configured".to_owned(),
            detail: "Speaker-only voice chat available".to_owned(),
            can_enable_steam_audio: false,
            vb_cable_url: Some("https://vb-audio.com/Cable/".to_owned()),
            available_drivers: Vec::new(),
        },
        busy_action: None,
        last_error: None,
    };
    assert_eq!(
        resolve_display_driver_action(&vb_snap, None),
        DisplayDriverAction::None
    );
    assert_eq!(
        format_virtual_audio_status(&vb_snap.virtual_audio),
        "Not configured · Speaker-only voice chat available"
    );
    assert_eq!(
        resolve_audio_driver_action(&vb_snap, None),
        AudioDriverAction::OpenVbCable("https://vb-audio.com/Cable/".to_owned())
    );

    assert!(
        bridge
            .open_external_driver_url("http://insecure.example.com")
            .is_err()
    );
    bridge
        .open_external_driver_url("https://vb-audio.com/Cable/")
        .expect("https driver url allowed");
    assert_eq!(
        bridge.opened_driver_urls(),
        vec!["https://vb-audio.com/Cable/".to_owned()]
    );
}

#[test]
fn settings_drivers_no_bundled_vdd_offers_download_page_and_ready_audio_keeps_device_name() {
    let vdd_url =
        "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest".to_owned();

    let no_bundled_snap = PeripheralDriverSnapshot {
        virtual_display: VirtualDisplayDriverSummary {
            readiness: DriverReadiness::NeedsInstall,
            driver_label: String::new(),
            detail: "Enables dedicated virtual displays and headless remote control".to_owned(),
            can_install_bundled: false,
            download_url: Some(vdd_url.clone()),
            available_drivers: Vec::new(),
            managed_vdd_installed: false,
        },
        virtual_audio: VirtualAudioDriverSummary {
            readiness: DriverReadiness::Ready,
            driver_label: "VB-Cable".to_owned(),
            detail: "Ready · VB-Cable (CABLE Output (VB-Audio Virtual Cable))".to_owned(),
            can_enable_steam_audio: false,
            vb_cable_url: None,
            available_drivers: Vec::new(),
        },
        busy_action: None,
        last_error: None,
    };
    assert_eq!(
        resolve_display_driver_action(&no_bundled_snap, None),
        DisplayDriverAction::OpenDownloadPage(vdd_url.clone())
    );
    assert_eq!(
        format_virtual_audio_status(&no_bundled_snap.virtual_audio),
        "Ready · VB-Cable (CABLE Output (VB-Audio Virtual Cable))"
    );

    let restricted_no_bundled = PeripheralDriverSnapshot {
        virtual_display: VirtualDisplayDriverSummary {
            readiness: DriverReadiness::ActionAvailable,
            driver_label: "MttVDD".to_owned(),
            detail: "Driver pipe permissions are restricted; please repair or reinstall".to_owned(),
            can_install_bundled: false,
            download_url: Some(vdd_url.clone()),
            available_drivers: Vec::new(),
            managed_vdd_installed: false,
        },
        ..PeripheralDriverSnapshot::default()
    };
    assert_eq!(
        resolve_display_driver_action(&restricted_no_bundled, None),
        DisplayDriverAction::OpenDownloadPage(vdd_url)
    );

    let restricted_with_bundled = PeripheralDriverSnapshot {
        virtual_display: VirtualDisplayDriverSummary {
            can_install_bundled: true,
            ..restricted_no_bundled.virtual_display.clone()
        },
        ..PeripheralDriverSnapshot::default()
    };
    assert_eq!(
        resolve_display_driver_action(&restricted_with_bundled, None),
        DisplayDriverAction::RepairBundled
    );
}

#[test]
fn ack_tracker_forces_off_on_unsolicited_runtime_failure_and_ignores_late_success_ack() {
    let mut tracker = SystemControlAckTracker::default();
    let t0 = Instant::now();

    let _ = tracker.begin_mic_passthrough_at(true, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: true,
        detail: None,
    });
    assert!(tracker.mic_passthrough_enabled);
    assert!(tracker.pending_mic_passthrough.is_none());

    let runtime_drop = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: false,
        detail: Some("Local microphone device disconnected".to_owned()),
    });
    assert_eq!(runtime_drop.tone, BannerTone::Error);
    assert!(!tracker.mic_passthrough_enabled);
    assert!(
        runtime_drop
            .message
            .contains("Local microphone device disconnected")
    );

    let late_mic_ack = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::MicPassthrough,
        accepted: true,
        detail: None,
    });
    assert_eq!(late_mic_ack.tone, BannerTone::Info);
    assert!(late_mic_ack.message.is_empty());
    assert!(!tracker.mic_passthrough_enabled);

    let _ = tracker.begin_voice_intercom_at(true, t0);
    let _ = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VoiceIntercom,
        accepted: true,
        detail: None,
    });
    assert!(tracker.voice_intercom_enabled);

    let intercom_drop = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VoiceIntercom,
        accepted: false,
        detail: Some("Audio send link interrupted".to_owned()),
    });
    assert_eq!(intercom_drop.tone, BannerTone::Error);
    assert!(!tracker.voice_intercom_enabled);

    let late_intercom_ack = tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::VoiceIntercom,
        accepted: true,
        detail: None,
    });
    assert_eq!(late_intercom_ack.tone, BannerTone::Info);
    assert!(late_intercom_ack.message.is_empty());
    assert!(!tracker.voice_intercom_enabled);
}

#[test]
fn topbar_mic_button_reflects_both_virtual_mic_and_voice_intercom_states() {
    let mic_on = resolve_topbar_mic_button_state(true, None, true, None, true, false, false);
    assert!(mic_on.active);
    assert!(mic_on.clickable);
    assert_eq!(
        mic_on.tooltip,
        "Virtual microphone (on · click to turn off)"
    );
    assert_eq!(
        mic_on.click_action,
        TopbarMicClickAction::ToggleMicPassthrough
    );

    let intercom_on = resolve_topbar_mic_button_state(
        false,
        Some("No virtual sound card"),
        true,
        None,
        false,
        true,
        false,
    );
    assert!(intercom_on.active);
    assert!(intercom_on.clickable);
    assert_eq!(intercom_on.tooltip, "Voice chat (on · click to turn off)");
    assert_eq!(
        intercom_on.click_action,
        TopbarMicClickAction::ToggleVoiceIntercom
    );

    let both_off_mic_ready =
        resolve_topbar_mic_button_state(true, None, true, None, false, false, false);
    assert!(!both_off_mic_ready.active);
    assert!(both_off_mic_ready.clickable);
    assert_eq!(
        both_off_mic_ready.click_action,
        TopbarMicClickAction::ToggleMicPassthrough
    );

    let both_off_intercom_only = resolve_topbar_mic_button_state(
        false,
        Some("No virtual sound card"),
        true,
        None,
        false,
        false,
        false,
    );
    assert!(!both_off_intercom_only.active);
    assert!(both_off_intercom_only.clickable);
    assert_eq!(
        both_off_intercom_only.click_action,
        TopbarMicClickAction::ToggleVoiceIntercom
    );

    let neither_supported = resolve_topbar_mic_button_state(
        false,
        Some("The host has no virtual microphone sound card configured"),
        false,
        Some("No speakers"),
        false,
        false,
        false,
    );
    assert!(!neither_supported.active);
    assert!(!neither_supported.clickable);
    assert_eq!(
        neither_supported.click_action,
        TopbarMicClickAction::ShowNotice(
            "The host has no virtual microphone sound card configured".to_owned()
        )
    );

    let intercom_pending_off =
        resolve_topbar_mic_button_state(false, None, true, None, false, true, true);
    assert!(intercom_pending_off.active);
    assert!(!intercom_pending_off.clickable);
    assert!(matches!(
        intercom_pending_off.click_action,
        TopbarMicClickAction::ShowNotice(_)
    ));
}

#[test]
fn drivers_tab_select_items_handle_auto_multi_restricted_and_stale_prefs() {
    let display_summary = VirtualDisplayDriverSummary {
        readiness: DriverReadiness::Ready,
        driver_label: "Parsec Virtual Display Adapter".to_owned(),
        detail: "In effect · Parsec Virtual Display Adapter".to_owned(),
        can_install_bundled: true,
        download_url: Some(
            "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest".to_owned(),
        ),
        available_drivers: vec![
            DriverChoiceOption {
                id: "mtt_vdd".to_owned(),
                label: "Virtual Display Driver (MttVDD)".to_owned(),
                detail: "Directory is not writable".to_owned(),
                ready: false,
            },
            DriverChoiceOption {
                id: "parsec_vdd".to_owned(),
                label: "Parsec Virtual Display Adapter".to_owned(),
                detail: "Ready".to_owned(),
                ready: true,
            },
        ],
        managed_vdd_installed: false,
    };
    let (items, selected_auto) = build_display_driver_select_items(&display_summary, None);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].value, DRIVER_AUTO_VALUE);
    assert!(!items[0].disabled);
    assert_eq!(items[1].value, "mtt_vdd");
    assert!(items[1].disabled);
    assert!(items[1].label.contains("Permission limited"));
    assert_eq!(items[2].value, "parsec_vdd");
    assert!(!items[2].disabled);
    assert_eq!(selected_auto, DRIVER_AUTO_VALUE);

    let (_, selected_parsec) =
        build_display_driver_select_items(&display_summary, Some("parsec_vdd"));
    assert_eq!(selected_parsec, "parsec_vdd");
    let (restricted_items, selected_restricted) =
        build_display_driver_select_items(&display_summary, Some("mtt_vdd"));
    assert_eq!(selected_restricted, "mtt_vdd");
    assert!(restricted_items[1].disabled);
    assert!(
        restricted_items[1]
            .label
            .contains("Permission limited · fell back")
    );
    let (stale_items, selected_stale) =
        build_display_driver_select_items(&display_summary, Some("removed_driver"));
    assert_eq!(selected_stale, "removed_driver");
    assert_eq!(stale_items.len(), 4);
    assert!(stale_items[3].disabled);
    assert!(stale_items[3].label.contains("offline · fell back"));

    let (third_party_items, _) =
        build_display_driver_select_items(&display_summary, Some("gameviewer_vdd"));
    let fallback_label = third_party_items[3].label.as_ref();
    assert!(fallback_label.contains("Third-party IddCx virtual display driver"));
    assert!(!fallback_label.contains("UU") && !fallback_label.contains("GameViewer"));

    let (oray_items, _) = build_display_driver_select_items(&display_summary, Some("oray_vdd"));
    let oray_label = oray_items[3].label.as_ref();
    assert!(oray_label.contains("Third-party virtual display driver"));
    assert!(!oray_label.contains("ToDesk") && !oray_label.contains("Oray"));

    let audio_summary = VirtualAudioDriverSummary {
        readiness: DriverReadiness::Ready,
        driver_label: "Steam virtual sound card".to_owned(),
        detail: "In effect · Steam virtual sound card (Steam Streaming Microphone)".to_owned(),
        can_enable_steam_audio: true,
        vb_cable_url: Some("https://vb-audio.com/Cable/".to_owned()),
        available_drivers: vec![
            DriverChoiceOption {
                id: "{0.0.1.00000000}.{steam-c}".to_owned(),
                label: "Steam virtual sound card · Steam Streaming Microphone".to_owned(),
                detail: "Inject speakers → Record microphone".to_owned(),
                ready: true,
            },
            DriverChoiceOption {
                id: "{0.0.1.00000000}.{vb-c}".to_owned(),
                label: "VB-Cable · CABLE Output (VB-Audio Virtual Cable)".to_owned(),
                detail: "Inject speakers → Record microphone".to_owned(),
                ready: true,
            },
        ],
    };
    let (audio_items, sel_vb) =
        build_audio_driver_select_items(&audio_summary, Some("wasapi:{0.0.1.00000000}.{vb-c}"));
    assert_eq!(audio_items.len(), 3);
    assert_eq!(audio_items[0].value, DRIVER_AUTO_VALUE);
    assert_eq!(sel_vb, "{0.0.1.00000000}.{vb-c}");
    let (missing_items, sel_missing) =
        build_audio_driver_select_items(&audio_summary, Some("{0.0.1.00000000}.{dead-beef-0000}"));
    assert_eq!(sel_missing, "{0.0.1.00000000}.{dead-beef-0000}");
    assert_eq!(missing_items.len(), 4);
    assert!(missing_items[3].disabled);
    assert_eq!(
        missing_items[3].label,
        "Previously selected virtual sound card (offline · fell back)"
    );
}

#[test]
fn ui_preferences_keep_virtual_displays_on_disconnect_defaults_false_and_roundtrips() {
    use ghostdesk_ui::UiExtraPreferences;

    let endpoint = ghostdesk_domain::EndpointIdentity::parse("b".repeat(64)).expect("endpoint");
    let bridge = InMemoryUiBridge::new(endpoint, Vec::new(), Vec::new(), AppSettings::default());
    let initial = bridge.ui_preferences();
    assert!(
        !initial.keep_virtual_displays_on_disconnect,
        "keep virtual displays on disconnect must default to off"
    );

    let updated = UiExtraPreferences {
        keep_virtual_displays_on_disconnect: true,
        ..initial
    };
    bridge
        .save_ui_preferences(updated)
        .expect("save keep_virtual_displays_on_disconnect = true");
    assert!(bridge.ui_preferences().keep_virtual_displays_on_disconnect);
}
