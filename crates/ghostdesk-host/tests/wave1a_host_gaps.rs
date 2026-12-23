//! @author kongweiguang

use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, AssistAuthMode, AuthMethod, BulkChannelKind, FileTransferService, RemotePowerAction,
    ShutdownDeadline, ViewerConnectRequest, ViewerSessionOrchestrator,
    ports::{
        media::{
            CaptureOutcome, CapturedFrame, DisplayInfo, InputInjector, PixelFormat, ScreenCapturer,
            VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec,
        },
        storage::{AppSettings, SecretVault, SettingsStore},
        transport::{PeerTransport, TransportEndpoint},
    },
};
use ghostdesk_domain::{
    AccessMode, ChromaSubsampling, ColorDepth, DeviceOs, PortProtocol, StreamProfile,
    VideoCodecKind,
};
use ghostdesk_host::{
    HeadlessHostConfig, HeadlessHostRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY,
    session_pumps::{CapturerFactoryFn, InjectorFactoryFn},
    streaming_blake3::StreamingBlake3Hasher,
};
use ghostdesk_infrastructure::{
    DataDirLayout, EncryptedSecretVault, InfraError, MemoryClipboardBackend,
    MemoryMasterKeyProvider, SystemClipboardPort, SystemControlAdapter, SystemControlBackend,
    TomlSettingsStore,
};
use ghostdesk_protocol::{
    BulkFrame, CodecCapabilities, ControlMessage, FileTransferFrame, HostPlatformCapabilities,
    PortForwardFrame, ReliableInputEvent, SystemControlKind, bulk::compute_blake3,
};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let path =
            std::env::temp_dir().join(format!("ghostdesk-wave1a-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct SyntheticCapturer {
    display_id: u16,
    frame_idx: u64,
}

impl ScreenCapturer for SyntheticCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Synthetic-Display".to_owned(),
            model_name: None,
            width: 320,
            height: 240,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: false,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }])
    }

    fn select_display(&mut self, display_id: u16) -> Result<(), AppError> {
        self.display_id = display_id;
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        self.frame_idx += 1;
        let width = 320u32;
        let height = 240u32;
        let stride = width * 4;
        let mut data = vec![0u8; (stride * height) as usize];
        let shade = (self.frame_idx % 200) as u8 + 20;
        for px in data.as_chunks_mut::<4>().0 {
            px[0] = shade;
            px[1] = 100;
            px[2] = 180;
            px[3] = 255;
        }
        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: self.display_id,
            width,
            height,
            stride,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: self.frame_idx * 16_000,
            dirty_rects: Vec::new(),
            data,
            cursor: None,
        }))
    }
}

struct ObservingInjector {
    updated_topologies: Arc<Mutex<Vec<Vec<DisplayInfo>>>>,
}

impl InputInjector for ObservingInjector {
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

    fn update_displays(&mut self, displays: Vec<DisplayInfo>) {
        if let Ok(mut guard) = self.updated_topologies.lock() {
            guard.push(displays);
        }
    }

    fn release_all_modifiers(&mut self) -> Result<(), AppError> {
        Ok(())
    }
}

#[derive(Default)]
struct MockVirtualDisplay {
    created_calls: AtomicUsize,
    restore_calls: AtomicUsize,
}

impl VirtualDisplayPort for MockVirtualDisplay {
    fn create_or_activate(
        &self,
        _spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, AppError> {
        let id = self.created_calls.fetch_add(1, Ordering::SeqCst) as u16 + 1;
        Ok(VirtualDisplayHandle {
            display_id: id,
            slot: 0,
            mode: ghostdesk_domain::VirtualDisplayMode::Extend,
            token: format!("vdd-{id}"),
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

struct ConfigurableSystemControlBackend {
    fail_privacy: AtomicBool,
    mute_state: AtomicBool,
}

impl ConfigurableSystemControlBackend {
    fn new(fail_privacy: bool) -> Self {
        Self {
            fail_privacy: AtomicBool::new(fail_privacy),
            mute_state: AtomicBool::new(false),
        }
    }
}

impl SystemControlBackend for ConfigurableSystemControlBackend {
    fn lock_screen(&self) -> Result<(), InfraError> {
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

    fn set_remote_input_locked(&self, _locked: bool) -> Result<(), InfraError> {
        Ok(())
    }

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), InfraError> {
        if self.fail_privacy.load(Ordering::SeqCst) {
            return Err(InfraError::SystemControl {
                action: "privacy_screen",
                reason: "simulated unsupported privacy screen on current system".to_owned(),
            });
        }
        Ok(())
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<bool, InfraError> {
        Ok(self.mute_state.swap(muted, Ordering::SeqCst))
    }
}

fn build_test_host_config(
    layout: DataDirLayout,
    master_key: Arc<MemoryMasterKeyProvider>,
    virtual_display: Arc<MockVirtualDisplay>,
    system_control: SystemControlAdapter,
    injector_log: Arc<Mutex<Vec<Vec<DisplayInfo>>>>,
    assist_auth_mode: Option<AssistAuthMode>,
    platform_caps: Option<HostPlatformCapabilities>,
) -> HeadlessHostConfig {
    let capturer_factory: CapturerFactoryFn = Arc::new(|display_id, _pool| {
        Ok(Box::new(SyntheticCapturer {
            display_id,
            frame_idx: 0,
        }))
    });
    let injector_factory: InjectorFactoryFn = Arc::new(move |_displays| {
        Ok(Box::new(ObservingInjector {
            updated_topologies: Arc::clone(&injector_log),
        }))
    });

    HeadlessHostConfig {
        prefer_hardware_encoder: false,
        prefer_vram_zero_copy: false,
        enable_audio_capture: false,
        allow_file_transfer: true,
        assist_auth_mode,
        platform_capabilities_override: platform_caps,
        displays_override: Some(vec![DisplayInfo {
            id: 0,
            name: "Synthetic-Display".to_owned(),
            model_name: None,
            width: 320,
            height: 240,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: false,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }]),
        master_key_provider: Some(master_key),
        virtual_display: Some(virtual_display),
        clipboard: Some(Arc::new(SystemClipboardPort::with_backend(Arc::new(
            MemoryClipboardBackend::new(),
        )))),
        system_control: Some(system_control),
        capturer_factory: Some(capturer_factory),
        injector_factory: Some(injector_factory),
        ..HeadlessHostConfig::production(layout, true)
    }
}

async fn wait_for_control<F, T>(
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
                if let Some(found) = matcher(msg) {
                    return Ok(found);
                }
            }
            Ok(Ok(None)) => return Err("control stream closed prematurely".into()),
            Ok(Err(err)) => return Err(Box::new(err)),
            Err(_) => break,
        }
    }
    Err("timed out waiting for expected control message".into())
}

#[test]
fn streaming_blake3_matches_protocol_blake3_across_chunk_boundaries() {
    let sizes = [
        0usize, 1, 63, 64, 65, 1023, 1024, 1025, 2048, 2049, 4096, 65_536, 131_072, 300_000,
    ];
    let step_sizes = [1usize, 13, 64, 1024, 65_536];

    for &size in &sizes {
        let data: Vec<u8> = (0..size)
            .map(|i| ((i.wrapping_mul(131) ^ (i >> 3)) & 0xFF) as u8)
            .collect();
        let expected = compute_blake3(&data);

        for &step in &step_sizes {
            if size > 8192 && step == 1 {
                continue;
            }
            let mut hasher = StreamingBlake3Hasher::new();
            for chunk in data.chunks(step) {
                hasher.update(chunk);
            }
            assert_eq!(
                hasher.finalize(),
                expected,
                "size={size}, step={step} BLAKE3 digest mismatch"
            );
        }
    }
}

#[path = "suites/wave1a_port_and_transfer.rs"]
mod wave1a_port_and_transfer;
#[path = "suites/wave1a_vault_and_acks.rs"]
mod wave1a_vault_and_acks;
