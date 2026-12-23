//! @author kongweiguang

#[path = "host_service_controllers.rs"]
mod controllers;
#[path = "host_headless_display.rs"]
pub mod headless_display;
#[path = "host_service_media.rs"]
mod media_bootstrap;

pub(crate) use media_bootstrap::{
    start_host_media_runner_with_meta, start_host_media_runner_with_request,
};

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock, atomic::AtomicBool},
    time::Duration,
};

use chrono::Utc;
use ghostdesk_application::{
    AppError, AudioEndpointPort, ControlMessage, FileTransferService, HostSessionOrchestrator,
    PersistentTerminalPort, ShutdownDeadline,
    ports::{
        media::{DisplayInfo, InputInjector, ScreenCapturer},
        system::{ClipboardPort, HostPowerControlPort, SleepInhibitPort},
        transport::PeerTransport,
    },
};
use ghostdesk_domain::{EndpointIdentity, SessionId};
use ghostdesk_infrastructure::{HostServiceConfigPatch, create_host_power_control};
use ghostdesk_media::{
    CaptureFactory, FrameBufferPool, InputInjectorFactory, has_audio_playback_endpoint,
    has_paired_virtual_mic_endpoint,
};
use ghostdesk_transport::{IrohPeerTransport, IrohTransportEndpoint, VideoDisplayBackpressureHub};
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::{
    host_bulk::{DownloadDirResolver, DropTargetDirResolver},
    host_pumps::{RunningHostSession, spawn_session_pumps},
    shared_peer::{SharedPeerTransport, format_media_start_failure},
};

pub(super) const SESSION_RECLAIM_TIMEOUT: Duration = Duration::from_secs(3);

pub type CapturerBuilder =
    Arc<dyn Fn(u16, FrameBufferPool) -> Result<Box<dyn ScreenCapturer>, AppError> + Send + Sync>;
pub type InjectorBuilder =
    Arc<dyn Fn(Vec<DisplayInfo>) -> Result<Box<dyn InputInjector>, AppError> + Send + Sync>;
pub type PreHandshakeHook =
    Arc<dyn Fn(EndpointIdentity) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
pub type ServiceAdoptPatchBuilder =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = HostServiceConfigPatch> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct HostRuntimeDeps {
    pub endpoint: Arc<IrohTransportEndpoint>,
    pub orchestrator: Arc<HostSessionOrchestrator>,
    pub file_transfer: Arc<FileTransferService>,
    pub clipboard: Option<Arc<dyn ClipboardPort>>,
    pub system_control: Arc<dyn HostPowerControlPort>,
    pub audio_endpoint: Option<Arc<dyn AudioEndpointPort>>,
    pub terminal_port: Option<Arc<dyn PersistentTerminalPort>>,
    pub sleep_inhibitor: Option<Arc<dyn SleepInhibitPort>>,
    pub displays: Vec<DisplayInfo>,
    pub download_dir: PathBuf,
    pub download_dir_resolver: DownloadDirResolver,
    pub allow_file_transfer: Arc<AtomicBool>,
    pub prefer_hardware_encoder: bool,
    pub prefer_vram_zero_copy: bool,
    pub enable_audio_capture: bool,
    pub use_paired_capture_and_input: bool,
    pub capturer_builder: CapturerBuilder,
    pub injector_builder: InjectorBuilder,
    pub on_sessions_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    pub encoder_override: Option<ghostdesk_media::EncoderSelectionOverride>,
}

impl HostRuntimeDeps {
    pub fn production(
        endpoint: Arc<IrohTransportEndpoint>,
        orchestrator: Arc<HostSessionOrchestrator>,
        file_transfer: Arc<FileTransferService>,
        clipboard: Option<Arc<dyn ClipboardPort>>,
        displays: Vec<DisplayInfo>,
        download_dir: PathBuf,
    ) -> Self {
        Self::production_with_power_control(
            endpoint,
            orchestrator,
            file_transfer,
            clipboard,
            displays,
            download_dir,
            create_host_power_control(),
        )
    }

    pub fn production_with_power_control(
        endpoint: Arc<IrohTransportEndpoint>,
        orchestrator: Arc<HostSessionOrchestrator>,
        file_transfer: Arc<FileTransferService>,
        clipboard: Option<Arc<dyn ClipboardPort>>,
        displays: Vec<DisplayInfo>,
        download_dir: PathBuf,
        system_control: Arc<dyn HostPowerControlPort>,
    ) -> Self {
        let dir_for_resolver = download_dir.clone();
        Self {
            endpoint,
            orchestrator,
            file_transfer,
            clipboard,
            system_control,
            audio_endpoint: None,
            terminal_port: None,
            sleep_inhibitor: None,
            displays,
            download_dir,
            download_dir_resolver: Arc::new(move || dir_for_resolver.clone()),
            allow_file_transfer: Arc::new(AtomicBool::new(true)),
            prefer_hardware_encoder: true,
            prefer_vram_zero_copy: cfg!(any(windows, target_os = "macos")),
            enable_audio_capture: true,
            use_paired_capture_and_input: true,
            capturer_builder: Arc::new(|display_id, pool| {
                CaptureFactory::create(Some(display_id), pool).map(|(_, cap)| cap)
            }),
            injector_builder: Arc::new(InputInjectorFactory::create),
            on_sessions_changed: None,
            encoder_override: None,
        }
    }
}

pub struct HostRuntimeService {
    pub(super) deps: HostRuntimeDeps,
    video_backpressure_hub: Arc<VideoDisplayBackpressureHub>,
    pub(super) headless_display: headless_display::HeadlessDisplayCoordinator,
    pub(super) cancel: CancellationToken,
    accept_task: AsyncMutex<Option<JoinHandle<()>>>,
    pub(super) active_sessions: Arc<AsyncMutex<HashMap<SessionId, RunningHostSession>>>,
    pub(super) accepted_tasks: StdMutex<Vec<JoinHandle<()>>>,
    pub(super) starting_peers: StdMutex<HashMap<SessionId, Arc<IrohPeerTransport>>>,
    pub(super) disconnecting_ids: StdMutex<HashSet<SessionId>>,
    pub(super) pre_handshake_hook: StdMutex<Option<PreHandshakeHook>>,
    pub(super) config_root: StdMutex<Option<PathBuf>>,
    pub(super) viewport_fit:
        StdMutex<Option<Arc<ghostdesk_infrastructure::HostViewportFitController>>>,
    pub(super) drop_target_resolver: StdMutex<Option<DropTargetDirResolver>>,
    pub(super) system_clipboard:
        StdMutex<Option<Arc<ghostdesk_infrastructure::SystemClipboardPort>>>,
    pub(super) preferred_virtual_mic: Arc<StdRwLock<Option<String>>>,
    pub(super) elevation_in_progress: Arc<AtomicBool>,
    pub(super) window_cmd_tx:
        StdMutex<Option<crossbeam_channel::Sender<crate::runtime::WindowCommand>>>,
    pub(super) service_adopt_patch_builder: StdMutex<Option<ServiceAdoptPatchBuilder>>,
}

#[cfg(windows)]
pub(crate) fn ensure_physical_input_executor_installed() -> Result<(), AppError> {
    let worker = ghostdesk_media::shared_win_sendinput_worker();
    ghostdesk_infrastructure::install_global_physical_input_executor(worker).map_err(AppError::from)
}

#[cfg(not(windows))]
pub(crate) fn ensure_physical_input_executor_installed() -> Result<(), AppError> {
    Ok(())
}

impl HostRuntimeService {
    pub fn start(runtime: &tokio::runtime::Handle, deps: HostRuntimeDeps) -> Arc<Self> {
        if let Err(err) = ensure_physical_input_executor_installed() {
            tracing::warn!("Failed to initialize the physical input lock executor: {err}");
        }
        if deps.enable_audio_capture || deps.audio_endpoint.is_some() {
            let mut caps = deps.orchestrator.platform_capabilities();
            caps.supports_mic_passthrough |= has_paired_virtual_mic_endpoint();
            caps.supports_voice_intercom |= has_audio_playback_endpoint();
            deps.orchestrator.set_platform_capabilities(caps);
        }

        let cancel = CancellationToken::new();
        let active_sessions = Arc::new(AsyncMutex::new(HashMap::new()));
        let service = Arc::new(Self {
            deps,
            video_backpressure_hub: VideoDisplayBackpressureHub::new(),
            headless_display: headless_display::HeadlessDisplayCoordinator::new(),
            cancel,
            accept_task: AsyncMutex::new(None),
            active_sessions,
            accepted_tasks: StdMutex::new(Vec::new()),
            starting_peers: StdMutex::new(HashMap::new()),
            disconnecting_ids: StdMutex::new(HashSet::new()),
            pre_handshake_hook: StdMutex::new(None),
            config_root: StdMutex::new(None),
            viewport_fit: StdMutex::new(None),
            drop_target_resolver: StdMutex::new(None),
            system_clipboard: StdMutex::new(None),
            preferred_virtual_mic: Arc::new(StdRwLock::new(None)),
            elevation_in_progress: Arc::new(AtomicBool::new(false)),
            window_cmd_tx: StdMutex::new(None),
            service_adopt_patch_builder: StdMutex::new(None),
        });

        let svc_for_loop = Arc::clone(&service);
        let handle = runtime.spawn(async move {
            svc_for_loop.run_accept_loop().await;
        });
        if let Ok(mut guard) = service.accept_task.try_lock() {
            *guard = Some(handle);
        }
        service
    }

    pub fn start_inactive(deps: HostRuntimeDeps) -> Arc<Self> {
        if let Err(err) = ensure_physical_input_executor_installed() {
            tracing::warn!("Failed to initialize the physical input lock executor: {err}");
        }
        Arc::new(Self {
            deps,
            video_backpressure_hub: VideoDisplayBackpressureHub::new(),
            headless_display: headless_display::HeadlessDisplayCoordinator::new(),
            cancel: CancellationToken::new(),
            accept_task: AsyncMutex::new(None),
            active_sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            accepted_tasks: StdMutex::new(Vec::new()),
            starting_peers: StdMutex::new(HashMap::new()),
            disconnecting_ids: StdMutex::new(HashSet::new()),
            pre_handshake_hook: StdMutex::new(None),
            config_root: StdMutex::new(None),
            viewport_fit: StdMutex::new(None),
            drop_target_resolver: StdMutex::new(None),
            system_clipboard: StdMutex::new(None),
            preferred_virtual_mic: Arc::new(StdRwLock::new(None)),
            elevation_in_progress: Arc::new(AtomicBool::new(false)),
            window_cmd_tx: StdMutex::new(None),
            service_adopt_patch_builder: StdMutex::new(None),
        })
    }

    async fn run_accept_loop(self: Arc<Self>) {
        loop {
            let peer = tokio::select! {
                _ = self.cancel.cancelled() => break,
                accepted = self.deps.endpoint.accept_peer() => match accepted {
                    Ok(peer) => Arc::new(peer),
                    Err(err) => {
                        if self.cancel.is_cancelled() || self.deps.endpoint.is_closed() {
                            break;
                        }
                        warn!("The host failed to accept an inbound connection: {err}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                }
            };

            let svc = Arc::clone(&self);
            let task = tokio::spawn(async move {
                svc.handle_accepted_peer(peer).await;
            });
            let mut tasks = self
                .accepted_tasks
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            tasks.retain(|handle| !handle.is_finished());
            tasks.push(task);
        }
    }

    async fn handle_accepted_peer(self: Arc<Self>, peer: Arc<IrohPeerTransport>) {
        let maybe_hook = self
            .pre_handshake_hook
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(hook) = maybe_hook {
            hook(peer.remote_endpoint_id()).await;
        }

        let handshake_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(10));
        let shared = Box::new(SharedPeerTransport::new(Arc::clone(&peer)));
        let mut record = match self
            .deps
            .orchestrator
            .handle_incoming_peer(shared, Utc::now(), handshake_deadline)
            .await
        {
            Ok(record) => record,
            Err(err) => {
                debug!(
                    "The inbound connection did not pass the handshake or authentication: {err}"
                );
                return;
            }
        };
        self.starting_peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(record.session_id, Arc::clone(&peer));

        self.reap_stale_sessions().await;

        info!(
            session_id = %record.session_id,
            peer = %record.peer_endpoint.short_label(),
            video_free = !record.owns_interactive_slot(),
            codec = ?record.negotiated.selected_codec,
            "The host inbound session handshake finished; starting the managed pipeline"
        );

        let pump_hooks = self.snapshot_pump_hooks();
        let is_video_session = record.is_desktop_video_session();
        if is_video_session {
            peer.set_video_backpressure_hub(Arc::clone(&self.video_backpressure_hub));
        }
        if is_video_session && self.deps.sleep_inhibitor.is_some() {
            let existing_desktop = self
                .active_sessions
                .lock()
                .await
                .values()
                .filter(|s| !s.is_video_free())
                .count();
            self.sync_sleep_inhibition(existing_desktop.saturating_add(1));
            let _ = tokio::task::spawn_blocking(ghostdesk_media::wake_windows_display).await;
        }

        let mut effective_deps = self.deps.clone();
        let hw_allowed =
            effective_deps.prefer_hardware_encoder && ghostdesk_media::is_hardware_codec_allowed();
        effective_deps.prefer_hardware_encoder = hw_allowed;
        effective_deps.prefer_vram_zero_copy = effective_deps.prefer_vram_zero_copy && hw_allowed;
        let prepare_result = if is_video_session {
            self.prepare_headless_display_after_auth(
                &mut record,
                &mut effective_deps,
                peer.as_ref(),
            )
            .await
        } else {
            Ok(())
        };
        let started = match prepare_result {
            Ok(()) => {
                spawn_session_pumps(
                    &effective_deps,
                    &self.cancel,
                    record.clone(),
                    Arc::clone(&peer),
                    pump_hooks,
                )
                .await
            }
            Err(err) => Err(err),
        };
        match started {
            Ok(running) => {
                let sid = running.session_id();
                let is_video_free = running.is_video_free();
                let reclaim_notify = running.reclaim_token();
                let (previous, desktop_count) = {
                    let mut guard = self.active_sessions.lock().await;
                    let prev = guard.insert(sid, running);
                    self.starting_peers
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&sid);
                    let count = guard.values().filter(|s| !s.is_video_free()).count();
                    (prev, count)
                };
                self.sync_sleep_inhibition(desktop_count);
                if !is_video_free {
                    self.notify_sessions_changed();
                }
                if let Some(old) = previous {
                    old.shutdown(ShutdownDeadline::from_timeout(SESSION_RECLAIM_TIMEOUT))
                        .await;
                }
                let svc_reap = Arc::clone(&self);
                tokio::spawn(async move {
                    reclaim_notify.cancelled().await;
                    svc_reap.reclaim_session(sid).await;
                });
            }
            Err(err) => {
                self.starting_peers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&record.session_id);
                self.release_headless_display_for_session(record.session_id);
                if is_video_session {
                    let desktop_count = self
                        .active_sessions
                        .lock()
                        .await
                        .values()
                        .filter(|s| !s.is_video_free())
                        .count();
                    self.sync_sleep_inhibition(desktop_count);
                }
                let readable_reason = format_media_start_failure(&err);
                warn!(session_id = %record.session_id, "Failed to start the host session media pipeline: {err}");
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    peer.send_control(&ControlMessage::SessionClosing {
                        reason: readable_reason.clone(),
                    }),
                )
                .await;
                let _ = self
                    .deps
                    .orchestrator
                    .disconnect_session(
                        record.session_id,
                        &readable_reason,
                        ShutdownDeadline::from_timeout(Duration::from_secs(2)),
                    )
                    .await;
            }
        }
    }

    pub(super) async fn reclaim_session(&self, session_id: SessionId) -> bool {
        let (removed, desktop_count) = {
            let mut guard = self.active_sessions.lock().await;
            self.starting_peers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&session_id);
            let r = guard.remove(&session_id);
            let count = guard.values().filter(|s| !s.is_video_free()).count();
            (r, count)
        };
        self.disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&session_id);
        self.sync_sleep_inhibition(desktop_count);
        self.release_headless_display_for_session(session_id);
        if let Some(session) = removed {
            let was_video_free = session.is_video_free();
            session
                .shutdown(ShutdownDeadline::from_timeout(SESSION_RECLAIM_TIMEOUT))
                .await;
            let _ = self
                .deps
                .orchestrator
                .disconnect_session(
                    session_id,
                    "session exited",
                    ShutdownDeadline::from_timeout(Duration::from_secs(1)),
                )
                .await;
            debug!(%session_id, "Reclaimed resources of host sessions that exited or were replaced automatically");
            if !was_video_free {
                self.notify_sessions_changed();
            }
            true
        } else {
            false
        }
    }

    pub async fn shutdown(&self, deadline: ShutdownDeadline) -> Result<(), AppError> {
        self.cancel.cancel();
        if let Some(handle) = self.accept_task.lock().await.take() {
            handle.abort();
            let remaining = deadline.remaining();
            if !remaining.is_zero() {
                let _ = tokio::time::timeout(remaining, handle).await;
            }
        }
        let accepted_tasks: Vec<JoinHandle<()>> = self
            .accepted_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        for mut task in accepted_tasks {
            let remaining = deadline.remaining();
            if remaining.is_zero() {
                task.abort();
                let _ = task.await;
                continue;
            }
            if tokio::time::timeout(remaining, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
        let sessions: Vec<RunningHostSession> = {
            let mut guard = self.active_sessions.lock().await;
            self.starting_peers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            guard.drain().map(|(_, sess)| sess).collect()
        };
        self.headless_display.clear_all();
        self.sync_sleep_inhibition(0);
        for session in sessions {
            session.shutdown(deadline).await;
        }
        if let Some(ref audio_ep) = self.deps.audio_endpoint {
            let _ = audio_ep.restore_original_default_mic();
        }
        let orch_res = self.deps.orchestrator.shutdown_all(deadline).await;
        let security_res = self.deps.system_control.reconcile_security_resources();
        orch_res.and(security_res)
    }
}
