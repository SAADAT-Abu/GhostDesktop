//! @author kongweiguang

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
};

use chrono::Utc;
use ghostdesk_application::{
    AppError, DefaultHostAuthVerifier, DisplayDescriptor, FileTransferService, HostSessionConfig,
    HostSessionOrchestrator, ReliableInputEvent,
    ports::media::{
        CaptureOutcome, CapturedFrame, DisplayInfo, InputInjector, PixelFormat, ScreenCapturer,
    },
};
use ghostdesk_desktop::{
    host_service::{HostRuntimeDeps, HostRuntimeService},
    shared_peer::{current_device_os, now_unix_us},
};
use ghostdesk_domain::{AccessPolicy, StreamProfile, VideoCodecKind};
use ghostdesk_infrastructure::{InfraError, SystemControlAdapter, SystemControlBackend};
use ghostdesk_protocol::CodecCapabilities;
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint, TransportEndpoint};

pub const TEST_WIDTH: u32 = 640;
pub const TEST_HEIGHT: u32 = 360;

pub struct PatternCapturer {
    frame_index: u32,
}

impl PatternCapturer {
    pub fn new() -> Self {
        Self { frame_index: 0 }
    }
}

impl ScreenCapturer for PatternCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Regression Display".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 30,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        let stride = TEST_WIDTH * 4;
        let mut data = vec![0u8; (stride * TEST_HEIGHT) as usize];
        let val = ((self.frame_index * 13) & 0xFF) as u8;
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk[0] = val;
            chunk[1] = 255u8.wrapping_sub(val);
            chunk[2] = 64;
            chunk[3] = 255;
        }
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: 0,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            stride,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: now_unix_us(),
            dirty_rects: Vec::new(),
            data,
            cursor: None,
        }))
    }
}

pub struct CountingInjector {
    release_count: Arc<Mutex<u32>>,
}

impl CountingInjector {
    pub fn new(release_count: Arc<Mutex<u32>>) -> Self {
        Self { release_count }
    }
}

impl InputInjector for CountingInjector {
    fn inject_reliable(&mut self, _event: &ReliableInputEvent) -> Result<(), AppError> {
        Ok(())
    }

    fn inject_mouse_move(
        &mut self,
        _display_id: u16,
        _x_norm: u16,
        _y_norm: u16,
    ) -> Result<(), AppError> {
        Ok(())
    }

    fn inject_mouse_relative(&mut self, _dx: i16, _dy: i16) -> Result<(), AppError> {
        Ok(())
    }

    fn release_all_modifiers(&mut self) -> Result<(), AppError> {
        let mut guard = self.release_count.lock().unwrap_or_else(|p| p.into_inner());
        *guard = guard.saturating_add(1);
        Ok(())
    }
}

pub fn h264_software_caps() -> CodecCapabilities {
    CodecCapabilities {
        supported_codecs: vec![VideoCodecKind::H264],
        supports_yuv444: false,
        supports_hdr10: false,
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
        supports_virtual_display: false,
        supports_opus_audio: false,
        prefers_constrained_baseline: true,
        ..CodecCapabilities::default()
    }
}

#[derive(Clone, Default)]
pub struct RecordingSystemControl {
    pub events: Arc<Mutex<Vec<String>>>,
}

impl RecordingSystemControl {
    fn record(&self, event: &str) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event.to_owned());
    }
}

impl SystemControlBackend for RecordingSystemControl {
    fn lock_screen(&self) -> Result<(), InfraError> {
        self.record("lock_screen");
        Ok(())
    }

    fn sign_out(&self) -> Result<(), InfraError> {
        self.record("sign_out");
        Ok(())
    }

    fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        self.record("ctrl_alt_del");
        Ok(())
    }

    fn restart(&self) -> Result<(), InfraError> {
        self.record("restart");
        Ok(())
    }

    fn shutdown(&self) -> Result<(), InfraError> {
        self.record("shutdown");
        Ok(())
    }

    fn set_remote_input_locked(&self, locked: bool) -> Result<(), InfraError> {
        self.record(&format!("input_locked:{locked}"));
        Ok(())
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        self.record(&format!("privacy_screen:{enabled}"));
        Ok(())
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<bool, InfraError> {
        self.record(&format!("host_audio_muted:{muted}"));
        Ok(false)
    }
}

pub struct RealHostHarness {
    pub host_ep: Arc<IrohTransportEndpoint>,
    pub viewer_ep: Arc<IrohTransportEndpoint>,
    pub host_orch: Arc<HostSessionOrchestrator>,
    pub host_service: Arc<HostRuntimeService>,
    pub pin: String,
    pub release_count: Arc<Mutex<u32>>,
    pub system_control_events: Arc<Mutex<Vec<String>>>,
}

impl RealHostHarness {
    pub async fn shutdown(self) -> u32 {
        let sd = ghostdesk_application::ShutdownDeadline::from_timeout(
            std::time::Duration::from_secs(3),
        );
        self.host_service.shutdown(sd).await.expect("host shutdown");
        assert!(
            self.host_orch.active_sessions().is_empty(),
            "host orchestrator active sessions table must be empty after shutdown"
        );
        self.viewer_ep
            .shutdown(sd.as_instant())
            .await
            .expect("viewer ep");
        self.host_ep
            .shutdown(sd.as_instant())
            .await
            .expect("host ep");
        let _observed_sys_ctrl = self
            .system_control_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        *self.release_count.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub async fn setup_real_host(download_dir: PathBuf, policy: AccessPolicy) -> RealHostHarness {
    let host_ep = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind host endpoint"),
    );
    let viewer_ep = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind viewer endpoint"),
    );
    let host_config = HostSessionConfig {
        host_name: "reg-host".to_owned(),
        host_os: current_device_os(),
        capabilities: h264_software_caps(),
        displays: vec![DisplayDescriptor {
            id: 0,
            name: "Regression Display".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 30,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }],
        default_profile: StreamProfile::balanced(),
    };
    let host_orch = Arc::new(
        HostSessionOrchestrator::new(policy, host_config, Arc::new(DefaultHostAuthVerifier), None)
            .expect("host orchestrator"),
    );
    let pin = host_orch
        .rotate_temporary_pin([1, 2, 3, 4, 5, 6, 7, 8], Utc::now(), 300, false)
        .expect("rotate pin")
        .code()
        .to_owned();

    let release_count = Arc::new(Mutex::new(0u32));
    let release_for_builder = Arc::clone(&release_count);
    let recorder = RecordingSystemControl::default();
    let system_control_events = Arc::clone(&recorder.events);
    let dl_for_resolver = download_dir.clone();
    let deps = HostRuntimeDeps {
        endpoint: Arc::clone(&host_ep),
        orchestrator: Arc::clone(&host_orch),
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        system_control: Arc::new(SystemControlAdapter::with_backend(Arc::new(recorder))),
        audio_endpoint: None,
        sleep_inhibitor: None,
        terminal_port: None,
        displays: vec![DisplayInfo {
            id: 0,
            name: "Regression Display".to_owned(),
            model_name: None,
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            refresh_hz: 30,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }],
        download_dir,
        download_dir_resolver: Arc::new(move || dl_for_resolver.clone()),
        allow_file_transfer: Arc::new(AtomicBool::new(true)),
        prefer_hardware_encoder: false,
        prefer_vram_zero_copy: false,
        enable_audio_capture: false,
        use_paired_capture_and_input: false,
        capturer_builder: Arc::new(|_, _| Ok(Box::new(PatternCapturer::new()))),
        injector_builder: Arc::new(move |_| {
            Ok(Box::new(CountingInjector::new(Arc::clone(
                &release_for_builder,
            ))))
        }),
        on_sessions_changed: None,
        encoder_override: None,
    };
    let host_service = HostRuntimeService::start(&tokio::runtime::Handle::current(), deps);
    RealHostHarness {
        host_ep,
        viewer_ep,
        host_orch,
        host_service,
        pin,
        release_count,
        system_control_events,
    }
}
