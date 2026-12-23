//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, AuthMethod, RemotePowerAction, ShutdownDeadline, ViewerConnectRequest,
    ViewerSessionOrchestrator,
    ports::{
        media::{
            CaptureOutcome, CapturedFrame, DisplayInfo, InputInjector, PixelFormat, ScreenCapturer,
            VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec,
        },
        system::{DisplayModeDescriptor, HostPowerControlPort, InstalledAppDescriptor},
        transport::{PeerTransport, TransportEndpoint},
    },
};
use ghostdesk_domain::{
    AccessMode, DeviceOs, PrivacyScreenMode, StreamProfile, VideoCodecKind, VirtualDisplayMode,
};
use ghostdesk_host::{
    HeadlessHostConfig, HeadlessHostRuntime,
    session_pumps::{CapturerFactoryFn, InjectorFactoryFn},
};
use ghostdesk_infrastructure::{
    DataDirLayout, InfraError, MemoryClipboardBackend, MemoryMasterKeyProvider,
    PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE, SystemClipboardPort,
};
use ghostdesk_protocol::{
    CodecCapabilities, ControlMessage, DisplayDescriptor, HostPlatformCapabilities,
    ReliableInputEvent, SystemControlKind,
};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

const EXPECTED_CLEAN_FALLBACK_HINT: &str = "The host physical display does not support this resolution. Enable the virtual display driver in “Settings → Drivers” on the host to use ultra high resolutions or window adaptation";

fn sample_physical_display() -> DisplayInfo {
    DisplayInfo {
        width: 2240,
        height: 1400,
        model_name: Some("2240x1400 Panel".to_owned()),
        ..DisplayInfo::default()
    }
}

struct SyntheticCapturer {
    display_id: u16,
    frame_idx: u64,
}

impl ScreenCapturer for SyntheticCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![sample_physical_display()])
    }

    fn select_display(&mut self, display_id: u16) -> Result<(), AppError> {
        self.display_id = display_id;
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        self.frame_idx += 1;
        let width = 320u32;
        let height = 200u32;
        let stride = width * 4;
        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: self.display_id,
            width,
            height,
            stride,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: self.frame_idx * 16_000,
            dirty_rects: Vec::new(),
            data: vec![0x66; (stride * height) as usize],
            cursor: None,
        }))
    }
}

struct NoopInjector {
    topologies: Arc<Mutex<Vec<Vec<DisplayInfo>>>>,
}

impl InputInjector for NoopInjector {
    fn inject_reliable(&mut self, _: &ReliableInputEvent) -> Result<(), AppError> {
        Ok(())
    }

    fn inject_mouse_move(&mut self, _: u16, _: u16, _: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn inject_mouse_relative(&mut self, _: i16, _: i16) -> Result<(), AppError> {
        Ok(())
    }

    fn update_displays(&mut self, displays: Vec<DisplayInfo>) {
        self.topologies
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(displays);
    }

    fn release_all_modifiers(&mut self) -> Result<(), AppError> {
        Ok(())
    }
}

struct PhysicalPanelPowerControl;

impl HostPowerControlPort for PhysicalPanelPowerControl {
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
    fn set_privacy_mode(&self, _: PrivacyScreenMode) -> Result<(), AppError> {
        Ok(())
    }
    fn set_input_locked(&self, _: bool) -> Result<(), AppError> {
        Ok(())
    }
    fn set_host_audio_muted(&self, _: bool) -> Result<(), AppError> {
        Ok(())
    }
    fn restore_host_audio_state(&self) -> Result<(), AppError> {
        Ok(())
    }
    fn list_display_modes(&self, _: u16) -> Result<Vec<DisplayModeDescriptor>, AppError> {
        Ok(vec![DisplayModeDescriptor {
            width: 2240,
            height: 1400,
            refresh_hz: 60,
        }])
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
    fn set_display_scale(&self, _: u16, _: u16) -> Result<(), AppError> {
        Ok(())
    }
    fn restore_display_settings(&self) -> Result<(), AppError> {
        Ok(())
    }
    fn list_installed_apps(&self) -> Result<Vec<InstalledAppDescriptor>, AppError> {
        Ok(Vec::new())
    }
    fn launch_remote_app(&self, _: &str, _: &str, _: &[String]) -> Result<(), AppError> {
        Ok(())
    }
}

struct MockSuperScreenVdd {
    driver_available: bool,
    attached_specs: Mutex<Vec<VirtualDisplaySpec>>,
    restore_calls: AtomicUsize,
}

impl MockSuperScreenVdd {
    fn new(driver_available: bool) -> Self {
        Self {
            driver_available,
            attached_specs: Mutex::new(Vec::new()),
            restore_calls: AtomicUsize::new(0),
        }
    }
}

impl VirtualDisplayPort for MockSuperScreenVdd {
    fn create_or_activate(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, AppError> {
        if !self.driver_available {
            return Err(AppError::InvalidState(
                "No installed virtual display driver detected".to_owned(),
            ));
        }
        self.attached_specs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(spec);
        Ok(VirtualDisplayHandle {
            display_id: 100,
            slot: spec.slot,
            mode: spec.mode,
            token: "host-super-100".to_owned(),
        })
    }

    fn restore_physical_topology(&self, _handle: &VirtualDisplayHandle) -> Result<(), AppError> {
        self.restore_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn restore_all(&self) -> Result<(), AppError> {
        self.restore_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

async fn start_headless_host_session(
    layout: DataDirLayout,
    vdd: Arc<MockSuperScreenVdd>,
) -> Result<
    (
        Arc<HeadlessHostRuntime>,
        Arc<IrohTransportEndpoint>,
        Arc<dyn PeerTransport>,
    ),
    Box<dyn Error>,
> {
    let master_key = Arc::new(MemoryMasterKeyProvider::with_key([0x77; 32]));
    let topologies = Arc::new(Mutex::new(Vec::new()));
    let capturer_factory: CapturerFactoryFn = Arc::new(|display_id, _| {
        Ok(Box::new(SyntheticCapturer {
            display_id,
            frame_idx: 0,
        }))
    });
    let injector_factory: InjectorFactoryFn = Arc::new(move |_| {
        Ok(Box::new(NoopInjector {
            topologies: Arc::clone(&topologies),
        }))
    });

    let cfg = HeadlessHostConfig {
        prefer_hardware_encoder: false,
        prefer_vram_zero_copy: false,
        enable_audio_capture: false,
        allow_file_transfer: false,
        displays_override: Some(vec![sample_physical_display()]),
        master_key_provider: Some(master_key),
        virtual_display: Some(vdd),
        clipboard: Some(Arc::new(SystemClipboardPort::with_backend(Arc::new(
            MemoryClipboardBackend::new(),
        )))),
        power_control_override: Some(Arc::new(PhysicalPanelPowerControl)),
        capturer_factory: Some(capturer_factory),
        injector_factory: Some(injector_factory),
        ..HeadlessHostConfig::production(layout, true)
    };

    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg).await?;
    let host_id = host.local_endpoint_id();
    let pin = host.initial_pin().to_owned();
    let host_addr = host.endpoint().local_peer_address()?;

    let viewer_ep = Arc::new(IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?);
    let mut profile = StreamProfile::balanced();
    profile.preferred_codec = VideoCodecKind::H264;
    let mut caps = CodecCapabilities::baseline();
    caps.supported_codecs = vec![VideoCodecKind::H264];

    let viewer_orch = ViewerSessionOrchestrator::new(
        Arc::clone(&viewer_ep) as Arc<dyn TransportEndpoint>,
        host_id,
        None,
        AccessMode::FullControl,
        profile.clone(),
    )?;
    viewer_orch
        .connect(
            ViewerConnectRequest {
                target: host_addr,
                device_id: None,
                access_mode: AccessMode::FullControl,
                profile,
                auth_method: AuthMethod::TemporaryPin,
                credential: pin.into_bytes(),
                capabilities: caps,
                client_name: "Fallback-Viewer".to_owned(),
                client_os: DeviceOs::Windows,
            },
            ShutdownDeadline::from_timeout(Duration::from_secs(10)),
        )
        .await?;
    let transport = viewer_orch
        .active_transport()
        .ok_or("active transport handle must be present after connecting")?;
    Ok((host, viewer_ep, transport))
}

async fn recv_matching_control<F, T>(
    transport: &Arc<dyn PeerTransport>,
    timeout: Duration,
    mut matcher: F,
) -> Result<T, Box<dyn Error>>
where
    F: FnMut(ControlMessage) -> Option<T>,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remain, transport.recv_control()).await {
            Ok(Ok(Some(msg))) => {
                if let Some(hit) = matcher(msg) {
                    return Ok(hit);
                }
            }
            Ok(Ok(None)) => return Err("control channel closed prematurely".into()),
            Ok(Err(err)) => return Err(Box::new(err)),
            Err(_) => break,
        }
    }
    Err("timed out waiting for target control message".into())
}

#[tokio::test]
async fn headless_host_set_display_mode_auto_mounts_super_screen_and_handles_elevation_ack()
-> TestResult {
    let tmp = TempDir::new()?;
    let layout = DataDirLayout::from_root(tmp.path())?;
    let vdd = Arc::new(MockSuperScreenVdd::new(true));
    let (host, viewer_ep, transport) =
        start_headless_host_session(layout, Arc::clone(&vdd)).await?;

    transport
        .send_control(&ControlMessage::RequestInputElevation)
        .await?;
    let elev_detail = recv_matching_control(&transport, Duration::from_secs(3), |msg| match msg {
        ControlMessage::SystemControlAck {
            action: SystemControlKind::EnableHostService,
            accepted: true,
            detail,
        } => Some(detail.unwrap_or_default()),
        _ => None,
    })
    .await?;
    assert_eq!(
        elev_detail,
        "The host is already running in elevated system service mode"
    );

    transport
        .send_control(&ControlMessage::SetDisplayMode {
            display_id: 0,
            width: 3840,
            height: 2160,
            refresh_hz: 0,
        })
        .await?;

    let mut latest_topology: Option<Vec<DisplayDescriptor>> = None;
    recv_matching_control(&transport, Duration::from_secs(4), |msg| match msg {
        ControlMessage::DisplayTopology(list) => {
            latest_topology = Some(list);
            None
        }
        ControlMessage::SystemControlAck {
            action: SystemControlKind::DisplayMode,
            accepted: true,
            ..
        } => Some(()),
        _ => None,
    })
    .await?;

    let specs = vdd
        .attached_specs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].width, 3840);
    assert_eq!(specs[0].height, 2160);
    assert_eq!(specs[0].refresh_hz, 60);
    assert!(specs[0].make_primary);
    assert_eq!(specs[0].mode, VirtualDisplayMode::SuperScreenExclusive);

    let topo =
        latest_topology.expect("must broadcast new DisplayTopology after super screen fallback");
    assert!(
        topo.iter()
            .any(|d| d.is_virtual && d.is_primary && d.width == 3840 && d.height == 2160),
        "new topology must include 3840x2160 exclusive super screen: {topo:?}"
    );

    transport
        .send_control(&ControlMessage::RestoreDisplays)
        .await?;
    let mut restored_topology: Option<Vec<DisplayDescriptor>> = None;
    recv_matching_control(&transport, Duration::from_secs(4), |msg| match msg {
        ControlMessage::DisplayTopology(list) => {
            restored_topology = Some(list);
            None
        }
        ControlMessage::SystemControlAck {
            action: SystemControlKind::RestoreDisplays,
            accepted: true,
            ..
        } => Some(()),
        _ => None,
    })
    .await?;
    assert_eq!(vdd.restore_calls.load(Ordering::SeqCst), 1);
    let restored =
        restored_topology.expect("must broadcast physical DisplayTopology after restore");
    assert!(restored.iter().all(|d| !d.is_virtual));

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(4));
    let _ = transport.close("test done", sd.as_instant()).await;
    host.shutdown(sd).await?;
    viewer_ep.shutdown(sd.as_instant()).await?;
    Ok(())
}

#[tokio::test]
async fn headless_host_set_display_mode_without_vdd_returns_clean_chinese_guidance_never_internal_code()
-> TestResult {
    let tmp = TempDir::new()?;
    let layout = DataDirLayout::from_root(tmp.path())?;
    let vdd = Arc::new(MockSuperScreenVdd::new(false));
    let (host, viewer_ep, transport) = start_headless_host_session(layout, vdd).await?;

    transport
        .send_control(&ControlMessage::SetDisplayMode {
            display_id: 0,
            width: 3840,
            height: 2160,
            refresh_hz: 60,
        })
        .await?;

    let detail = recv_matching_control(&transport, Duration::from_secs(4), |msg| match msg {
        ControlMessage::SystemControlAck {
            action: SystemControlKind::DisplayMode,
            accepted: false,
            detail,
        } => Some(detail.unwrap_or_default()),
        _ => None,
    })
    .await?;

    assert_eq!(detail, EXPECTED_CLEAN_FALLBACK_HINT);
    assert!(!detail.contains(PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE));

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(4));
    let _ = transport.close("test done", sd.as_instant()).await;
    host.shutdown(sd).await?;
    viewer_ep.shutdown(sd.as_instant()).await?;
    Ok(())
}
