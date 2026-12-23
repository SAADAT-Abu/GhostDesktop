//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec},
};
use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayModeCandidate, DisplayTopologyEntry, DisplayTopologySnapshot,
    DriverHealthProbeInputs, DriverSetupAction, HOST_SETUP_STEAM_AUDIO_ARG, HOST_SETUP_VDD_ARG,
    HardwareEncodeGpuBinding, IddDriverController, IddDriverProtocol, IddDriverTransport,
    InfraError, MTT_VDD_OFFICIAL_URL, MttVddCountOutcome, MttVddOpError, OnlineIddInterfaces,
    PairedVirtualMicRoute, PluggedIddSlot, ResolutionDpiMemory, SUDO_VDA_INTERFACE_GUID_U128,
    SystemVirtualDisplayPort, VB_CABLE_OFFICIAL_URL, VirtualAudioDriverHealth, VirtualAudioFamily,
    VirtualDisplayDiagKind, VirtualDisplayDiagnostic, VirtualDisplayDriverBackend,
    VirtualDisplayDriverHealth, VirtualDisplayMountMode, encode_amyuni_plug_packet,
    encode_parsec_remove_buffer, find_bundled_vdd_dir_near, find_oem_inf_in_pnputil_enum,
    find_steam_audio_driver_infs_in, find_steam_audio_driver_infs_in_roots, is_valid_inf_filename,
    is_valid_oem_inf_name, parse_inf_catalog_filename, parse_inf_root_hardware_id,
    parse_published_oem_inf, pick_plugged_virtual_adapter,
    rank_usable_virtual_adapters_with_preference, recommended_dpi_for_resolution,
    render_mtt_vdd_settings_xml, requires_virtual_display_fallback, resolve_host_exe_path_from,
    select_closest_physical_mode, select_preferred_encode_gpu,
    should_try_preattached_preferred_first, summarize_driver_health, virtual_display_state_path,
};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn cold_mtt_cleanup_preserves_unlisted_device_until_recheck() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    let records = [PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY8".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    }];
    let mut live = DisplayTopologySnapshot {
        entries: [8, 9]
            .map(|number| DisplayTopologyEntry {
                device_name: format!(r"\\.\DISPLAY{number}"),
                detected_virtual_driver: Some(
                    ghostdesk_infrastructure::VirtualDisplayDriverKind::IddSampleOrMttVdd,
                ),
                active: true,
                width: 1920,
                height: 1080,
                ..Default::default()
            })
            .into(),
    };
    ctrl.observe_idd_slots(&records, &live)?;
    assert!(ctrl.unplug_persisted_slots(&records).is_err());
    assert!(transport.events().is_empty());
    live.entries.clear();
    assert!(ctrl.observe_idd_slots(&records, &live)?);
    ctrl.unplug_persisted_slots(&records)?;
    assert_eq!(transport.events(), ["mtt:count=0:gpu=none"]);
    Ok(())
}

#[test]
fn cold_mtt_survives_rollback_and_normal_detach() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    let persisted = [PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY8".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    }];
    let live = DisplayTopologySnapshot {
        entries: vec![DisplayTopologyEntry {
            device_name: r"\\.\display8".to_owned(),
            detected_virtual_driver: Some(
                ghostdesk_infrastructure::VirtualDisplayDriverKind::IddSampleOrMttVdd,
            ),
            active: true,
            width: 1920,
            height: 1080,
            ..Default::default()
        }],
    };
    ctrl.observe_idd_slots(&persisted, &DisplayTopologySnapshot::default())?;
    assert!(
        ctrl.plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
            .is_err()
    );
    assert!(transport.events().is_empty());
    let mut ambiguous = live.clone();
    ambiguous.entries.push(live.entries[0].clone());
    ctrl.observe_idd_slots(&persisted, &ambiguous)?;
    assert!(
        ctrl.plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
            .is_err()
    );
    assert!(transport.events().is_empty());
    ctrl.observe_idd_slots(&persisted, &live)?;
    ctrl.observe_idd_slots(&persisted, &live)?;
    assert!(
        ctrl.active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .is_empty()
    );
    for bound in [false, true] {
        let mode = VirtualDisplayMountMode::Extended;
        let (protocol, index) = ctrl
            .plug_in_slot(1, 1920, 1080, 60, mode)
            .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
        if bound {
            ctrl.finish_plug(1, protocol, index, mode, Ok(r"\\.\DISPLAY9".to_owned()))?;
            let mut stale = persisted.clone();
            stale[0].slot = 1;
            let before = ctrl.active_slots_and_heartbeat().expect("active slots");
            assert!(ctrl.observe_idd_slots(&stale, &live).is_err());
            assert_eq!(
                ctrl.active_slots_and_heartbeat().expect("active slots"),
                before
            );
            ctrl.unplug_slot(1)?;
        } else {
            let timeout = InfraError::VirtualDisplay {
                reason: "arrival timeout".to_owned(),
            };
            let error = ctrl
                .finish_plug(1, protocol, index, mode, Err(timeout))
                .unwrap_err();
            assert!(error.to_string().contains("arrival timeout"));
        }
        assert!(
            ctrl.active_slots_and_heartbeat()
                .expect("active slots")
                .0
                .is_empty()
        );
    }
    ctrl.unplug_untracked_protocol(IddDriverProtocol::MttVdd, 0)?;
    ctrl.unplug_persisted_slots(&persisted)?;
    assert_eq!(
        transport.events(),
        [2, 1, 2, 1, 0].map(|count| format!("mtt:count={count}:gpu=none"))
    );
    Ok(())
}

#[test]
fn uncertain_mtt_allows_amyuni_without_global_writes() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    *transport.amyuni_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    let unknown = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: String::new(),
        mode: VirtualDisplayMountMode::Extended,
    };
    ctrl.observe_idd_slots(&[unknown], &DisplayTopologySnapshot::default())?;
    let (protocol, _) = ctrl
        .plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert_eq!(protocol, IddDriverProtocol::AmyuniUsbmmiddV2);
    ctrl.unplug_slot(1)?;
    assert_eq!(
        transport.events(),
        ["amyuni:slot=1:plug=true", "amyuni:slot=1:plug=false"]
    );
    Ok(())
}

#[test]
fn idd_protection_follows_authoritative_records() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    let record = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY8".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    let online = DisplayTopologySnapshot {
        entries: vec![DisplayTopologyEntry {
            device_name: r"\\.\DISPLAY8".to_owned(),
            detected_virtual_driver: Some(
                ghostdesk_infrastructure::VirtualDisplayDriverKind::IddSampleOrMttVdd,
            ),
            active: true,
            width: 1920,
            height: 1080,
            ..Default::default()
        }],
    };
    assert!(ctrl.observe_idd_slots(std::slice::from_ref(&record), &online)?);
    assert!(
        !ctrl.observe_idd_slots(&[], &online)?,
        "must reject as unknown device when record was removed while screen is still online, without reusing stale protection"
    );
    assert!(ctrl.observe_idd_slots(&[], &DisplayTopologySnapshot::default())?);
    let mode = VirtualDisplayMountMode::Extended;
    let (protocol, index) = ctrl
        .plug_in_slot(1, 1920, 1080, 60, mode)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert_eq!(protocol, IddDriverProtocol::MttVdd);
    ctrl.finish_plug(1, protocol, index, mode, Ok(r"\\.\DISPLAY9".to_owned()))?;
    assert_eq!(transport.events(), ["mtt:count=1:gpu=none"]);
    Ok(())
}

#[derive(Default)]
struct MockIddTransport {
    gpu: Option<HardwareEncodeGpuBinding>,
    probe_pause: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    mtt_mode: Mutex<MockDriverBehavior>,
    parsec_mode: Mutex<MockDriverBehavior>,
    amyuni_mode: Mutex<MockDriverBehavior>,
    parsec_keepalive_ticks: AtomicUsize,
    events: Mutex<Vec<String>>,
}

#[derive(Clone, Copy, Default)]
enum MockDriverBehavior {
    #[default]
    Unavailable,
    ElevationDenied,
    Available,
}

impl MockIddTransport {
    fn push_event(&self, ev: impl Into<String>) {
        if let Ok(mut g) = self.events.lock() {
            g.push(ev.into());
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn record_mtt_count(
        &self,
        count: u8,
        gpu: Option<&HardwareEncodeGpuBinding>,
    ) -> Result<(), MttVddOpError> {
        match *self.mtt_mode.lock().unwrap() {
            MockDriverBehavior::Unavailable => {
                Err(MttVddOpError::PipeUnavailable("no mtt pipe".to_owned()))
            }
            MockDriverBehavior::ElevationDenied => {
                Err(MttVddOpError::ElevationRequired("access denied".to_owned()))
            }
            MockDriverBehavior::Available => {
                let gpu_tag = gpu.map(|g| g.friendly_name.as_str()).unwrap_or("none");
                self.push_event(format!("mtt:count={count}:gpu={gpu_tag}"));
                Ok(())
            }
        }
    }
}

impl IddDriverTransport for MockIddTransport {
    fn probe_encode_gpu(&self) -> Option<HardwareEncodeGpuBinding> {
        let pause = self.probe_pause.lock().unwrap().take();
        if let Some((entered, resume)) = pause {
            entered.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        self.gpu.clone()
    }

    fn mtt_attach_display(
        &self,
        _slot: u8,
        count: u8,
        gpu: Option<&HardwareEncodeGpuBinding>,
        _requested_mode: Option<(u32, u32, u16)>,
        _mode: VirtualDisplayMountMode,
        _tracked_outputs: &[String],
    ) -> Result<MttVddCountOutcome, MttVddOpError> {
        self.record_mtt_count(count, gpu)?;
        Ok(MttVddCountOutcome {
            applied_count: count,
            activated_device: None,
            reused: false,
            rebound: Vec::new(),
            outputs: Vec::new(),
        })
    }

    fn mtt_release_display(
        &self,
        remaining_count: u8,
        gpu: Option<&HardwareEncodeGpuBinding>,
        _tracked_outputs: &[String],
        _target_device: Option<&str>,
    ) -> Result<MttVddCountOutcome, MttVddOpError> {
        self.record_mtt_count(remaining_count, gpu)?;
        Ok(MttVddCountOutcome {
            applied_count: remaining_count,
            activated_device: None,
            reused: false,
            rebound: Vec::new(),
            outputs: Vec::new(),
        })
    }

    fn parsec_add_display(&self) -> Result<u16, VirtualDisplayDiagnostic> {
        let mode = *self.parsec_mode.lock().unwrap();
        match mode {
            MockDriverBehavior::Unavailable => Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverNotInstalled,
                message: "no parsec".to_owned(),
                user_action_hint: String::new(),
            }),
            MockDriverBehavior::ElevationDenied => Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::ElevationRequired,
                message: "parsec denied".to_owned(),
                user_action_hint: String::new(),
            }),
            MockDriverBehavior::Available => {
                self.push_event("parsec:add->2");
                Ok(2)
            }
        }
    }

    fn parsec_remove_display(&self, driver_index: u16) -> Result<(), VirtualDisplayDiagnostic> {
        if matches!(
            *self.parsec_mode.lock().unwrap(),
            MockDriverBehavior::ElevationDenied
        ) {
            return Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::ElevationRequired,
                message: "parsec remove denied".to_owned(),
                user_action_hint: String::new(),
            });
        }
        self.push_event(format!("parsec:remove:{driver_index}"));
        Ok(())
    }

    fn parsec_ping_keepalive(&self) -> Result<(), VirtualDisplayDiagnostic> {
        self.parsec_keepalive_ticks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn amyuni_set_slot(&self, slot: u8, plug_in: bool) -> Result<(), VirtualDisplayDiagnostic> {
        let mode = *self.amyuni_mode.lock().unwrap();
        match mode {
            MockDriverBehavior::Available => {
                self.push_event(format!("amyuni:slot={slot}:plug={plug_in}"));
                Ok(())
            }
            MockDriverBehavior::ElevationDenied => Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::ElevationRequired,
                message: "amyuni denied".to_owned(),
                user_action_hint: String::new(),
            }),
            MockDriverBehavior::Unavailable => Err(VirtualDisplayDiagnostic {
                kind: VirtualDisplayDiagKind::DriverNotInstalled,
                message: "no amyuni".to_owned(),
                user_action_hint: String::new(),
            }),
        }
    }
}

#[test]
fn select_encode_gpu_prefers_discrete_luid_and_renders_valid_mtt_xml() {
    let candidates = vec![
        HardwareEncodeGpuBinding {
            friendly_name: "AMD Radeon(TM) Graphics".to_owned(),
            luid_high: 0,
            luid_low: 0x1041,
            dedicated_vram_bytes: 512 * 1024 * 1024 - 1,
        },
        HardwareEncodeGpuBinding {
            friendly_name: "GameViewer Virtual Display Adapter".to_owned(),
            luid_high: 0,
            luid_low: 0x9999,
            dedicated_vram_bytes: 16 * 1024 * 1024 * 1024,
        },
        HardwareEncodeGpuBinding {
            friendly_name: "NVIDIA GeForce RTX 5080 & Studio".to_owned(),
            luid_high: 0,
            luid_low: 0x89d7,
            dedicated_vram_bytes: 16 * 1024 * 1024 * 1024,
        },
    ];
    let chosen =
        select_preferred_encode_gpu(&candidates).expect("should select discrete RTX 5080 GPU");
    assert_eq!(chosen.luid_low, 0x89d7);

    let xml = render_mtt_vdd_settings_xml(2, Some(&chosen), Some((3440, 1440, 144)));
    assert!(xml.contains("<count>2</count>"));
    assert!(xml.contains("NVIDIA GeForce RTX 5080 &amp; Studio"));
    assert!(xml.contains("<luid>00000000:000089d7</luid>"));
    assert!(xml.contains("<width>3440</width>"));
    assert!(xml.contains("<refresh_rate>144</refresh_rate>"));
    let pos_req = xml.find("<width>3440</width>").expect("3440 entry");
    let pos_1080 = xml.find("<width>1920</width>").expect("1920 entry");
    assert!(
        pos_req < pos_1080,
        "requested_mode should be first in MttVDD <resolutions> so hot-reload picks it by default"
    );
    assert!(
        xml.contains(
            "<width>3440</width>\n      <height>1440</height>\n      <refresh_rate>60</refresh_rate>"
        ),
        "non-60Hz request should include a 60Hz fallback entry at the same resolution"
    );
    let xml_preset = render_mtt_vdd_settings_xml(1, None, Some((2560, 1440, 120)));
    assert_eq!(
        xml_preset
            .matches("<width>2560</width>\n      <height>1440</height>\n      <refresh_rate>120</refresh_rate>")
            .count(),
        1
    );
    assert!(
        xml_preset.find("<width>2560</width>").expect("2560")
            < xml_preset.find("<width>1920</width>").expect("1920")
    );

    assert_eq!(encode_amyuni_plug_packet(2, true), [0x12]);
    assert_eq!(encode_amyuni_plug_packet(2, false), [0x02]);
    let parsec_rm = encode_parsec_remove_buffer(0x0102);
    assert_eq!(&parsec_rm[..2], &[0x01, 0x02]);
}

#[test]
fn idd_controller_handles_mtt_parsec_100ms_heartbeat_amyuni_and_elevation_diag() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());

    let (proto, idx) = ctrl
        .plug_in_slot(0, 2560, 1440, 144, VirtualDisplayMountMode::Extended)
        .map_err(|d| d.message)?;
    assert_eq!(proto, IddDriverProtocol::ParsecVdd);
    assert_eq!(idx, 2);
    assert!(ctrl.active_slots_and_heartbeat().expect("active slots").1);

    let hb_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while transport.parsec_keepalive_ticks.load(Ordering::SeqCst) < 2
        && std::time::Instant::now() < hb_deadline
    {
        thread::yield_now();
    }
    let ticks_while_alive = transport.parsec_keepalive_ticks.load(Ordering::SeqCst);
    assert!(
        ticks_while_alive >= 2,
        "100ms heartbeat should trigger at least twice within timeout window, got {ticks_while_alive}"
    );

    ctrl.unplug_slot(0)?;
    assert!(!ctrl.active_slots_and_heartbeat().expect("active slots").1);
    let ticks_after_stop = transport.parsec_keepalive_ticks.load(Ordering::SeqCst);
    assert_eq!(
        transport.parsec_keepalive_ticks.load(Ordering::SeqCst),
        ticks_after_stop,
        "keepalive thread should have synchronously joined and stopped after unplugging last Parsec slot"
    );

    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Unavailable;
    *transport.amyuni_mode.lock().unwrap() = MockDriverBehavior::Available;
    let (proto_a, _) = ctrl
        .plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(|d| d.message)?;
    assert_eq!(proto_a, IddDriverProtocol::AmyuniUsbmmiddV2);
    ctrl.unplug_slot(1)?;
    assert!(
        transport
            .events()
            .contains(&"amyuni:slot=1:plug=true".to_owned())
    );
    assert!(
        transport
            .events()
            .contains(&"amyuni:slot=1:plug=false".to_owned())
    );

    *transport.amyuni_mode.lock().unwrap() = MockDriverBehavior::ElevationDenied;
    let diag = ctrl
        .plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .expect_err("access denied must return diagnostic error");
    assert_eq!(diag.kind, VirtualDisplayDiagKind::ElevationRequired);
    assert!(matches!(
        AppError::from(diag.into_infra_error()),
        AppError::PermissionDenied(_)
    ));
    Ok(())
}

#[derive(Default)]
struct QuotaMockBackend {
    controller: Option<Arc<IddDriverController>>,
    extra_mtt: AtomicUsize,
    old_offline: AtomicBool,
    old_physical: AtomicBool,
    old_physical_after: AtomicUsize,
    old_parsec: AtomicBool,
    extra0_parsec: AtomicBool,
    extra0_offline: AtomicBool,
    binding_physical: AtomicBool,
    binding_inactive: AtomicBool,
    hide_bindings: AtomicBool,
    captures: AtomicUsize,
    capture_fail_at: AtomicUsize,
    blanked_with: Mutex<Vec<Vec<String>>>,
    detach_calls: AtomicUsize,
    relit_with: Mutex<Vec<Vec<String>>>,
    physical_count: usize,
    detach_failure: Mutex<Option<(u8, &'static str)>>,
    unplugged_persisted: Mutex<Vec<u8>>,
}

impl VirtualDisplayDriverBackend for QuotaMockBackend {
    fn blank_physical_displays_for_privacy(
        &self,
        primary: &str,
        _width: u32,
        preserved: &[String],
    ) -> Result<(), InfraError> {
        assert!(
            !preserved
                .iter()
                .any(|name| name.eq_ignore_ascii_case(primary))
        );
        self.blanked_with.lock().unwrap().push(preserved.to_vec());
        Ok(())
    }

    fn restore_topology_preserving_virtuals(
        &self,
        snapshot: &DisplayTopologySnapshot,
        _ccd: Option<&ghostdesk_infrastructure::CcdActiveTopologySnapshot>,
        preserved: &[String],
    ) -> Result<(), InfraError> {
        if snapshot.active_physical_count() > 0 {
            self.relit_with.lock().unwrap().push(preserved.to_vec());
        }
        Ok(())
    }

    fn observe_idd_slots(
        &self,
        records: &[PluggedIddSlot],
        live: &DisplayTopologySnapshot,
    ) -> Result<bool, InfraError> {
        if let Some(controller) = &self.controller {
            return ghostdesk_infrastructure::platform::virtual_display::WindowsDisplayBackend::with_idd_controller(controller.clone())
                .observe_idd_slots(records, live);
        }
        Ok(true)
    }

    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(Vec::new())
    }

    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        let capture = self.captures.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_at = self.capture_fail_at.load(Ordering::SeqCst);
        if fail_at != 0 && capture == fail_at {
            return Err(InfraError::VirtualDisplay {
                reason: "simulated live topology capture failure".to_owned(),
            });
        }
        let old_physical = self.old_physical.load(Ordering::SeqCst)
            || (self.old_physical_after.load(Ordering::SeqCst) != 0
                && capture > self.old_physical_after.load(Ordering::SeqCst));
        let mut entries = Vec::new();
        for i in 0..self.physical_count {
            entries.push(DisplayTopologyEntry {
                device_name: format!("\\\\.\\DISPLAY{}", i + 1),
                device_string: "NVIDIA GeForce RTX 5080".to_owned(),
                device_id: "PCI\\VEN_10DE".to_owned(),
                active: true,
                primary: i == 0,
                position_x: (i as i32) * 1920,
                position_y: 0,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                bits_per_pel: 32,
                detected_virtual_driver: None,
            });
        }
        let mut devices = Vec::<(String, bool, bool)>::new();
        if let Some(controller) = &self.controller {
            if !self.old_offline.load(Ordering::SeqCst) {
                devices.push((r"\\.\DISPLAY10".to_owned(), !old_physical, true));
            }
            if !self.hide_bindings.load(Ordering::SeqCst) {
                let binding_active = !self.binding_inactive.load(Ordering::SeqCst);
                let binding_virtual = !self.binding_physical.load(Ordering::SeqCst);
                for binding in controller
                    .active_slots_and_heartbeat()
                    .expect("active slots")
                    .0
                {
                    devices.push((binding.device_name, binding_virtual, binding_active));
                }
            }
        }
        for offset in 0..self.extra_mtt.load(Ordering::SeqCst) {
            if offset == 0 && self.extra0_offline.load(Ordering::SeqCst) {
                continue;
            }
            devices.push((format!(r"\\.\DISPLAY{}", 11 + offset), true, true));
        }
        devices.sort();
        devices.dedup();
        for (device_name, virtual_display, active) in devices {
            entries.push(DisplayTopologyEntry {
                device_name,
                device_string: if virtual_display {
                    "SudoMaker Virtual Display Driver".to_owned()
                } else {
                    "NVIDIA GeForce RTX 5080".to_owned()
                },
                device_id: if virtual_display {
                    "ROOT\\MTTVDD\\0000".to_owned()
                } else {
                    "PCI\\VEN_10DE".to_owned()
                },
                detected_virtual_driver: virtual_display.then_some(
                    ghostdesk_infrastructure::VirtualDisplayDriverKind::IddSampleOrMttVdd,
                ),
                active,
                width: 1920,
                height: 1080,
                ..Default::default()
            });
        }
        if self.old_parsec.load(Ordering::SeqCst)
            && let Some(entry) = entries
                .iter_mut()
                .find(|entry| entry.device_name.eq_ignore_ascii_case(r"\\.\DISPLAY10"))
            && entry.detected_virtual_driver.is_some()
        {
            entry.device_string = "Parsec Virtual Display Adapter".to_owned();
            entry.device_id = "ROOT\\PARSEC\\0000".to_owned();
            entry.detected_virtual_driver =
                Some(ghostdesk_infrastructure::VirtualDisplayDriverKind::ParsecVdd);
        }
        if self.extra0_parsec.load(Ordering::SeqCst)
            && let Some(entry) = entries
                .iter_mut()
                .find(|entry| entry.device_name.eq_ignore_ascii_case(r"\\.\DISPLAY11"))
            && entry.detected_virtual_driver.is_some()
        {
            entry.device_string = "Parsec Virtual Display Adapter".to_owned();
            entry.device_id = "ROOT\\PARSEC\\0000".to_owned();
            entry.detected_virtual_driver =
                Some(ghostdesk_infrastructure::VirtualDisplayDriverKind::ParsecVdd);
        }
        Ok(DisplayTopologySnapshot { entries })
    }

    fn topology_reports_virtual_displays(&self) -> bool {
        true
    }

    fn create_virtual_display(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        Ok(VirtualDisplayHandle::with_slot_mode(
            u16::from(spec.slot) + 10,
            spec.slot,
            spec.mode,
            format!("slot={};device=\\\\.\\DISPLAY{}", spec.slot, spec.slot + 10),
        ))
    }

    fn create_virtual_display_in_slot(
        &self,
        slot: u8,
        spec: VirtualDisplaySpec,
        mode: VirtualDisplayMountMode,
        _claimed: &[String],
    ) -> Result<(VirtualDisplayHandle, Option<PluggedIddSlot>), InfraError> {
        let handle = self.create_virtual_display(spec)?;
        if let Some(controller) = &self.controller {
            let (protocol, index) = controller
                .plug_in_slot(slot, spec.width, spec.height, spec.refresh_hz, mode)
                .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
            let device = handle.device_name().unwrap().to_owned();
            let plugged = controller.finish_plug(slot, protocol, index, mode, Ok(device))?;
            return Ok((handle, Some(plugged)));
        }
        let plugged = PluggedIddSlot {
            slot,
            protocol: IddDriverProtocol::MttVdd,
            driver_index: u16::from(slot),
            device_name: format!("\\\\.\\DISPLAY{}", slot + 10),
            mode,
        };
        Ok((handle, Some(plugged)))
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        self.detach_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(device) = handle.device_name() {
            let old_physical = self.old_physical.load(Ordering::SeqCst)
                || (self.old_physical_after.load(Ordering::SeqCst) != 0
                    && self.captures.load(Ordering::SeqCst)
                        > self.old_physical_after.load(Ordering::SeqCst));
            let controller_binding = self.controller.as_ref().is_some_and(|controller| {
                controller
                    .active_slots_and_heartbeat()
                    .expect("active slots")
                    .0
                    .iter()
                    .any(|binding| binding.device_name.eq_ignore_ascii_case(device))
            });
            if (device.eq_ignore_ascii_case(r"\\.\DISPLAY10") && old_physical)
                || (controller_binding && self.binding_physical.load(Ordering::SeqCst))
            {
                return Err(InfraError::VirtualDisplay {
                    reason: format!("Refused to detach physical display {device}"),
                });
            }
        }
        if let Some(controller) = &self.controller {
            return ghostdesk_infrastructure::platform::virtual_display::execute_windows_virtual_display_destroy(
                handle, None, controller, |_| Ok(()),
            );
        }
        if let Some((slot, reason)) = *self.detach_failure.lock().unwrap()
            && handle.slot == slot
        {
            return Err(InfraError::VirtualDisplay {
                reason: reason.to_owned(),
            });
        }
        Ok(())
    }

    fn unplug_persisted_idd_slots(&self, slots: &[PluggedIddSlot]) -> Result<(), InfraError> {
        if let Some(controller) = &self.controller {
            return controller.unplug_persisted_slots(slots);
        }
        if let Ok(mut g) = self.unplugged_persisted.lock() {
            g.extend(slots.iter().map(|s| s.slot));
        }
        Ok(())
    }

    fn release_protected_idd_slot(&self, record: &PluggedIddSlot) -> Result<(), InfraError> {
        if let Some(controller) = &self.controller {
            return controller.release_protected_mtt(record);
        }
        Ok(())
    }
}

type ColdMttPort = (
    SystemVirtualDisplayPort,
    Arc<QuotaMockBackend>,
    Arc<MockIddTransport>,
);

fn cold_mtt_port(path: &std::path::Path) -> Result<ColdMttPort, Box<dyn Error>> {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let controller = Arc::new(IddDriverController::with_transport(transport.clone()));
    let backend = Arc::new(QuotaMockBackend {
        controller: Some(controller),
        physical_count: 1,
        ..Default::default()
    });
    let old = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY10".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    std::fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1, "active_idd_slots": [old]
        }))?,
    )?;
    let port =
        SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.to_owned());
    Ok((port, backend, transport))
}

#[test]
fn blocked_mtt_cleanup_relights_without_detaching_or_granting_privacy() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert_eq!(private.slot, 2);
    let before = std::fs::read(&path)?;
    backend.extra_mtt.store(2, Ordering::SeqCst);
    assert!(matches!(port.restore_all(), Err(AppError::Conflict(_))));
    let restores = backend.relit_with.lock().unwrap().clone();
    assert_eq!(restores.len(), 1);
    let mut kept = restores[0].clone();
    kept.sort();
    assert_eq!(kept, [r"\\.\DISPLAY10", r"\\.\DISPLAY11", r"\\.\DISPLAY12"]);
    assert_eq!(port.active_handles()?, [private]);
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(transport.events(), ["mtt:count=2:gpu=none"]);
    assert_eq!(std::fs::read(&path)?, before);
    assert!(port.acquire_privacy_takeover(1920, 1080, 60).is_err());
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    assert!(port.release_privacy_takeover().is_err());
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    backend.extra_mtt.store(0, Ordering::SeqCst);
    port.release_privacy_takeover()?;
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.relit_with.lock().unwrap().last().unwrap(),
        &[r"\\.\DISPLAY10"]
    );
    assert!(path.exists());
    port.acquire_privacy_takeover(1920, 1080, 60)?;
    port.restore_all()?;
    assert!(!path.exists());
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert_eq!(
        transport.events(),
        [2, 1, 2, 1, 0].map(|count| format!("mtt:count={count}:gpu=none"))
    );
    Ok(())
}

#[test]
fn privacy_keeps_live_idd_only_devices() -> TestResult {
    for borrowed in [false, true] {
        let dir = tempfile::tempdir()?;
        let (port, backend, _) = cold_mtt_port(&virtual_display_state_path(dir.path()))?;
        if borrowed {
            port.create_or_activate(VirtualDisplaySpec::default())?;
            port.create_or_activate(VirtualDisplaySpec::default())?;
        }
        let original = port.active_handles()?;
        let primary = port.acquire_privacy_takeover(1920, 1080, 60)?;
        assert_eq!(primary.slot, if borrowed { 1 } else { 2 });
        let mut kept = backend.blanked_with.lock().unwrap()[0].clone();
        kept.sort();
        let mut expected = vec![r"\\.\DISPLAY10"];
        if borrowed {
            expected.push(r"\\.\DISPLAY12");
        }
        assert_eq!(kept, expected);
        port.release_privacy_takeover()?;
        assert_eq!(port.active_handles()?, original);
        let mut restored = backend.relit_with.lock().unwrap()[0].clone();
        restored.sort();
        if borrowed {
            expected.insert(1, r"\\.\DISPLAY11");
        }
        assert_eq!(restored, expected);
    }
    Ok(())
}

#[test]
fn missing_old_mtt_can_drain_owned_screen_after_external_leaves() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let current = port.create_or_activate(VirtualDisplaySpec::default())?;
    let before = std::fs::read(&path)?;
    backend.old_offline.store(true, Ordering::SeqCst);
    backend.extra_mtt.store(2, Ordering::SeqCst);
    assert!(matches!(port.restore_all(), Err(AppError::Conflict(_))));
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&path)?, before);
    assert_eq!(port.active_handles()?, [current]);
    backend.extra_mtt.store(0, Ordering::SeqCst);
    port.restore_all()?;
    port.restore_all()?;
    assert!(port.active_handles()?.is_empty());
    assert!(
        backend
            .controller
            .as_ref()
            .unwrap()
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .is_empty()
    );
    assert!(!path.exists());
    assert_eq!(
        transport.events(),
        ["mtt:count=2:gpu=none", "mtt:count=0:gpu=none"]
    );
    Ok(())
}

#[test]
fn cold_mtt_count_reaches_controller_through_port() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let controller = backend.controller.as_ref().unwrap();
    let new = port.create_or_activate(VirtualDisplaySpec::default())?;
    assert_eq!(new.slot, 1);
    assert_eq!(
        controller
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .len(),
        1
    );
    let original = std::fs::read(&path)?;
    backend.extra_mtt.store(2, Ordering::SeqCst);
    assert!(matches!(
        port.restore_physical_topology(&new),
        Err(AppError::Conflict(_))
    ));
    assert!(backend.relit_with.lock().unwrap().is_empty());
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(transport.events(), ["mtt:count=2:gpu=none"]);
    assert_eq!(port.active_handles()?, std::slice::from_ref(&new));
    assert_eq!(std::fs::read(&path)?, original);
    backend.extra_mtt.store(0, Ordering::SeqCst);
    port.restore_physical_topology(&new)?;
    assert!(
        controller
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .is_empty()
    );
    assert!(path.exists());
    let before = std::fs::read(&path)?;
    backend.extra_mtt.store(1, Ordering::SeqCst);
    assert!(port.restore_all().is_err());
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&path)?, before);
    backend.extra_mtt.store(0, Ordering::SeqCst);
    port.restore_all()?;
    assert!(!path.exists());
    assert_eq!(
        transport.events(),
        [2, 1, 0].map(|count| format!("mtt:count={count}:gpu=none"))
    );
    Ok(())
}

#[test]
fn recovered_idd_handle_detach_lowers_mtt_count() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let record = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY10".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    let handle = VirtualDisplayHandle::new(11, r"slot=0;device=\\.\DISPLAY10");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "active_handles": [handle],
            "active_idd_slots": [record],
        }))?,
    )?;
    port.detach_slot(0)?;
    assert!(port.active_handles()?.is_empty());
    assert_eq!(transport.events(), ["mtt:count=0:gpu=none"]);
    backend.old_offline.store(true, Ordering::SeqCst);
    let next = port.create_or_activate(VirtualDisplaySpec::default())?;
    assert_eq!(next.slot, 0);
    assert_eq!(
        transport.events(),
        ["mtt:count=0:gpu=none", "mtt:count=1:gpu=none"]
    );
    Ok(())
}

#[test]
fn recovered_privacy_handle_release_lowers_mtt_count() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, _, transport) = cold_mtt_port(&path)?;
    let old = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY10".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    let private = PluggedIddSlot {
        slot: 2,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 2,
        device_name: r"\\.\DISPLAY12".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    let mut handle = VirtualDisplayHandle::new(12, r"slot=2;device=\\.\DISPLAY12");
    handle.slot = 2;
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "active_handles": [handle],
            "active_idd_slots": [old, private],
            "slot_owners": { "2": "PrivacyTakeover" },
        }))?,
    )?;
    port.release_privacy_takeover()?;
    assert!(port.active_handles()?.is_empty());
    assert_eq!(transport.events(), ["mtt:count=1:gpu=none"]);
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(disk["active_idd_slots"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn restore_all_adopts_disk_record_index_over_stale_cache() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, _, transport) = cold_mtt_port(&path)?;
    let handle = VirtualDisplayHandle::new(13, r"slot=0;device=\\.\DISPLAY9");
    let stale = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::ParsecVdd,
        driver_index: 7,
        device_name: r"\\.\DISPLAY9".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    let seeded = serde_json::json!({
        "schema_version": 1,
        "active_handles": [handle.clone()],
        "active_idd_slots": [stale],
    });
    std::fs::write(&path, serde_json::to_vec(&seeded)?)?;
    assert!(port.restore_physical_topology(&handle).is_err());
    let mut rebuilt = seeded;
    rebuilt["active_idd_slots"][0]["driver_index"] = serde_json::json!(9);
    std::fs::write(&path, serde_json::to_vec(&rebuilt)?)?;
    port.restore_all()?;
    assert_eq!(transport.events(), ["parsec:remove:9"]);
    assert!(!path.exists());
    Ok(())
}

#[test]
fn privacy_rejects_physical_reuse_before_mount() -> TestResult {
    for borrowed in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = virtual_display_state_path(dir.path());
        let (port, backend, transport) = cold_mtt_port(&path)?;
        if borrowed {
            port.create_or_activate(VirtualDisplaySpec::default())?;
            port.create_or_activate(VirtualDisplaySpec::default())?;
        }
        let handles = port.active_handles()?;
        let events = transport.events();
        let before = std::fs::read(&path)?;
        backend.old_physical.store(true, Ordering::SeqCst);
        let error = port.acquire_privacy_takeover(1920, 1080, 60).unwrap_err();
        assert!(
            matches!(&error, AppError::Conflict(reason) if reason.contains("physical display")),
            "{error:?}"
        );
        assert_eq!(port.privacy_takeover_ref_count()?, 0);
        assert_eq!(port.active_handles()?, handles);
        assert!(backend.blanked_with.lock().unwrap().is_empty());
        assert_eq!(transport.events(), events);
        assert_eq!(std::fs::read(&path)?, before);

        backend.old_physical.store(false, Ordering::SeqCst);
        let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
        assert_eq!(private.slot, if borrowed { 1 } else { 2 });
        assert_eq!(port.privacy_takeover_ref_count()?, 1);
        let kept = backend.blanked_with.lock().unwrap();
        assert_eq!(kept.len(), 1);
        let mut names = kept[0].clone();
        names.sort();
        let expected: Vec<String> = if borrowed {
            vec![r"\\.\DISPLAY10".to_owned(), r"\\.\DISPLAY12".to_owned()]
        } else {
            vec![r"\\.\DISPLAY10".to_owned()]
        };
        assert_eq!(names, expected);
    }
    Ok(())
}

#[test]
fn dedicated_privacy_keeps_pending_screen_when_target_is_physical() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let old = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY10".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    backend.binding_physical.store(true, Ordering::SeqCst);
    let error = port.acquire_privacy_takeover(1920, 1080, 60).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, AppError::InvalidState(_)), "{message}");
    assert!(
        message.contains("privacy virtual display")
            && message.contains("pending virtual display was kept"),
        "{message}"
    );
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert_eq!(port.active_handles()?.len(), 1);
    assert_eq!(
        port.slot_owner(2)?,
        Some(ghostdesk_infrastructure::VirtualDisplayOwnerKind::PrivacyTakeover)
    );
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert!(backend.relit_with.lock().unwrap().is_empty());
    assert!(backend.blanked_with.lock().unwrap().is_empty());
    assert_eq!(transport.events(), ["mtt:count=2:gpu=none"]);
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(disk["active_idd_slots"].as_array().unwrap().len(), 2);
    let pending = port
        .active_handles()?
        .into_iter()
        .next()
        .ok_or("pending display should be kept")?;
    let rejected = backend.destroy_virtual_display(&pending).unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("Refused to detach physical display"),
        "{rejected}"
    );

    backend.binding_physical.store(false, Ordering::SeqCst);
    port.release_privacy_takeover()?;
    assert!(port.active_handles()?.is_empty());
    assert_eq!(port.slot_owner(2)?, None);
    assert_eq!(
        transport.events(),
        ["mtt:count=2:gpu=none", "mtt:count=1:gpu=none"]
    );
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(disk["active_idd_slots"], serde_json::json!([old]));
    assert_eq!(disk["active_handles"], serde_json::json!([]));
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert_eq!(private.slot, 2);
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    assert_eq!(transport.events().last().unwrap(), "mtt:count=2:gpu=none");
    Ok(())
}

#[test]
fn dedicated_privacy_keeps_pending_screen_when_snapshot_fails() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    backend.capture_fail_at.store(3, Ordering::SeqCst);
    let error = port.acquire_privacy_takeover(1920, 1080, 60).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, AppError::InvalidState(_)), "{message}");
    assert!(
        message.contains("simulated live topology capture failure")
            && message.contains("pending virtual display was kept"),
        "{message}"
    );
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert_eq!(port.active_handles()?.len(), 1);
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert!(backend.relit_with.lock().unwrap().is_empty());
    assert!(backend.blanked_with.lock().unwrap().is_empty());
    assert_eq!(transport.events(), ["mtt:count=2:gpu=none"]);
    assert!(port.acquire_privacy_takeover(1920, 1080, 60).is_err());

    backend.capture_fail_at.store(0, Ordering::SeqCst);
    port.release_privacy_takeover()?;
    assert!(port.active_handles()?.is_empty());
    assert_eq!(
        transport.events(),
        ["mtt:count=2:gpu=none", "mtt:count=1:gpu=none"]
    );
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert_eq!(private.slot, 2);
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    Ok(())
}

#[test]
fn post_mount_physical_reuse_rolls_back_without_baseline_replay() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let old = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::ParsecVdd,
        driver_index: 5,
        device_name: r"\\.\DISPLAY10".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "active_idd_slots": [old.clone()],
        }))?,
    )?;
    backend.old_physical_after.store(2, Ordering::SeqCst);
    backend.old_parsec.store(true, Ordering::SeqCst);
    let error = port.acquire_privacy_takeover(1920, 1080, 60).unwrap_err();
    assert!(
        matches!(&error, AppError::Conflict(reason) if reason.contains("physical display")),
        "{error:?}"
    );
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert!(port.active_handles()?.is_empty());
    assert_eq!(port.slot_owner(2)?, None);
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 1);
    assert!(backend.relit_with.lock().unwrap().is_empty());
    assert!(backend.blanked_with.lock().unwrap().is_empty());
    assert_eq!(
        transport.events(),
        ["mtt:count=1:gpu=none", "mtt:count=0:gpu=none"]
    );
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(disk["active_idd_slots"], serde_json::json!([old]));
    assert_eq!(disk["active_handles"], serde_json::json!([]));

    backend.old_physical_after.store(0, Ordering::SeqCst);
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert_eq!(private.slot, 2);
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    assert_eq!(transport.events().last().unwrap(), "mtt:count=1:gpu=none");
    Ok(())
}

#[test]
fn privacy_target_must_be_listed_and_online() -> TestResult {
    for hidden in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = virtual_display_state_path(dir.path());
        let (port, backend, transport) = cold_mtt_port(&path)?;
        if hidden {
            backend.hide_bindings.store(true, Ordering::SeqCst);
        } else {
            backend.binding_inactive.store(true, Ordering::SeqCst);
        }
        let error = port.acquire_privacy_takeover(1920, 1080, 60).unwrap_err();
        let message = error.to_string();
        assert!(matches!(error, AppError::InvalidState(_)), "{message}");
        assert!(
            message.contains("privacy virtual display")
                && message.contains("pending virtual display was kept"),
            "{message}"
        );
        assert_eq!(port.privacy_takeover_ref_count()?, 0);
        assert_eq!(port.active_handles()?.len(), 1);
        assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(backend.blanked_with.lock().unwrap().is_empty());
        assert_eq!(transport.events(), ["mtt:count=2:gpu=none"]);

        backend.hide_bindings.store(false, Ordering::SeqCst);
        backend.binding_inactive.store(false, Ordering::SeqCst);
        port.release_privacy_takeover()?;
        assert!(port.active_handles()?.is_empty());
        let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
        assert_eq!(private.slot, 2);
        assert_eq!(port.privacy_takeover_ref_count()?, 1);
    }
    Ok(())
}

#[test]
fn recovered_privacy_parsec_requires_full_restore() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, _) = cold_mtt_port(&path)?;
    let mut private = VirtualDisplayHandle::new(12, r"slot=2;device=\\.\DISPLAY12");
    private.slot = 2;
    let seeded = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "active_handles": [private.clone()],
        "active_idd_slots": [PluggedIddSlot {
            slot: 2,
            protocol: IddDriverProtocol::ParsecVdd,
            driver_index: 7,
            device_name: r"\\.\DISPLAY12".to_owned(),
            mode: VirtualDisplayMountMode::Extended,
        }],
        "slot_owners": { "2": "PrivacyTakeover" },
    }))?;
    std::fs::write(&path, &seeded)?;
    let error = port.restore_physical_topology(&private).unwrap_err();
    assert!(
        matches!(&error, AppError::InvalidState(reason) if reason.contains("Restore physical displays")),
        "{error:?}"
    );
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.active_handles()?, [private.clone()]);
    assert_eq!(std::fs::read(&path)?, seeded);

    let error = port.release_privacy_takeover().unwrap_err();
    assert!(
        matches!(&error, AppError::InvalidState(reason) if reason.contains("Restore physical displays")),
        "{error:?}"
    );
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.active_handles()?, [private]);
    assert_eq!(std::fs::read(&path)?, seeded);
    Ok(())
}

struct BorrowFixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    port: SystemVirtualDisplayPort,
    backend: Arc<QuotaMockBackend>,
    transport: Arc<MockIddTransport>,
}

fn read_state_json(path: &std::path::Path) -> Result<serde_json::Value, Box<dyn Error>> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

fn seeded_borrow_fixture(parsec_index: Option<u16>) -> Result<BorrowFixture, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    backend.old_offline.store(true, Ordering::SeqCst);
    backend.extra_mtt.store(3, Ordering::SeqCst);
    if parsec_index.is_some() {
        backend.extra0_parsec.store(true, Ordering::SeqCst);
    }
    let devices = [r"\\.\DISPLAY11", r"\\.\DISPLAY12", r"\\.\DISPLAY13"];
    let mut handles = Vec::new();
    let mut records = Vec::new();
    for (slot, device) in devices.iter().enumerate() {
        let slot = u8::try_from(slot)?;
        let mut handle =
            VirtualDisplayHandle::new(20 + u16::from(slot), format!("slot={slot};device={device}"));
        handle.slot = slot;
        handles.push(handle);
        records.push(PluggedIddSlot {
            slot,
            protocol: if slot == 0 && parsec_index.is_some() {
                IddDriverProtocol::ParsecVdd
            } else {
                IddDriverProtocol::MttVdd
            },
            driver_index: if slot == 0 {
                parsec_index.unwrap_or(0)
            } else {
                u16::from(slot)
            },
            device_name: (*device).to_owned(),
            mode: VirtualDisplayMountMode::Extended,
        });
    }
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "active_handles": handles,
            "active_idd_slots": records,
        }))?,
    )?;
    Ok(BorrowFixture {
        _dir: dir,
        path,
        port,
        backend,
        transport,
    })
}

#[test]
fn privacy_release_restores_after_recovery_merge_without_dropping_borrow() -> TestResult {
    let devices = [r"\\.\DISPLAY11", r"\\.\DISPLAY12", r"\\.\DISPLAY13"];
    let mut expected_all: Vec<String> = devices.iter().map(|device| (*device).to_owned()).collect();
    expected_all.sort();

    {
        let f = seeded_borrow_fixture(None)?;
        let borrowed = f.port.acquire_privacy_takeover(1920, 1080, 60)?;
        assert_eq!(borrowed.slot, 0);
        assert_eq!(f.port.privacy_takeover_ref_count()?, 1);
        assert_eq!(
            f.backend.blanked_with.lock().unwrap()[0],
            [devices[1].to_owned(), devices[2].to_owned()]
        );
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
        f.port.release_privacy_takeover()?;
        assert_eq!(f.port.privacy_takeover_ref_count()?, 0);
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_all);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
        let disk = read_state_json(&f.path)?;
        assert_eq!(disk["active_idd_slots"].as_array().unwrap().len(), 3);
        assert_eq!(disk["active_handles"].as_array().unwrap().len(), 3);
        assert_eq!(
            disk["active_idd_slots"][0]["device_name"],
            serde_json::json!(devices[0])
        );
    }

    {
        let f = seeded_borrow_fixture(None)?;
        f.port.acquire_privacy_takeover(1920, 1080, 60)?;
        std::fs::remove_file(&f.path)?;
        f.port.release_privacy_takeover()?;
        assert_eq!(f.port.privacy_takeover_ref_count()?, 0);
        assert!(f.port.active_handles()?.is_empty());
        assert!(!f.path.exists());
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_all);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
    }

    {
        let f = seeded_borrow_fixture(None)?;
        f.port.acquire_privacy_takeover(1920, 1080, 60)?;
        std::fs::remove_file(&f.path)?;
        f.backend.capture_fail_at.store(2, Ordering::SeqCst);
        let error = f.port.release_privacy_takeover().unwrap_err();
        assert!(
            error.to_string().contains("live display topology"),
            "{error}"
        );
        assert_eq!(f.port.privacy_takeover_ref_count()?, 1);
        assert!(f.backend.relit_with.lock().unwrap().is_empty());
        assert!(!f.path.exists());
        f.backend.capture_fail_at.store(0, Ordering::SeqCst);
        f.port.release_privacy_takeover()?;
        assert_eq!(f.port.privacy_takeover_ref_count()?, 0);
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_all);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
        assert!(!f.path.exists());
    }

    {
        let f = seeded_borrow_fixture(None)?;
        f.port.acquire_privacy_takeover(1920, 1080, 60)?;
        let mut disk = read_state_json(&f.path)?;
        disk["active_idd_slots"]
            .as_array_mut()
            .unwrap()
            .retain(|record| record["slot"].as_u64() != Some(0));
        disk["active_handles"]
            .as_array_mut()
            .unwrap()
            .retain(|handle| handle["slot"].as_u64() != Some(0));
        std::fs::write(&f.path, serde_json::to_vec(&disk)?)?;
        assert!(matches!(
            f.port.release_privacy_takeover(),
            Err(AppError::Conflict(_))
        ));
        assert_eq!(f.port.privacy_takeover_ref_count()?, 1);
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_all);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        let disk = read_state_json(&f.path)?;
        assert!(
            disk["active_idd_slots"]
                .as_array()
                .unwrap()
                .iter()
                .all(|record| record["slot"].as_u64() != Some(0))
        );

        f.backend.extra0_offline.store(true, Ordering::SeqCst);
        f.port.release_privacy_takeover()?;
        assert_eq!(f.port.privacy_takeover_ref_count()?, 0);
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_all);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
        let disk = read_state_json(&f.path)?;
        let records = disk["active_idd_slots"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        assert!(
            records
                .iter()
                .all(|record| record["slot"].as_u64() != Some(0))
        );
    }

    {
        let f = seeded_borrow_fixture(None)?;
        f.port.acquire_privacy_takeover(1920, 1080, 60)?;
        let mut disk = read_state_json(&f.path)?;
        disk["active_idd_slots"][0]["device_name"] = serde_json::json!(r"\\.\DISPLAY14");
        disk["active_handles"][0]["token"] = serde_json::json!(r"slot=0;device=\\.\DISPLAY14");
        std::fs::write(&f.path, serde_json::to_vec(&disk)?)?;
        assert!(f.port.release_privacy_takeover().is_err());
        assert_eq!(f.port.privacy_takeover_ref_count()?, 1);
        let mut expected_reused = expected_all.clone();
        expected_reused.push(r"\\.\DISPLAY14".to_owned());
        expected_reused.sort();
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_reused);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);

        let mut disk = read_state_json(&f.path)?;
        disk["active_idd_slots"][0]["device_name"] = serde_json::json!(devices[0]);
        disk["active_idd_slots"][0]["driver_index"] = serde_json::json!(0);
        disk["active_handles"][0]["token"] =
            serde_json::json!(format!("slot=0;device={}", devices[0]));
        std::fs::write(&f.path, serde_json::to_vec(&disk)?)?;
        f.port.release_privacy_takeover()?;
        assert_eq!(f.port.privacy_takeover_ref_count()?, 0);
        let relit = f
            .backend
            .relit_with
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default();
        let mut relit = relit;
        relit.sort();
        assert_eq!(relit, expected_all);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
        let disk = read_state_json(&f.path)?;
        assert_eq!(
            disk["active_idd_slots"][0]["device_name"],
            serde_json::json!(devices[0])
        );

        let again = f.port.acquire_privacy_takeover(1920, 1080, 60)?;
        assert_eq!(again.slot, 0);
        assert_eq!(f.port.privacy_takeover_ref_count()?, 1);
        let blanked = f.backend.blanked_with.lock().unwrap();
        assert_eq!(blanked.len(), 2);
        assert_eq!(blanked[1], [devices[1].to_owned(), devices[2].to_owned()]);
        assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
        assert!(f.transport.events().is_empty());
    }
    Ok(())
}

#[test]
fn privacy_release_adopts_reindexed_parsec_record_and_full_restore_uses_it() -> TestResult {
    let f = seeded_borrow_fixture(Some(7))?;
    let borrowed = f.port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert_eq!(borrowed.slot, 0);
    let mut disk = read_state_json(&f.path)?;
    disk["active_idd_slots"][0]["driver_index"] = serde_json::json!(9);
    std::fs::write(&f.path, serde_json::to_vec(&disk)?)?;
    f.port.release_privacy_takeover()?;
    assert_eq!(f.port.privacy_takeover_ref_count()?, 0);
    let relit = f
        .backend
        .relit_with
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap_or_default();
    let mut relit = relit;
    relit.sort();
    assert_eq!(
        relit,
        [
            r"\\.\DISPLAY11".to_owned(),
            r"\\.\DISPLAY12".to_owned(),
            r"\\.\DISPLAY13".to_owned()
        ]
    );
    assert_eq!(f.backend.detach_calls.load(Ordering::SeqCst), 0);
    assert!(f.transport.events().is_empty());
    let disk = read_state_json(&f.path)?;
    assert_eq!(disk["active_idd_slots"][0]["driver_index"], 9);
    assert_eq!(
        disk["active_idd_slots"][0]["protocol"],
        serde_json::json!("ParsecVdd")
    );

    f.port.restore_all()?;
    let events = f.transport.events();
    assert!(events.contains(&"parsec:remove:9".to_owned()), "{events:?}");
    assert!(
        !events.iter().any(|event| event == "parsec:remove:7"),
        "stale index must not be used by full restore: {events:?}"
    );
    assert!(!f.path.exists());
    Ok(())
}

#[test]
fn privacy_detach_conflict_has_no_side_effects() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let manual = port.create_or_activate(VirtualDisplaySpec::default())?;
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert_eq!(private.slot, 2);
    let before = std::fs::read(&path)?;
    let events = transport.events();
    backend.extra_mtt.store(3, Ordering::SeqCst);
    let error = port.restore_physical_topology(&manual).unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    assert!(backend.relit_with.lock().unwrap().is_empty());
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(transport.events(), events);
    assert_eq!(port.active_handles()?, [manual.clone(), private.clone()]);
    assert_eq!(std::fs::read(&path)?, before);

    backend.extra_mtt.store(0, Ordering::SeqCst);
    port.restore_physical_topology(&manual)?;
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    assert_eq!(port.active_handles()?, [private]);
    assert_eq!(transport.events().last().unwrap(), "mtt:count=2:gpu=none");
    Ok(())
}

#[test]
fn slot_device_mismatch_blocks_detach_and_privacy_release() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, _) = cold_mtt_port(&path)?;
    let handle = VirtualDisplayHandle::new(11, r"slot=0;device=\\.\DISPLAY9");
    let seeded = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "active_handles": [handle.clone()],
        "active_idd_slots": [PluggedIddSlot {
            slot: 0,
            protocol: IddDriverProtocol::MttVdd,
            driver_index: 0,
            device_name: r"\\.\DISPLAY10".to_owned(),
            mode: VirtualDisplayMountMode::Extended,
        }],
    }))?;
    std::fs::write(&path, &seeded)?;
    let error = port.restore_physical_topology(&handle).unwrap_err();
    assert!(
        matches!(&error, AppError::InvalidState(reason) if reason.contains("conflicts")),
        "{error:?}"
    );
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.active_handles()?, [handle]);
    assert_eq!(std::fs::read(&path)?, seeded);

    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, _) = cold_mtt_port(&path)?;
    let mut private = VirtualDisplayHandle::new(12, r"slot=2;device=\\.\DISPLAY9");
    private.slot = 2;
    let seeded = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "active_handles": [private.clone()],
        "active_idd_slots": [PluggedIddSlot {
            slot: 2,
            protocol: IddDriverProtocol::MttVdd,
            driver_index: 2,
            device_name: r"\\.\DISPLAY10".to_owned(),
            mode: VirtualDisplayMountMode::Extended,
        }],
        "slot_owners": { "2": "PrivacyTakeover" },
    }))?;
    std::fs::write(&path, &seeded)?;
    let error = port.release_privacy_takeover().unwrap_err();
    assert!(
        matches!(&error, AppError::InvalidState(reason) if reason.contains("conflicts")),
        "{error:?}"
    );
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.active_handles()?, [private]);
    assert_eq!(std::fs::read(&path)?, seeded);
    Ok(())
}

#[test]
fn recovered_parsec_requires_full_restore_but_in_process_detach_works() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let (port, backend, transport) = cold_mtt_port(&path)?;
    let handle = VirtualDisplayHandle::new(13, r"slot=0;device=\\.\DISPLAY9");
    let seeded = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "active_handles": [handle.clone()],
        "active_idd_slots": [PluggedIddSlot {
            slot: 0,
            protocol: IddDriverProtocol::ParsecVdd,
            driver_index: 7,
            device_name: r"\\.\DISPLAY9".to_owned(),
            mode: VirtualDisplayMountMode::Extended,
        }],
    }))?;
    std::fs::write(&path, &seeded)?;
    let error = port.restore_physical_topology(&handle).unwrap_err();
    assert!(
        matches!(&error, AppError::InvalidState(reason) if reason.contains("Restore physical displays")),
        "{error:?}"
    );
    assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
    assert!(transport.events().is_empty());
    assert_eq!(std::fs::read(&path)?, seeded);
    assert_eq!(port.active_handles()?, [handle]);

    port.restore_all()?;
    assert!(port.active_handles()?.is_empty());
    assert!(!path.exists());
    assert_eq!(transport.events(), ["parsec:remove:7"]);

    let transport = Arc::new(MockIddTransport::default());
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    let controller = Arc::new(IddDriverController::with_transport(transport.clone()));
    let backend = Arc::new(QuotaMockBackend {
        controller: Some(controller.clone()),
        physical_count: 1,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend);
    let mounted = port.create_or_activate(VirtualDisplaySpec::default())?;
    assert!(
        controller
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .iter()
            .all(|binding| binding.protocol == IddDriverProtocol::ParsecVdd)
    );
    port.restore_physical_topology(&mounted)?;
    assert!(
        controller
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .is_empty()
    );
    assert!(transport.events().contains(&"parsec:remove:2".to_owned()));
    Ok(())
}

#[test]
fn restore_all_ignores_stale_recovered_records_after_external_rewrite() -> TestResult {
    for remove_file in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = virtual_display_state_path(dir.path());
        let (port, backend, transport) = cold_mtt_port(&path)?;
        let local = port.create_or_activate(VirtualDisplaySpec::default())?;
        assert_eq!(local.slot, 1);
        let controller = backend.controller.as_ref().unwrap();
        assert_eq!(
            controller
                .active_slots_and_heartbeat()
                .expect("active slots")
                .0
                .len(),
            1
        );
        if remove_file {
            std::fs::remove_file(&path)?;
        } else {
            let mut disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            let slots = disk["active_idd_slots"].as_array_mut().unwrap();
            slots.retain(|record| record["slot"].as_u64() != Some(0));
            std::fs::write(&path, serde_json::to_vec(&disk)?)?;
        }
        let before = std::fs::read(&path).ok();
        let events = transport.events();
        let error = port.restore_all().unwrap_err();
        assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
        assert_eq!(transport.events(), events);
        assert_eq!(backend.detach_calls.load(Ordering::SeqCst), 0);
        assert_eq!(port.active_handles()?, std::slice::from_ref(&local));
        assert_eq!(
            controller
                .active_slots_and_heartbeat()
                .expect("active slots")
                .0
                .len(),
            1
        );
        assert_eq!(std::fs::read(&path).ok(), before);

        backend.old_offline.store(true, Ordering::SeqCst);
        port.restore_all()?;
        assert!(port.active_handles()?.is_empty());
        assert!(!path.exists());
        assert_eq!(
            transport.events(),
            [events.as_slice(), &["mtt:count=0:gpu=none".to_owned()]].concat()
        );
    }
    Ok(())
}

#[test]
fn bulk_cleanup_must_not_bypass_failed_detach() -> TestResult {
    for (cold_start, reason) in [
        (false, "Refused to detach the only active display"),
        (true, "QueryDisplayConfig failed"),
    ] {
        let dir = tempfile::tempdir()?;
        let path = virtual_display_state_path(dir.path());
        let backend = Arc::new(QuotaMockBackend::default());
        let mut port =
            SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
        let failed = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
        port.create_or_activate(VirtualDisplaySpec::extend(1, 1920, 1080, 60))?;
        if cold_start {
            port = SystemVirtualDisplayPort::with_backend_and_state_file(
                backend.clone(),
                path.clone(),
            );
        }
        *backend.detach_failure.lock().unwrap() = Some((0, reason));
        let err = port
            .restore_all()
            .expect_err("must report single-display failure");
        assert!(err.to_string().contains(reason));
        assert!(backend.unplugged_persisted.lock().unwrap().is_empty());
        assert_eq!(port.active_handles()?, vec![failed.clone()]);
        assert!(port.slot_owner(0)?.is_some());
        assert!(port.saved_baseline_snapshot()?.is_some());
        let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        let pending: Vec<PluggedIddSlot> =
            serde_json::from_value(disk["active_idd_slots"].clone())?;
        assert_eq!(pending.len(), if cold_start { 2 } else { 1 });
        assert_eq!(pending[0].slot, 0);
        assert_eq!(Some(pending[0].device_name.as_str()), failed.device_name());
        *backend.detach_failure.lock().unwrap() = None;
        port.restore_all()?;
        port.restore_all()?;
        assert!(port.active_handles()?.is_empty());
        assert!(!path.exists());
        let expected = if cold_start { vec![0, 1] } else { vec![] };
        assert_eq!(*backend.unplugged_persisted.lock().unwrap(), expected);
    }
    Ok(())
}

#[test]
fn cold_retry_rechecks_pending_slots_without_live_handles() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(QuotaMockBackend::default());
    let restart =
        || SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    let worker = restart();
    for slot in 0..2 {
        worker.create_or_activate(VirtualDisplaySpec::extend(slot, 1920, 1080, 60))?;
    }
    drop(worker);

    for slot in [0, 1, 0] {
        *backend.detach_failure.lock().unwrap() = Some((
            slot,
            "simulated detach rejection after display path came back online",
        ));
        let result = restart().restore_all();
        assert!(backend.unplugged_persisted.lock().unwrap().is_empty());
        assert!(result.is_err());
        assert!(path.exists());
    }
    *backend.detach_failure.lock().unwrap() = None;
    restart().restore_all()?;
    assert_eq!(*backend.unplugged_persisted.lock().unwrap(), vec![0, 1]);
    assert!(!path.exists());
    Ok(())
}

#[test]
fn cold_retry_preserves_conflicting_slot_identity() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(QuotaMockBackend::default());
    let restart =
        || SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    restart().create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    let original = std::fs::read(&path)?;
    let mut disk: serde_json::Value = serde_json::from_slice(&original)?;
    disk["active_idd_slots"][0]["device_name"] = serde_json::json!(r"\\.\DISPLAY99");
    let conflicting = serde_json::to_vec(&disk)?;
    std::fs::write(&path, &conflicting)?;
    assert!(matches!(
        restart().restore_all(),
        Err(AppError::InvalidState(_))
    ));
    assert!(backend.unplugged_persisted.lock().unwrap().is_empty());
    assert_eq!(std::fs::read(&path)?, conflicting);
    std::fs::write(&path, original)?;
    restart().restore_all()?;
    assert_eq!(*backend.unplugged_persisted.lock().unwrap(), vec![0]);
    Ok(())
}

#[test]
fn quota_3_virtual_5_total_headless_auto_primary_and_cold_start_self_heal() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_file = virtual_display_state_path(dir.path());

    let port = SystemVirtualDisplayPort::with_backend_and_state_file(
        Arc::new(QuotaMockBackend {
            physical_count: 1,
            ..Default::default()
        }),
        state_file.clone(),
    );
    let _s0 = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    let _s1 = port.create_or_activate(VirtualDisplaySpec::extend(1, 2560, 1440, 120))?;
    let _s2 = port.create_or_activate(VirtualDisplaySpec::extend(2, 3840, 2160, 144))?;
    assert!(
        port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))
            .is_err()
    );
    port.detach_slot(1)?;
    assert_eq!(port.active_handles()?.len(), 2);

    let heal_backend = Arc::new(QuotaMockBackend {
        physical_count: 1,
        ..Default::default()
    });
    let heal_port =
        SystemVirtualDisplayPort::with_backend_and_state_file(heal_backend.clone(), state_file);
    heal_port.startup_self_heal()?;
    assert_eq!(
        *heal_backend.unplugged_persisted.lock().unwrap(),
        vec![0, 2]
    );

    let four_phys = SystemVirtualDisplayPort::with_backend(Arc::new(QuotaMockBackend {
        physical_count: 4,
        ..Default::default()
    }));
    let _ok_fifth = four_phys.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    assert!(
        four_phys
            .create_or_activate(VirtualDisplaySpec::extend(1, 1920, 1080, 60))
            .is_err()
    );

    let headless = SystemVirtualDisplayPort::with_backend(Arc::new(QuotaMockBackend {
        physical_count: 0,
        ..Default::default()
    }));
    let created = headless.ensure_headless_primary_display(1920, 1080, 60)?;
    assert!(created.is_some());
    assert!(
        headless
            .ensure_headless_primary_display(1920, 1080, 60)?
            .is_none()
    );
    Ok(())
}

#[test]
fn physical_mode_rejects_mismatch_and_persists_per_resolution_dpi_memory() -> TestResult {
    let laptop_single = vec![
        DisplayModeCandidate {
            width: 2560,
            height: 1600,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1600,
            refresh_hz: 120,
            bits_per_pel: 32,
        },
    ];
    assert_eq!(
        select_closest_physical_mode(&laptop_single, 1920, 1080, 0),
        None
    );
    assert_eq!(
        select_closest_physical_mode(&laptop_single, 3840, 2160, 60),
        None
    );

    let fallback_err = InfraError::Unsupported {
        feature: ghostdesk_infrastructure::PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE,
        reason: "need virtual display".to_owned(),
    };
    assert!(requires_virtual_display_fallback(&fallback_err));

    assert_eq!(recommended_dpi_for_resolution(3840, 2160), 150);
    assert_eq!(recommended_dpi_for_resolution(2560, 1440), 100);

    let dir = tempfile::tempdir()?;
    let dpi_path = dir.path().join("display_dpi_memory.json");
    let mut mem = ResolutionDpiMemory::new();
    assert_eq!(mem.resolve_scale_for(3840, 2160), 150);
    assert_eq!(mem.resolve_scale_for(2560, 1440), 100);

    mem.remember(3840, 2160, 175)?;
    mem.save_to_path(&dpi_path)?;
    let reloaded = ResolutionDpiMemory::load_from_path(&dpi_path)?;
    assert_eq!(reloaded.resolve_scale_for(3840, 2160), 175);
    assert_eq!(reloaded.resolve_scale_for(2560, 1440), 100);
    Ok(())
}

#[test]
fn idd_controller_binds_slot_device_name_and_exposes_sudo_vda_guid() -> TestResult {
    assert_eq!(
        SUDO_VDA_INTERFACE_GUID_U128,
        0xe5bcc234_1e0c_418a_a0d4_ef8b7501414d
    );

    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport);

    let (proto, _) = ctrl
        .plug_in_slot(1, 2560, 1440, 120, VirtualDisplayMountMode::Extended)
        .map_err(|d| d.message)?;
    assert_eq!(proto, IddDriverProtocol::MttVdd);
    assert!(
        ctrl.bind_slot_device_name(1, "\\\\.\\DISPLAY5")
            .expect("bind")
    );
    assert!(
        !ctrl
            .bind_slot_device_name(2, "\\\\.\\DISPLAY6")
            .expect("bind")
    );

    let (slots, _) = ctrl.active_slots_and_heartbeat().expect("active slots");
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].slot, 1);
    assert_eq!(slots[0].device_name, "\\\\.\\DISPLAY5");
    Ok(())
}

#[test]
fn driver_health_summary_and_setup_path_helpers_cover_all_states() -> TestResult {
    assert_eq!(
        MTT_VDD_OFFICIAL_URL,
        "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest"
    );

    let empty_report = summarize_driver_health(DriverHealthProbeInputs::default());
    assert_eq!(
        empty_report.virtual_display,
        VirtualDisplayDriverHealth::NotInstalled
    );
    assert_eq!(
        empty_report.virtual_audio,
        VirtualAudioDriverHealth::NotConfigured {
            download_url: VB_CABLE_OFFICIAL_URL.to_owned(),
        }
    );
    assert!(!empty_report.bundled_vdd_available);
    assert!(!empty_report.managed_vdd_installed);

    let restricted_report = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            mtt_vdd_pipe_online: true,
            ..Default::default()
        },
        mtt_config_dir_writable: false,
        steam_audio_infs: vec![std::path::PathBuf::from(
            r"C:\Program Files (x86)\Common Files\Steam\drivers\Windows10\x64\SteamStreamingMicrophone.inf",
        )],
        bundled_vdd_dir: Some(std::path::PathBuf::from(
            r"C:\Program Files\GhostDesk\drivers\vdd",
        )),
        managed_vdd_installed: true,
        ..Default::default()
    });
    assert!(matches!(
        restricted_report.virtual_display,
        VirtualDisplayDriverHealth::PermissionRestricted { .. }
    ));
    assert!(matches!(
        restricted_report.virtual_audio,
        VirtualAudioDriverHealth::SteamDriverAvailable { ref inf_paths } if inf_paths.len() == 1
    ));
    assert!(restricted_report.bundled_vdd_available);
    assert!(restricted_report.managed_vdd_installed);

    let single_sided_and_sudo = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            sudo_vda_online: true,
            ..Default::default()
        },
        steam_audio_infs: vec![std::path::PathBuf::from(
            r"C:\Program Files (x86)\Common Files\Steam\drivers\Windows10\x64\SteamStreamingSpeakers.inf",
        )],
        ..Default::default()
    });
    assert_eq!(
        single_sided_and_sudo.virtual_display,
        VirtualDisplayDriverHealth::NotInstalled
    );
    assert_eq!(
        single_sided_and_sudo.virtual_audio,
        VirtualAudioDriverHealth::NotConfigured {
            download_url: VB_CABLE_OFFICIAL_URL.to_owned(),
        }
    );

    let sudo_mounted = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            sudo_vda_online: true,
            ..Default::default()
        },
        usable_display_driver_name: Some("SudoVDA Virtual Display (SudoMaker)".to_owned()),
        ..Default::default()
    });
    assert_eq!(
        sudo_mounted.virtual_display,
        VirtualDisplayDriverHealth::Ready {
            driver_name: "SudoVDA Virtual Display (SudoMaker)".to_owned(),
        }
    );

    let mtt_denied_only = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            mtt_vdd_pipe_online: true,
            mtt_vdd_pipe_access_denied: true,
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(matches!(
        mtt_denied_only.virtual_display,
        VirtualDisplayDriverHealth::PermissionRestricted { .. }
    ));

    let mtt_denied_with_parsec = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            mtt_vdd_pipe_online: true,
            mtt_vdd_pipe_access_denied: true,
            parsec_vdd_online: true,
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        mtt_denied_with_parsec.virtual_display,
        VirtualDisplayDriverHealth::Ready {
            driver_name: "Parsec Virtual Display Adapter".to_owned(),
        }
    );

    let ready_report = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            mtt_vdd_pipe_online: true,
            ..Default::default()
        },
        mtt_config_dir_writable: true,
        paired_virtual_mic: Some(PairedVirtualMicRoute {
            family: VirtualAudioFamily::VbCable,
            render_device_id: "{vb-in}".to_owned(),
            render_device_name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            capture_device_id: "{vb-out}".to_owned(),
            capture_device_name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
        }),
        ..Default::default()
    });
    assert_eq!(
        ready_report.virtual_display,
        VirtualDisplayDriverHealth::Ready {
            driver_name: "Virtual Display Driver (MttVDD)".to_owned(),
        }
    );
    assert_eq!(
        ready_report.virtual_audio,
        VirtualAudioDriverHealth::Ready {
            family_name: "VB-Cable virtual sound card".to_owned(),
            render_device_name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            capture_device_name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
        }
    );

    let temp = tempfile::tempdir()?;
    let x86_root = temp.path().join("common_x86");
    let native_root = temp.path().join("common_native");
    let x86_steam = x86_root
        .join("Steam")
        .join("drivers")
        .join("Windows10")
        .join("x64");
    std::fs::create_dir_all(&x86_steam)?;
    std::fs::write(x86_steam.join("SteamStreamingSpeakers.inf"), "[Version]\n")?;
    assert!(
        find_steam_audio_driver_infs_in(&x86_root).is_empty(),
        "must never treat SteamStreamingSpeakers.inf alone as one-click virtual microphone ready"
    );

    let native_steam = native_root
        .join("Steam")
        .join("drivers")
        .join("Windows10")
        .join("x64");
    std::fs::create_dir_all(&native_steam)?;
    std::fs::write(
        native_steam.join("SteamStreamingMicrophone.inf"),
        "[Version]\n",
    )?;
    let fallback_found =
        find_steam_audio_driver_infs_in_roots(&[&x86_root, &x86_root, &native_root]);
    assert_eq!(fallback_found.len(), 1);
    assert!(fallback_found[0].ends_with("SteamStreamingMicrophone.inf"));

    std::fs::write(
        x86_steam.join("SteamStreamingMicrophone.inf"),
        "[Version]\n",
    )?;
    let found_steam = find_steam_audio_driver_infs_in(&x86_root);
    assert_eq!(found_steam.len(), 2);
    assert!(found_steam[0].ends_with("SteamStreamingSpeakers.inf"));
    assert!(found_steam[1].ends_with("SteamStreamingMicrophone.inf"));

    let app_dir = temp.path().join("app");
    let vdd_dir = app_dir.join("drivers").join("vdd");
    std::fs::create_dir_all(&vdd_dir)?;
    assert_eq!(find_bundled_vdd_dir_near(&app_dir), None);
    std::fs::write(vdd_dir.join("MttVDD.inf"), "[Version]\n")?;
    assert_eq!(find_bundled_vdd_dir_near(&app_dir), Some(vdd_dir));

    let fake_gui = app_dir.join("GhostDesk.exe");
    let fake_host = app_dir.join("ghostdesk-host.exe");
    std::fs::write(&fake_gui, b"gui")?;
    assert_eq!(resolve_host_exe_path_from(&fake_gui), None);
    std::fs::write(&fake_host, b"host")?;
    assert_eq!(resolve_host_exe_path_from(&fake_gui), Some(fake_host));

    assert_eq!(
        parse_published_oem_inf("Published Name: oem42.inf\nDriver package added successfully."),
        Some("oem42.inf".to_owned())
    );
    assert_eq!(
        parse_published_oem_inf("Published Name: OEM108.INF\nDriver package added successfully."),
        Some("oem108.inf".to_owned())
    );
    assert!(is_valid_oem_inf_name("oem7.inf"));
    assert!(!is_valid_oem_inf_name("oem7.inf /force"));
    assert!(!is_valid_oem_inf_name("../oem7.inf"));
    assert!(is_valid_inf_filename("MttVDD.inf"));
    assert!(!is_valid_inf_filename(""));
    assert!(!is_valid_inf_filename("vdd"));
    assert!(!is_valid_inf_filename("../MttVDD.inf"));
    assert!(!is_valid_inf_filename("MttVDD.inf /force"));

    let enum_sample = "\
Published Name:     oem0.inf
Original Name:      nv_dispig.inf
Provider Name:      NVIDIA

Published Name:     oem42.inf
Original Name:      MttVDD.inf
Provider Name:      VirtualDrivers
";
    assert_eq!(
        find_oem_inf_in_pnputil_enum(enum_sample, "MttVDD.inf"),
        Some("oem42.inf".to_owned())
    );
    assert_eq!(find_oem_inf_in_pnputil_enum(enum_sample, ""), None);
    assert_eq!(find_oem_inf_in_pnputil_enum(enum_sample, "inf"), None);
    assert_eq!(find_oem_inf_in_pnputil_enum(enum_sample, "vdd.inf"), None);
    assert_eq!(find_oem_inf_in_pnputil_enum(enum_sample, "nv.inf"), None);

    assert_eq!(DriverSetupAction::SetupVdd.cli_arg(), HOST_SETUP_VDD_ARG);
    assert_eq!(
        DriverSetupAction::SetupSteamAudio.cli_arg(),
        HOST_SETUP_STEAM_AUDIO_ARG
    );

    let mtt_inf_sample = "\
[Version]
Class = Display
CatalogFile=MttVDD.cat ; signed by SignPath Foundation
DriverVer = 12/03/2026,26.12.3.103

[Standard.NTamd64]
%DeviceName%=MyDevice_Install, Root\\MttVDD ; TODO: edit hw-id
%DeviceName%=MyDevice_Install, MttVDD
";
    assert_eq!(
        parse_inf_catalog_filename(mtt_inf_sample),
        Some("MttVDD.cat".to_owned())
    );
    assert_eq!(
        parse_inf_root_hardware_id(mtt_inf_sample),
        Some("Root\\MttVDD".to_owned())
    );
    assert_eq!(
        parse_inf_catalog_filename("[Version]\nCatalogFile=../evil.cat\n"),
        None
    );

    Ok(())
}

#[test]
fn idd_controller_honors_preferred_driver_mixed_slot_count_and_full_driver_list() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());

    ctrl.set_preferred_driver(Some("parsec_vdd".to_owned()));
    let (proto0, _) = ctrl
        .plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(|d| d.message)?;
    assert_eq!(proto0, IddDriverProtocol::ParsecVdd);

    ctrl.set_preferred_driver(Some("mtt_vdd".to_owned()));
    let (proto1, _) = ctrl
        .plug_in_slot(1, 2560, 1440, 144, VirtualDisplayMountMode::Extended)
        .map_err(|d| d.message)?;
    assert_eq!(proto1, IddDriverProtocol::MttVdd);
    assert!(
        transport
            .events()
            .iter()
            .any(|ev| ev.starts_with("mtt:count=1:")),
        "under mixed protocols MttVDD display count should count only its own slots (count=1), got events: {:?}",
        transport.events()
    );

    ctrl.unplug_slot(0)?;
    ctrl.unplug_slot(1)?;
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Unavailable;
    ctrl.set_preferred_driver(Some("parsec_vdd".to_owned()));
    let (fallback_proto, _) = ctrl
        .plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(|d| d.message)?;
    assert_eq!(fallback_proto, IddDriverProtocol::MttVdd);
    ctrl.unplug_slot(0)?;

    let adapters = vec![
        DisplayAdapterInfo {
            device_name: r"\\.\DISPLAY2".to_owned(),
            device_string: "Virtual Display Driver (MttVDD)".to_owned(),
            device_id: r"Root\MttVDD".to_owned(),
            active: false,
            primary: false,
            mirroring_driver: false,
            detected_virtual_driver: None,
        },
        DisplayAdapterInfo {
            device_name: r"\\.\DISPLAY3".to_owned(),
            device_string: "Parsec Virtual Display Adapter".to_owned(),
            device_id: r"Root\ParsecVDA".to_owned(),
            active: false,
            primary: false,
            mirroring_driver: false,
            detected_virtual_driver: None,
        },
    ];
    let ranked =
        rank_usable_virtual_adapters_with_preference(&adapters, |_| true, Some("parsec_vdd"));
    assert_eq!(ranked[0].1.device_name, r"\\.\DISPLAY3");

    let multi = summarize_driver_health(DriverHealthProbeInputs {
        online_interfaces: OnlineIddInterfaces {
            mtt_vdd_pipe_online: true,
            mtt_vdd_pipe_access_denied: true,
            parsec_vdd_online: true,
            ..Default::default()
        },
        usable_display_drivers: vec![(
            "gameviewer_vdd".to_owned(),
            "GameViewer / UU Remote Virtual Display".to_owned(),
        )],
        available_paired_virtual_mics: vec![
            PairedVirtualMicRoute {
                family: VirtualAudioFamily::UuRemote,
                render_device_id: "{uu-r}".to_owned(),
                render_device_name: "Speakers (UU Remote Virtual Audio Device)".to_owned(),
                capture_device_id: "{uu-c}".to_owned(),
                capture_device_name: "Microphone Array (UU Remote Virtual Audio Device)".to_owned(),
            },
            PairedVirtualMicRoute {
                family: VirtualAudioFamily::ToDesk,
                render_device_id: "{td-r}".to_owned(),
                render_device_name: "Speakers (ToDesk Virtual Audio)".to_owned(),
                capture_device_id: "{td-c}".to_owned(),
                capture_device_name: "Microphone (ToDesk Virtual Audio)".to_owned(),
            },
        ],
        steam_audio_infs: vec![std::path::PathBuf::from(
            r"C:\Program Files (x86)\Common Files\Steam\drivers\Windows10\x64\SteamStreamingMicrophone.inf",
        )],
        ..Default::default()
    });
    assert_eq!(multi.available_display_drivers.len(), 3);
    assert!(!multi.available_display_drivers[0].ready);
    assert_eq!(multi.available_display_drivers[0].id, "mtt_vdd");
    assert!(multi.available_display_drivers[1].ready);
    assert_eq!(multi.available_display_drivers[1].id, "parsec_vdd");
    assert_eq!(multi.available_display_drivers[2].id, "gameviewer_vdd");
    assert_eq!(multi.available_audio_drivers.len(), 2);
    assert!(multi.steam_audio_available);

    assert!(should_try_preattached_preferred_first(Some(
        "gameviewer_vdd"
    )));
    assert!(should_try_preattached_preferred_first(Some("oray_vdd")));
    assert!(should_try_preattached_preferred_first(Some("sudo_vda")));
    assert!(!should_try_preattached_preferred_first(None));
    assert!(!should_try_preattached_preferred_first(Some("auto")));
    assert!(!should_try_preattached_preferred_first(Some("mtt_vdd")));
    assert!(!should_try_preattached_preferred_first(Some("parsec_vdd")));

    let pre_existing_only = vec![DisplayAdapterInfo {
        device_name: r"\\.\DISPLAY4".to_owned(),
        device_string: "GameViewer Virtual Display".to_owned(),
        device_id: r"Root\GameViewerVdd".to_owned(),
        active: false,
        primary: false,
        mirroring_driver: false,
        detected_virtual_driver: None,
    }];
    assert!(
        pick_plugged_virtual_adapter(&pre_existing_only, |_| true, &[], Some("parsec_vdd"), false)
            .is_none(),
        "must not hijack an existing GameViewer virtual adapter while waiting for parsec_vdd PnP arrival"
    );
    let fallback_pick =
        pick_plugged_virtual_adapter(&pre_existing_only, |_| true, &[], Some("parsec_vdd"), true)
            .expect("timeout fallback should return an available unclaimed virtual adapter");
    assert_eq!(fallback_pick.device_name, r"\\.\DISPLAY4");

    let mut after_arrival = pre_existing_only;
    after_arrival.push(DisplayAdapterInfo {
        device_name: r"\\.\DISPLAY5".to_owned(),
        device_string: "Parsec Virtual Display Adapter".to_owned(),
        device_id: r"Root\ParsecVDA".to_owned(),
        active: false,
        primary: false,
        mirroring_driver: false,
        detected_virtual_driver: None,
    });
    let strict_pick =
        pick_plugged_virtual_adapter(&after_arrival, |_| true, &[], Some("parsec_vdd"), false)
            .expect("should strictly lock onto Parsec adapter once it arrives");
    assert_eq!(strict_pick.device_name, r"\\.\DISPLAY5");
    Ok(())
}

#[test]
fn idd_controller_unplug_untracked_protocol_lowers_mtt_count_and_amyuni_slot() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    *transport.amyuni_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());

    ctrl.unplug_untracked_protocol(IddDriverProtocol::MttVdd, 1)?;
    ctrl.unplug_untracked_protocol(IddDriverProtocol::AmyuniUsbmmiddV2, 0)?;
    assert!(
        transport.events().is_empty(),
        "must never globally rewrite driver when other same-protocol adapters or unknown Amyuni slots exist"
    );

    ctrl.unplug_untracked_protocol(IddDriverProtocol::MttVdd, 0)?;
    assert_eq!(transport.events(), vec!["mtt:count=0:gpu=none".to_owned()]);

    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::ElevationDenied;
    let write_err = ctrl
        .unplug_untracked_protocol(IddDriverProtocol::MttVdd, 0)
        .expect_err("driver write failure must be reported explicitly");
    assert!(write_err.to_string().contains("access denied"));
    Ok(())
}

#[test]
fn untracked_cleanup_preserves_mtt_slot_added_during_gpu_probe() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = Arc::new(IddDriverController::with_transport(transport.clone()));
    let (entered, probing) = channel();
    let (resume, resumed) = channel();
    *transport.probe_pause.lock().unwrap() = Some((entered, resumed));
    let cleanup = ctrl.clone();
    let worker =
        thread::spawn(move || cleanup.unplug_untracked_protocol(IddDriverProtocol::MttVdd, 0));
    probing.recv_timeout(Duration::from_secs(5))?;
    ctrl.plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert!(
        ctrl.bind_slot_device_name(0, r"\\.\DISPLAY9")
            .expect("bind")
    );
    let live = ctrl.active_slots_and_heartbeat().expect("active slots");
    resume.send(())?;
    worker
        .join()
        .expect("orphan display cleanup thread panicked")?;
    assert_eq!(transport.events(), vec!["mtt:count=1:gpu=none"]);
    assert_eq!(
        ctrl.active_slots_and_heartbeat().expect("active slots"),
        live
    );
    ctrl.unplug_slot(0)?;
    assert_eq!(transport.events().last().unwrap(), "mtt:count=0:gpu=none");
    Ok(())
}

#[test]
fn tracked_retry_must_write_to_driver() -> TestResult {
    for parsec in [false, true] {
        let transport = Arc::new(MockIddTransport::default());
        let mode = if parsec {
            &transport.parsec_mode
        } else {
            &transport.mtt_mode
        };
        *mode.lock().unwrap() = MockDriverBehavior::Available;
        let ctrl = IddDriverController::with_transport(transport.clone());
        ctrl.plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
            .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
        assert!(
            ctrl.bind_slot_device_name(1, r"\\.\DISPLAY9")
                .expect("bind")
        );
        let before = ctrl.active_slots_and_heartbeat().expect("active slots");
        assert_eq!(before.1, parsec);
        *mode.lock().unwrap() = MockDriverBehavior::ElevationDenied;
        assert!(ctrl.unplug_slot(1).is_err());
        assert_eq!(
            ctrl.active_slots_and_heartbeat().expect("active slots"),
            before
        );
        *mode.lock().unwrap() = MockDriverBehavior::Available;
        ctrl.unplug_slot(1)?;
        ctrl.unplug_slot(1)?;
        let events = transport.events();
        assert_eq!(events.len(), 2);
        let expected = if parsec {
            "parsec:remove:2"
        } else {
            "mtt:count=0:gpu=none"
        };
        assert_eq!(events[1], expected);
        assert_eq!(
            ctrl.active_slots_and_heartbeat().expect("active slots"),
            (Vec::new(), false)
        );
    }
    Ok(())
}

#[test]
fn persisted_cleanup_preserves_live_retry_until_slot_is_released() -> TestResult {
    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    ctrl.plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert!(
        ctrl.bind_slot_device_name(1, r"\\.\DISPLAY9")
            .expect("bind")
    );
    let live = ctrl.active_slots_and_heartbeat().expect("active slots");
    let persisted = [PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY8".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    }];
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::ElevationDenied;
    assert!(ctrl.unplug_slot(1).is_err());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let before = transport.events();
    let result = ctrl.unplug_persisted_slots(&persisted);
    assert_eq!(
        ctrl.active_slots_and_heartbeat().expect("active slots"),
        live
    );
    assert_eq!(transport.events(), before);
    assert!(result.is_err());
    ctrl.unplug_slot(1)?;
    ctrl.unplug_persisted_slots(&persisted)?;
    assert_eq!(transport.events().len(), before.len() + 2);
    Ok(())
}

#[test]
fn retry_rechecks_slot_binding_after_ccd() -> TestResult {
    use ghostdesk_infrastructure::platform::virtual_display::execute_windows_virtual_display_destroy;

    let transport = Arc::new(MockIddTransport::default());
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    ctrl.plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert!(
        ctrl.bind_slot_device_name(0, r"\\.\DISPLAY2")
            .expect("bind")
    );
    let handle = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2");
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::ElevationDenied;
    assert!(execute_windows_virtual_display_destroy(&handle, None, &ctrl, |_| Ok(())).is_err());
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    let before = transport.events();
    let result = execute_windows_virtual_display_destroy(&handle, None, &ctrl, |_| {
        assert!(
            ctrl.bind_slot_device_name(0, r"\\.\DISPLAY3")
                .expect("bind")
        );
        Ok(())
    });
    assert_eq!(transport.events(), before);
    assert!(result.is_err());
    assert_eq!(
        ctrl.active_slots_and_heartbeat().expect("active slots").0[0].device_name,
        r"\\.\DISPLAY3"
    );
    Ok(())
}

#[test]
fn stale_device_cannot_unplug_rebound_driver_slot() -> TestResult {
    use ghostdesk_infrastructure::platform::virtual_display::execute_windows_virtual_display_destroy;

    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    ctrl.plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert!(
        ctrl.bind_slot_device_name(0, r"\\.\DISPLAY3")
            .expect("bind")
    );
    let before = transport.events();
    let stale = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2");
    let mut ccd_called = false;
    let result = execute_windows_virtual_display_destroy(&stale, None, &ctrl, |_| {
        ccd_called = true;
        Ok(())
    });
    assert!(!ccd_called);
    assert_eq!(transport.events(), before);
    assert!(result.is_err());
    assert_eq!(
        ctrl.active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .len(),
        1
    );
    let current = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\display3");
    execute_windows_virtual_display_destroy(&current, None, &ctrl, |_| Ok(()))?;
    assert!(
        ctrl.active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .is_empty()
    );
    Ok(())
}

#[test]
fn missing_device_cannot_bypass_ccd_before_driver_write() -> TestResult {
    use ghostdesk_infrastructure::platform::virtual_display::execute_windows_virtual_display_destroy;

    let transport = Arc::new(MockIddTransport::default());
    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());
    ctrl.plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    let before = transport.events();
    let incomplete = VirtualDisplayHandle::new(1, "slot=0;device=");
    assert!(execute_windows_virtual_display_destroy(&incomplete, None, &ctrl, |_| Ok(())).is_err());
    assert_eq!(transport.events(), before);
    assert_eq!(
        ctrl.active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .len(),
        1
    );
    let complete = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2");
    execute_windows_virtual_display_destroy(&complete, None, &ctrl, |_| Ok(()))?;
    assert!(
        ctrl.active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .is_empty()
    );
    Ok(())
}

#[test]
fn ccd_query_failure_blocks_driver_updates_until_detach_succeeds() -> TestResult {
    use ghostdesk_infrastructure::platform::virtual_display::execute_windows_virtual_display_destroy;

    let transport = Arc::new(MockIddTransport::default());
    let ctrl = IddDriverController::with_transport(transport.clone());
    let untracked = VirtualDisplayHandle::new(1, r"device=\\.\DISPLAY2");
    let query_failure = |_: &str| {
        Err(InfraError::VirtualDisplay {
            reason: "QueryDisplayConfig failed".to_owned(),
        })
    };
    let err = execute_windows_virtual_display_destroy(
        &untracked,
        Some((IddDriverProtocol::ParsecVdd, 0)),
        &ctrl,
        query_failure,
    )
    .expect_err("query failure must be reported as-is");
    assert!(err.to_string().contains("QueryDisplayConfig failed"));
    assert!(transport.events().is_empty());

    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    ctrl.plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    assert!(
        ctrl.bind_slot_device_name(0, r"\\.\DISPLAY2")
            .expect("bind")
    );
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::ElevationDenied;
    let tracked = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2");
    let partial = execute_windows_virtual_display_destroy(&tracked, None, &ctrl, |_| Ok(()))
        .expect_err("detach success followed by driver denial must report clearly");
    assert!(
        partial
            .to_string()
            .contains("The display path was detached")
    );
    assert!(partial.to_string().contains("parsec remove denied"));

    *transport.mtt_mode.lock().unwrap() = MockDriverBehavior::Available;
    ctrl.plug_in_slot(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    let mtt_handle = VirtualDisplayHandle::new(1, r"slot=1;device=\\.\DISPLAY4");
    let mut external_ccd_called = false;
    execute_windows_virtual_display_destroy(&mtt_handle, None, &ctrl, |_| {
        external_ccd_called = true;
        Ok(())
    })?;
    assert!(
        !external_ccd_called,
        "must not call external CCD again when MttVDD pool transaction handles detach"
    );
    assert!(
        !ctrl
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .iter()
            .any(|slot| slot.slot == 1)
    );
    Ok(())
}

#[test]
fn protective_sole_display_ccd_rejection_blocks_driver_writes_for_tracked_and_untracked()
-> TestResult {
    use ghostdesk_infrastructure::platform::virtual_display::execute_windows_virtual_display_destroy;

    let transport = Arc::new(MockIddTransport::default());
    *transport.parsec_mode.lock().unwrap() = MockDriverBehavior::Available;
    let ctrl = IddDriverController::with_transport(transport.clone());

    let ccd_reject = |dev: &str| {
        Err(InfraError::VirtualDisplay {
            reason: format!("Refused to detach the only active display {dev}"),
        })
    };

    let untracked_handle = VirtualDisplayHandle::new(1, r"device=\\.\DISPLAY2");
    let err_untracked = execute_windows_virtual_display_destroy(
        &untracked_handle,
        Some((IddDriverProtocol::ParsecVdd, 0)),
        &ctrl,
        ccd_reject,
    )
    .expect_err("CCD refusal to detach sole active orphan display must return error");
    assert!(
        err_untracked
            .to_string()
            .contains("Refused to detach the only active display")
    );
    assert!(
        transport.events().is_empty(),
        "driver write count must be 0 when refusing to detach sole active orphan display"
    );

    ctrl.plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;
    let events_after_plug = transport.events().len();
    let tracked_handle = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2");
    let err_tracked =
        execute_windows_virtual_display_destroy(&tracked_handle, None, &ctrl, ccd_reject)
            .expect_err("CCD refusal to detach sole active managed display must return error");
    assert!(
        err_tracked
            .to_string()
            .contains("Refused to detach the only active display")
    );
    assert_eq!(
        transport.events().len(),
        events_after_plug,
        "driver write count must be 0 when refusing to detach sole active managed display"
    );
    assert_eq!(
        ctrl.active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .len(),
        1,
        "original managed slot state must remain intact after detach refusal"
    );
    Ok(())
}
