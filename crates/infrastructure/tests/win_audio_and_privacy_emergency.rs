//! @author kongweiguang

use std::{
    error::Error,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use ghostdesk_application::ports::audio::AudioEndpointPort;
use ghostdesk_domain::{AudioDeviceBrief, PrivacyScreenMode};
use ghostdesk_infrastructure::{
    AudioEndpointBackend, CaptureEndpointInfo, DefaultCaptureSnapshot, InfraError,
    LLKHF_INJECTED_FLAG, PhysicalEmergencyHotkeyTracker, SystemControlAdapter,
    SystemControlBackend, VK_LCONTROL_CODE, VK_LMENU_CODE, VK_P_CODE, VirtualAudioFamily,
    WindowsAudioEndpointManager, audio_endpoint_state_path, classify_virtual_audio_family,
    classify_virtual_microphone_rank, deduplicate_audio_device_briefs,
    enumerate_paired_virtual_mic_devices, resolve_paired_virtual_mic_devices,
    select_best_virtual_microphone,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct OrderRecordingControlBackend {
    ops: Mutex<Vec<String>>,
}

impl SystemControlBackend for OrderRecordingControlBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
        self.ops.lock().unwrap().push("lock_screen".to_owned());
        Ok(())
    }
    fn sign_out(&self) -> Result<(), InfraError> {
        Ok(())
    }
    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        Ok(())
    }
    fn restart(&self) -> Result<(), InfraError> {
        Ok(())
    }
    fn shutdown(&self) -> Result<(), InfraError> {
        Ok(())
    }
    fn set_remote_input_locked(&self, locked: bool) -> Result<(), InfraError> {
        self.ops
            .lock()
            .unwrap()
            .push(format!("input_locked:{locked}"));
        Ok(())
    }
    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        self.ops.lock().unwrap().push(format!("privacy:{enabled}"));
        Ok(())
    }
    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), InfraError> {
        self.ops
            .lock()
            .unwrap()
            .push(format!("privacy_mode:{mode:?}"));
        Ok(())
    }
}

#[test]
fn physical_ctrl_alt_p_ignores_injected_input_and_locks_before_removing_curtain() -> TestResult {
    let mut tracker = PhysicalEmergencyHotkeyTracker::new();

    assert!(!tracker.on_key_event(VK_LCONTROL_CODE, true, LLKHF_INJECTED_FLAG));
    assert!(!tracker.on_key_event(VK_LMENU_CODE, true, LLKHF_INJECTED_FLAG));
    assert!(!tracker.on_key_event(VK_P_CODE, true, LLKHF_INJECTED_FLAG));

    assert!(!tracker.on_key_event(VK_LCONTROL_CODE, true, 0));
    assert!(!tracker.on_key_event(VK_LMENU_CODE, true, 0));
    assert!(tracker.on_key_event(VK_P_CODE, true, 0));
    assert!(!tracker.on_key_event(VK_P_CODE, true, 0));
    assert!(!tracker.on_key_event(VK_P_CODE, false, 0));
    assert!(tracker.on_key_event(VK_P_CODE, true, 0));

    let backend = Arc::new(OrderRecordingControlBackend::default());
    let adapter = SystemControlAdapter::with_backend(backend.clone());
    adapter.set_privacy_mode(PrivacyScreenMode::MonitorPowerOff)?;
    adapter.set_remote_input_locked(true)?;

    adapter.emergency_exit_privacy_and_lock()?;
    assert_eq!(adapter.privacy_screen_mode(), PrivacyScreenMode::Off);
    assert!(!adapter.is_remote_input_locked());

    let recorded = backend.ops.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "privacy_mode:MonitorPowerOff",
            "input_locked:true",
            "lock_screen",
            "input_locked:false",
            "privacy_mode:Off",
        ]
    );
    Ok(())
}

struct MockAudioPolicyBackend {
    endpoints: Vec<CaptureEndpointInfo>,
    defaults: Mutex<DefaultCaptureSnapshot>,
    expected_wal_file: PathBuf,
    fail_on_switch: bool,
}

impl AudioEndpointBackend for MockAudioPolicyBackend {
    fn list_active_capture_endpoints(&self) -> Result<Vec<CaptureEndpointInfo>, InfraError> {
        Ok(self.endpoints.clone())
    }

    fn get_default_capture_snapshot(&self) -> Result<DefaultCaptureSnapshot, InfraError> {
        Ok(self.defaults.lock().unwrap().clone())
    }

    fn set_default_capture_endpoint(
        &self,
        endpoint_id: &str,
        set_console: bool,
        set_communications: bool,
        set_multimedia: bool,
    ) -> Result<(), InfraError> {
        if endpoint_id.contains("virtual") {
            assert!(
                self.expected_wal_file.exists(),
                "invariant violation: original physical mic must be atomically persisted to audio_endpoint_state.json before switching default mic via IPolicyConfig"
            );
            if self.fail_on_switch {
                return Err(InfraError::SystemControl {
                    action: "set_default_audio_endpoint",
                    reason: "simulated IPolicyConfig failure".to_owned(),
                });
            }
        }
        let mut g = self.defaults.lock().unwrap();
        if set_console {
            g.console_id = Some(endpoint_id.to_owned());
        }
        if set_communications {
            g.communications_id = Some(endpoint_id.to_owned());
        }
        if set_multimedia {
            g.multimedia_id = Some(endpoint_id.to_owned());
        }
        Ok(())
    }
}

#[test]
fn virtual_mic_wal_crash_recovery_never_leaves_physical_mic_muted() -> TestResult {
    assert_eq!(
        classify_virtual_microphone_rank("CABLE Output (VB-Audio Virtual Cable)"),
        Some(1)
    );
    assert_eq!(
        classify_virtual_microphone_rank("Steam Streaming Microphone"),
        Some(2)
    );
    assert_eq!(
        classify_virtual_microphone_rank("Microphone (UU Remote Virtual Audio Device)"),
        Some(4)
    );
    assert_eq!(
        classify_virtual_microphone_rank("Microphone Array (Realtek(R) Audio)"),
        None
    );

    let deduped = deduplicate_audio_device_briefs(vec![
        AudioDeviceBrief {
            id: "{nvidia-pin-idle}".to_owned(),
            name: "PHL 279P1 (NVIDIA High Definition Audio)".to_owned(),
            is_default: false,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{nvidia-pin-active}".to_owned(),
            name: "PHL 279P1 (NVIDIA High Definition Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
    ]);
    assert_eq!(deduped.len(), 1);
    assert_eq!(deduped[0].id, "{nvidia-pin-active}");
    assert!(deduped[0].is_default);

    let dir = tempfile::tempdir()?;
    let state_file = audio_endpoint_state_path(dir.path());
    let endpoints = vec![
        CaptureEndpointInfo {
            id: "{phys-mic-realtek}".to_owned(),
            friendly_name: "Microphone (Realtek Audio)".to_owned(),
            is_virtual_mic: false,
            virtual_rank: None,
        },
        CaptureEndpointInfo {
            id: "{virtual-vb-cable}".to_owned(),
            friendly_name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_virtual_mic: true,
            virtual_rank: Some(1),
        },
    ];

    let shared_backend = Arc::new(MockAudioPolicyBackend {
        endpoints: endpoints.clone(),
        defaults: Mutex::new(DefaultCaptureSnapshot {
            console_id: Some("{phys-mic-realtek}".to_owned()),
            communications_id: Some("{phys-mic-realtek}".to_owned()),
            multimedia_id: Some("{phys-mic-realtek}".to_owned()),
        }),
        expected_wal_file: state_file.clone(),
        fail_on_switch: false,
    });

    let mgr_a =
        WindowsAudioEndpointManager::with_backend(shared_backend.clone(), state_file.clone());
    let activated = mgr_a
        .activate_virtual_mic_as_default(None)?
        .expect("should activate VB-Cable successfully");
    assert_eq!(activated.id, "{virtual-vb-cable}");
    assert!(state_file.exists());
    assert_eq!(
        shared_backend
            .get_default_capture_snapshot()?
            .console_id
            .as_deref(),
        Some("{virtual-vb-cable}")
    );
    std::mem::forget(mgr_a);

    let mgr_b =
        WindowsAudioEndpointManager::with_backend(shared_backend.clone(), state_file.clone());
    let _ = mgr_b.activate_virtual_mic_as_default(None)?;
    std::mem::forget(mgr_b);

    let mgr_c =
        WindowsAudioEndpointManager::with_backend(shared_backend.clone(), state_file.clone());
    assert!(mgr_c.recover_stale_endpoint_on_startup()?);
    assert!(!state_file.exists());
    let restored = shared_backend.get_default_capture_snapshot()?;
    assert_eq!(restored.console_id.as_deref(), Some("{phys-mic-realtek}"));
    assert_eq!(
        restored.communications_id.as_deref(),
        Some("{phys-mic-realtek}")
    );

    assert!(!mgr_c.recover_stale_endpoint_on_startup()?);

    let only_phys_backend = Arc::new(MockAudioPolicyBackend {
        endpoints: vec![endpoints[0].clone()],
        defaults: Mutex::new(DefaultCaptureSnapshot::default()),
        expected_wal_file: state_file,
        fail_on_switch: false,
    });
    let mgr_no_vdd =
        WindowsAudioEndpointManager::with_backend(only_phys_backend, dir.path().join("none.json"));
    assert!(mgr_no_vdd.activate_virtual_mic_as_default(None)?.is_none());
    Ok(())
}

#[test]
fn paired_virtual_mic_strictly_binds_same_family_and_rejects_unpaired_endpoints() {
    assert_eq!(
        classify_virtual_audio_family("CABLE Input (VB-Audio Virtual Cable)"),
        Some(VirtualAudioFamily::VbCable)
    );
    assert_eq!(
        classify_virtual_audio_family("VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"),
        Some(VirtualAudioFamily::Voicemeeter)
    );
    assert_eq!(
        classify_virtual_audio_family("Steam Streaming Microphone"),
        Some(VirtualAudioFamily::SteamStreaming)
    );
    assert_eq!(
        classify_virtual_audio_family("Microphone (UU Remote Virtual Audio Device)"),
        Some(VirtualAudioFamily::UuRemote)
    );
    assert_eq!(
        classify_virtual_audio_family("ToDesk Virtual Audio"),
        Some(VirtualAudioFamily::ToDesk)
    );
    assert_eq!(
        classify_virtual_audio_family("GhostDesk Virtual Audio Device"),
        Some(VirtualAudioFamily::GhostDesk)
    );
    assert_eq!(
        classify_virtual_audio_family("Speakers (Realtek(R) Audio)"),
        None
    );

    let renders = vec![
        AudioDeviceBrief {
            id: "{phys-spk}".to_owned(),
            name: "Speakers (Realtek(R) Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{uu-render}".to_owned(),
            name: "Speakers (UU Remote Virtual Audio Device)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{vb-render}".to_owned(),
            name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{steam-spk}".to_owned(),
            name: "Speakers (Steam Streaming Speakers)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{steam-mic-render}".to_owned(),
            name: "Steam Streaming Microphone".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let captures = vec![
        AudioDeviceBrief {
            id: "{phys-mic}".to_owned(),
            name: "Microphone Array (Realtek(R) Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{uu-capture}".to_owned(),
            name: "Microphone (UU Remote Virtual Audio Device)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{vb-capture}".to_owned(),
            name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{steam-mic-capture}".to_owned(),
            name: "Microphone (Steam Streaming Microphone)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];

    let auto_route = resolve_paired_virtual_mic_devices(&renders, &captures, None)
        .expect("VB-Cable should match as a pair");
    assert_eq!(auto_route.family, VirtualAudioFamily::VbCable);
    assert_eq!(
        auto_route.render_device_name,
        "CABLE Input (VB-Audio Virtual Cable)"
    );
    assert_eq!(auto_route.capture_device_id, "{vb-capture}");

    let uu_route = resolve_paired_virtual_mic_devices(&renders, &captures, Some("{uu-capture}"))
        .expect("preferred pointing to UU Remote must match UuRemote as a pair");
    assert_eq!(uu_route.family, VirtualAudioFamily::UuRemote);
    assert_eq!(uu_route.render_device_id, "{uu-render}");
    assert_eq!(uu_route.capture_device_id, "{uu-capture}");

    let steam_route = resolve_paired_virtual_mic_devices(&renders, &captures, Some("Steam"))
        .expect("preferred pointing to Steam must match SteamStreaming as a pair");
    assert_eq!(steam_route.family, VirtualAudioFamily::SteamStreaming);
    assert_eq!(steam_route.render_device_id, "{steam-mic-render}");
    assert_eq!(steam_route.capture_device_id, "{steam-mic-capture}");

    let only_speaker = vec![renders[0].clone(), renders[3].clone()];
    let only_phys_mic = vec![captures[0].clone()];
    assert!(resolve_paired_virtual_mic_devices(&only_speaker, &only_phys_mic, None).is_none());

    let mismatched_render = vec![renders[2].clone()]; // VB-Cable render only
    let mismatched_capture = vec![captures[1].clone()]; // UU Remote capture only
    assert!(
        resolve_paired_virtual_mic_devices(&mismatched_render, &mismatched_capture, None).is_none(),
        "unpaired single-sided endpoints across audio families must never form a false pair causing a silent mic"
    );

    let renders_with_paired_todesk = vec![
        AudioDeviceBrief {
            id: "{vb-r}".to_owned(),
            name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{todesk-r}".to_owned(),
            name: "ToDesk Virtual Audio".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let captures_with_unpaired_first = vec![
        AudioDeviceBrief {
            id: "{empty-name}".to_owned(),
            name: "   ".to_owned(),
            is_default: false,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{orphan-generic-cap}".to_owned(),
            name: "Virtual Audio Cable (Line 1)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{todesk-c}".to_owned(),
            name: "ToDesk Virtual Audio".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{vb-c}".to_owned(),
            name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let fallback_pref = resolve_paired_virtual_mic_devices(
        &renders_with_paired_todesk,
        &captures_with_unpaired_first,
        Some("Virtual Audio"),
    )
    .expect(
        "should continue matching the second paired preferred device after first single-sided hit",
    );
    assert_eq!(fallback_pref.family, VirtualAudioFamily::ToDesk);
    assert_eq!(fallback_pref.render_device_id, "{todesk-r}");
    assert_eq!(fallback_pref.capture_device_id, "{todesk-c}");

    let generic_renders = vec![
        AudioDeviceBrief {
            id: "{generic-spk}".to_owned(),
            name: "Virtual Speaker (Acme)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{generic-mic-render}".to_owned(),
            name: "Virtual Microphone (Acme)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let generic_captures = vec![AudioDeviceBrief {
        id: "{generic-mic-cap}".to_owned(),
        name: "Virtual Microphone (Acme)".to_owned(),
        is_default: false,
        is_virtual: true,
    }];
    let generic_pair =
        resolve_paired_virtual_mic_devices(&generic_renders, &generic_captures, None)
            .expect("generic virtual audio device should match as a pair");
    assert_eq!(generic_pair.family, VirtualAudioFamily::GenericVirtual);
    assert_eq!(generic_pair.render_device_id, "{generic-mic-render}");
    assert_eq!(generic_pair.capture_device_id, "{generic-mic-cap}");
}

#[test]
fn virtual_mic_rank_single_source_full_enumeration_and_wasapi_prefix_matching() {
    assert_eq!(
        classify_virtual_microphone_rank("VoiceMeeter Aux Output (VB-Audio VoiceMeeter AUX VAIO)"),
        Some(VirtualAudioFamily::Voicemeeter.priority_rank())
    );
    assert_eq!(
        classify_virtual_microphone_rank("BlackHole 2ch"),
        Some(VirtualAudioFamily::GenericVirtual.priority_rank())
    );
    assert_eq!(
        classify_virtual_microphone_rank("Microphone (Virtual Audio Device)"),
        Some(VirtualAudioFamily::GenericVirtual.priority_rank())
    );
    assert_eq!(
        classify_virtual_microphone_rank("Microphone (ToDesk Virtual Audio)"),
        Some(VirtualAudioFamily::ToDesk.priority_rank())
    );

    let renders = vec![
        AudioDeviceBrief {
            id: "{phys-r}".to_owned(),
            name: "Speakers (Realtek(R) Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{todesk-r}".to_owned(),
            name: "Speakers (ToDesk Virtual Audio)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{uu-r}".to_owned(),
            name: "Speakers (UU Remote Virtual Audio Device)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{vb-r}".to_owned(),
            name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{orphan-steam-spk}".to_owned(),
            name: "Speakers (Steam Streaming Speakers)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let captures = vec![
        AudioDeviceBrief {
            id: "{phys-c}".to_owned(),
            name: "Microphone (Realtek(R) Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{todesk-c}".to_owned(),
            name: "Microphone (ToDesk Virtual Audio)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{uu-c}".to_owned(),
            name: "Microphone Array (UU Remote Virtual Audio Device)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{vb-c}".to_owned(),
            name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let all_pairs = enumerate_paired_virtual_mic_devices(&renders, &captures);
    assert_eq!(all_pairs.len(), 3);
    assert_eq!(all_pairs[0].family, VirtualAudioFamily::VbCable);
    assert_eq!(all_pairs[1].family, VirtualAudioFamily::UuRemote);
    assert_eq!(all_pairs[2].family, VirtualAudioFamily::ToDesk);

    let capture_infos = vec![
        CaptureEndpointInfo {
            id: "{0.0.1.00000000}.{phys-guid}".to_owned(),
            friendly_name: "Microphone (Realtek(R) Audio)".to_owned(),
            is_virtual_mic: false,
            virtual_rank: None,
        },
        CaptureEndpointInfo {
            id: "{0.0.1.00000000}.{vb-guid}".to_owned(),
            friendly_name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_virtual_mic: true,
            virtual_rank: Some(1),
        },
        CaptureEndpointInfo {
            id: "{0.0.1.00000000}.{uu-guid}".to_owned(),
            friendly_name: "Microphone Array (UU Remote Virtual Audio Device)".to_owned(),
            is_virtual_mic: true,
            virtual_rank: Some(4),
        },
    ];
    let prefixed_uu =
        select_best_virtual_microphone(&capture_infos, Some("wasapi:{0.0.1.00000000}.{uu-guid}"))
            .expect("wasapi: prefix should match UU virtual mic accurately");
    assert_eq!(prefixed_uu.id, "{0.0.1.00000000}.{uu-guid}");

    let phys_rejected =
        select_best_virtual_microphone(&capture_infos, Some("{0.0.1.00000000}.{phys-guid}"))
            .expect("should fall back to virtual mic");
    assert!(phys_rejected.is_virtual_mic);
    assert_eq!(phys_rejected.id, "{0.0.1.00000000}.{vb-guid}");

    let cpal_prefixed_renders = vec![
        AudioDeviceBrief {
            id: "wasapi:{0.0.0.00000000}.{vb-r}".to_owned(),
            name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "wasapi:{0.0.0.00000000}.{td-r}".to_owned(),
            name: "Auto Gain Virtual Audio".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let cpal_prefixed_captures = vec![
        AudioDeviceBrief {
            id: "wasapi:{0.0.1.00000000}.{vb-c}".to_owned(),
            name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "wasapi:{0.0.1.00000000}.{td-c}".to_owned(),
            name: "Auto Gain Virtual Audio".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let bare_hits_prefixed = resolve_paired_virtual_mic_devices(
        &cpal_prefixed_renders,
        &cpal_prefixed_captures,
        Some("{0.0.1.00000000}.{td-c}"),
    )
    .expect("bare COM GUID should match wasapi:-prefixed device");
    assert_eq!(
        bare_hits_prefixed.capture_device_id,
        "wasapi:{0.0.1.00000000}.{td-c}"
    );
    let auto_selects_highest_priority = resolve_paired_virtual_mic_devices(
        &cpal_prefixed_renders,
        &cpal_prefixed_captures,
        Some("auto"),
    )
    .expect("auto should select VB-Cable by family priority");
    assert_eq!(
        auto_selects_highest_priority.family,
        VirtualAudioFamily::VbCable
    );
}
