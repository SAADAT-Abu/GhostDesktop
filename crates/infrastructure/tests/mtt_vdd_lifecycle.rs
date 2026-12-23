//! @author kongweiguang

use std::{
    collections::{HashMap, VecDeque},
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayModeCandidate, MttVddCcdPort, MttVddCountOutcome,
    MttVddDisplayEnumeratorPort, MttVddIdleOutcome, MttVddOpError, MttVddPnpDevice, MttVddPnpPort,
    MttVddPnpState, MttVddPool, MttVddPoolConfig, VirtualDisplayDriverKind,
    VirtualDisplayMountMode, parse_mtt_vdd_settings_count, patch_mtt_vdd_settings_xml_with_mode,
    read_mtt_vdd_settings_xml, reconcile_mtt_output_names, render_mtt_vdd_settings_xml,
    write_mtt_vdd_settings_xml,
};

type TestResult = Result<(), Box<dyn Error>>;

#[cfg(windows)]
fn set_file_readonly(path: &Path, readonly: bool) -> TestResult {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, SetFileAttributesW,
        },
        core::PCWSTR,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let attrs = if readonly {
        FILE_ATTRIBUTE_READONLY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), attrs) }?;
    Ok(())
}

#[cfg(not(windows))]
fn set_file_readonly(path: &Path, readonly: bool) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(if readonly { 0o444 } else { 0o644 });
    fs::set_permissions(path, perms)?;
    Ok(())
}

const DISPLAY1: &str = r"\\.\DISPLAY1";
const DISPLAY2: &str = r"\\.\DISPLAY2";
const DISPLAY3: &str = r"\\.\DISPLAY3";
const DISPLAY4: &str = r"\\.\DISPLAY4";
const DISPLAY5: &str = r"\\.\DISPLAY5";

const TEMPLATE_WITH_COMMENT: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<!-- mttvdd test template keep -->\n\
<vdd_settings>\n\
  <monitors>\n\
    <count>0</count>\n\
  </monitors>\n\
  <gpu>\n\
    <friendlyname>Test GPU</friendlyname>\n\
  </gpu>\n\
  <options>\n\
    <CustomEdid>true</CustomEdid>\n\
  </options>\n\
</vdd_settings>\n";

fn physical_adapter(name: &str, active: bool) -> DisplayAdapterInfo {
    DisplayAdapterInfo {
        device_name: name.to_owned(),
        device_string: "Test Physical GPU".to_owned(),
        device_id: r"PCI\VEN_10DE&DEV_0000".to_owned(),
        active,
        primary: active,
        mirroring_driver: false,
        detected_virtual_driver: None,
    }
}

fn mtt_adapter(name: &str, active: bool) -> DisplayAdapterInfo {
    DisplayAdapterInfo {
        device_name: name.to_owned(),
        device_string: "Virtual Display Driver (MttVDD)".to_owned(),
        device_id: r"Root\MttVDD\0000".to_owned(),
        active,
        primary: false,
        mirroring_driver: false,
        detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
    }
}

fn mode_candidate(width: u32, height: u32, refresh_hz: u16) -> DisplayModeCandidate {
    DisplayModeCandidate {
        width,
        height,
        refresh_hz,
        bits_per_pel: 32,
    }
}

struct FakeState {
    xml_path: PathBuf,
    pnp: Mutex<MttVddPnpState>,
    physical: Mutex<Vec<DisplayAdapterInfo>>,
    mtt: Mutex<Vec<DisplayAdapterInfo>>,
    supported: Mutex<HashMap<String, Vec<DisplayModeCandidate>>>,
    enable_script: Mutex<VecDeque<Vec<String>>>,
    events: Mutex<Vec<String>>,
    fail_enable: AtomicBool,
    fail_disable: AtomicBool,
    fail_activate: AtomicBool,
    fail_detach: AtomicBool,
    fail_detach_on: Mutex<Option<String>>,
    fail_enumerate_after_activate: AtomicBool,
    activated_since_enumerate: AtomicBool,
}

impl FakeState {
    fn new(
        xml_path: PathBuf,
        pnp: MttVddPnpState,
        physical: Vec<DisplayAdapterInfo>,
        mtt: Vec<DisplayAdapterInfo>,
    ) -> Arc<Self> {
        Arc::new(Self {
            xml_path,
            pnp: Mutex::new(pnp),
            physical: Mutex::new(physical),
            mtt: Mutex::new(mtt),
            supported: Mutex::new(HashMap::new()),
            enable_script: Mutex::new(VecDeque::new()),
            events: Mutex::new(Vec::new()),
            fail_enable: AtomicBool::new(false),
            fail_disable: AtomicBool::new(false),
            fail_activate: AtomicBool::new(false),
            fail_detach: AtomicBool::new(false),
            fail_detach_on: Mutex::new(None),
            fail_enumerate_after_activate: AtomicBool::new(false),
            activated_since_enumerate: AtomicBool::new(false),
        })
    }

    fn adapters(&self) -> Vec<DisplayAdapterInfo> {
        let mut adapters = self.physical.lock().unwrap().clone();
        adapters.extend(self.mtt.lock().unwrap().clone());
        adapters
    }

    fn push_enable_script(&self, names: &[&str]) {
        self.enable_script
            .lock()
            .unwrap()
            .push_back(names.iter().map(|name| (*name).to_owned()).collect());
    }

    fn set_modes(&self, device: &str, modes: &[(u32, u32, u16)]) {
        self.supported.lock().unwrap().insert(
            device.to_owned(),
            modes
                .iter()
                .map(|(width, height, refresh)| mode_candidate(*width, *height, *refresh))
                .collect(),
        );
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn pnp_state(&self) -> MttVddPnpState {
        *self.pnp.lock().unwrap()
    }

    fn set_fail_detach_on(&self, device: Option<&str>) {
        *self.fail_detach_on.lock().unwrap() = device.map(str::to_owned);
    }
}

struct FakePnp(Arc<FakeState>);

impl MttVddPnpPort for FakePnp {
    fn enumerate_devices(&self) -> Result<Vec<MttVddPnpDevice>, MttVddOpError> {
        let state = self.0.pnp_state();
        if state == MttVddPnpState::Missing {
            return Ok(Vec::new());
        }
        Ok(vec![MttVddPnpDevice {
            hardware_id: r"Root\MttVDD".to_owned(),
            state,
        }])
    }

    fn query_state(&self, hardware_id: &str) -> Result<MttVddPnpState, MttVddOpError> {
        if hardware_id.eq_ignore_ascii_case(r"Root\MttVDD") {
            Ok(self.0.pnp_state())
        } else {
            Err(MttVddOpError::PnpFailed(format!(
                "unknown hardware ID: {hardware_id}"
            )))
        }
    }

    fn set_enabled(&self, hardware_id: &str, enabled: bool) -> Result<(), MttVddOpError> {
        if !hardware_id.eq_ignore_ascii_case(r"Root\MttVDD") {
            return Err(MttVddOpError::PnpFailed(format!(
                "unknown hardware ID: {hardware_id}"
            )));
        }
        if enabled {
            self.0.events.lock().unwrap().push("pnp:enable".to_owned());
            if self.0.fail_enable.load(Ordering::SeqCst) {
                return Err(MttVddOpError::PnpFailed(
                    "simulated PnP enable failure".to_owned(),
                ));
            }
            let names = match self.0.enable_script.lock().unwrap().pop_front() {
                Some(script) => script,
                None => {
                    let count = read_mtt_vdd_settings_xml(&self.0.xml_path)
                        .ok()
                        .flatten()
                        .and_then(|xml| parse_mtt_vdd_settings_count(&xml).ok())
                        .unwrap_or(0);
                    (0..count)
                        .map(|index| format!(r"\\.\DISPLAY{}", index + 2))
                        .collect()
                }
            };
            {
                let mut mtt = self.0.mtt.lock().unwrap();
                mtt.clear();
                for name in names {
                    mtt.push(mtt_adapter(&name, false));
                }
            }
            *self.0.pnp.lock().unwrap() = MttVddPnpState::Enabled;
            Ok(())
        } else {
            self.0.events.lock().unwrap().push("pnp:disable".to_owned());
            if self.0.fail_disable.load(Ordering::SeqCst) {
                return Err(MttVddOpError::PnpFailed(
                    "simulated PnP disable failure".to_owned(),
                ));
            }
            self.0.mtt.lock().unwrap().clear();
            *self.0.pnp.lock().unwrap() = MttVddPnpState::Disabled;
            Ok(())
        }
    }
}

struct FakeDisplays(Arc<FakeState>);

impl MttVddDisplayEnumeratorPort for FakeDisplays {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, MttVddOpError> {
        if self.0.fail_enumerate_after_activate.load(Ordering::SeqCst)
            && self
                .0
                .activated_since_enumerate
                .swap(false, Ordering::SeqCst)
        {
            return Err(MttVddOpError::IoFailure(
                "simulated post-activation display adapter enumeration failure".to_owned(),
            ));
        }
        Ok(self.0.adapters())
    }

    fn supported_modes(
        &self,
        device_name: &str,
    ) -> Result<Vec<DisplayModeCandidate>, MttVddOpError> {
        if let Some(modes) = self.0.supported.lock().unwrap().get(device_name) {
            return Ok(modes.clone());
        }
        Ok(vec![
            mode_candidate(1920, 1080, 60),
            mode_candidate(2560, 1440, 60),
        ])
    }
}

struct FakeCcd(Arc<FakeState>);

impl MttVddCcdPort for FakeCcd {
    fn activate(
        &self,
        device_name: &str,
        width: u32,
        height: u32,
        refresh_hz: u16,
        _mode: VirtualDisplayMountMode,
    ) -> Result<(), MttVddOpError> {
        self.0.events.lock().unwrap().push(format!(
            "ccd:activate:{device_name}:{width}x{height}@{refresh_hz}"
        ));
        if self.0.fail_activate.load(Ordering::SeqCst) {
            return Err(MttVddOpError::PnpFailed(
                "simulated CCD activation failure".to_owned(),
            ));
        }
        let mut mtt = self.0.mtt.lock().unwrap();
        let Some(adapter) = mtt
            .iter_mut()
            .find(|adapter| adapter.device_name.eq_ignore_ascii_case(device_name))
        else {
            return Err(MttVddOpError::PnpFailed(format!(
                "simulated CCD target output does not exist: {device_name}"
            )));
        };
        adapter.active = true;
        self.0
            .activated_since_enumerate
            .store(true, Ordering::SeqCst);
        Ok(())
    }

    fn detach(&self, device_name: &str) -> Result<(), MttVddOpError> {
        self.0
            .events
            .lock()
            .unwrap()
            .push(format!("ccd:detach:{device_name}"));
        let targeted_failure = self
            .0
            .fail_detach_on
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|target| target.eq_ignore_ascii_case(device_name));
        if self.0.fail_detach.load(Ordering::SeqCst) || targeted_failure {
            return Err(MttVddOpError::PnpFailed(
                "simulated CCD detach failure".to_owned(),
            ));
        }
        let mut mtt = self.0.mtt.lock().unwrap();
        if let Some(adapter) = mtt
            .iter_mut()
            .find(|adapter| adapter.device_name.eq_ignore_ascii_case(device_name))
        {
            adapter.active = false;
        }
        Ok(())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    xml_path: PathBuf,
    lock_path: PathBuf,
    recovery_path: PathBuf,
    state: Arc<FakeState>,
    pool: Arc<MttVddPool>,
}

impl Fixture {
    fn new(
        xml: Option<&str>,
        pnp: MttVddPnpState,
        physical: Vec<DisplayAdapterInfo>,
        mtt: Vec<DisplayAdapterInfo>,
    ) -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let xml_path = dir.path().join("vdd_settings.xml");
        let lock_path = dir.path().join("mttvdd.lock");
        let recovery_path = dir.path().join("mttvdd.recovery.json");
        if let Some(xml) = xml {
            fs::write(&xml_path, xml)?;
        }
        let state = FakeState::new(xml_path.clone(), pnp, physical, mtt);
        let config = MttVddPoolConfig::new(&xml_path)
            .with_lock_path(&lock_path)
            .with_wait_timeout(Duration::from_millis(150))
            .with_poll_interval(Duration::from_millis(5));
        let pool = Arc::new(MttVddPool::new(
            config,
            Arc::new(FakePnp(state.clone())),
            Arc::new(FakeDisplays(state.clone())),
            Arc::new(FakeCcd(state.clone())),
        ));
        Ok(Self {
            _dir: dir,
            xml_path,
            lock_path,
            recovery_path,
            state,
            pool,
        })
    }

    fn second_pool(&self) -> Arc<MttVddPool> {
        let config = MttVddPoolConfig::new(&self.xml_path)
            .with_lock_path(&self.lock_path)
            .with_wait_timeout(Duration::from_millis(150))
            .with_poll_interval(Duration::from_millis(5));
        Arc::new(MttVddPool::new(
            config,
            Arc::new(FakePnp(self.state.clone())),
            Arc::new(FakeDisplays(self.state.clone())),
            Arc::new(FakeCcd(self.state.clone())),
        ))
    }

    fn xml(&self) -> String {
        fs::read_to_string(&self.xml_path).unwrap_or_default()
    }
}

#[test]
fn lifecycle_0_to_1_1_to_2_2_to_1_1_to_0_physical() -> TestResult {
    let fixture = Fixture::new(
        Some(TEMPLATE_WITH_COMMENT),
        MttVddPnpState::Disabled,
        vec![physical_adapter(DISPLAY1, true)],
        Vec::new(),
    )?;
    fixture.state.push_enable_script(&[DISPLAY2]);
    fixture.state.push_enable_script(&[DISPLAY3, DISPLAY4]);
    fixture.state.push_enable_script(&[DISPLAY5]);

    let first = fixture.pool.attach_display(
        1,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[],
    )?;
    assert_eq!(first.applied_count, 1);
    assert_eq!(first.activated_device.as_deref(), Some(DISPLAY2));
    assert!(!first.reused);
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 1);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(fixture.xml().contains("<!-- mttvdd test template keep -->"));
    assert!(fixture.xml().contains("<CustomEdid>true</CustomEdid>"));
    assert!(fixture.second_pool().other_process_active()?);

    let second = fixture.pool.attach_display(
        2,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[DISPLAY2.to_owned()],
    )?;
    assert_eq!(second.applied_count, 2);
    assert_eq!(second.activated_device.as_deref(), Some(DISPLAY4));
    assert_eq!(
        second.rebound,
        vec![(DISPLAY2.to_owned(), DISPLAY3.to_owned())]
    );
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 2);
    let after_scale: Vec<String> = fixture
        .state
        .events()
        .into_iter()
        .filter(|event| event.starts_with("pnp:"))
        .collect();
    assert_eq!(after_scale, vec!["pnp:enable", "pnp:disable", "pnp:enable"]);

    let third = fixture.pool.detach_display(
        1,
        None,
        &[DISPLAY3.to_owned(), DISPLAY4.to_owned()],
        Some(DISPLAY4),
    )?;
    assert_eq!(third.applied_count, 1);
    assert_eq!(third.activated_device, None);
    assert_eq!(
        third.rebound,
        vec![(DISPLAY3.to_owned(), DISPLAY5.to_owned())]
    );
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 1);
    let events = fixture.state.events();
    let detach_display4 = events
        .iter()
        .position(|event| event == "ccd:detach:\\\\.\\DISPLAY4")
        .expect("should CCD-detach DISPLAY4");
    let last_disable = events
        .iter()
        .rposition(|event| event == "pnp:disable")
        .expect("count change should restart PnP");
    assert!(
        detach_display4 < last_disable,
        "CCD detach must happen before PnP restart"
    );

    let fourth = fixture
        .pool
        .detach_display(0, None, &[DISPLAY5.to_owned()], Some(DISPLAY5))?;
    assert_eq!(fourth.applied_count, 0);
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 0);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    assert!(!fixture.pool.other_process_active()?);
    assert!(fixture.xml().contains("<!-- mttvdd test template keep -->"));
    let events = fixture.state.events();
    let detach_display5 = events
        .iter()
        .position(|event| event == "ccd:detach:\\\\.\\DISPLAY5")
        .expect("should CCD-detach DISPLAY5");
    let final_disable = events
        .iter()
        .rposition(|event| event == "pnp:disable")
        .expect("should disable PnP");
    assert!(detach_display5 < final_disable);
    Ok(())
}

#[test]
fn exact_mode_reuse_avoids_xml_and_pnp_restart() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(1, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, false)],
    )?;
    fixture.state.set_modes(DISPLAY2, &[(1920, 1080, 60)]);

    let outcome = fixture
        .pool
        .reuse_existing_output((1920, 1080, 60), VirtualDisplayMountMode::Extended, &[])?
        .expect("sole unused output with exact mode support should be reused");
    assert_eq!(
        outcome,
        MttVddCountOutcome {
            applied_count: 1,
            activated_device: Some(DISPLAY2.to_owned()),
            reused: true,
            rebound: Vec::new(),
            outputs: vec![DISPLAY2.to_owned()],
        }
    );
    assert_eq!(fixture.xml(), xml, "reuse path must not rewrite XML");
    assert!(
        fixture
            .state
            .events()
            .iter()
            .all(|event| !event.starts_with("pnp:")),
        "reuse path must not trigger PnP enable/disable/restart"
    );
    assert_eq!(
        fixture.state.events(),
        vec!["ccd:activate:\\\\.\\DISPLAY2:1920x1080@60"]
    );
    assert!(fixture.second_pool().other_process_active()?);

    let second = fixture.second_pool();
    match second.reuse_existing_output((1920, 1080, 60), VirtualDisplayMountMode::Extended, &[]) {
        Err(MttVddOpError::Busy(_)) => {}
        other => panic!("reuse while active lease is held must return Busy, got: {other:?}"),
    }

    let xml_two = render_mtt_vdd_settings_xml(2, None, None);
    let scale_fixture = Fixture::new(
        Some(&xml_two),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, true), mtt_adapter(DISPLAY3, false)],
    )?;
    scale_fixture.state.set_modes(DISPLAY3, &[(2560, 1440, 60)]);
    let scaled = scale_fixture.pool.attach_display(
        2,
        None,
        Some((2560, 1440, 60)),
        VirtualDisplayMountMode::Extended,
        &[DISPLAY2.to_owned()],
    )?;
    assert!(scaled.reused);
    assert_eq!(scaled.activated_device.as_deref(), Some(DISPLAY3));
    assert_eq!(scale_fixture.xml(), xml_two);
    assert!(
        scale_fixture
            .state
            .events()
            .iter()
            .all(|event| !event.starts_with("pnp:"))
    );

    let unsupported_fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, false)],
    )?;
    unsupported_fixture
        .state
        .set_modes(DISPLAY2, &[(1280, 720, 60)]);
    assert_eq!(
        unsupported_fixture.pool.reuse_existing_output(
            (1920, 1080, 60),
            VirtualDisplayMountMode::Extended,
            &[]
        )?,
        None
    );
    Ok(())
}

#[test]
fn shared_locks_allow_concurrent_shared_and_block_exclusive_mutations() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(1, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, false)],
    )?;

    let pool_a = fixture.second_pool();
    let reused = pool_a
        .reuse_existing_output((1920, 1080, 60), VirtualDisplayMountMode::Extended, &[])?
        .expect("should reuse DISPLAY2");
    assert_eq!(reused.activated_device.as_deref(), Some(DISPLAY2));
    assert!(!pool_a.other_process_active()?);
    let pool_b = fixture.second_pool();
    assert!(pool_b.other_process_active()?);

    match pool_b.reuse_existing_output((1920, 1080, 60), VirtualDisplayMountMode::Extended, &[]) {
        Err(MttVddOpError::Busy(_)) => {}
        other => panic!("reuse while active lease is held must return Busy, got: {other:?}"),
    }
    match pool_b.attach_display(
        2,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[],
    ) {
        Err(MttVddOpError::Busy(_)) => {}
        other => panic!(
            "exclusive transaction while shared lock is held must return Busy, got: {other:?}"
        ),
    }
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 1);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);

    let events_before = fixture.state.events();
    match pool_b.detach_display(0, None, &[DISPLAY2.to_owned()], Some(DISPLAY2)) {
        Err(MttVddOpError::Busy(_)) => {}
        other => panic!(
            "last-display reclaim while active lease is held must return Busy, got: {other:?}"
        ),
    }
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 1);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert_eq!(
        fixture.state.events(),
        events_before,
        "Busy path must not perform CCD detach or PnP toggle"
    );

    drop(pool_a);
    assert!(!fixture.pool.other_process_active()?);
    let outcome = pool_b.detach_display(0, None, &[DISPLAY2.to_owned()], Some(DISPLAY2))?;
    assert_eq!(outcome.applied_count, 0);
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 0);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    Ok(())
}

#[test]
fn headless_detach_and_idle_reclaim_keep_driver_alive_count_one() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(1, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        Vec::new(),
        vec![mtt_adapter(DISPLAY2, true)],
    )?;

    match fixture
        .pool
        .detach_display(0, None, &[DISPLAY2.to_owned()], Some(DISPLAY2))
    {
        Err(MttVddOpError::WouldBlackout(_)) => {}
        other => panic!("headless last-display reclaim must return WouldBlackout, got: {other:?}"),
    }
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 1);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(
        fixture
            .state
            .events()
            .iter()
            .all(|event| !event.starts_with("pnp:")),
        "anti-blackout rejection path must not trigger PnP toggle"
    );
    assert!(
        fixture
            .state
            .events()
            .iter()
            .all(|event| !event.starts_with("ccd:detach")),
        "anti-blackout rejection must return before any CCD detach"
    );
    assert!(fixture.second_pool().other_process_active()?);

    let idle_fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        Vec::new(),
        vec![mtt_adapter(DISPLAY2, true)],
    )?;
    assert_eq!(
        idle_fixture.pool.reclaim_idle()?,
        MttVddIdleOutcome::KeptAliveHeadless
    );
    assert_eq!(parse_mtt_vdd_settings_count(&idle_fixture.xml())?, 1);
    assert_eq!(idle_fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(idle_fixture.second_pool().other_process_active()?);
    Ok(())
}

#[test]
fn headless_detach_zero_when_mtt_already_disabled_converges_without_blackout() -> TestResult {
    let xml_zero = render_mtt_vdd_settings_xml(0, None, None);
    for state in [MttVddPnpState::Disabled, MttVddPnpState::Missing] {
        let fixture = Fixture::new(
            Some(&xml_zero),
            state,
            Vec::new(),
            vec![mtt_adapter(DISPLAY2, false)],
        )?;
        let outcome = fixture.pool.detach_display(0, None, &[], Some(DISPLAY2))?;
        assert_eq!(outcome.applied_count, 0);
        assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 0);
        assert_eq!(fixture.state.pnp_state(), state);
        assert!(!fixture.recovery_path.exists());
        assert!(!fixture.pool.other_process_active()?);
        let events = fixture.state.events();
        assert!(
            events
                .iter()
                .all(|event| !event.starts_with("pnp:") && !event.starts_with("ccd:")),
            "convergence from non-enabled state must not touch PnP or CCD: {events:?}"
        );
    }
    Ok(())
}

#[test]
fn pnp_enable_failure_rolls_back_without_journal() -> TestResult {
    let fixture = Fixture::new(
        Some(TEMPLATE_WITH_COMMENT),
        MttVddPnpState::Disabled,
        vec![physical_adapter(DISPLAY1, true)],
        Vec::new(),
    )?;
    fixture.state.fail_enable.store(true, Ordering::SeqCst);

    match fixture.pool.attach_display(
        1,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[],
    ) {
        Err(MttVddOpError::PnpFailed(_)) => {}
        other => panic!("PnP enable failure must return PnpFailed, got: {other:?}"),
    }
    assert_eq!(fixture.xml(), TEMPLATE_WITH_COMMENT);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    assert!(
        !fixture.recovery_path.exists(),
        "successful rollback should remove recovery journal"
    );
    assert!(!fixture.pool.other_process_active()?);
    Ok(())
}

#[test]
fn wait_timeout_rolls_back_and_preserves_original_config() -> TestResult {
    let template = render_mtt_vdd_settings_xml(1, None, None);
    let fixture = Fixture::new(
        Some(&template),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, true)],
    )?;
    fixture.state.push_enable_script(&[]);
    match fixture.pool.attach_display(
        2,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[DISPLAY2.to_owned(), DISPLAY3.to_owned()],
    ) {
        Err(MttVddOpError::Timeout(_)) => {}
        other => panic!("no outputs after enable must return Timeout, got: {other:?}"),
    }
    assert_eq!(
        fixture.xml(),
        template,
        "XML must be restored to original bytes after rollback"
    );
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(!fixture.recovery_path.exists());
    assert!(!fixture.pool.other_process_active()?);
    Ok(())
}

#[test]
fn ccd_activation_failure_rolls_back_pnp_and_xml() -> TestResult {
    let fixture = Fixture::new(
        Some(TEMPLATE_WITH_COMMENT),
        MttVddPnpState::Disabled,
        vec![physical_adapter(DISPLAY1, true)],
        Vec::new(),
    )?;
    fixture.state.push_enable_script(&[DISPLAY2]);
    fixture.state.fail_activate.store(true, Ordering::SeqCst);
    match fixture.pool.attach_display(
        1,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[],
    ) {
        Err(MttVddOpError::PnpFailed(_)) => {}
        other => panic!("CCD activation failure must return an explicit error, got: {other:?}"),
    }
    assert_eq!(fixture.xml(), TEMPLATE_WITH_COMMENT);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    assert!(!fixture.recovery_path.exists());
    let events = fixture.state.events();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("pnp:"))
            .cloned()
            .collect::<Vec<_>>(),
        vec!["pnp:enable", "pnp:disable"],
        "rollback must restore PnP to original Disabled state"
    );
    Ok(())
}

#[test]
fn rollback_pnp_failure_preserves_record_until_recover_pending() -> TestResult {
    let fixture = Fixture::new(
        Some(TEMPLATE_WITH_COMMENT),
        MttVddPnpState::Disabled,
        vec![physical_adapter(DISPLAY1, true)],
        Vec::new(),
    )?;
    fixture.state.push_enable_script(&[DISPLAY2]);
    fixture.state.fail_activate.store(true, Ordering::SeqCst);
    fixture.state.fail_disable.store(true, Ordering::SeqCst);

    match fixture.pool.attach_display(
        1,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[],
    ) {
        Err(MttVddOpError::RollbackPending(_)) => {}
        other => panic!("rollback PnP disable failure must return RollbackPending, got: {other:?}"),
    }
    assert!(
        fixture.recovery_path.exists(),
        "rollback failure must keep recovery journal"
    );
    assert!(
        fixture.pool.pending_recovery().is_some(),
        "must not clear pending recovery record in pool after RollbackPending"
    );
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 0);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(!fixture.pool.other_process_active()?);

    fixture.state.fail_disable.store(false, Ordering::SeqCst);
    assert!(fixture.pool.recover_pending()?);
    assert_eq!(fixture.xml(), TEMPLATE_WITH_COMMENT);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    assert!(!fixture.recovery_path.exists());
    assert!(!fixture.pool.recover_pending()?);
    Ok(())
}

#[test]
fn reuse_post_activation_enumeration_failure_keeps_owner_lease() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(1, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, false)],
    )?;
    fixture.state.set_modes(DISPLAY2, &[(1920, 1080, 60)]);
    fixture
        .state
        .fail_enumerate_after_activate
        .store(true, Ordering::SeqCst);
    match fixture.pool.reuse_existing_output(
        (1920, 1080, 60),
        VirtualDisplayMountMode::Extended,
        &[],
    ) {
        Err(MttVddOpError::IoFailure(_)) => {}
        other => panic!(
            "post-activation enumeration failure must return an explicit error, got: {other:?}"
        ),
    }
    assert_eq!(fixture.xml(), xml);
    assert!(
        fixture
            .state
            .events()
            .iter()
            .all(|event| !event.starts_with("pnp:"))
    );
    assert!(
        fixture.second_pool().other_process_active()?,
        "active lease must be kept to protect the display even if enumeration fails after CCD activation"
    );
    Ok(())
}

#[test]
fn lock_io_failure_during_active_lease_returns_explicit_error_and_keeps_protection() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(1, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, false)],
    )?;
    fixture.state.set_modes(DISPLAY2, &[(1920, 1080, 60)]);
    fixture
        .pool
        .reuse_existing_output((1920, 1080, 60), VirtualDisplayMountMode::Extended, &[])?
        .expect("should reuse DISPLAY2");
    let events_before = fixture.state.events();

    set_file_readonly(&fixture.lock_path, true)?;
    #[cfg(not(windows))]
    let gate_path = fixture.lock_path.with_extension("lock.gate");
    #[cfg(not(windows))]
    set_file_readonly(&gate_path, true)?;
    let result = fixture
        .pool
        .detach_display(0, None, &[DISPLAY2.to_owned()], Some(DISPLAY2));
    set_file_readonly(&fixture.lock_path, false)?;
    #[cfg(not(windows))]
    set_file_readonly(&gate_path, false)?;

    match result {
        Err(MttVddOpError::ElevationRequired(_)) | Err(MttVddOpError::IoFailure(_)) => {}
        Err(MttVddOpError::Busy(_)) => {
            panic!("lock I/O failure must not be silently classified as ordinary Busy")
        }
        other => panic!("lock I/O failure must report an explicit error, got: {other:?}"),
    }
    assert_eq!(fixture.state.events(), events_before);
    assert_eq!(parse_mtt_vdd_settings_count(&fixture.xml())?, 1);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(
        fixture.second_pool().other_process_active()?,
        "failed transaction entry must not drop an already-held active lease"
    );
    Ok(())
}

#[test]
fn recovery_journal_supports_near_1mib_xml_and_patch_over_limit_is_rejected() -> TestResult {
    let padding = "x\n".repeat(500_000);
    let big_template = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<vdd_settings>\n  <monitors>\n    <count>0</count>\n  </monitors>\n  <!--{padding}-->\n  <resolutions>\n    <resolution>\n      <width>1920</width>\n      <height>1080</height>\n      <refresh_rate>60</refresh_rate>\n    </resolution>\n  </resolutions>\n</vdd_settings>\n"
    );
    assert!(big_template.len() < 1024 * 1024);
    let fixture = Fixture::new(
        Some(&big_template),
        MttVddPnpState::Disabled,
        vec![physical_adapter(DISPLAY1, true)],
        Vec::new(),
    )?;
    fixture.state.push_enable_script(&[DISPLAY2]);
    fixture.state.fail_activate.store(true, Ordering::SeqCst);
    fixture.state.fail_disable.store(true, Ordering::SeqCst);
    match fixture.pool.attach_display(
        1,
        None,
        Some((1920, 1080, 60)),
        VirtualDisplayMountMode::Extended,
        &[],
    ) {
        Err(MttVddOpError::RollbackPending(_)) => {}
        other => panic!("rollback failure must return RollbackPending, got: {other:?}"),
    }
    assert!(fixture.recovery_path.exists());
    assert!(
        fixture.pool.pending_recovery().is_some(),
        "pending recovery record must be retained after RollbackPending regardless of active lease"
    );
    assert!(
        fs::metadata(&fixture.recovery_path)?.len() > 1024 * 1024,
        "recovery journal JSON embedding near-1 MiB XML must exceed legacy 1 MiB XML read limit"
    );
    fixture.state.fail_disable.store(false, Ordering::SeqCst);
    assert!(fixture.pool.recover_pending()?);
    assert_eq!(fixture.xml(), big_template);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    assert!(!fixture.recovery_path.exists());

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("vdd_settings.xml");
    let head = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<vdd_settings>\n  <monitors>\n    <count>1</count>\n  </monitors>\n  <resolutions>\n    <resolution>\n      <width>1920</width>\n      <height>1080</height>\n      <refresh_rate>60</refresh_rate>\n    </resolution>\n  </resolutions>\n  <!--";
    let tail = "-->\n</vdd_settings>\n";
    let target_len = 1024 * 1024 - 40;
    let near = format!(
        "{head}{}{tail}",
        "x".repeat(target_len - head.len() - tail.len())
    );
    assert_eq!(near.len(), target_len);
    fs::write(&path, &near)?;
    assert!(patch_mtt_vdd_settings_xml_with_mode(&near, 1, Some((1728, 1080, 120))).is_err());
    match write_mtt_vdd_settings_xml(&path, 1, None, Some((1728, 1080, 120))) {
        Err(MttVddOpError::IoFailure(_)) => {}
        other => panic!("patch exceeding 1 MiB must be explicitly rejected, got: {other:?}"),
    }
    assert_eq!(fs::read_to_string(&path)?, near);
    Ok(())
}

#[test]
fn reconcile_names_exact_positional_mapping_and_attach_rejects_zero() -> TestResult {
    assert_eq!(
        reconcile_mtt_output_names(
            &[
                r"\\.\DISPLAY2".to_owned(),
                r"\\.\DISPLAY3".to_owned(),
                r"\\.\DISPLAY4".to_owned()
            ],
            &[
                r"\\.\DISPLAY3".to_owned(),
                r"\\.\DISPLAY2".to_owned(),
                r"\\.\DISPLAY4".to_owned()
            ]
        ),
        vec![
            (r"\\.\DISPLAY2".to_owned(), r"\\.\DISPLAY3".to_owned()),
            (r"\\.\DISPLAY3".to_owned(), r"\\.\DISPLAY2".to_owned()),
        ]
    );
    let fixture = Fixture::new(
        Some(TEMPLATE_WITH_COMMENT),
        MttVddPnpState::Disabled,
        vec![physical_adapter(DISPLAY1, true)],
        Vec::new(),
    )?;
    match fixture
        .pool
        .attach_display(0, None, None, VirtualDisplayMountMode::Extended, &[])
    {
        Err(MttVddOpError::IoFailure(_)) => {}
        other => panic!("target count 0 must not write XML or enable driver, got: {other:?}"),
    }
    assert_eq!(fixture.xml(), TEMPLATE_WITH_COMMENT);
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Disabled);
    assert!(!Path::new(&fixture.lock_path).exists() || !fixture.pool.other_process_active()?);
    Ok(())
}

#[test]
fn journal_write_failure_aborts_before_any_ccd_detach() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(1, None, None);
    for use_idle_reclaim in [false, true] {
        let fixture = Fixture::new(
            Some(&xml),
            MttVddPnpState::Enabled,
            vec![physical_adapter(DISPLAY1, true)],
            vec![mtt_adapter(DISPLAY2, true)],
        )?;
        fs::create_dir_all(&fixture.recovery_path)?;
        let result = if use_idle_reclaim {
            fixture
                .pool
                .reclaim_idle()
                .map(|_| MttVddIdleOutcome::Disabled)
        } else {
            fixture
                .pool
                .detach_display(0, None, &[DISPLAY2.to_owned()], Some(DISPLAY2))
                .map(|outcome| {
                    if outcome.applied_count == 0 {
                        MttVddIdleOutcome::Disabled
                    } else {
                        MttVddIdleOutcome::AlreadyIdle
                    }
                })
        };
        assert!(
            result.is_err(),
            "recovery journal write failure must return an explicit error"
        );
        assert!(
            fixture
                .state
                .events()
                .iter()
                .all(|event| !event.starts_with("ccd:detach")),
            "must never perform CCD detach before recovery journal is persisted: {:?}",
            fixture.state.events()
        );
        assert_eq!(
            fixture.xml(),
            xml,
            "XML must remain unchanged when no display is detached"
        );
        assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    }
    Ok(())
}

#[test]
fn mid_loop_detach_failure_rolls_back_snapshot_and_cleans_journal() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(2, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, true), mtt_adapter(DISPLAY3, true)],
    )?;
    fixture.state.set_fail_detach_on(Some(DISPLAY3));

    match fixture.pool.reclaim_idle() {
        Err(MttVddOpError::PnpFailed(reason))
            if reason.contains("simulated CCD detach failure") => {}
        other => panic!("mid-loop detach failure must return original PnP error, got: {other:?}"),
    }
    assert_eq!(
        fixture.xml(),
        xml,
        "rollback must restore pre-operation XML bytes"
    );
    assert_eq!(fixture.state.pnp_state(), MttVddPnpState::Enabled);
    assert!(
        !fixture.recovery_path.exists(),
        "successful rollback must clean up recovery journal without leaving dangling records"
    );
    assert!(fixture.pool.pending_recovery().is_none());
    let events = fixture.state.events();
    let first_detach = events
        .iter()
        .position(|event| event == "ccd:detach:\\\\.\\DISPLAY2")
        .expect("should have detached first output");
    let failed_detach = events
        .iter()
        .position(|event| event == "ccd:detach:\\\\.\\DISPLAY3")
        .expect("should have attempted to detach second output");
    let rollback_restart = events
        .iter()
        .rposition(|event| event == "pnp:enable")
        .expect("failed detach rollback must restart PnP to restore snapshot");
    assert!(first_detach < failed_detach);
    assert!(
        failed_detach < rollback_restart,
        "rollback must occur after detach failure: {events:?}"
    );
    assert!(
        events.iter().any(|event| event == "pnp:disable"),
        "enabled snapshot rollback must disable then re-enable PnP to restore display config"
    );
    Ok(())
}

#[test]
fn targeted_detach_failure_rolls_back_journal_and_preserves_snapshot() -> TestResult {
    let xml = render_mtt_vdd_settings_xml(2, None, None);
    let fixture = Fixture::new(
        Some(&xml),
        MttVddPnpState::Enabled,
        vec![physical_adapter(DISPLAY1, true)],
        vec![mtt_adapter(DISPLAY2, true), mtt_adapter(DISPLAY3, true)],
    )?;
    fixture.state.set_fail_detach_on(Some(DISPLAY2));

    match fixture.pool.detach_display(
        1,
        None,
        &[DISPLAY2.to_owned(), DISPLAY3.to_owned()],
        Some(DISPLAY2),
    ) {
        Err(MttVddOpError::PnpFailed(reason))
            if reason.contains("simulated CCD detach failure") => {}
        other => panic!("targeted detach failure must return original error, got: {other:?}"),
    }
    assert_eq!(fixture.xml(), xml);
    assert!(!fixture.recovery_path.exists());
    assert!(fixture.pool.pending_recovery().is_none());
    let events = fixture.state.events();
    assert!(
        events.iter().any(|event| event == "pnp:enable"),
        "targeted detach failure rollback must restart PnP to restore display: {events:?}"
    );
    Ok(())
}
