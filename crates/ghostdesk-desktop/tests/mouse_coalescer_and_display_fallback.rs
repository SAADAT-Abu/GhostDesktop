//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Utc;
use ghostdesk_application::{
    AUTO_VIRTUAL_DISPLAY_SLOT, AppError, AuthMethod, CodecCapabilities, DefaultHostAuthVerifier,
    DisplayDescriptor, FileTransferService, HostPlatformCapabilities, HostSessionConfig,
    HostSessionOrchestrator, KeyState, MouseButton, ReliableInputEvent, RemotePowerAction,
    ShutdownDeadline, SystemControlKind, ViewerConnectRequest,
    host::host_orchestrator::DisplayEnumerator,
    ports::{
        media::{
            DisplayInfo, InputInjector, VirtualDisplayHandle, VirtualDisplayPort,
            VirtualDisplaySpec,
        },
        system::HostPowerControlPort,
        transport::TransportEndpoint,
    },
};
use ghostdesk_desktop::{
    acceptance_capturer::AcceptanceDesktopCapturer,
    host_control_os::{
        PHYSICAL_DISPLAY_FALLBACK_USER_HINT, execute_input_elevation_with,
        is_physical_display_mode_mismatch,
    },
    host_service::{HostRuntimeDeps, HostRuntimeService},
    session_bridge::{CoalescedMouseEvent, DesktopSessionBridge, MouseMoveCoalescer},
    shared_peer::current_device_os,
    viewer_pumps::should_activate_uac_warning_for_rejection,
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{
    AccessMode, AccessPolicy, SessionPhase, StreamProfile, VideoCodecKind, VirtualDisplayMode,
};
use ghostdesk_infrastructure::{
    HostServiceRuntimeState, InfraError, PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE,
};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use ghostdesk_ui::{SessionCommandBridge, SystemControlAck};
use tempfile::TempDir;

fn h264_software_caps() -> CodecCapabilities {
    CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264],
        supports_opus_audio: false,
        prefers_constrained_baseline: true,
        ..CodecCapabilities::default()
    }
}

const REAL_UIPI_DENIED_REASON: &str = "SendInput blocked by system UIPI (possible UAC secure desktop, screenshot overlay, or elevated administrator window)";
const REAL_UIPI_WIRE_FULL_TEXT: &str = "Permission limited: SendInput blocked by system UIPI (possible UAC secure desktop, screenshot overlay, or elevated administrator window)";
/// Alternative UIPI rejection phrasing without the "Permission limited" prefix.
const ALT_UIPI_WIRE_FULL_TEXT: &str =
    "Permission denied: SendInput blocked by system UIPI (UAC secure desktop or elevated window)";

struct TinyInjector {
    simulate_uipi: Arc<AtomicBool>,
}

impl InputInjector for TinyInjector {
    fn inject_reliable(&mut self, ev: &ReliableInputEvent) -> Result<(), AppError> {
        if !matches!(ev, ReliableInputEvent::ReleaseAllModifiers)
            && self.simulate_uipi.load(Ordering::Acquire)
        {
            return Err(AppError::PermissionDenied(
                REAL_UIPI_DENIED_REASON.to_owned(),
            ));
        }
        Ok(())
    }
    fn inject_mouse_move(&mut self, _: u16, _: u16, _: u16) -> Result<(), AppError> {
        Ok(())
    }
    fn inject_mouse_relative(&mut self, _: i16, _: i16) -> Result<(), AppError> {
        Ok(())
    }
    fn release_all_modifiers(&mut self) -> Result<(), AppError> {
        Ok(())
    }
}

#[test]
fn mouse_coalescer_overwrites_absolute_preserves_final_stop_point_and_clears_before_click() {
    let coalescer = MouseMoveCoalescer::new();
    assert_eq!(coalescer.try_pop(), None);
    for step in 1..=500u16 {
        coalescer.push_absolute(0, step * 100, step * 80);
    }
    let expected = CoalescedMouseEvent::Absolute {
        display_id: 0,
        x_norm: 50_000,
        y_norm: 40_000,
    };
    assert_eq!(coalescer.try_pop(), Some(expected));
    assert_eq!(coalescer.try_pop(), None);

    coalescer.push_absolute(1, 12_345, 54_321);
    coalescer.clear_pending_absolute();
    assert_eq!(coalescer.try_pop(), None);
}

#[tokio::test]
async fn mouse_coalescer_accumulates_high_speed_relative_deltas_into_i16_chunks_without_loss() {
    let coalescer = Arc::new(MouseMoveCoalescer::new());
    coalescer.push_relative(0, 0);
    assert_eq!(coalescer.try_pop(), None);

    coalescer.push_relative(30_000, -25_000);
    coalescer.push_relative(30_000, -25_000);
    coalescer.push_relative(20_000, 0);
    coalescer.push_absolute(0, 9_999, 8_888);
    coalescer.clear_pending_absolute();

    let (mut sum_dx, mut sum_dy, mut chunks) = (0i32, 0i32, 0usize);
    while let Some(ev) = coalescer.try_pop() {
        match ev {
            CoalescedMouseEvent::Relative { dx, dy } => {
                sum_dx += i32::from(dx);
                sum_dy += i32::from(dy);
                chunks += 1;
            }
            CoalescedMouseEvent::Absolute { .. } => {
                panic!("cleared absolute position must not be popped")
            }
        }
    }
    assert_eq!((chunks, sum_dx, sum_dy), (3, 80_000, -50_000));

    let c_bg = Arc::clone(&coalescer);
    let waiter = tokio::spawn(async move { (c_bg.recv().await, c_bg.recv().await) });
    tokio::task::yield_now().await;
    coalescer.push_relative(-420, 315);
    tokio::time::sleep(Duration::from_millis(20)).await;
    coalescer.close();

    let (first, after_close) = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("coalescer finish")
        .expect("join waiter");
    assert_eq!(
        first,
        Some(CoalescedMouseEvent::Relative { dx: -420, dy: 315 })
    );
    assert_eq!(after_close, None);
}

#[test]
fn execute_input_elevation_covers_non_windows_already_running_install_and_uac_cancel() {
    assert!(is_physical_display_mode_mismatch(
        "Required capability not supported: physical_display_mode_mismatch (physical display only supports 2240x1400)"
    ));
    assert!(!PHYSICAL_DISPLAY_FALLBACK_USER_HINT.contains(PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE));
    assert!(should_activate_uac_warning_for_rejection(Some(
        REAL_UIPI_WIRE_FULL_TEXT
    )));
    assert!(should_activate_uac_warning_for_rejection(Some(
        ALT_UIPI_WIRE_FULL_TEXT
    )));
    assert!(!should_activate_uac_warning_for_rejection(Some(
        "View-only sessions cannot request enabling the host elevated system service"
    )));
    assert!(!should_activate_uac_warning_for_rejection(Some(
        "Failed to enable the host elevated system service: insufficient system control permission: user cancelled the administrator permission prompt (UAC)"
    )));

    let state_of = |on: bool| {
        if on {
            HostServiceRuntimeState::Running
        } else {
            HostServiceRuntimeState::NotInstalled
        }
    };
    let no_uac = || panic!("UAC must not be triggered");
    assert!(execute_input_elevation_with(false, || Ok(state_of(false)), no_uac).is_err());
    let already = execute_input_elevation_with(true, || Ok(state_of(true)), no_uac).unwrap();
    assert!(already.contains("system service is already running"));

    let (installed_flag, install_calls) = (AtomicBool::new(false), AtomicUsize::new(0));
    let installed_ok = execute_input_elevation_with(
        true,
        || Ok(state_of(installed_flag.load(Ordering::Acquire))),
        || {
            install_calls.fetch_add(1, Ordering::SeqCst);
            installed_flag.store(true, Ordering::Release);
            Ok(())
        },
    )
    .expect("install ok");
    assert_eq!(install_calls.load(Ordering::SeqCst), 1);
    assert!(installed_ok.contains("installed and started"));

    let cancel_uac = || {
        Err(InfraError::PermissionDenied {
            action: "launch_elevated_host_driver_setup",
            reason: "User cancelled the administrator permission prompt (UAC)".to_owned(),
        })
    };
    let err_msg = execute_input_elevation_with(true, || Ok(state_of(false)), cancel_uac)
        .expect_err("uac cancelled should fail");
    assert!(err_msg.contains("UAC"));
}

struct PhysicalLimitPowerControl;

impl HostPowerControlPort for PhysicalLimitPowerControl {
    fn capabilities(&self) -> HostPlatformCapabilities {
        HostPlatformCapabilities {
            supports_display_mode_switch: true,
            supports_virtual_display: true,
            ..HostPlatformCapabilities::default()
        }
    }
    fn execute_power_action(&self, _: RemotePowerAction) -> Result<(), AppError> {
        Ok(())
    }
    fn set_privacy_screen(&self, _: bool) -> Result<(), AppError> {
        Ok(())
    }
    fn set_input_locked(&self, _: bool) -> Result<(), AppError> {
        Ok(())
    }
    fn set_host_audio_muted(&self, _: bool) -> Result<(), AppError> {
        Ok(())
    }
    fn set_display_mode(&self, _: u16, w: u32, h: u32, _: u16) -> Result<(), AppError> {
        if w == 2240 && h == 1400 {
            return Ok(());
        }
        Err(AppError::from(InfraError::Unsupported {
            feature: PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE,
            reason: format!("Physical display does not support {w}x{h}"),
        }))
    }
}

#[derive(Default)]
struct RecordingVirtualDisplayPort {
    specs: Mutex<Vec<VirtualDisplaySpec>>,
    visible: Mutex<Vec<DisplayInfo>>,
    restores: AtomicUsize,
}

impl RecordingVirtualDisplayPort {
    fn with_physical_panel() -> Arc<Self> {
        let port = Self::default();
        port.visible
            .lock()
            .expect("visible lock")
            .push(physical_panel());
        Arc::new(port)
    }

    fn enumerate(&self) -> Vec<DisplayInfo> {
        self.visible.lock().expect("visible lock").clone()
    }
}

fn physical_panel() -> DisplayInfo {
    DisplayInfo {
        id: 0,
        name: "Physical Panel".to_owned(),
        width: 2240,
        height: 1400,
        refresh_hz: 60,
        is_primary: true,
        scale_percent: 100,
        dpi_scale_percent: 100,
        ..DisplayInfo::default()
    }
}

impl VirtualDisplayPort for RecordingVirtualDisplayPort {
    fn create_or_activate(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, AppError> {
        self.specs.lock().expect("specs lock").push(spec);
        let device = "GhostDesk Super Screen".to_owned();
        let mut visible = self.visible.lock().expect("visible lock");
        let next_id = visible
            .iter()
            .map(|display| display.id + 1)
            .max()
            .unwrap_or(0);
        if spec.make_primary {
            for display in visible.iter_mut() {
                display.is_primary = false;
            }
        }
        visible.push(DisplayInfo {
            id: next_id,
            name: device.clone(),
            width: spec.width,
            height: spec.height,
            refresh_hz: spec.refresh_hz,
            is_primary: spec.make_primary,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
            ..DisplayInfo::default()
        });
        Ok(VirtualDisplayHandle::with_slot_mode(
            next_id,
            spec.slot,
            spec.mode,
            format!("slot={};device={device}", spec.slot),
        ))
    }

    fn restore_physical_topology(&self, handle: &VirtualDisplayHandle) -> Result<(), AppError> {
        self.restores.fetch_add(1, Ordering::SeqCst);
        let Some(device) = handle.device_name() else {
            return Ok(());
        };
        self.visible
            .lock()
            .expect("visible lock")
            .retain(|display| !display.is_virtual || !display.name.eq_ignore_ascii_case(device));
        Ok(())
    }

    fn restore_all(&self) -> Result<(), AppError> {
        self.restores.fetch_add(1, Ordering::SeqCst);
        self.visible
            .lock()
            .expect("visible lock")
            .retain(|display| !display.is_virtual);
        Ok(())
    }
}

struct DesktopLoopbackHarness {
    _temp: TempDir,
    host_ep: Arc<IrohTransportEndpoint>,
    viewer_ep: Arc<IrohTransportEndpoint>,
    host_svc: Arc<HostRuntimeService>,
    host_orch: Arc<HostSessionOrchestrator>,
    viewer: Arc<LiveViewerSession>,
    bridge: Arc<DesktopSessionBridge>,
    simulate_uipi: Arc<AtomicBool>,
}

impl DesktopLoopbackHarness {
    async fn start(
        vdd_port: Option<Arc<dyn VirtualDisplayPort>>,
        display_enumerator: Option<DisplayEnumerator>,
        access_mode: AccessMode,
    ) -> Self {
        let temp = TempDir::new().expect("tempdir");
        let rt = tokio::runtime::Handle::current();
        let host_ep = Arc::new(
            IrohTransportEndpoint::bind(EndpointConfig::loopback())
                .await
                .expect("bind host"),
        );
        let viewer_ep = Arc::new(
            IrohTransportEndpoint::bind(EndpointConfig::loopback())
                .await
                .expect("bind viewer"),
        );
        let host_config = HostSessionConfig {
            host_name: "fallback-desktop-host".to_owned(),
            host_os: current_device_os(),
            capabilities: h264_software_caps(),
            displays: vec![DisplayDescriptor {
                id: 0,
                name: "Physical Panel".to_owned(),
                width: 2240,
                height: 1400,
                refresh_hz: 60,
                is_primary: true,
                scale_percent: 100,
                dpi_scale_percent: 100,
                ..DisplayDescriptor::default()
            }],
            default_profile: StreamProfile::balanced(),
        };
        let policy = AccessPolicy {
            default_access_mode: access_mode,
            ..AccessPolicy::default()
        };
        let auth = Arc::new(DefaultHostAuthVerifier);
        let cap_info = match &display_enumerator {
            Some(enumerate) => enumerate(),
            None => vec![AcceptanceDesktopCapturer::display_info(320, 240)],
        };
        let host_orch = HostSessionOrchestrator::new(policy, host_config, auth, vdd_port).unwrap();
        let host_orch = match display_enumerator {
            Some(enumerate) => host_orch.with_display_enumerator(enumerate),
            None => host_orch,
        };
        let host_orch = Arc::new(host_orch);
        let pin = host_orch
            .rotate_temporary_pin([2, 4, 6, 8, 1, 3, 5, 7], Utc::now(), 300, false)
            .expect("pin");

        let ft = Arc::new(FileTransferService::new());
        let mut deps = HostRuntimeDeps::production(
            Arc::clone(&host_ep),
            Arc::clone(&host_orch),
            Arc::clone(&ft),
            None,
            cap_info,
            temp.path().join("dl"),
        );
        deps.system_control = Arc::new(PhysicalLimitPowerControl);
        deps.prefer_hardware_encoder = false;
        deps.prefer_vram_zero_copy = false;
        deps.enable_audio_capture = false;
        deps.use_paired_capture_and_input = false;
        let simulate_uipi = Arc::new(AtomicBool::new(false));
        let uipi_for_inj = Arc::clone(&simulate_uipi);
        deps.capturer_builder =
            Arc::new(|_, _| Ok(Box::new(AcceptanceDesktopCapturer::new(320, 240))));
        deps.injector_builder = Arc::new(move |_| {
            Ok(Box::new(TinyInjector {
                simulate_uipi: Arc::clone(&uipi_for_inj),
            }))
        });
        let host_svc = HostRuntimeService::start(&rt, deps);

        let viewer = LiveViewerSession::create(ViewerSessionInit {
            device_name: "fallback-desktop-host".to_owned(),
            runtime: rt,
            endpoint: Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
            request: ViewerConnectRequest {
                target: host_ep.local_peer_address().expect("host addr"),
                device_id: None,
                access_mode,
                profile: StreamProfile::balanced(),
                auth_method: AuthMethod::TemporaryPin,
                credential: pin.code().as_bytes().to_vec(),
                capabilities: h264_software_caps(),
                client_name: "fallback-viewer".to_owned(),
                client_os: current_device_os(),
            },
            file_transfer: ft,
            clipboard: None,
            diagnostics_dir: temp.path().to_path_buf(),
            prefer_hardware_decoder: false,
            enable_audio_playback: false,
        })
        .expect("create viewer");
        let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(8));
        let snap = viewer.connect_and_start(deadline).await.expect("connect");
        assert_eq!(snap.phase, SessionPhase::Streaming);
        let bridge = DesktopSessionBridge::new(Arc::clone(&viewer));
        Self {
            _temp: temp,
            host_ep,
            viewer_ep,
            host_svc,
            host_orch,
            viewer,
            bridge,
            simulate_uipi,
        }
    }

    async fn wait_for_ack(&self, expected_kind: SystemControlKind) -> SystemControlAck {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(ack) = self
                .bridge
                .poll_system_control_acks()
                .into_iter()
                .find(|a| a.action == expected_kind)
            {
                return ack;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {expected_kind:?} ack"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn teardown(self) {
        let sd = ShutdownDeadline::from_timeout(Duration::from_secs(4));
        let _ = self.viewer.disconnect_and_stop("test done", sd).await;
        self.host_svc.shutdown(sd).await.expect("shutdown host_svc");
        self.viewer_ep.shutdown(sd.as_instant()).await.expect("vep");
        self.host_ep.shutdown(sd.as_instant()).await.expect("hep");
    }
}

#[tokio::test]
async fn desktop_host_set_display_mode_mismatch_falls_back_to_super_screen_or_clean_chinese_hint() {
    let kind_elev = SystemControlKind::InputElevationRequired;
    let h_a = DesktopLoopbackHarness::start(None, None, AccessMode::FullControl).await;
    h_a.bridge.set_display_mode(0, 3840, 2160, 60).unwrap();
    let rejected_ack = h_a.wait_for_ack(SystemControlKind::DisplayMode).await;
    assert!(!rejected_ack.accepted);
    let rejected_detail = rejected_ack.detail.unwrap_or_default();
    assert_eq!(rejected_detail, PHYSICAL_DISPLAY_FALLBACK_USER_HINT);
    assert!(!rejected_detail.contains(PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE));

    h_a.simulate_uipi.store(true, Ordering::Release);
    let click = ReliableInputEvent::MouseButton {
        button: MouseButton::Left,
        state: KeyState::Pressed,
        display_id: 0,
        pos: None,
    };
    h_a.bridge.send_reliable_input(click).expect("uipi click");
    let uipi_ack = h_a.wait_for_ack(kind_elev).await;
    assert!(!uipi_ack.accepted);
    assert_eq!(uipi_ack.detail.as_deref(), Some(REAL_UIPI_WIRE_FULL_TEXT));
    assert!(h_a.viewer.uac_warning());
    h_a.teardown().await;
    assert!(!should_activate_uac_warning_for_rejection(Some(
        "Regular rejection"
    )));

    let h_vo = DesktopLoopbackHarness::start(None, None, AccessMode::ViewOnly).await;
    assert!(!h_vo.viewer.uac_warning());
    h_vo.bridge.request_input_elevation().unwrap();
    let elev_ack = h_vo
        .wait_for_ack(SystemControlKind::EnableHostService)
        .await;
    assert!(!elev_ack.accepted);
    assert!(elev_ack.detail.unwrap_or_default().contains("View-only"));
    assert!(!h_vo.viewer.uac_warning());
    h_vo.teardown().await;

    let vdd = RecordingVirtualDisplayPort::with_physical_panel();
    let vdd_port: Arc<dyn VirtualDisplayPort> = Arc::clone(&vdd) as _;
    let enumerate: DisplayEnumerator = {
        let vdd = Arc::clone(&vdd);
        Arc::new(move || vdd.enumerate())
    };
    let h_b =
        DesktopLoopbackHarness::start(Some(vdd_port), Some(enumerate), AccessMode::FullControl)
            .await;
    h_b.bridge.set_display_mode(0, 3840, 2160, 0).unwrap();
    let fb_ack = h_b.wait_for_ack(SystemControlKind::DisplayMode).await;
    assert!(
        fb_ack.accepted,
        "super screen fallback must succeed: {fb_ack:?}"
    );

    let recorded_specs = vdd.specs.lock().expect("specs lock").clone();
    assert_eq!(recorded_specs.len(), 1);
    let spec = &recorded_specs[0];
    assert_eq!((spec.width, spec.height, spec.refresh_hz), (3840, 2160, 60));
    assert!(spec.make_primary);
    assert_eq!(spec.mode, VirtualDisplayMode::SuperScreenExclusive);
    assert!(
        vdd.enumerate()
            .iter()
            .any(|display| display.is_virtual && display.width == 3840),
        "3840x2160 super screen must appear in system enumeration after simulated driver attach"
    );

    h_b.bridge.restore_physical_displays().unwrap();
    let restore_ack = h_b.wait_for_ack(SystemControlKind::RestoreDisplays).await;
    assert!(restore_ack.accepted);
    assert!(vdd.restores.load(Ordering::SeqCst) >= 1);
    assert!(
        vdd.enumerate().iter().all(|display| !display.is_virtual),
        "simulated virtual display must disappear from system enumeration after restore"
    );
    h_b.teardown().await;
}

#[tokio::test]
async fn failed_virtual_display_attach_reclaims_only_unconfirmed_screen() {
    let vdd = RecordingVirtualDisplayPort::with_physical_panel();
    let vdd_port: Arc<dyn VirtualDisplayPort> = Arc::clone(&vdd) as _;
    let enumerate: DisplayEnumerator = Arc::new(|| vec![physical_panel()]);
    let h = DesktopLoopbackHarness::start(Some(vdd_port), Some(enumerate), AccessMode::FullControl)
        .await;
    let session = h.host_orch.active_sessions();
    let sid = session
        .first()
        .expect("an active session must exist after handshake")
        .session_id;

    for attempt in 1..=2 {
        h.bridge
            .attach_virtual_display(AUTO_VIRTUAL_DISPLAY_SLOT, 1920, 1080, 60)
            .unwrap();
        let ack = h.wait_for_ack(SystemControlKind::VirtualDisplay).await;
        assert!(
            !ack.accepted,
            "unconfirmed attach attempt {attempt} must ack failure: {ack:?}"
        );
        assert!(
            ack.detail.unwrap_or_default().contains("sync"),
            "failure detail must indicate sync has not completed"
        );
        assert!(
            vdd.enumerate().iter().all(|display| !display.is_virtual),
            "no unconfirmed virtual display may remain after attempt {attempt} fails"
        );
        assert_eq!(
            h.host_orch.active_display_id(sid),
            Some(0),
            "primary stream must return to original physical display after reclaim"
        );
    }
    assert_eq!(
        vdd.specs.lock().expect("specs lock").len(),
        2,
        "both retry attempts created a new virtual device"
    );
    assert!(
        vdd.restores.load(Ordering::SeqCst) >= 2,
        "each failure must trigger targeted driver unload"
    );
    assert!(vdd.enumerate().iter().all(|display| !display.is_virtual));

    h.bridge.set_display_mode(0, 2240, 1400, 60).unwrap();
    let accepted = h.wait_for_ack(SystemControlKind::DisplayMode).await;
    assert!(
        accepted.accepted,
        "original physical display must remain usable after failed reclaim: {accepted:?}"
    );
    h.teardown().await;
}
