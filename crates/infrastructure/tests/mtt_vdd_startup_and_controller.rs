//! @author kongweiguang

use std::{
    collections::VecDeque,
    error::Error,
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplaySpec},
};
use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayModeCandidate, IddDriverController, IddDriverProtocol,
    IddDriverTransport, InfraError, MttVddCcdPort, MttVddCountOutcome, MttVddDisplayEnumeratorPort,
    MttVddOpError, MttVddPnpDevice, MttVddPnpPort, MttVddPnpState, MttVddPool, MttVddPoolConfig,
    PluggedIddSlot, SystemVirtualDisplayPort, VirtualDisplayDiagKind, VirtualDisplayDiagnostic,
    VirtualDisplayDriverBackend, VirtualDisplayDriverKind, VirtualDisplayMountMode,
    should_fallback_after_plug_diagnostic, virtual_display_state_path,
};

type TestResult = Result<(), Box<dyn Error>>;

struct StartupBackend {
    busy_pool: Mutex<Option<Arc<MttVddPool>>>,
    destroyed: Mutex<Vec<String>>,
    unplugged: Mutex<Vec<u8>>,
    reset_idle_calls: AtomicUsize,
    recover_calls: AtomicUsize,
}

impl StartupBackend {
    fn new(busy_pool: Option<Arc<MttVddPool>>) -> Arc<Self> {
        Arc::new(Self {
            busy_pool: Mutex::new(busy_pool),
            destroyed: Mutex::new(Vec::new()),
            unplugged: Mutex::new(Vec::new()),
            reset_idle_calls: AtomicUsize::new(0),
            recover_calls: AtomicUsize::new(0),
        })
    }
}

impl VirtualDisplayDriverBackend for StartupBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(vec![DisplayAdapterInfo {
            device_name: r"\\.\DISPLAY1".to_owned(),
            device_string: "Test Physical".to_owned(),
            device_id: r"PCI\VEN_10DE".to_owned(),
            active: true,
            primary: true,
            mirroring_driver: false,
            detected_virtual_driver: None,
        }])
    }

    fn create_virtual_display(
        &self,
        _spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        Err(InfraError::VirtualDisplay {
            reason: "startup self-heal test double does not create displays".to_owned(),
        })
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        self.destroyed.lock().unwrap().push(handle.token.clone());
        Ok(())
    }

    fn unplug_persisted_idd_slots(&self, slots: &[PluggedIddSlot]) -> Result<(), InfraError> {
        self.unplugged
            .lock()
            .unwrap()
            .extend(slots.iter().map(|slot| slot.slot));
        Ok(())
    }

    fn mtt_reclamation_busy(&self) -> Result<bool, InfraError> {
        let guard = self.busy_pool.lock().unwrap();
        match guard.as_ref() {
            Some(pool) => pool
                .other_process_active()
                .map_err(|err| err.into_infra_error()),
            None => Ok(false),
        }
    }

    fn recover_pending_mtt_transaction(&self) -> Result<bool, InfraError> {
        self.recover_calls.fetch_add(1, Ordering::SeqCst);
        Ok(false)
    }

    fn reset_idle_managed_mtt(&self) -> Result<(), InfraError> {
        self.reset_idle_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct BusyPnp;

impl MttVddPnpPort for BusyPnp {
    fn enumerate_devices(&self) -> Result<Vec<MttVddPnpDevice>, MttVddOpError> {
        Ok(vec![MttVddPnpDevice {
            hardware_id: r"Root\MttVDD".to_owned(),
            state: MttVddPnpState::Enabled,
        }])
    }

    fn query_state(&self, _hardware_id: &str) -> Result<MttVddPnpState, MttVddOpError> {
        Ok(MttVddPnpState::Enabled)
    }

    fn set_enabled(&self, _hardware_id: &str, _enabled: bool) -> Result<(), MttVddOpError> {
        Err(MttVddOpError::PnpFailed(
            "busy-lock test double does not perform real PnP".to_owned(),
        ))
    }
}

struct BusyDisplays(Arc<Mutex<Vec<DisplayAdapterInfo>>>);

impl MttVddDisplayEnumeratorPort for BusyDisplays {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, MttVddOpError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn supported_modes(
        &self,
        _device_name: &str,
    ) -> Result<Vec<DisplayModeCandidate>, MttVddOpError> {
        Ok(vec![DisplayModeCandidate {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 32,
        }])
    }
}

struct BusyCcd(Arc<Mutex<Vec<DisplayAdapterInfo>>>);

impl MttVddCcdPort for BusyCcd {
    fn activate(
        &self,
        device_name: &str,
        _width: u32,
        _height: u32,
        _refresh_hz: u16,
        _mode: VirtualDisplayMountMode,
    ) -> Result<(), MttVddOpError> {
        let mut adapters = self.0.lock().unwrap();
        if let Some(adapter) = adapters
            .iter_mut()
            .find(|adapter| adapter.device_name.eq_ignore_ascii_case(device_name))
        {
            adapter.active = true;
        }
        Ok(())
    }

    fn detach(&self, _device_name: &str) -> Result<(), MttVddOpError> {
        Ok(())
    }
}

fn physical_display1() -> DisplayAdapterInfo {
    DisplayAdapterInfo {
        device_name: r"\\.\DISPLAY1".to_owned(),
        device_string: "Test Physical".to_owned(),
        device_id: r"PCI\VEN_10DE".to_owned(),
        active: true,
        primary: true,
        mirroring_driver: false,
        detected_virtual_driver: None,
    }
}

fn busy_mtt_adapter() -> DisplayAdapterInfo {
    DisplayAdapterInfo {
        device_name: r"\\.\DISPLAY2".to_owned(),
        device_string: "Virtual Display Driver (MttVDD)".to_owned(),
        device_id: r"Root\MttVDD\0000".to_owned(),
        active: false,
        primary: false,
        mirroring_driver: false,
        detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
    }
}

fn hold_mtt_shared_lock(
    dir: &tempfile::TempDir,
) -> Result<(Arc<MttVddPool>, Arc<MttVddPool>), Box<dyn Error>> {
    let xml = dir.path().join("vdd_settings.xml");
    fs::write(
        &xml,
        ghostdesk_infrastructure::render_mtt_vdd_settings_xml(1, None, None),
    )?;
    let adapters = Arc::new(Mutex::new(vec![physical_display1(), busy_mtt_adapter()]));
    let config = MttVddPoolConfig::new(&xml)
        .with_wait_timeout(Duration::from_millis(80))
        .with_poll_interval(Duration::from_millis(5));
    let pool = Arc::new(MttVddPool::new(
        config.clone(),
        Arc::new(BusyPnp),
        Arc::new(BusyDisplays(adapters.clone())),
        Arc::new(BusyCcd(adapters.clone())),
    ));
    let observer = Arc::new(MttVddPool::new(
        config,
        Arc::new(BusyPnp),
        Arc::new(BusyDisplays(adapters.clone())),
        Arc::new(BusyCcd(adapters)),
    ));
    let reused = pool
        .reuse_existing_output((1920, 1080, 60), VirtualDisplayMountMode::Extended, &[])?
        .expect("should reuse sole output and hold active lease");
    assert!(reused.reused);
    Ok((pool, observer))
}

#[test]
fn startup_self_heal_checks_cross_process_lock_before_touching_stale_record() -> TestResult {
    let lock_dir = tempfile::tempdir()?;
    let state_dir = tempfile::tempdir()?;
    let state_path = virtual_display_state_path(state_dir.path());
    let (pool, observer) = hold_mtt_shared_lock(&lock_dir)?;
    let stale = PluggedIddSlot {
        slot: 0,
        protocol: IddDriverProtocol::MttVdd,
        driver_index: 0,
        device_name: r"\\.\DISPLAY10".to_owned(),
        mode: VirtualDisplayMountMode::Extended,
    };
    fs::write(
        &state_path,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "active_idd_slots": [stale],
        }))?,
    )?;
    let before = fs::read(&state_path)?;
    let backend = StartupBackend::new(Some(observer));
    let port =
        SystemVirtualDisplayPort::with_backend_and_state_file(backend.clone(), state_path.clone());

    match port.service_worker_startup_self_heal() {
        Err(AppError::Conflict(_)) => {}
        other => panic!("must return Conflict when another process holds MttVDD, got: {other:?}"),
    }
    assert_eq!(
        fs::read(&state_path)?,
        before,
        "must not modify recovery file while busy"
    );
    assert!(backend.destroyed.lock().unwrap().is_empty());
    assert!(backend.unplugged.lock().unwrap().is_empty());
    assert_eq!(backend.recover_calls.load(Ordering::SeqCst), 0);
    assert_eq!(backend.reset_idle_calls.load(Ordering::SeqCst), 0);

    drop(pool);
    backend.busy_pool.lock().unwrap().take();
    port.service_worker_startup_self_heal()?;
    assert_eq!(backend.destroyed.lock().unwrap().len(), 1);
    assert_eq!(*backend.unplugged.lock().unwrap(), vec![0]);
    assert_eq!(backend.reset_idle_calls.load(Ordering::SeqCst), 0);
    assert!(
        !state_path.exists(),
        "stale recovery file should be deleted after cleanup"
    );
    Ok(())
}

#[test]
fn startup_self_heal_idle_resets_and_corrupt_state_is_preserved() -> TestResult {
    let idle_dir = tempfile::tempdir()?;
    let idle_path = virtual_display_state_path(idle_dir.path());
    let idle_backend = StartupBackend::new(None);
    let idle_port = SystemVirtualDisplayPort::with_backend_and_state_file(
        idle_backend.clone(),
        idle_path.clone(),
    );
    idle_port.service_worker_startup_self_heal()?;
    assert_eq!(idle_backend.recover_calls.load(Ordering::SeqCst), 1);
    assert_eq!(idle_backend.reset_idle_calls.load(Ordering::SeqCst), 1);
    assert!(!idle_path.exists());

    let corrupt_dir = tempfile::tempdir()?;
    let corrupt_path = virtual_display_state_path(corrupt_dir.path());
    let corrupt_bytes = b"{ not valid json";
    fs::write(&corrupt_path, corrupt_bytes)?;
    let corrupt_backend = StartupBackend::new(None);
    let corrupt_port = SystemVirtualDisplayPort::with_backend_and_state_file(
        corrupt_backend.clone(),
        corrupt_path.clone(),
    );
    assert!(corrupt_port.service_worker_startup_self_heal().is_err());
    assert_eq!(fs::read(&corrupt_path)?, corrupt_bytes);
    assert_eq!(corrupt_backend.reset_idle_calls.load(Ordering::SeqCst), 0);
    assert!(corrupt_backend.destroyed.lock().unwrap().is_empty());
    Ok(())
}

struct FakeControllerTransport {
    outcomes: Mutex<VecDeque<MttVddCountOutcome>>,
    rebindings: Mutex<Vec<(String, String)>>,
    attach_entered: Mutex<Option<Sender<()>>>,
    attach_release: Mutex<Option<Receiver<()>>>,
}

impl FakeControllerTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            outcomes: Mutex::new(VecDeque::new()),
            rebindings: Mutex::new(Vec::new()),
            attach_entered: Mutex::new(None),
            attach_release: Mutex::new(None),
        })
    }
}

fn not_available() -> VirtualDisplayDiagnostic {
    VirtualDisplayDiagnostic {
        kind: VirtualDisplayDiagKind::DriverNotInstalled,
        message: "test double does not implement this protocol".to_owned(),
        user_action_hint: String::new(),
    }
}

impl IddDriverTransport for FakeControllerTransport {
    fn mtt_attach_display(
        &self,
        _slot: u8,
        _count: u8,
        _gpu: Option<&ghostdesk_infrastructure::HardwareEncodeGpuBinding>,
        _requested_mode: Option<(u32, u32, u16)>,
        _mode: VirtualDisplayMountMode,
        _tracked_outputs: &[String],
    ) -> Result<MttVddCountOutcome, MttVddOpError> {
        if let Some(entered) = self.attach_entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        if let Some(release) = self.attach_release.lock().unwrap().take() {
            let _ = release.recv();
        }
        self.outcomes.lock().unwrap().pop_front().ok_or_else(|| {
            MttVddOpError::PipeUnavailable("no scripted transaction outcome".to_owned())
        })
    }

    fn mtt_release_display(
        &self,
        _remaining_count: u8,
        _gpu: Option<&ghostdesk_infrastructure::HardwareEncodeGpuBinding>,
        _tracked_outputs: &[String],
        _target_device: Option<&str>,
    ) -> Result<MttVddCountOutcome, MttVddOpError> {
        self.outcomes.lock().unwrap().pop_front().ok_or_else(|| {
            MttVddOpError::PipeUnavailable("no scripted transaction outcome".to_owned())
        })
    }

    fn take_mtt_rebindings(&self) -> Result<Vec<(String, String)>, MttVddOpError> {
        Ok(std::mem::take(&mut *self.rebindings.lock().unwrap()))
    }

    fn probe_encode_gpu(&self) -> Option<ghostdesk_infrastructure::HardwareEncodeGpuBinding> {
        None
    }

    fn parsec_add_display(&self) -> Result<u16, VirtualDisplayDiagnostic> {
        Err(not_available())
    }

    fn parsec_remove_display(&self, _driver_index: u16) -> Result<(), VirtualDisplayDiagnostic> {
        Ok(())
    }

    fn parsec_ping_keepalive(&self) -> Result<(), VirtualDisplayDiagnostic> {
        Ok(())
    }

    fn amyuni_set_slot(&self, _slot: u8, _plug_in: bool) -> Result<(), VirtualDisplayDiagnostic> {
        Err(not_available())
    }
}

#[test]
fn controller_releases_state_lock_across_attach_and_propagates_rebindings() -> TestResult {
    let transport = FakeControllerTransport::new();
    transport
        .outcomes
        .lock()
        .unwrap()
        .push_back(MttVddCountOutcome {
            applied_count: 1,
            activated_device: Some(r"\\.\DISPLAY2".to_owned()),
            reused: false,
            rebound: Vec::new(),
            outputs: vec![r"\\.\DISPLAY2".to_owned()],
        });
    transport
        .outcomes
        .lock()
        .unwrap()
        .push_back(MttVddCountOutcome {
            applied_count: 2,
            activated_device: Some(r"\\.\DISPLAY5".to_owned()),
            reused: false,
            rebound: vec![(r"\\.\DISPLAY2".to_owned(), r"\\.\DISPLAY3".to_owned())],
            outputs: vec![r"\\.\DISPLAY3".to_owned(), r"\\.\DISPLAY5".to_owned()],
        });
    let controller = Arc::new(IddDriverController::with_transport(transport.clone()));
    assert!(
        controller
            .plug_in_slot(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
            .map_err(|err| err.message)?
            .0
            == IddDriverProtocol::MttVdd
    );
    assert!(
        controller
            .bind_slot_device_name(0, r"\\.\DISPLAY2")
            .expect("bind")
    );

    let (protocol, index, outcome) = controller
        .plug_in_slot_with_outcome(1, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .map_err(|err| err.message)?;
    assert_eq!(protocol, IddDriverProtocol::MttVdd);
    assert_eq!(index, 1);
    assert_eq!(outcome.as_ref().map(|done| done.applied_count), Some(2));
    let slots = controller
        .active_slots_and_heartbeat()
        .expect("active slots")
        .0;
    assert_eq!(slots.len(), 2);
    assert_eq!(
        slots
            .iter()
            .find(|slot| slot.slot == 0)
            .map(|slot| slot.device_name.as_str()),
        Some(r"\\.\DISPLAY3")
    );
    assert_eq!(
        controller.take_device_rebindings().expect("rebindings"),
        vec![(r"\\.\DISPLAY2".to_owned(), r"\\.\DISPLAY3".to_owned())]
    );
    assert!(
        controller
            .take_device_rebindings()
            .expect("rebindings")
            .is_empty()
    );

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *transport.attach_entered.lock().unwrap() = Some(entered_tx);
    *transport.attach_release.lock().unwrap() = Some(release_rx);
    transport
        .outcomes
        .lock()
        .unwrap()
        .push_back(MttVddCountOutcome {
            applied_count: 3,
            activated_device: Some(r"\\.\DISPLAY6".to_owned()),
            reused: false,
            rebound: Vec::new(),
            outputs: vec![
                r"\\.\DISPLAY3".to_owned(),
                r"\\.\DISPLAY5".to_owned(),
                r"\\.\DISPLAY6".to_owned(),
            ],
        });
    let attach_controller = controller.clone();
    let attach_thread = std::thread::spawn(move || {
        attach_controller.plug_in_slot(2, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
    });
    entered_rx.recv_timeout(Duration::from_secs(2))?;
    let query_controller = controller.clone();
    let (query_tx, query_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let slots = query_controller
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0;
        let _ = query_tx.send(slots.len());
    });
    let count = query_rx.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(count, 2, "status query should not wait on transport I/O");
    release_tx.send(())?;
    assert!(attach_thread.join().is_ok_and(|result| result.is_ok()));
    assert_eq!(
        controller
            .active_slots_and_heartbeat()
            .expect("active slots")
            .0
            .len(),
        3
    );
    Ok(())
}

struct BlackoutBackend;

impl VirtualDisplayDriverBackend for BlackoutBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(Vec::new())
    }

    fn create_virtual_display(
        &self,
        _spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        Ok(VirtualDisplayHandle::new(1, r"slot=0;device=\\.\DISPLAY2"))
    }

    fn destroy_virtual_display(&self, _handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        Err(InfraError::WouldBlackout {
            reason: "sole active MttVDD display, refusing detach".to_owned(),
        })
    }
}

#[test]
fn headless_reclaim_would_blackout_is_kept_alive_without_false_error() -> TestResult {
    let port = SystemVirtualDisplayPort::with_backend(Arc::new(BlackoutBackend));
    let handle = port
        .acquire_headless_session(1920, 1080, 60)?
        .expect("should create headless primary virtual display");
    let epoch = port
        .release_headless_session()?
        .expect("releasing last session should return reclaim epoch");
    assert!(!port.reclaim_headless_if_idle(epoch, 0)?);
    assert_eq!(port.active_handles()?, vec![handle]);
    Ok(())
}

struct BusyFallbackTransport {
    parsec_calls: AtomicUsize,
    amyuni_calls: AtomicUsize,
}

impl IddDriverTransport for BusyFallbackTransport {
    fn mtt_attach_display(
        &self,
        _slot: u8,
        _count: u8,
        _gpu: Option<&ghostdesk_infrastructure::HardwareEncodeGpuBinding>,
        _requested_mode: Option<(u32, u32, u16)>,
        _mode: VirtualDisplayMountMode,
        _tracked_outputs: &[String],
    ) -> Result<MttVddCountOutcome, MttVddOpError> {
        Err(MttVddOpError::Busy(
            "Process A holds exclusive MttVDD active lease".to_owned(),
        ))
    }

    fn mtt_release_display(
        &self,
        _remaining_count: u8,
        _gpu: Option<&ghostdesk_infrastructure::HardwareEncodeGpuBinding>,
        _tracked_outputs: &[String],
        _target_device: Option<&str>,
    ) -> Result<MttVddCountOutcome, MttVddOpError> {
        Err(MttVddOpError::Busy(
            "Process A holds exclusive MttVDD active lease".to_owned(),
        ))
    }

    fn probe_encode_gpu(&self) -> Option<ghostdesk_infrastructure::HardwareEncodeGpuBinding> {
        None
    }

    fn parsec_add_display(&self) -> Result<u16, VirtualDisplayDiagnostic> {
        self.parsec_calls.fetch_add(1, Ordering::SeqCst);
        Err(not_available())
    }

    fn parsec_remove_display(&self, _driver_index: u16) -> Result<(), VirtualDisplayDiagnostic> {
        Ok(())
    }

    fn parsec_ping_keepalive(&self) -> Result<(), VirtualDisplayDiagnostic> {
        Ok(())
    }

    fn amyuni_set_slot(&self, _slot: u8, _plug_in: bool) -> Result<(), VirtualDisplayDiagnostic> {
        self.amyuni_calls.fetch_add(1, Ordering::SeqCst);
        Err(not_available())
    }
}

#[test]
fn busy_mtt_error_propagates_without_hijacking_other_virtual_adapters() -> TestResult {
    let transport = Arc::new(BusyFallbackTransport {
        parsec_calls: AtomicUsize::new(0),
        amyuni_calls: AtomicUsize::new(0),
    });
    let controller = IddDriverController::with_transport(transport.clone());
    let diag = controller
        .plug_in_slot_with_outcome(0, 1920, 1080, 60, VirtualDisplayMountMode::Extended)
        .expect_err("Busy must fail explicitly");
    assert_eq!(diag.kind, VirtualDisplayDiagKind::DriverBusy);
    assert_eq!(transport.parsec_calls.load(Ordering::SeqCst), 0);
    assert_eq!(transport.amyuni_calls.load(Ordering::SeqCst), 0);
    assert!(should_fallback_after_plug_diagnostic(
        VirtualDisplayDiagKind::DriverNotInstalled
    ));
    for kind in [
        VirtualDisplayDiagKind::DriverBusy,
        VirtualDisplayDiagKind::WouldBlackout,
        VirtualDisplayDiagKind::DriverFailed,
        VirtualDisplayDiagKind::ElevationRequired,
        VirtualDisplayDiagKind::DriverHandshakeTimeout,
        VirtualDisplayDiagKind::DisplayModeRejected,
        VirtualDisplayDiagKind::SlotLimitExceeded,
    ] {
        assert!(!should_fallback_after_plug_diagnostic(kind));
    }
    Ok(())
}
