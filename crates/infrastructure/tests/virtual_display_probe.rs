//! @author kongweiguang

use std::{
    error::Error,
    sync::{Arc, Mutex},
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec},
};
use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayModeCandidate, DisplayTopologyEntry, DisplayTopologySnapshot,
    IddDriverProtocol, InfraError, OnlineIddInterfaces, PluggedIddSlot, SystemVirtualDisplayPort,
    VirtualDisplayDriverBackend, VirtualDisplayDriverKind, VirtualDisplayMountMode,
    classify_virtual_driver, compute_primary_switch_shifts, evaluate_virtual_display_capability,
    pick_plugged_virtual_adapter, probe_from_adapters, select_best_display_mode,
    virtual_display_state_path,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct MockTopologyDriverBackend {
    next_id: Mutex<u16>,
    snapshot_calls: Mutex<usize>,
    mount_snapshot: Option<DisplayTopologySnapshot>,
    claimed: Mutex<Vec<Vec<String>>>,
    destroyed_devices: Mutex<Vec<String>>,
    fail_on_create: bool,
    fail_on_enumerate: bool,
    fail_on_restore_topology: bool,
    fail_destroy_ids: Vec<u16>,
    headless: bool,
    virtual_display2_active: bool,
    virtual_device_name: Option<&'static str>,
    destroyed: Mutex<Vec<u16>>,
    created_screens: Mutex<Vec<(u16, String)>>,
    restored_snapshots: Mutex<Vec<DisplayTopologySnapshot>>,
    preserved_devices: Mutex<Vec<String>>,
}

impl MockTopologyDriverBackend {
    fn sample_physical_snapshot() -> DisplayTopologySnapshot {
        DisplayTopologySnapshot {
            entries: vec![
                DisplayTopologyEntry {
                    device_name: "\\\\.\\DISPLAY1".to_owned(),
                    device_string: "NVIDIA GeForce RTX 5080".to_owned(),
                    device_id: "PCI\\VEN_10DE".to_owned(),
                    active: true,
                    primary: true,
                    position_x: 0,
                    position_y: 0,
                    width: 2560,
                    height: 1440,
                    refresh_hz: 144,
                    bits_per_pel: 32,
                    detected_virtual_driver: None,
                },
                DisplayTopologyEntry {
                    device_name: "\\\\.\\DISPLAY2".to_owned(),
                    device_string: "SudoMaker Virtual Display Driver".to_owned(),
                    device_id: "ROOT\\MTTVDD\\0000".to_owned(),
                    active: false,
                    primary: false,
                    position_x: 0,
                    position_y: 0,
                    width: 0,
                    height: 0,
                    refresh_hz: 0,
                    bits_per_pel: 0,
                    detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
                },
            ],
        }
    }
}

impl VirtualDisplayDriverBackend for MockTopologyDriverBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        if self.fail_on_enumerate {
            return Err(InfraError::VirtualDisplay {
                reason: "simulated adapter enumeration failure".to_owned(),
            });
        }
        let mut list = vec![
            DisplayAdapterInfo {
                device_name: "\\\\.\\DISPLAY1".to_owned(),
                device_string: "NVIDIA GeForce RTX 5080".to_owned(),
                device_id: "PCI\\VEN_10DE".to_owned(),
                active: true,
                primary: true,
                mirroring_driver: false,
                detected_virtual_driver: None,
            },
            DisplayAdapterInfo {
                device_name: self
                    .virtual_device_name
                    .unwrap_or(r"\\.\DISPLAY2")
                    .to_owned(),
                device_string: "SudoMaker Virtual Display Driver".to_owned(),
                device_id: "ROOT\\MTTVDD\\0000".to_owned(),
                active: self.virtual_display2_active,
                primary: false,
                mirroring_driver: false,
                detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
            },
        ];
        if self.virtual_display2_active || self.mount_snapshot.is_some() {
            list.push(DisplayAdapterInfo {
                device_name: "\\\\.\\DISPLAY3".to_owned(),
                device_string: "SudoMaker Virtual Display Driver".to_owned(),
                device_id: "ROOT\\MTTVDD\\0000".to_owned(),
                active: true,
                primary: false,
                mirroring_driver: false,
                detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
            });
        }
        Ok(list)
    }

    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        *self.snapshot_calls.lock().unwrap() += 1;
        if let Some(snapshot) = &self.mount_snapshot {
            return Ok(snapshot.clone());
        }
        let mut snapshot = Self::sample_physical_snapshot();
        let created = self
            .created_screens
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for (_, device_name) in created {
            if let Some(entry) = snapshot
                .entries
                .iter_mut()
                .find(|entry| entry.device_name.eq_ignore_ascii_case(&device_name))
            {
                entry.active = true;
                entry.width = 1920;
                entry.height = 1080;
                entry.detected_virtual_driver = Some(VirtualDisplayDriverKind::IddSampleOrMttVdd);
            } else {
                snapshot.entries.push(DisplayTopologyEntry {
                    device_name,
                    device_string: "SudoMaker Virtual Display Driver".to_owned(),
                    device_id: "ROOT\\MTTVDD\\0000".to_owned(),
                    active: true,
                    primary: false,
                    position_x: 0,
                    position_y: 0,
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    bits_per_pel: 32,
                    detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
                });
            }
        }
        if self.headless {
            snapshot.entries.clear();
        }
        Ok(snapshot)
    }

    fn topology_reports_virtual_displays(&self) -> bool {
        true
    }

    fn restore_topology_preserving_virtuals(
        &self,
        snapshot: &DisplayTopologySnapshot,
        _ccd: Option<&ghostdesk_infrastructure::CcdActiveTopologySnapshot>,
        preserved: &[String],
    ) -> Result<(), InfraError> {
        *self.preserved_devices.lock().unwrap() = preserved.to_vec();
        self.restore_topology_snapshot(snapshot)
    }

    fn restore_topology_snapshot(
        &self,
        snapshot: &DisplayTopologySnapshot,
    ) -> Result<(), InfraError> {
        let mut guard = self
            .restored_snapshots
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "lock poisoned".to_owned(),
            })?;
        guard.push(snapshot.clone());
        if self.fail_on_restore_topology {
            return Err(InfraError::VirtualDisplay {
                reason: "simulated topology snapshot restore failure (e.g. original primary display unplugged)".to_owned(),
            });
        }
        Ok(())
    }

    fn create_virtual_display(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        if self.fail_on_create {
            return Err(InfraError::VirtualDisplay {
                reason: "simulated missing or unplugged virtual display driver".to_owned(),
            });
        }
        let mut guard = self
            .next_id
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "lock poisoned".to_owned(),
            })?;
        *guard += 1;
        let id = *guard;
        let device = format!("\\\\.\\DISPLAY{}", id + 1);
        if let Ok(mut created) = self.created_screens.lock() {
            created.push((id, device.clone()));
        }
        Ok(VirtualDisplayHandle::with_slot_mode(
            id, spec.slot, spec.mode, device,
        ))
    }

    fn create_virtual_display_in_slot(
        &self,
        slot: u8,
        spec: VirtualDisplaySpec,
        mode: VirtualDisplayMountMode,
        claimed_devices: &[String],
    ) -> Result<(VirtualDisplayHandle, Option<PluggedIddSlot>), InfraError> {
        self.claimed.lock().unwrap().push(claimed_devices.to_vec());
        if self.mount_snapshot.is_none() {
            return Ok((self.create_virtual_display(spec)?, None));
        }
        let protocol = IddDriverProtocol::MttVdd;
        let adapter = pick_plugged_virtual_adapter(
            &self.enumerate_adapters()?,
            |adapter| adapter.active,
            claimed_devices,
            Some(protocol.stable_id()),
            false,
        )
        .ok_or_else(|| InfraError::VirtualDisplay {
            reason: "no unclaimed device found for the same driver".to_owned(),
        })?;
        let handle = VirtualDisplayHandle::with_slot_mode(
            u16::from(slot) + 1,
            slot,
            spec.mode,
            format!("slot={slot};device={}", adapter.device_name),
        );
        let record = PluggedIddSlot {
            slot,
            protocol,
            driver_index: u16::from(slot),
            device_name: adapter.device_name,
            mode,
        };
        Ok((handle, Some(record)))
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        if self.fail_destroy_ids.contains(&handle.display_id) {
            return Err(InfraError::VirtualDisplay {
                reason: format!(
                    "simulated destroy failure for display_id={}",
                    handle.display_id
                ),
            });
        }
        let mut guard = self
            .destroyed
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "lock poisoned".to_owned(),
            })?;
        guard.push(handle.display_id);
        if let Ok(mut created) = self.created_screens.lock() {
            created.retain(|(id, _)| *id != handle.display_id);
        }
        if let Some(device) = handle.device_name() {
            self.destroyed_devices
                .lock()
                .unwrap()
                .push(device.to_owned());
        }
        Ok(())
    }
}

#[test]
fn virtual_display_classifier_identifies_known_drivers() {
    assert_eq!(
        classify_virtual_driver("NVIDIA GeForce RTX 5080", "PCI\\VEN_10DE"),
        None
    );
    assert_eq!(
        classify_virtual_driver("AMD Radeon(TM) Graphics", "PCI\\VEN_1002"),
        None
    );
    assert_eq!(
        classify_virtual_driver("GameViewer Virtual Display Adapter", "ROOT\\GAMEVIEWER"),
        Some(VirtualDisplayDriverKind::GameViewerVdd)
    );
    assert_eq!(
        classify_virtual_driver("IddSampleDriver Device", "ROOT\\DISPLAY\\0000"),
        Some(VirtualDisplayDriverKind::IddSampleOrMttVdd)
    );
    assert_eq!(
        classify_virtual_driver("MttVDD Virtual Display", "ROOT\\MTTVDD\\0000"),
        Some(VirtualDisplayDriverKind::IddSampleOrMttVdd)
    );
    assert_eq!(
        classify_virtual_driver("SudoMaker Virtual Display", "ROOT\\SUDOMAKER"),
        Some(VirtualDisplayDriverKind::SudoVda)
    );
    assert_eq!(
        classify_virtual_driver("SudoVDA Virtual Display Adapter", "ROOT\\SUDOVDA\\0000"),
        Some(VirtualDisplayDriverKind::SudoVda)
    );
    assert_eq!(
        classify_virtual_driver("Parsec Virtual Display Adapter", "ROOT\\PARSEC"),
        Some(VirtualDisplayDriverKind::ParsecVdd)
    );
    assert_eq!(
        classify_virtual_driver("OrayIddDriver Device", "ROOT\\ORAY"),
        Some(VirtualDisplayDriverKind::OrayVdd)
    );
    assert_eq!(
        classify_virtual_driver("GhostDesk Virtual Display", "ROOT\\GHOSTDESK_IDD"),
        Some(VirtualDisplayDriverKind::GhostDeskIdd)
    );
    assert_eq!(
        classify_virtual_driver("spacedesk Graphics Adapter", "ROOT\\SPACEDESK"),
        Some(VirtualDisplayDriverKind::ThirdPartyVirtualDisplay)
    );
}

#[test]
fn virtual_display_mode_matcher_selects_best_resolution_and_refresh() {
    let modes = vec![
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            refresh_hz: 120,
            bits_per_pel: 32,
        },
    ];

    assert_eq!(
        select_best_display_mode(&modes, 2560, 1440, 120),
        Some(modes[2])
    );
    assert_eq!(
        select_best_display_mode(&modes, 2560, 1440, 144),
        Some(modes[2])
    );
    assert_eq!(
        select_best_display_mode(&modes, 1920, 1080, 60),
        Some(modes[0])
    );
    assert_eq!(select_best_display_mode(&[], 1920, 1080, 60), None);
}

#[test]
fn readonly_host_probe_and_fail_closed_when_driver_missing() -> TestResult {
    let real_port = SystemVirtualDisplayPort::new();
    let report = real_port.probe()?;
    let snapshot = real_port.capture_topology_snapshot()?;
    assert_eq!(
        probe_from_adapters(&report.adapters).adapters.len(),
        report.adapters.len()
    );
    assert_eq!(snapshot.entries.len(), report.adapters.len());
    real_port.restore_all()?;

    let missing_backend = Arc::new(MockTopologyDriverBackend {
        fail_on_create: true,
        ..Default::default()
    });
    let fail_port = SystemVirtualDisplayPort::with_backend(missing_backend);
    let err = fail_port
        .create_or_activate(VirtualDisplaySpec {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            make_primary: false,
            ..Default::default()
        })
        .err()
        .ok_or("must never return false success when driver is missing")?;
    assert!(matches!(err, AppError::Media(_)));
    assert!(fail_port.active_handles()?.is_empty());
    assert!(fail_port.saved_baseline_snapshot()?.is_none());
    Ok(())
}

#[test]
fn virtual_display_rejects_out_of_range_spec() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend);

    let bad_resolution = VirtualDisplaySpec {
        width: 320,
        height: 240,
        refresh_hz: 60,
        make_primary: false,
        ..Default::default()
    };
    assert!(matches!(
        port.create_or_activate(bad_resolution),
        Err(AppError::InvalidState(_))
    ));

    let bad_refresh = VirtualDisplaySpec {
        width: 1920,
        height: 1080,
        refresh_hz: 500,
        make_primary: false,
        ..Default::default()
    };
    assert!(matches!(
        port.create_or_activate(bad_refresh),
        Err(AppError::InvalidState(_))
    ));
    Ok(())
}

#[test]
fn virtual_display_saves_baseline_and_restores_topology_idempotently() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());

    let spec = VirtualDisplaySpec {
        width: 2560,
        height: 1440,
        refresh_hz: 120,
        make_primary: true,
        ..Default::default()
    };
    let h1 = port.create_or_activate(spec)?;
    let h2 = port.create_or_activate(spec)?;
    assert_eq!(port.active_handles()?.len(), 2);

    let baseline = port
        .saved_baseline_snapshot()?
        .ok_or("must retain physical topology baseline snapshot after first activation")?;
    assert_eq!(baseline.primary_physical_device(), Some("\\\\.\\DISPLAY1"));
    assert_eq!(baseline.right_most_active_edge(), 2560);

    let unknown = VirtualDisplayHandle::new(999, "unknown");
    assert!(matches!(
        port.restore_physical_topology(&unknown),
        Err(AppError::InvalidState(_))
    ));

    port.restore_physical_topology(&h1)?;
    assert_eq!(port.active_handles()?, vec![h2.clone()]);
    assert!(port.saved_baseline_snapshot()?.is_some());

    port.restore_all()?;
    assert!(port.active_handles()?.is_empty());
    assert!(port.saved_baseline_snapshot()?.is_none());
    port.restore_all()?;

    let destroyed = backend
        .destroyed
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(destroyed, vec![h1.display_id, h2.display_id]);

    let restored = backend
        .restored_snapshots
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0], baseline);
    Ok(())
}

#[test]
fn virtual_display_restore_all_still_restores_baseline_on_partial_destroy_failure() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend {
        fail_destroy_ids: vec![1],
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let spec = VirtualDisplaySpec {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        make_primary: true,
        ..Default::default()
    };
    let _h1 = port.create_or_activate(spec)?;
    let _h2 = port.create_or_activate(spec)?;

    let err = port
        .restore_all()
        .err()
        .ok_or("must report error upward when handle 1 fails to destroy")?;
    assert!(matches!(err, AppError::Media(_)));
    assert_eq!(port.active_handles()?.len(), 1);
    let restored = backend
        .restored_snapshots
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(restored.len(), 1);
    Ok(())
}

#[test]
fn virtual_display_cross_process_crash_recovery_via_persisted_state() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(dir.path());

    let worker_backend = Arc::new(MockTopologyDriverBackend::default());
    let worker_handle = {
        let worker_port = SystemVirtualDisplayPort::with_backend_and_state_file(
            worker_backend,
            state_path.clone(),
        );
        let handle = worker_port.create_or_activate(VirtualDisplaySpec {
            width: 2560,
            height: 1440,
            refresh_hz: 120,
            make_primary: true,
            ..Default::default()
        })?;
        assert!(state_path.exists());
        handle
    };

    let supervisor_backend = Arc::new(MockTopologyDriverBackend::default());
    let supervisor_port = SystemVirtualDisplayPort::with_backend_and_state_file(
        Arc::clone(&supervisor_backend) as Arc<dyn VirtualDisplayDriverBackend>,
        state_path.clone(),
    );
    assert!(supervisor_port.active_handles()?.is_empty());
    supervisor_port.restore_all()?;

    assert!(!state_path.exists());
    let destroyed = supervisor_backend
        .destroyed
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(destroyed, vec![worker_handle.display_id]);

    let restored = supervisor_backend
        .restored_snapshots
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(restored.len(), 1);
    assert_eq!(
        restored[0],
        MockTopologyDriverBackend::sample_physical_snapshot()
    );

    supervisor_port.restore_all()?;
    assert_eq!(
        supervisor_backend
            .destroyed
            .lock()
            .map_err(|_| "mock lock poisoned")?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn restore_all_keeps_unpersisted_self_binding_without_record() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    let handle = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    assert!(path.exists());
    std::fs::remove_file(&path)?;
    port.restore_all()?;
    assert_eq!(*backend.destroyed.lock().unwrap(), vec![handle.display_id]);
    assert!(port.active_handles()?.is_empty());
    assert!(!path.exists());
    Ok(())
}

#[test]
fn privacy_release_cleans_unpersisted_self_binding_after_state_loss() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert!(path.exists());
    std::fs::remove_file(&path)?;
    port.release_privacy_takeover()?;
    assert_eq!(*backend.destroyed.lock().unwrap(), vec![private.display_id]);
    assert!(port.active_handles()?.is_empty());
    assert!(!path.exists());
    Ok(())
}

#[test]
fn restore_all_preserves_unreadable_recovery_state_until_retry() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let worker =
        SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    let handle = worker.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    drop(worker);
    let original = std::fs::read(&path)?;
    let truncated = &original[..original.len() / 2];
    std::fs::write(&path, truncated)?;

    let recovery =
        SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    for _ in 0..2 {
        assert!(recovery.restore_all().is_err());
        assert_eq!(std::fs::read(&path)?, truncated);
    }
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert!(backend.restored_snapshots.lock().unwrap().is_empty());

    std::fs::write(&path, original)?;
    recovery.restore_all()?;
    recovery.restore_all()?;
    assert_eq!(*backend.destroyed.lock().unwrap(), vec![handle.display_id]);
    assert_eq!(backend.restored_snapshots.lock().unwrap().len(), 1);
    assert!(!path.exists());
    Ok(())
}

#[test]
fn unreadable_state_does_not_block_live_physical_recovery() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    let handle = port.acquire_privacy_takeover(1920, 1080, 60)?;
    let original = std::fs::read(&path)?;
    let truncated = &original[..original.len() / 2];
    std::fs::write(&path, truncated)?;

    assert!(port.restore_all().is_err());
    assert_eq!(
        *backend.restored_snapshots.lock().unwrap(),
        vec![MockTopologyDriverBackend::sample_physical_snapshot()]
    );
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert_eq!(port.active_handles()?, vec![handle.clone()]);
    assert_eq!(port.privacy_takeover_ref_count()?, 1);
    assert_eq!(std::fs::read(&path)?, truncated);

    std::fs::write(&path, original)?;
    port.restore_all()?;
    assert_eq!(*backend.destroyed.lock().unwrap(), vec![handle.display_id]);
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert!(!path.exists());
    Ok(())
}

#[test]
fn live_recovery_preserves_manual_displays_and_reports_both_failures() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = virtual_display_state_path(dir.path());
    let backend = Arc::new(MockTopologyDriverBackend {
        fail_on_restore_topology: true,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), path.clone());
    let manual = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    let private = port.acquire_privacy_takeover(1920, 1080, 60)?;
    std::fs::write(&path, b"{")?;
    let error = port
        .restore_all()
        .expect_err("both failures must be reported")
        .to_string();
    assert!(error.contains("Failed to parse the state file"));
    assert!(error.contains("simulated topology snapshot restore failure"));
    assert_eq!(
        *backend.preserved_devices.lock().unwrap(),
        vec![
            manual.device_name().unwrap(),
            private.device_name().unwrap()
        ]
    );
    assert_eq!(port.active_handles()?, vec![manual, private]);
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert_eq!(std::fs::read(&path)?, b"{");
    Ok(())
}

#[test]
fn primary_switch_shifts_existing_active_displays_without_overlap() {
    let single = MockTopologyDriverBackend::sample_physical_snapshot();
    assert_eq!(
        compute_primary_switch_shifts(&single, "\\\\.\\DISPLAY2", 1920),
        vec![("\\\\.\\DISPLAY1".to_owned(), 1920, 0)]
    );

    let multi_with_negative = DisplayTopologySnapshot {
        entries: vec![
            DisplayTopologyEntry {
                device_name: "\\\\.\\DISPLAY1".to_owned(),
                device_string: "Left Monitor".to_owned(),
                device_id: "PCI\\1".to_owned(),
                active: true,
                primary: false,
                position_x: -1920,
                position_y: 120,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                bits_per_pel: 32,
                detected_virtual_driver: None,
            },
            DisplayTopologyEntry {
                device_name: "\\\\.\\DISPLAY2".to_owned(),
                device_string: "Primary Monitor".to_owned(),
                device_id: "PCI\\2".to_owned(),
                active: true,
                primary: true,
                position_x: 0,
                position_y: 0,
                width: 2560,
                height: 1440,
                refresh_hz: 144,
                bits_per_pel: 32,
                detected_virtual_driver: None,
            },
            DisplayTopologyEntry {
                device_name: "\\\\.\\DISPLAY3".to_owned(),
                device_string: "Virtual Display".to_owned(),
                device_id: "ROOT\\VDD".to_owned(),
                active: false,
                primary: false,
                position_x: 0,
                position_y: 0,
                width: 0,
                height: 0,
                refresh_hz: 0,
                bits_per_pel: 0,
                detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
            },
        ],
    };
    let shifts = compute_primary_switch_shifts(&multi_with_negative, "\\\\.\\DISPLAY3", 3840);
    assert_eq!(
        shifts,
        vec![
            ("\\\\.\\DISPLAY1".to_owned(), 3840, 120),
            ("\\\\.\\DISPLAY2".to_owned(), 5760, 0),
        ]
    );

    let already_right = DisplayTopologySnapshot {
        entries: vec![DisplayTopologyEntry {
            device_name: "\\\\.\\DISPLAY1".to_owned(),
            device_string: "Right Monitor".to_owned(),
            device_id: "PCI\\1".to_owned(),
            active: true,
            primary: false,
            position_x: 4000,
            position_y: 0,
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 32,
            detected_virtual_driver: None,
        }],
    };
    assert!(compute_primary_switch_shifts(&already_right, "\\\\.\\DISPLAY2", 1920).is_empty());
}

#[test]
fn virtual_display_purges_orphaned_baseline_without_touching_host_display() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(dir.path());

    let stale_json = r#"{
  "schema_version": 1,
  "active_handles": [],
  "baseline_snapshot": {
    "entries": [
      {
        "device_name": "\\\\.\\DISPLAY10",
        "device_string": "GameViewer Virtual Display Adapter",
        "device_id": "Root\\GameViewerIddDriver",
        "active": true,
        "primary": true,
        "position_x": 0,
        "position_y": 0,
        "width": 3840,
        "height": 2160,
        "refresh_hz": 144,
        "bits_per_pel": 32,
        "detected_virtual_driver": "GameViewerVdd"
      }
    ]
  }
}"#;
    std::fs::write(&state_path, stale_json)?;

    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(
        Arc::clone(&backend) as Arc<dyn VirtualDisplayDriverBackend>,
        state_path.clone(),
    );
    port.restore_all()?;
    assert!(
        !state_path.exists(),
        "orphaned stale state file with no handles must be deleted immediately after restore_all"
    );
    assert!(
        backend
            .restored_snapshots
            .lock()
            .map_err(|_| "mock lock poisoned")?
            .is_empty(),
        "must never call restore_topology_snapshot to overwrite user desktop when no managed virtual display handles exist"
    );

    std::fs::write(&state_path, stale_json)?;
    let _handle = port.create_or_activate(VirtualDisplaySpec {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        make_primary: false,
        ..Default::default()
    })?;
    let saved = port
        .saved_baseline_snapshot()?
        .ok_or("should save live physical baseline after activation")?;
    assert_eq!(
        saved,
        MockTopologyDriverBackend::sample_physical_snapshot(),
        "must never pollute a new session's physical baseline with an orphaned stale snapshot"
    );
    Ok(())
}

#[test]
fn virtual_display_restore_all_clears_baseline_after_handles_drained_on_topology_error()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(dir.path());
    let backend = Arc::new(MockTopologyDriverBackend {
        fail_on_restore_topology: true,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(
        Arc::clone(&backend) as Arc<dyn VirtualDisplayDriverBackend>,
        state_path.clone(),
    );

    let _h1 = port.create_or_activate(VirtualDisplaySpec {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        make_primary: true,
        ..Default::default()
    })?;
    assert!(state_path.exists());

    let err = port
        .restore_all()
        .err()
        .ok_or("current call must expose error upward when topology restore fails")?;
    assert!(matches!(err, AppError::Media(_)));
    assert!(port.active_handles()?.is_empty());
    assert!(port.saved_baseline_snapshot()?.is_none());
    assert!(
        !state_path.exists(),
        "must delete persisted file once all handles are drained to avoid an empty-handle + stale-snapshot loop"
    );

    port.restore_all()?;
    assert_eq!(
        backend
            .restored_snapshots
            .lock()
            .map_err(|_| "mock lock poisoned")?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn virtual_display_capability_never_false_positives_on_stale_xml_without_online_interface()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let stale_xml = dir.path().join("vdd_settings.xml");
    std::fs::write(
        &stale_xml,
        "<vdd_settings><monitors><count>1</count></monitors></vdd_settings>",
    )?;
    assert!(stale_xml.exists());

    let physical_only = vec![DisplayAdapterInfo {
        device_name: "\\\\.\\DISPLAY1".to_owned(),
        device_string: "NVIDIA GeForce RTX 5080".to_owned(),
        device_id: "PCI\\VEN_10DE".to_owned(),
        active: true,
        primary: true,
        mirroring_driver: false,
        detected_virtual_driver: None,
    }];

    let offline = OnlineIddInterfaces::default();
    assert!(!offline.has_any_connectable());
    assert!(!evaluate_virtual_display_capability(
        offline,
        &physical_only,
        |adapter| adapter.active
    ));

    let sudo_online = OnlineIddInterfaces {
        sudo_vda_online: true,
        ..Default::default()
    };
    assert!(!sudo_online.has_any_connectable());
    assert_eq!(sudo_online.primary_driver_label(), None);
    assert!(!evaluate_virtual_display_capability(
        sudo_online,
        &physical_only,
        |adapter| adapter.active
    ));

    let with_mounted_sudo = vec![
        physical_only[0].clone(),
        DisplayAdapterInfo {
            device_name: "\\\\.\\DISPLAY2".to_owned(),
            device_string: "SudoVDA Virtual Display Adapter".to_owned(),
            device_id: "ROOT\\SUDOVDA\\0000".to_owned(),
            active: true,
            primary: false,
            mirroring_driver: false,
            detected_virtual_driver: Some(VirtualDisplayDriverKind::SudoVda),
        },
    ];
    assert!(evaluate_virtual_display_capability(
        sudo_online,
        &with_mounted_sudo,
        |adapter| adapter.active
    ));

    let mtt_denied = OnlineIddInterfaces {
        mtt_vdd_pipe_online: true,
        mtt_vdd_pipe_access_denied: true,
        ..Default::default()
    };
    assert!(!mtt_denied.has_any_connectable());
    assert_eq!(mtt_denied.primary_driver_label(), None);
    assert!(!evaluate_virtual_display_capability(
        mtt_denied,
        &physical_only,
        |adapter| adapter.active
    ));

    let mtt_denied_parsec_ok = OnlineIddInterfaces {
        mtt_vdd_pipe_online: true,
        mtt_vdd_pipe_access_denied: true,
        parsec_vdd_online: true,
        ..Default::default()
    };
    assert!(mtt_denied_parsec_ok.has_any_connectable());
    assert_eq!(
        mtt_denied_parsec_ok.primary_driver_label(),
        Some("Parsec Virtual Display Adapter")
    );
    assert!(evaluate_virtual_display_capability(
        mtt_denied_parsec_ok,
        &physical_only,
        |adapter| adapter.active
    ));

    let mtt_online = OnlineIddInterfaces {
        mtt_vdd_pipe_online: true,
        ..Default::default()
    };
    assert!(mtt_online.has_any_connectable());
    assert_eq!(
        mtt_online.primary_driver_label(),
        Some("Virtual Display Driver (MttVDD)")
    );
    assert!(evaluate_virtual_display_capability(
        mtt_online,
        &physical_only,
        |adapter| adapter.active
    ));
    Ok(())
}

#[test]
fn untracked_detach_preserves_active_headless_sessions() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend {
        headless: true,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let handle = port
        .acquire_headless_session(1920, 1080, 60)?
        .ok_or("headless display was not created")?;
    assert_eq!(
        port.acquire_headless_session(1920, 1080, 60)?,
        Some(handle.clone())
    );
    let result = port.detach_untracked_virtual_display(99, r"\\.\display2");
    assert_eq!(port.headless_session_ref_count()?, 2);
    assert_eq!(port.active_handles()?, vec![handle]);
    assert!(matches!(result, Err(AppError::InvalidState(_))));
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert!(backend.restored_snapshots.lock().unwrap().is_empty());
    assert_eq!(port.release_headless_session()?, None);
    let epoch = port
        .release_headless_session()?
        .ok_or("reclaim token was not generated")?;
    assert!(port.reclaim_headless_if_idle(epoch, 0)?);
    assert!(port.active_handles()?.is_empty());
    Ok(())
}

#[test]
fn occupied_headless_slot_cannot_be_reassigned() -> TestResult {
    use ghostdesk_infrastructure::VirtualDisplayMountMode;

    let backend = Arc::new(MockTopologyDriverBackend {
        headless: true,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let handle = port
        .acquire_headless_session(1920, 1080, 60)?
        .ok_or("headless primary display was not created")?;
    let spec = VirtualDisplaySpec::extend(0, 1920, 1080, 60);
    let result = port.attach_slot(0, spec, VirtualDisplayMountMode::Extended);
    assert_eq!(*backend.next_id.lock().unwrap(), 1);
    assert!(matches!(result, Err(AppError::Conflict(_))));
    assert_eq!(port.active_handles()?, vec![handle]);
    assert_eq!(port.headless_session_ref_count()?, 1);
    assert!(
        port.detach_untracked_virtual_display(1, r"\\.\DISPLAY2")
            .is_err()
    );
    Ok(())
}

#[test]
fn cloned_ports_share_slot_ownership_during_mount() -> TestResult {
    use ghostdesk_infrastructure::VirtualDisplayMountMode;

    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let spec = VirtualDisplaySpec::extend(0, 1920, 1080, 60);
    let workers = [port.clone(), port.clone()].map(|worker| {
        let start = barrier.clone();
        std::thread::spawn(move || {
            start.wait();
            worker.attach_slot(0, spec, VirtualDisplayMountMode::Extended)
        })
    });
    let results = workers.map(|worker| worker.join().expect("mount thread exited abnormally"));
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .any(|result| matches!(result, Err(AppError::Conflict(_))))
    );
    assert_eq!(*backend.next_id.lock().unwrap(), 1);
    port.detach_slot(0)?;
    port.attach_slot(0, spec, VirtualDisplayMountMode::Extended)?;
    assert_eq!(*backend.next_id.lock().unwrap(), 2);
    Ok(())
}

#[test]
fn untracked_detach_preserves_dedicated_and_reused_privacy_displays() -> TestResult {
    for manual_count in [0, 3] {
        let backend = Arc::new(MockTopologyDriverBackend::default());
        let port = SystemVirtualDisplayPort::with_backend(backend.clone());
        for slot in 0..manual_count {
            port.create_or_activate(VirtualDisplaySpec::extend(slot, 1920, 1080, 60))?;
        }
        let handle = port.acquire_privacy_takeover(1920, 1080, 60)?;
        let device = handle
            .device_name()
            .ok_or("missing privacy display device name")?;
        assert!(matches!(
            port.detach_untracked_virtual_display(99, device),
            Err(AppError::InvalidState(_))
        ));
        assert_eq!(port.privacy_takeover_ref_count()?, 1);
        assert!(port.active_handles()?.contains(&handle));
        assert!(backend.destroyed.lock().unwrap().is_empty());
        if manual_count > 0 {
            port.detach_untracked_virtual_display(99, r"\\.\DISPLAY3")?;
        }
        port.release_privacy_takeover()?;
        if manual_count > 0 {
            port.detach_untracked_virtual_display(99, device)?;
        }
        assert!(!port.active_handles()?.contains(&handle));
    }
    Ok(())
}

#[test]
fn tracked_detach_respects_privacy_borrow_until_release() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    for slot in 0..3 {
        port.create_or_activate(VirtualDisplaySpec::extend(slot, 1920, 1080, 60))?;
    }
    let borrowed = port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert!(matches!(
        port.restore_physical_topology(&borrowed),
        Err(AppError::InvalidState(_))
    ));
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert!(port.active_handles()?.contains(&borrowed));
    port.release_privacy_takeover()?;
    port.restore_physical_topology(&borrowed)?;
    assert!(!port.active_handles()?.contains(&borrowed));
    Ok(())
}

#[test]
fn untracked_detach_rejects_ambiguous_device_identity() {
    let backend = Arc::new(MockTopologyDriverBackend {
        virtual_display2_active: true,
        virtual_device_name: Some("cgdisplay:virtual:65537"),
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    for device in [r"\\.\DISPLAY1", "unknown", "cgdisplay:virtual:65537"] {
        assert!(matches!(
            port.detach_untracked_virtual_display(1, device),
            Err(AppError::InvalidState(_))
        ));
    }
    assert!(backend.destroyed.lock().unwrap().is_empty());
}

#[test]
fn unmatched_token_requires_confirmed_offline_device() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend {
        virtual_display2_active: true,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let active = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    for token in [
        r"slot=1;device=\\.\display2",
        r"device=\\.\DISPLAY3",
        r"device=\\.\DISPLAY1",
        "device=GhostDesk Virtual Display #1",
        "slot=0",
        "",
    ] {
        let stale = VirtualDisplayHandle::new(active.display_id, token);
        assert!(
            matches!(
                port.restore_physical_topology(&stale),
                Err(AppError::InvalidState(_))
            ),
            "{token:?}"
        );
    }
    assert_eq!(port.active_handles()?, vec![active.clone()]);
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert!(backend.restored_snapshots.lock().unwrap().is_empty());
    port.restore_physical_topology(&active)?;
    assert!(port.active_handles()?.is_empty());
    Ok(())
}

#[test]
fn unmatched_token_distinguishes_platform_alias_and_probe_failure_from_offline() {
    let mac = SystemVirtualDisplayPort::with_backend(Arc::new(MockTopologyDriverBackend {
        virtual_display2_active: true,
        virtual_device_name: Some("cgdisplay:virtual:65537"),
        ..Default::default()
    }));
    let alias = VirtualDisplayHandle::new(1, "slot=0;device=cgdisplay:65537");
    assert!(matches!(
        mac.restore_physical_topology(&alias),
        Err(AppError::InvalidState(_))
    ));

    let handle = VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2");
    let unavailable = SystemVirtualDisplayPort::with_backend(Arc::new(MockTopologyDriverBackend {
        fail_on_enumerate: true,
        ..Default::default()
    }));
    assert!(matches!(
        unavailable.restore_physical_topology(&handle),
        Err(AppError::InvalidState(_))
    ));
    let offline =
        SystemVirtualDisplayPort::with_backend(Arc::new(MockTopologyDriverBackend::default()));
    assert!(matches!(
        offline.restore_physical_topology(&handle),
        Err(AppError::NotFound(_))
    ));
}

#[test]
fn system_virtual_display_port_matches_rebound_handle_by_token() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());

    let handle_a = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    let handle_b = port.create_or_activate(VirtualDisplaySpec::extend(1, 2560, 1440, 60))?;
    assert_ne!(handle_a.token, handle_b.token);

    let mut rebound_b = handle_b.clone();
    rebound_b.display_id = handle_a.display_id;

    let unknown_same_id = VirtualDisplayHandle::with_slot_mode(
        handle_a.display_id,
        0,
        handle_a.mode,
        "slot=0;device=\\\\.\\DISPLAY999",
    );
    assert!(matches!(
        port.restore_physical_topology(&unknown_same_id),
        Err(AppError::NotFound(_))
    ));
    assert_eq!(port.active_handles()?.len(), 2);

    port.restore_physical_topology(&rebound_b)?;
    assert_eq!(port.active_handles()?, vec![handle_a.clone()]);
    let destroyed = backend
        .destroyed
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(destroyed, vec![handle_b.display_id]);
    Ok(())
}

#[test]
fn system_virtual_display_port_detaches_untracked_virtual_display_by_device_name() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend {
        virtual_display2_active: true,
        ..Default::default()
    });
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());

    let active_handle = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;

    assert!(matches!(
        port.detach_untracked_virtual_display(
            active_handle.display_id,
            "GhostDesk Virtual Display #1"
        ),
        Err(AppError::InvalidState(_))
    ));
    assert!(matches!(
        port.detach_untracked_virtual_display(active_handle.display_id, "\\\\.\\DISPLAY9"),
        Err(AppError::NotFound(_))
    ));
    assert_eq!(port.active_handles()?.len(), 1);

    port.detach_untracked_virtual_display(active_handle.display_id, "\\\\.\\DISPLAY3")?;
    assert_eq!(port.active_handles()?.len(), 1);
    let destroyed = backend
        .destroyed
        .lock()
        .map_err(|_| "mock lock poisoned")?
        .clone();
    assert_eq!(destroyed, vec![active_handle.display_id]);

    port.detach_untracked_virtual_display(99, "\\\\.\\DISPLAY2")?;
    assert!(port.active_handles()?.is_empty());
    Ok(())
}

#[test]
fn full_slots_conflict_before_driver_and_reuse_released_slot() -> TestResult {
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let spec = VirtualDisplaySpec::default();
    for slot in 0..3 {
        assert_eq!(port.create_or_activate(spec)?.slot, slot);
    }
    let snapshots = *backend.snapshot_calls.lock().unwrap();
    let error = port.create_or_activate(spec).unwrap_err();
    assert_eq!(*backend.next_id.lock().unwrap(), 3);
    assert!(
        matches!(&error, AppError::Conflict(reason) if reason.contains("slots are full")),
        "{error:?}"
    );
    assert_eq!(*backend.snapshot_calls.lock().unwrap(), snapshots);
    port.detach_slot(1)?;
    assert_eq!(port.create_or_activate(spec)?.slot, 1);
    assert_eq!(*backend.next_id.lock().unwrap(), 4);
    Ok(())
}

#[test]
fn full_slots_from_persisted_idd_only_conflict_before_driver() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(dir.path());
    let entries: Vec<_> = (0..3)
        .map(|slot| {
            serde_json::json!({
                "slot": slot,
                "protocol": "MttVdd",
                "driver_index": slot,
                "device_name": format!(r"\\.\DISPLAY{}", slot + 2),
                "mode": "Extended"
            })
        })
        .collect();
    let seeded = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "active_idd_slots": entries
    }))?;
    std::fs::write(&state_path, &seeded)?;
    let backend = Arc::new(MockTopologyDriverBackend::default());
    let port =
        SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), state_path.clone());
    let error = port
        .create_or_activate(VirtualDisplaySpec::default())
        .unwrap_err();
    assert_eq!(*backend.next_id.lock().unwrap(), 0);
    assert!(
        matches!(&error, AppError::Conflict(reason) if reason.contains("slots are full")),
        "{error:?}"
    );
    assert_eq!(*backend.snapshot_calls.lock().unwrap(), 0);
    assert_eq!(std::fs::read(&state_path)?, seeded);
    Ok(())
}

fn persisted_idd_only() -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "active_handles": [],
        "active_idd_slots": [
            {
                "slot": 0,
                "protocol": "MttVdd",
                "driver_index": 0,
                "device_name": "\\\\.\\DISPLAY2",
                "mode": "HeadlessPrimary"
            }
        ]
    })
}

fn idd_arrival_backend(physical_count: usize, old_online: bool) -> Arc<MockTopologyDriverBackend> {
    let mut snapshot = MockTopologyDriverBackend::sample_physical_snapshot();
    let old = &mut snapshot.entries[1];
    if old_online {
        old.active = true;
        old.width = 1920;
        old.height = 1080;
    }
    for index in 1..physical_count {
        let mut physical = snapshot.entries[0].clone();
        physical.primary = false;
        physical.device_name = format!(r"\\.\DISPLAY{}", index + 3);
        snapshot.entries.push(physical);
    }
    Arc::new(MockTopologyDriverBackend {
        mount_snapshot: Some(snapshot),
        virtual_display2_active: old_online,
        ..Default::default()
    })
}

#[test]
fn create_or_activate_skips_slot_occupied_only_in_persisted_idd_slots() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(dir.path());
    let mut seeded = persisted_idd_only();
    seeded["baseline_snapshot"] =
        serde_json::to_value(MockTopologyDriverBackend::sample_physical_snapshot())?;
    std::fs::write(&state_path, serde_json::to_vec(&seeded)?)?;
    let backend = idd_arrival_backend(1, true);
    let port =
        SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), state_path.clone());
    let attached = port.create_or_activate(VirtualDisplaySpec::extend(0, 1920, 1080, 60))?;
    assert_eq!(
        attached.slot, 1,
        "must advance to slot 1 rather than returning Conflict when slot 0 is occupied by persisted active_idd_slots"
    );

    assert_eq!(
        attached.device_name(),
        Some(r"\\.\DISPLAY3"),
        "driver received exclusion list {:?}",
        backend.claimed.lock().unwrap()
    );
    assert_eq!(backend.claimed.lock().unwrap()[0], [r"\\.\DISPLAY2"]);
    assert_eq!(port.active_handles()?, [attached]);
    port.detach_slot(1)?;
    assert_eq!(
        *backend.destroyed_devices.lock().unwrap(),
        [r"\\.\DISPLAY3"]
    );
    let mut live = backend.mount_snapshot.clone().unwrap();
    let mut new_display = live.entries[1].clone();
    new_display.device_name = r"\\.\DISPLAY3".to_owned();
    live.entries.push(new_display);
    let plan = ghostdesk_infrastructure::plan_topology_restore_preserving_virtuals(
        &backend.restored_snapshots.lock().unwrap()[0],
        &live,
        &backend.preserved_devices.lock().unwrap(),
    );
    let detached: Vec<_> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            ghostdesk_infrastructure::TopologyRestoreOp::DetachVirtual { device_name } => {
                Some(device_name.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(detached, [r"\\.\DISPLAY3"]);
    assert!(port.active_handles()?.is_empty());
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path)?)?;
    assert_eq!(disk["active_idd_slots"], seeded["active_idd_slots"]);
    assert_eq!(disk["active_handles"], seeded["active_handles"]);
    Ok(())
}

#[test]
fn persisted_idd_only_counts_toward_quota_when_live() -> TestResult {
    for online in [true, false] {
        let dir = tempfile::tempdir()?;
        let state_path = virtual_display_state_path(dir.path());
        std::fs::write(&state_path, serde_json::to_vec(&persisted_idd_only())?)?;
        let backend = idd_arrival_backend(4, online);
        let port =
            SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), state_path);
        let result = port.create_or_activate(VirtualDisplaySpec::default());
        if online {
            assert!(
                matches!(result, Err(AppError::InvalidState(reason)) if reason.contains("total limit"))
            );
            assert!(backend.claimed.lock().unwrap().is_empty());
            assert!(port.active_handles()?.is_empty());
        } else {
            assert_eq!(result?.slot, 1);
            assert_eq!(backend.claimed.lock().unwrap()[0], [r"\\.\DISPLAY2"]);
        }
    }
    Ok(())
}

#[test]
fn persisted_idd_claims_deduplicate_names_and_slots() -> TestResult {
    let dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(dir.path());
    let mut seeded = persisted_idd_only();
    seeded["active_handles"] = serde_json::json!([VirtualDisplayHandle::new(1, r"\\.\display2")]);
    let mut pending = seeded["active_idd_slots"][0].clone();
    pending["slot"] = serde_json::json!(1);
    pending["driver_index"] = serde_json::json!(1);
    pending["device_name"] = serde_json::json!("  ");
    seeded["active_idd_slots"]
        .as_array_mut()
        .unwrap()
        .push(pending);
    std::fs::write(&state_path, serde_json::to_vec(&seeded)?)?;
    let backend = idd_arrival_backend(3, true);
    let port = SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), state_path);
    let attached = port.create_or_activate(VirtualDisplaySpec::default())?;
    assert_eq!(attached.slot, 2);
    assert_eq!(attached.device_name(), Some(r"\\.\DISPLAY3"));
    assert_eq!(backend.claimed.lock().unwrap()[0], [r"\\.\display2"]);
    Ok(())
}
