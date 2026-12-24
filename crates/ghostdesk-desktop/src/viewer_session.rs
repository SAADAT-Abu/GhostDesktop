//! @author kongweiguang

#[path = "viewer_session_accessors.rs"]
mod accessors;
#[path = "viewer_session_frames.rs"]
mod frames;
#[path = "viewer_session_lifecycle.rs"]
mod lifecycle;
#[path = "viewer_session_mic.rs"]
mod mic;
#[path = "viewer_session_pipelines.rs"]
mod pipelines;

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, AuthMethod, CursorShapeUpdate, DisplayModeDescriptor, FileTransferService,
    InstalledAppDescriptor, StreamNegotiation, ViewerConnectRequest, ViewerCursorCoordinator,
    ViewerSessionOrchestrator,
    ports::{
        media::{DecodedFrame, VirtualDisplaySpec},
        system::ClipboardPort,
        transport::{PeerAddress, PeerTransport, TransportEndpoint},
    },
};
use ghostdesk_domain::{
    DeviceId, DeviceOs, EndpointIdentity, QuickLaunchApp, SessionGeneration, SessionId,
    StreamProfile,
};
use ghostdesk_infrastructure::{SystemClipboardPort, VirtualFileDragHandle};
use ghostdesk_media::{AtomicLatestFrameSlot, audio::AudioRenderReferenceTap};
use ghostdesk_protocol::OfferedRemoteFile;
use ghostdesk_transport::{DiagProbeRouter, IrohPeerTransport};
use ghostdesk_ui::{AckOutcome, MacKeyMapping, SystemControlAck, SystemControlAckTracker};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
pub(crate) use lifecycle::should_release_expected_display_after_switch_failure;

use crate::{viewer_force_relay::HomeRelayProvider, viewer_pumps::ViewerAudioCommand};

pub(crate) const MAX_PENDING_CONTROL_ACKS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LastReconciledCursorPresentation {
    pub(crate) connection_generation: u64,
    pub(crate) stream_binding_generation: u64,
    pub(crate) epoch: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CursorModeRequestFloor {
    pub(crate) connection_generation: u64,
    pub(crate) display_id: u16,
    pub(crate) stream_binding_generation: u64,
    pub(crate) epoch: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObservedDisplayBinding {
    pub(crate) connection_generation: u64,
    pub(crate) stream_binding_generation: u64,
}

#[derive(Debug, Default)]
pub(crate) struct CursorModeReconciliationState {
    pub(crate) last_reconciled: Option<LastReconciledCursorPresentation>,
    pub(crate) request_floor: Option<CursorModeRequestFloor>,
    pub(crate) observed_bindings: HashMap<u16, ObservedDisplayBinding>,
}
const OPTIMISTIC_PROFILE_GUARD_WINDOW: Duration = Duration::from_millis(1500);

pub const SNAPSHOT_POLL_INTERVAL_MS: u64 = 240;

pub const fn should_sync_snapshot_before_frame(
    force_refresh: bool,
    has_latest_frame: bool,
    elapsed_since_last_snapshot_ms: u64,
) -> bool {
    force_refresh || has_latest_frame || elapsed_since_last_snapshot_ms >= SNAPSHOT_POLL_INTERVAL_MS
}

#[derive(Debug, Default)]
pub(crate) struct HostMuteTracker {
    pub(crate) confirmed: bool,
    pub(crate) pending: VecDeque<bool>,
}

pub type MacKeyMappingReader = Arc<dyn Fn() -> MacKeyMapping + Send + Sync>;

pub type TransportReadyHook =
    Arc<dyn Fn(SessionId, Option<DeviceId>, Arc<dyn PeerTransport>) + Send + Sync>;

pub type RemoteHostNameHook = Arc<dyn Fn(EndpointIdentity, Option<DeviceOs>, String) + Send + Sync>;

pub type PeerAddressRefresher = Arc<dyn Fn(&PeerAddress) -> PeerAddress + Send + Sync>;

pub use mic::{
    RUNTIME_MIC_DISCONNECTED_DETAIL, runtime_mic_disconnect_actions, should_keep_local_mic_capture,
};
pub use pipelines::ActiveViewerPipelines;
pub(crate) type SharedIrohTransportSlot = Arc<Mutex<Option<Arc<IrohPeerTransport>>>>;

pub struct LiveViewerSession {
    pub(crate) force_relay_error: Mutex<Option<(SessionGeneration, String)>>,
    pub(crate) force_relay_lock: AsyncMutex<()>,
    pub(crate) active_transport_forced_relay: Arc<AtomicBool>,
    pub(crate) device_name: RwLock<String>,
    pub(crate) device_id: Option<DeviceId>,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) orchestrator: Arc<ViewerSessionOrchestrator>,
    pub(crate) request: Mutex<ViewerConnectRequest>,
    pub(crate) file_transfer: Arc<FileTransferService>,
    pub(crate) clipboard: Option<Arc<dyn ClipboardPort>>,
    pub(crate) system_clipboard: Mutex<Option<Arc<SystemClipboardPort>>>,
    pub(crate) active_drag_out: Mutex<Option<VirtualFileDragHandle>>,
    pub(crate) diagnostics_dir: PathBuf,
    pub(crate) prefer_hardware_decoder: AtomicBool,
    pub(crate) enable_audio_playback: bool,
    pub(crate) audio_enabled: AtomicBool,
    pub(crate) audio_volume: Arc<AtomicU32>,
    pub(crate) aec_reference_tap: Arc<AudioRenderReferenceTap>,
    pub(crate) audio_cmd_tx: Mutex<Option<crossbeam_channel::Sender<ViewerAudioCommand>>>,
    pub(crate) selected_local_output_device: Mutex<Option<String>>,
    pub(crate) selected_local_input_device: Mutex<Option<String>>,
    pub(crate) clipboard_sync: AtomicBool,
    pub(crate) host_muted: AtomicBool,
    pub(crate) host_mute_tracker: Mutex<HostMuteTracker>,
    pub(crate) mic_passthrough: AtomicBool,
    pub(crate) mic_requested: AtomicBool,
    pub(crate) voice_intercom: AtomicBool,
    pub(crate) voice_intercom_requested: AtomicBool,
    pub(crate) mic_device_cmd_tx: Mutex<Option<crossbeam_channel::Sender<Option<String>>>>,
    pub(crate) mic_task: Mutex<Option<JoinHandle<()>>>,
    pub(crate) mic_cancel: Mutex<Option<CancellationToken>>,
    pub(crate) voice_op_lock: Arc<AsyncMutex<()>>,
    pub(crate) lock_on_disconnect: Arc<AtomicBool>,
    pub(crate) force_relay: Arc<AtomicBool>,
    pub(crate) diag_router: DiagProbeRouter,
    pub(crate) last_synced_clipboard_seq: AtomicU64,
    pub(crate) last_offered_file_seq: AtomicU64,
    pub(crate) clipboard_send_arbiter: Arc<AsyncMutex<()>>,
    pub(crate) clipboard_outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    pub(crate) offered_remote_files: Mutex<Option<(u64, Vec<OfferedRemoteFile>)>>,
    pub(crate) uac_warning: AtomicBool,
    pub(crate) actual_width: AtomicU32,
    pub(crate) actual_height: AtomicU32,
    pub(crate) last_interaction_us: AtomicU64,
    pub(crate) remote_failure: Mutex<Option<(SessionGeneration, String)>>,
    pub(crate) latest_cursor_shape: Mutex<Option<CursorShapeUpdate>>,
    pub(crate) cursor_shape_seq: AtomicU64,
    pub(crate) pending_cursor_shape: Mutex<Option<CursorShapeUpdate>>,
    pub(crate) cursor_coordinator: Mutex<ViewerCursorCoordinator>,
    pub(crate) ack_next_seq: AtomicU64,
    pub(crate) system_control_acks: Mutex<VecDeque<(u64, SystemControlAck)>>,
    pub(crate) control_ack_tracker: Arc<Mutex<SystemControlAckTracker>>,
    pub(crate) security_feedback: Mutex<VecDeque<(u64, AckOutcome)>>,
    pub(crate) security_feedback_seq: AtomicU64,
    pub(crate) synced_negotiated_profile: Mutex<Option<StreamNegotiation>>,
    pub(crate) optimistic_profile: Mutex<Option<(Instant, StreamProfile)>>,
    pub(crate) display_modes: Mutex<HashMap<u16, Vec<DisplayModeDescriptor>>>,
    pub(crate) catalog: crate::app_catalog::AppCatalog,
    pub(crate) installed_apps_waiters: Mutex<Vec<oneshot::Sender<Vec<InstalledAppDescriptor>>>>,
    pub(crate) launch_app_on_connect: Mutex<Option<QuickLaunchApp>>,
    pub(crate) preferred_display_id: Mutex<Option<u16>>,
    pub(crate) fallback_auth_method: Mutex<Option<AuthMethod>>,
    pub(crate) local_display_spec: Mutex<Option<VirtualDisplaySpec>>,
    pub(crate) mac_key_mapping_reader: Mutex<Option<MacKeyMappingReader>>,
    pub(crate) iroh_transport_slot: Mutex<Option<SharedIrohTransportSlot>>,
    pub(crate) on_transport_ready: Mutex<Option<TransportReadyHook>>,
    pub(crate) on_remote_host_name: Mutex<Option<RemoteHostNameHook>>,
    pub(crate) peer_address_refresher: Mutex<Option<PeerAddressRefresher>>,
    pub(crate) home_relay_provider: Mutex<Option<HomeRelayProvider>>,
    pub(crate) latest_slot: Mutex<Arc<AtomicLatestFrameSlot<DecodedFrame>>>,
    pub(crate) ui_wakeup: Arc<Notify>,
    pub(crate) force_ui_refresh: AtomicBool,
    pub(crate) per_display_slots: Mutex<HashMap<u16, Arc<AtomicLatestFrameSlot<DecodedFrame>>>>,
    pub(crate) per_display_wakeups: Mutex<HashMap<u16, Arc<Notify>>>,
    pub(crate) per_display_rendered_images: Mutex<HashMap<u16, Arc<gpui_pre::RenderImage>>>,
    pub(crate) per_display_cursor_revisions: Mutex<HashMap<u16, u64>>,
    pub(crate) cursor_mode_reconciliation: Mutex<CursorModeReconciliationState>,
    pub(crate) detached_displays: Mutex<BTreeSet<u16>>,
    pub(crate) last_rendered_image: Mutex<Option<Arc<gpui_pre::RenderImage>>>,
    pub(crate) last_rendered_frame: Mutex<Option<DecodedFrame>>,
    pub(crate) connect_cancel: Mutex<CancellationToken>,
    pub(crate) closed_by_user: AtomicBool,
    pub(crate) auto_reconnect_in_flight: AtomicBool,
    pub(crate) service_takeover_reconnecting: AtomicBool,
    pub(crate) lifecycle_lock: AsyncMutex<()>,
    pub(crate) active_pipelines: AsyncMutex<Option<ActiveViewerPipelines>>,
}

pub struct ViewerSessionInit {
    pub device_name: String,
    pub runtime: tokio::runtime::Handle,
    pub endpoint: Arc<dyn TransportEndpoint>,
    pub request: ViewerConnectRequest,
    pub file_transfer: Arc<FileTransferService>,
    pub clipboard: Option<Arc<dyn ClipboardPort>>,
    pub diagnostics_dir: PathBuf,
    pub prefer_hardware_decoder: bool,
    pub enable_audio_playback: bool,
}

impl LiveViewerSession {
    pub fn trigger_p2p_upgrade(&self) -> bool {
        !self.is_force_relay_enabled()
            && self
                .orchestrator
                .active_transport()
                .is_some_and(|peer| peer.trigger_p2p_upgrade())
    }
    pub fn create(init: ViewerSessionInit) -> Result<Arc<Self>, AppError> {
        Self::create_with_force_relay(init, Arc::new(AtomicBool::new(false)))
    }

    pub fn create_with_force_relay(
        init: ViewerSessionInit,
        force_relay: Arc<AtomicBool>,
    ) -> Result<Arc<Self>, AppError> {
        Self::create_with_dial_policy(init, force_relay, Arc::new(AtomicBool::new(false)))
    }

    pub(crate) fn create_with_dial_policy(
        init: ViewerSessionInit,
        force_relay: Arc<AtomicBool>,
        active_transport_forced_relay: Arc<AtomicBool>,
    ) -> Result<Arc<Self>, AppError> {
        let device_id = init.request.device_id;
        let audio_enabled = init.request.profile.audio_enabled && init.enable_audio_playback;
        let clipboard_sync = init.request.profile.clipboard_sync;
        let orchestrator = Arc::new(ViewerSessionOrchestrator::new(
            init.endpoint,
            init.request.target.endpoint_id.clone(),
            init.request.device_id,
            init.request.access_mode,
            init.request.profile.clone(),
        )?);
        Ok(Arc::new(Self {
            force_relay_error: Mutex::new(None),
            force_relay_lock: AsyncMutex::new(()),
            active_transport_forced_relay,
            device_name: RwLock::new(init.device_name),
            device_id,
            runtime: init.runtime,
            orchestrator,
            request: Mutex::new(init.request),
            file_transfer: init.file_transfer,
            clipboard: init.clipboard,
            system_clipboard: Mutex::new(None),
            active_drag_out: Mutex::new(None),
            diagnostics_dir: init.diagnostics_dir,
            prefer_hardware_decoder: AtomicBool::new(init.prefer_hardware_decoder),
            enable_audio_playback: init.enable_audio_playback,
            audio_enabled: AtomicBool::new(audio_enabled),
            audio_volume: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            aec_reference_tap: Arc::new(AudioRenderReferenceTap::new()),
            audio_cmd_tx: Mutex::new(None),
            selected_local_output_device: Mutex::new(None),
            selected_local_input_device: Mutex::new(None),
            clipboard_sync: AtomicBool::new(clipboard_sync),
            host_muted: AtomicBool::new(false),
            host_mute_tracker: Mutex::new(HostMuteTracker::default()),
            mic_passthrough: AtomicBool::new(false),
            mic_requested: AtomicBool::new(false),
            voice_intercom: AtomicBool::new(false),
            voice_intercom_requested: AtomicBool::new(false),
            mic_device_cmd_tx: Mutex::new(None),
            mic_task: Mutex::new(None),
            mic_cancel: Mutex::new(None),
            voice_op_lock: Arc::new(AsyncMutex::new(())),
            lock_on_disconnect: Arc::new(AtomicBool::new(false)),
            force_relay,
            diag_router: DiagProbeRouter::new(),
            last_synced_clipboard_seq: AtomicU64::new(0),
            last_offered_file_seq: AtomicU64::new(0),
            clipboard_send_arbiter: Arc::new(AsyncMutex::new(())),
            clipboard_outbound: ghostdesk_infrastructure::ClipboardOutboundGuard::new(),
            offered_remote_files: Mutex::new(None),
            uac_warning: AtomicBool::new(false),
            actual_width: AtomicU32::new(0),
            actual_height: AtomicU32::new(0),
            last_interaction_us: AtomicU64::new(0),
            remote_failure: Mutex::new(None),
            latest_cursor_shape: Mutex::new(None),
            cursor_shape_seq: AtomicU64::new(0),
            pending_cursor_shape: Mutex::new(None),
            cursor_coordinator: Mutex::new(ViewerCursorCoordinator::new()),
            ack_next_seq: AtomicU64::new(0),
            system_control_acks: Mutex::new(VecDeque::new()),
            control_ack_tracker: Arc::new(Mutex::new(SystemControlAckTracker::default())),
            security_feedback: Mutex::new(VecDeque::new()),
            security_feedback_seq: AtomicU64::new(0),
            synced_negotiated_profile: Mutex::new(None),
            optimistic_profile: Mutex::new(None),
            display_modes: Mutex::new(HashMap::new()),
            catalog: crate::app_catalog::AppCatalog::new(None),
            installed_apps_waiters: Mutex::new(Vec::new()),
            launch_app_on_connect: Mutex::new(None),
            preferred_display_id: Mutex::new(None),
            fallback_auth_method: Mutex::new(None),
            local_display_spec: Mutex::new(None),
            mac_key_mapping_reader: Mutex::new(None),
            iroh_transport_slot: Mutex::new(None),
            on_transport_ready: Mutex::new(None),
            on_remote_host_name: Mutex::new(None),
            peer_address_refresher: Mutex::new(None),
            home_relay_provider: Mutex::new(None),
            latest_slot: Mutex::new(Arc::new(AtomicLatestFrameSlot::new())),
            ui_wakeup: Arc::new(Notify::new()),
            force_ui_refresh: AtomicBool::new(false),
            per_display_slots: Mutex::new(HashMap::new()),
            per_display_wakeups: Mutex::new(HashMap::new()),
            per_display_rendered_images: Mutex::new(HashMap::new()),
            per_display_cursor_revisions: Mutex::new(HashMap::new()),
            cursor_mode_reconciliation: Mutex::new(CursorModeReconciliationState::default()),
            detached_displays: Mutex::new(BTreeSet::new()),
            last_rendered_image: Mutex::new(None),
            last_rendered_frame: Mutex::new(None),
            connect_cancel: Mutex::new(CancellationToken::new()),
            closed_by_user: AtomicBool::new(false),
            auto_reconnect_in_flight: AtomicBool::new(false),
            service_takeover_reconnecting: AtomicBool::new(false),
            lifecycle_lock: AsyncMutex::new(()),
            active_pipelines: AsyncMutex::new(None),
        }))
    }

    pub fn set_iroh_transport_slot(&self, slot: Arc<Mutex<Option<Arc<IrohPeerTransport>>>>) {
        *self
            .iroh_transport_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(slot);
    }

    pub(crate) fn current_iroh_transport(&self) -> Option<Arc<IrohPeerTransport>> {
        self.iroh_transport_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    pub fn set_home_relay_provider(&self, provider: HomeRelayProvider) {
        *self
            .home_relay_provider
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(provider);
    }

    pub(crate) fn local_home_relay(&self) -> Option<String> {
        let provider = self
            .home_relay_provider
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        provider.and_then(|read| read())
    }

    pub fn set_peer_address_refresher(&self, refresher: PeerAddressRefresher) {
        *self
            .peer_address_refresher
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(refresher);
    }

    pub fn set_on_transport_ready(&self, hook: TransportReadyHook) {
        *self
            .on_transport_ready
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    pub fn set_system_clipboard(&self, clip: Option<Arc<SystemClipboardPort>>) {
        *self
            .system_clipboard
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = clip;
    }

    pub(crate) fn system_clipboard(&self) -> Option<Arc<SystemClipboardPort>> {
        self.system_clipboard
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn remote_capabilities_ext(&self) -> Option<ghostdesk_protocol::PeerCapabilitiesExtInfo> {
        self.orchestrator.remote_capabilities_ext()
    }

    pub fn last_offered_file_seq(&self) -> u64 {
        self.last_offered_file_seq
            .load(std::sync::atomic::Ordering::Acquire)
    }
}
