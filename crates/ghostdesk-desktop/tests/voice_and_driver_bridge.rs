//! @author kongweiguang

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use ghostdesk_application::{
    AppError, AudioEndpointPort, ControlMessage, SystemControlKind,
    ports::media::{AudioFrame, AudioPlayer},
};
use ghostdesk_desktop::{
    host_control::{
        HostPowerSessionGuard, cleanup_voice_state_on_disconnect,
        format_voice_intercom_opened_detail, open_paired_virtual_mic_with,
    },
    ui_bridge::{
        map_driver_health_to_snapshot, map_driver_health_to_snapshot_with_prefs,
        sync_host_capabilities_from_driver_report, validate_external_driver_url,
    },
    viewer_session::{
        RUNTIME_MIC_DISCONNECTED_DETAIL, runtime_mic_disconnect_actions,
        should_keep_local_mic_capture,
    },
};
use ghostdesk_domain::AudioDeviceBrief;
use ghostdesk_infrastructure::{
    DetectedVirtualDisplayDriver, DriverHealthReport, MTT_VDD_OFFICIAL_URL,
    PairedVirtualMicRoute as InfraPairedVirtualMicRoute, VB_CABLE_OFFICIAL_URL,
    VirtualAudioDriverHealth, VirtualAudioFamily as InfraVirtualAudioFamily,
    VirtualDisplayDriverHealth, create_host_power_control,
};
use ghostdesk_media::{PairedVirtualMicRoute, VirtualAudioFamily};
use ghostdesk_protocol::HostPlatformCapabilities;
use ghostdesk_ui::DriverReadiness;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

struct StubPlayer {
    opened_render: String,
}

impl AudioPlayer for StubPlayer {
    fn play(&mut self, _frame: &AudioFrame) -> Result<(), AppError> {
        Ok(())
    }

    fn set_muted(&mut self, _muted: bool) {}

    fn set_volume(&mut self, _volume: f32) {}
}

#[derive(Default)]
struct RecordingAudioEndpoint {
    activated_selectors: Mutex<Vec<Option<String>>>,
    restore_calls: AtomicUsize,
}

impl AudioEndpointPort for RecordingAudioEndpoint {
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceBrief>, AppError> {
        Ok(Vec::new())
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceBrief>, AppError> {
        Ok(Vec::new())
    }

    fn activate_virtual_mic_as_default(
        &self,
        preferred_device_id: Option<&str>,
    ) -> Result<Option<AudioDeviceBrief>, AppError> {
        self.activated_selectors
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(preferred_device_id.map(str::to_owned));
        Ok(Some(AudioDeviceBrief {
            id: preferred_device_id.unwrap_or_default().to_owned(),
            name: "Steam Streaming Microphone".to_owned(),
            is_default: true,
            is_virtual: true,
        }))
    }

    fn restore_original_default_mic(&self) -> Result<bool, AppError> {
        self.restore_calls.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }

    fn recover_stale_endpoint_on_startup(&self) -> Result<bool, AppError> {
        Ok(false)
    }
}

#[test]
fn desktop_missing_paired_virtual_mic_rejects_without_opening_speaker() {
    let ep = Arc::new(RecordingAudioEndpoint::default());
    let ep_port: Arc<dyn AudioEndpointPort> = ep.clone();
    let opened = AtomicUsize::new(0);
    let res = open_paired_virtual_mic_with(
        None,
        Some(&ep_port),
        |_| None,
        |name| {
            opened.fetch_add(1, Ordering::SeqCst);
            Ok(StubPlayer {
                opened_render: name.to_owned(),
            })
        },
    );
    assert!(matches!(res, Ok(None)));
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    assert!(ep.activated_selectors.lock().unwrap().is_empty());
}

#[test]
fn desktop_paired_virtual_mic_opens_matched_render_and_switches_capture_id() {
    let ep = Arc::new(RecordingAudioEndpoint::default());
    let ep_port: Arc<dyn AudioEndpointPort> = ep.clone();
    let route = PairedVirtualMicRoute {
        family: VirtualAudioFamily::SteamStreaming,
        render_device_id: "wasapi-render-steam".to_owned(),
        render_device_name: "Steam Streaming Microphone (Render)".to_owned(),
        capture_device_id: "wasapi-capture-steam".to_owned(),
        capture_device_name: "Steam Streaming Microphone".to_owned(),
    };
    let res = open_paired_virtual_mic_with(
        Some("Steam"),
        Some(&ep_port),
        |pref| {
            assert_eq!(pref, Some("Steam"));
            Some(route.clone())
        },
        |render_name| {
            Ok(StubPlayer {
                opened_render: render_name.to_owned(),
            })
        },
    )
    .expect("paired open should succeed")
    .expect("route should be present");

    assert_eq!(res.0.opened_render, "Steam Streaming Microphone (Render)");
    assert!(
        res.1.contains("virtual sound card") && res.1.contains("Steam"),
        "{}",
        res.1
    );
    let selectors = ep.activated_selectors.lock().unwrap().clone();
    assert_eq!(selectors, vec![Some("wasapi-capture-steam".to_owned())]);
}

#[test]
fn local_mic_capture_stays_alive_until_both_voice_modes_are_off() {
    assert!(!should_keep_local_mic_capture(false, false, false, false));
    assert!(should_keep_local_mic_capture(true, false, false, false));
    assert!(should_keep_local_mic_capture(false, true, false, false));
    assert!(should_keep_local_mic_capture(false, false, true, false));
    assert!(should_keep_local_mic_capture(false, false, false, true));
    assert!(should_keep_local_mic_capture(false, false, true, true));
    assert!(should_keep_local_mic_capture(true, true, false, false));
}

#[test]
fn maps_driver_health_variants_to_ui_snapshot_accurately() {
    let ready_report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::Ready {
            driver_name: "MttVDD".to_owned(),
        },
        virtual_audio: VirtualAudioDriverHealth::Ready {
            family_name: "Steam virtual sound card".to_owned(),
            render_device_name: "Steam Streaming Microphone".to_owned(),
            capture_device_name: "Steam Streaming Microphone".to_owned(),
        },
        bundled_vdd_available: true,
        bundled_vdd_dir: Some("C:\\Program Files\\GhostDesk\\drivers\\vdd".to_owned()),
        managed_vdd_installed: true,
        available_display_drivers: vec![DetectedVirtualDisplayDriver {
            id: "mtt_vdd".to_owned(),
            display_name: "MttVDD".to_owned(),
            ready: true,
            detail: Some("Supports hot-plug and high refresh rate virtual displays".to_owned()),
        }],
        available_audio_drivers: vec![InfraPairedVirtualMicRoute {
            family: InfraVirtualAudioFamily::SteamStreaming,
            render_device_id: "{steam-r}".to_owned(),
            render_device_name: "Steam Streaming Microphone".to_owned(),
            capture_device_id: "{steam-c}".to_owned(),
            capture_device_name: "Steam Streaming Microphone".to_owned(),
        }],
        steam_audio_available: true,
    };
    let ready_snap = map_driver_health_to_snapshot(&ready_report);
    assert_eq!(ready_snap.virtual_display.readiness, DriverReadiness::Ready);
    assert_eq!(ready_snap.virtual_display.driver_label, "MttVDD");
    assert!(ready_snap.virtual_display.can_install_bundled);
    assert_eq!(
        ready_snap.virtual_display.download_url.as_deref(),
        Some(MTT_VDD_OFFICIAL_URL)
    );
    assert_eq!(ready_snap.virtual_display.available_drivers.len(), 1);
    assert_eq!(ready_snap.virtual_audio.readiness, DriverReadiness::Ready);
    assert_eq!(
        ready_snap.virtual_audio.driver_label,
        "Steam virtual sound card"
    );
    assert!(!ready_snap.virtual_audio.can_enable_steam_audio);
    assert_eq!(
        ready_snap.virtual_audio.vb_cable_url.as_deref(),
        Some(VB_CABLE_OFFICIAL_URL)
    );
    assert_eq!(ready_snap.virtual_audio.available_drivers.len(), 1);

    let actionable_report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::PermissionRestricted {
            driver_name: "MttVDD".to_owned(),
            detail: "Directory is not writable".to_owned(),
        },
        virtual_audio: VirtualAudioDriverHealth::SteamDriverAvailable {
            inf_paths: vec!["C:\\Steam\\SteamStreamingMicrophone.inf".to_owned()],
        },
        bundled_vdd_available: true,
        bundled_vdd_dir: Some("C:\\Program Files\\GhostDesk\\drivers\\vdd".to_owned()),
        managed_vdd_installed: false,
        available_display_drivers: Vec::new(),
        available_audio_drivers: Vec::new(),
        steam_audio_available: true,
    };
    let actionable_snap = map_driver_health_to_snapshot(&actionable_report);
    assert_eq!(
        actionable_snap.virtual_display.readiness,
        DriverReadiness::ActionAvailable
    );
    assert_eq!(
        actionable_snap.virtual_display.detail,
        "Directory is not writable"
    );
    assert_eq!(
        actionable_snap.virtual_display.download_url.as_deref(),
        Some(MTT_VDD_OFFICIAL_URL)
    );
    assert_eq!(
        actionable_snap.virtual_audio.readiness,
        DriverReadiness::ActionAvailable
    );
    assert!(actionable_snap.virtual_audio.can_enable_steam_audio);
    assert_eq!(
        actionable_snap.virtual_audio.vb_cable_url.as_deref(),
        Some(VB_CABLE_OFFICIAL_URL)
    );

    let missing_report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::NotInstalled,
        virtual_audio: VirtualAudioDriverHealth::NotConfigured {
            download_url: VB_CABLE_OFFICIAL_URL.to_owned(),
        },
        bundled_vdd_available: false,
        bundled_vdd_dir: None,
        managed_vdd_installed: false,
        available_display_drivers: Vec::new(),
        available_audio_drivers: Vec::new(),
        steam_audio_available: false,
    };
    let missing_snap = map_driver_health_to_snapshot(&missing_report);
    assert_eq!(
        missing_snap.virtual_display.readiness,
        DriverReadiness::NeedsInstall
    );
    assert!(!missing_snap.virtual_display.can_install_bundled);
    assert_eq!(
        missing_snap.virtual_display.download_url.as_deref(),
        Some(MTT_VDD_OFFICIAL_URL)
    );
    assert_eq!(
        missing_snap.virtual_audio.readiness,
        DriverReadiness::NeedsInstall
    );
    assert!(!missing_snap.virtual_audio.can_enable_steam_audio);
    assert_eq!(
        missing_snap.virtual_audio.vb_cable_url.as_deref(),
        Some(VB_CABLE_OFFICIAL_URL)
    );

    let unsupported_report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::UnsupportedPlatform {
            detail: "Windows only".to_owned(),
        },
        virtual_audio: VirtualAudioDriverHealth::UnsupportedPlatform {
            detail: "Windows only".to_owned(),
        },
        bundled_vdd_available: false,
        bundled_vdd_dir: None,
        managed_vdd_installed: false,
        available_display_drivers: Vec::new(),
        available_audio_drivers: Vec::new(),
        steam_audio_available: false,
    };
    let unsupported_snap = map_driver_health_to_snapshot(&unsupported_report);
    assert_eq!(
        unsupported_snap.virtual_display.readiness,
        DriverReadiness::Unsupported
    );
    assert_eq!(unsupported_snap.virtual_display.download_url, None);
}

#[test]
fn syncs_host_capabilities_live_from_driver_report() {
    let mut caps = HostPlatformCapabilities {
        supports_virtual_display: true,
        supports_system_audio: true,
        ..HostPlatformCapabilities::default()
    };
    let restricted_report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::PermissionRestricted {
            driver_name: "MttVDD".to_owned(),
            detail: "Pipe permission restricted".to_owned(),
        },
        virtual_audio: VirtualAudioDriverHealth::NotConfigured {
            download_url: VB_CABLE_OFFICIAL_URL.to_owned(),
        },
        bundled_vdd_available: true,
        bundled_vdd_dir: None,
        managed_vdd_installed: false,
        available_display_drivers: Vec::new(),
        available_audio_drivers: Vec::new(),
        steam_audio_available: false,
    };
    sync_host_capabilities_from_driver_report(&mut caps, &restricted_report, false, true, false);
    assert!(!caps.supports_virtual_display);
    assert!(!caps.supports_mic_passthrough);
    assert!(caps.supports_voice_intercom);
    assert!(!caps.supports_system_audio);

    let ready_report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::Ready {
            driver_name: "MttVDD".to_owned(),
        },
        virtual_audio: VirtualAudioDriverHealth::Ready {
            family_name: "VB-Cable virtual sound card".to_owned(),
            render_device_name: "CABLE Input".to_owned(),
            capture_device_name: "CABLE Output".to_owned(),
        },
        bundled_vdd_available: true,
        bundled_vdd_dir: None,
        managed_vdd_installed: true,
        available_display_drivers: Vec::new(),
        available_audio_drivers: Vec::new(),
        steam_audio_available: false,
    };
    sync_host_capabilities_from_driver_report(&mut caps, &ready_report, false, true, true);
    assert!(caps.supports_virtual_display);
    assert!(caps.supports_mic_passthrough);
    assert!(caps.supports_voice_intercom);
    assert!(caps.supports_system_audio);
}

#[test]
fn runtime_mic_disconnect_emits_close_commands_and_ui_reset_acks() {
    let mic_only = runtime_mic_disconnect_actions(true, false);
    assert_eq!(mic_only.len(), 1);
    assert!(matches!(
        mic_only[0].0,
        ControlMessage::SetMicPassthrough { enabled: false }
    ));
    assert_eq!(mic_only[0].1.action, SystemControlKind::MicPassthrough);
    assert!(!mic_only[0].1.accepted);
    assert_eq!(
        mic_only[0].1.detail.as_deref(),
        Some(RUNTIME_MIC_DISCONNECTED_DETAIL)
    );

    let intercom_only = runtime_mic_disconnect_actions(false, true);
    assert_eq!(intercom_only.len(), 1);
    assert!(matches!(
        intercom_only[0].0,
        ControlMessage::SetVoiceIntercom { enabled: false }
    ));
    assert_eq!(intercom_only[0].1.action, SystemControlKind::VoiceIntercom);
    assert!(!intercom_only[0].1.accepted);
    assert_eq!(
        intercom_only[0].1.detail.as_deref(),
        Some(RUNTIME_MIC_DISCONNECTED_DETAIL)
    );

    let both = runtime_mic_disconnect_actions(true, true);
    assert_eq!(both.len(), 2);
}

#[tokio::test]
async fn desktop_disconnect_voice_cleanup_serializes_with_in_flight_op() {
    let cancel = CancellationToken::new();
    let voice_op_lock = Arc::new(AsyncMutex::new(()));
    let mic_enabled = Arc::new(AtomicBool::new(false));
    let intercom_enabled = Arc::new(AtomicBool::new(false));
    let mic_player: Arc<Mutex<Option<Box<dyn AudioPlayer>>>> = Arc::new(Mutex::new(None));
    let ep = Arc::new(RecordingAudioEndpoint::default());
    let ep_port: Arc<dyn AudioEndpointPort> = ep.clone();

    let held = voice_op_lock.clone().lock_owned().await;
    let cancel_c = cancel.clone();
    let lock_c = Arc::clone(&voice_op_lock);
    let mic_c = Arc::clone(&mic_enabled);
    let intercom_c = Arc::clone(&intercom_enabled);
    let player_c = Arc::clone(&mic_player);
    let ep_c = Arc::clone(&ep_port);
    let handle = tokio::spawn(async move {
        cleanup_voice_state_on_disconnect(
            &cancel_c,
            &lock_c,
            &mic_c,
            &intercom_c,
            &player_c,
            Some(&ep_c),
        )
        .await;
    });

    tokio::time::timeout(std::time::Duration::from_secs(1), cancel.cancelled())
        .await
        .expect("cancel must fire immediately");
    tokio::task::yield_now().await;
    assert_eq!(ep.restore_calls.load(Ordering::SeqCst), 0);

    mic_enabled.store(true, Ordering::SeqCst);
    *mic_player.lock().unwrap() = Some(Box::new(StubPlayer {
        opened_render: "Steam Streaming Microphone".to_owned(),
    }));
    drop(held);

    handle.await.expect("cleanup join");
    assert!(!mic_enabled.load(Ordering::SeqCst));
    assert!(!intercom_enabled.load(Ordering::SeqCst));
    assert!(mic_player.lock().unwrap().is_none());
    assert_eq!(ep.restore_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn desktop_host_mute_state_and_voice_intercom_hint_match_expectation() {
    let guard = HostPowerSessionGuard::new(create_host_power_control());
    assert!(!guard.is_host_audio_muted());
    guard.set_host_audio_muted_state(true);
    assert!(guard.is_host_audio_muted());
    guard.set_host_audio_muted_state(false);
    assert!(!guard.is_host_audio_muted());

    assert_eq!(
        format_voice_intercom_opened_detail(true, None),
        "Voice chat on (note: the host is muted, so unmute it first if the other side should hear)"
    );
    assert_eq!(
        format_voice_intercom_opened_detail(false, None),
        "Host speaker voice chat on"
    );
    let virtual_hint = format_voice_intercom_opened_detail(true, Some("VB-Audio Virtual Cable"));
    assert!(virtual_hint.contains("the host is muted"));
    assert!(virtual_hint.contains("VB-Audio Virtual Cable"));
}

#[test]
fn validates_external_driver_urls_strictly_https() {
    assert!(validate_external_driver_url("https://vb-audio.com/Cable/").is_ok());
    assert!(validate_external_driver_url("http://vb-audio.com/Cable/").is_err());
    assert!(validate_external_driver_url("file:///C:/Windows/cmd.exe").is_err());
    assert!(validate_external_driver_url("https://").is_err());
    assert!(validate_external_driver_url("https://vb-audio.com/Cable/ && calc").is_err());
    assert!(validate_external_driver_url("").is_err());
}

#[test]
fn maps_preferred_drivers_with_fallback_and_persists_driver_preferences() {
    let report = DriverHealthReport {
        virtual_display: VirtualDisplayDriverHealth::Ready {
            driver_name: "Virtual Display Driver (MttVDD)".to_owned(),
        },
        virtual_audio: VirtualAudioDriverHealth::Ready {
            family_name: "UU Remote virtual audio".to_owned(),
            render_device_name: "Speakers (UU Remote Virtual Audio)".to_owned(),
            capture_device_name: "Microphone (UU Remote Virtual Audio)".to_owned(),
        },
        bundled_vdd_available: true,
        bundled_vdd_dir: Some("C:\\Program Files\\GhostDesk\\drivers\\vdd".to_owned()),
        managed_vdd_installed: true,
        available_display_drivers: vec![
            DetectedVirtualDisplayDriver {
                id: "mtt_vdd".to_owned(),
                display_name: "Virtual Display Driver (MttVDD)".to_owned(),
                ready: true,
                detail: Some("Supports hot-plug and high refresh rate virtual displays".to_owned()),
            },
            DetectedVirtualDisplayDriver {
                id: "parsec_vdd".to_owned(),
                display_name: "Parsec Virtual Display Adapter".to_owned(),
                ready: true,
                detail: Some("Supports hot-plug and keep-alive heartbeat".to_owned()),
            },
        ],
        available_audio_drivers: vec![
            InfraPairedVirtualMicRoute {
                family: InfraVirtualAudioFamily::UuRemote,
                render_device_id: "{uu-r}".to_owned(),
                render_device_name: "Speakers (UU Remote Virtual Audio)".to_owned(),
                capture_device_id: "{uu-c}".to_owned(),
                capture_device_name: "Microphone (UU Remote Virtual Audio)".to_owned(),
            },
            InfraPairedVirtualMicRoute {
                family: InfraVirtualAudioFamily::ToDesk,
                render_device_id: "{td-r}".to_owned(),
                render_device_name: "Speakers (ToDesk Virtual Audio)".to_owned(),
                capture_device_id: "{td-c}".to_owned(),
                capture_device_name: "Microphone (ToDesk Virtual Audio)".to_owned(),
            },
        ],
        steam_audio_available: true,
    };

    let chosen = map_driver_health_to_snapshot_with_prefs(
        &report,
        Some("parsec_vdd"),
        Some("wasapi:{td-c}"),
    );
    assert_eq!(
        chosen.virtual_display.driver_label,
        "Parsec Virtual Display Adapter"
    );
    assert!(chosen.virtual_display.detail.contains("In effect"));
    assert_eq!(chosen.virtual_audio.driver_label, "ToDesk virtual audio");
    assert!(chosen.virtual_audio.detail.contains("ToDesk Virtual Audio"));
    assert!(
        chosen.virtual_audio.can_enable_steam_audio,
        "one-click Steam WHQL driver enable should remain available when reusing a third-party virtual sound card"
    );

    let offline_fallback =
        map_driver_health_to_snapshot_with_prefs(&report, Some("removed_vdd"), Some("{missing}"));
    assert!(
        offline_fallback
            .virtual_display
            .detail
            .contains("fell back automatically")
    );
    assert!(
        offline_fallback
            .virtual_audio
            .detail
            .contains("fell back automatically")
    );

    let mut restricted_report = report.clone();
    restricted_report.available_display_drivers[0].ready = false;
    restricted_report
        .available_audio_drivers
        .push(InfraPairedVirtualMicRoute {
            family: InfraVirtualAudioFamily::VbCable,
            render_device_id: "{vb-r}".to_owned(),
            render_device_name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            capture_device_id: "{vb-c}".to_owned(),
            capture_device_name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
        });
    let restricted_snap =
        map_driver_health_to_snapshot_with_prefs(&restricted_report, Some("mtt_vdd"), None);
    assert!(restricted_snap.virtual_display.detail.contains(
        "The previously selected driver has limited permissions; fell back automatically"
    ));
    assert!(
        restricted_snap
            .virtual_audio
            .available_drivers
            .iter()
            .any(|opt| opt.label == "VB-Cable · CABLE Output")
    );
}
