//! @author kongweiguang

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use ghostdesk_application::{
    AppError, ControlMessage, CursorBackendCapabilities, CursorCaptureMode, CursorMode,
    CursorObservation, CursorStreamScope, FEAT_CURSOR_PRESENTATION, HostCursorCoordinator,
};
use ghostdesk_media::{
    CursorBoundaryFeed, CursorCaptureBoundary, CursorMailbox, HostCursorCommandHandle,
    HostMediaRunner,
};
use ghostdesk_protocol::CursorBitmap;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(crate) trait CursorModeController {
    fn set_mode(&self, mode: CursorCaptureMode) -> Result<CursorCaptureMode, AppError>;
    fn applied_state(&self) -> (u64, CursorCaptureMode);
}

pub(crate) fn peer_supports_cursor_presentation(feature_bits: u64) -> bool {
    feature_bits & FEAT_CURSOR_PRESENTATION != 0
}

pub type CursorTransport = Arc<
    dyn Fn(ControlMessage) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync + 'static,
>;

#[derive(Clone)]
pub struct CursorPublisher {
    tx: mpsc::Sender<ControlMessage>,
    capacity_changed: Arc<Notify>,
    capacity_generation: Arc<(Mutex<u64>, Condvar)>,
    recovery_state: Arc<Mutex<Option<Weak<Mutex<CursorRegistryState>>>>>,
}

impl CursorPublisher {
    pub(crate) fn channel(capacity: usize) -> (Self, mpsc::Receiver<ControlMessage>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (
            Self {
                tx,
                capacity_changed: Arc::new(Notify::new()),
                capacity_generation: Arc::new((Mutex::new(0), Condvar::new())),
                recovery_state: Arc::new(Mutex::new(None)),
            },
            rx,
        )
    }

    pub fn spawn(
        transport: CursorTransport,
        capacity: usize,
        cancel: CancellationToken,
    ) -> (Self, JoinHandle<()>) {
        let (publisher, mut rx) = Self::channel(capacity);
        let capacity_publisher = publisher.clone();
        let task = tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    _ = cancel.cancelled() => break,
                    message = rx.recv() => match message {
                        Some(message) => message,
                        None => break,
                    },
                };
                capacity_publisher.notify_capacity();
                if !transport(message).await {
                    break;
                }
            }
        });
        (publisher, task)
    }

    pub(crate) async fn wait_for_capacity(&self) {
        let notified = self.capacity_changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.tx.capacity() > 0 {
            return;
        }
        notified.await;
    }
}

include!("../../ghostdesk-host/src/session_cursor_capacity.rs");

#[derive(Clone)]
pub(crate) struct CursorRunnerSnapshot {
    pub(crate) mailbox: Arc<CursorMailbox>,
    pub(crate) boundary_feed: CursorBoundaryFeed,
    pub(crate) identity: u64,
    pub(crate) applied_revision: u64,
    pub(crate) applied_mode: CursorCaptureMode,
}

impl CursorRunnerSnapshot {
    pub(crate) fn from_runner(runner: &HostMediaRunner) -> Self {
        let (applied_revision, applied_mode) = runner.applied_cursor_capture_state();
        Self::from_parts(
            runner.cursor_mailbox(),
            runner.cursor_boundary_feed(),
            runner.runner_id(),
            applied_revision,
            applied_mode,
        )
    }

    pub(crate) fn from_parts(
        mailbox: Arc<CursorMailbox>,
        boundary_feed: CursorBoundaryFeed,
        identity: u64,
        applied_revision: u64,
        applied_mode: CursorCaptureMode,
    ) -> Self {
        Self {
            mailbox,
            boundary_feed,
            identity,
            applied_revision,
            applied_mode,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct InFlightCommand {
    pub(crate) target_mode: CursorCaptureMode,
}

pub(crate) const MAX_PENDING_PRESENTATIONS: usize = 128;

#[derive(Clone)]
pub(crate) struct PendingPresentation {
    pub(crate) requested_mode: CursorMode,
    pub(crate) actual_mode: CursorCaptureMode,
    pub(crate) revision: u64,
    pub(crate) first_runner_frame_seq: u64,
    pub(crate) wire_frame_seq: Option<u64>,
    pub(crate) wire_runner_frame_seq: Option<u64>,
    pub(crate) runner_generation: u64,
    pub(crate) force_epoch: bool,
}

#[derive(Default)]
pub(crate) struct PendingPublication {
    pub(crate) presentations: VecDeque<PendingPresentation>,
    pub(crate) needs_forced_snapshot: bool,
}

pub(crate) struct CursorStreamState {
    pub(crate) coordinator: HostCursorCoordinator,
    pub(crate) backend_label: String,
    pub(crate) requested_mode: CursorMode,
    pub(crate) applied_revision: u64,
    pub(crate) applied_mode: CursorCaptureMode,
    pub(crate) in_flight: Option<InFlightCommand>,
    pub(crate) presented: CursorCaptureBoundary,
    pub(crate) presented_requested_mode: CursorMode,
    pub(crate) presented_privacy_active: bool,
    pub(crate) presented_wire_frame_seq: u64,
    pub(crate) mailbox: Option<Arc<CursorMailbox>>,
    pub(crate) boundary_feed: Option<CursorBoundaryFeed>,
    pub(crate) runner_identity: u64,
    pub(crate) runner_generation: u64,
    pub(crate) publication: PendingPublication,
    pub(crate) prepared_wire_frame_seq: Option<u64>,
    pub(crate) prepared_wire_generation: u64,
    pub(crate) prepared_wire_boundaries: Vec<CursorCaptureBoundary>,
    pub(crate) reconciled_policy_revision: u64,
    pub(crate) superseded_preparations: Vec<PreparedWireReservation>,
    pub(crate) pending_initial_presentation: Option<PendingPresentation>,
    pub(crate) last_observation: Option<CursorObservation>,
    pub(crate) cached_shape: Option<(u64, Arc<CursorBitmap>)>,
}

impl CursorStreamState {
    fn new(
        scope: CursorStreamScope,
        requested_mode: CursorMode,
        backend_label: &str,
        view_only: bool,
        peer_supported: bool,
        privacy_active: bool,
    ) -> Self {
        let mut coordinator = HostCursorCoordinator::new(
            scope,
            requested_mode,
            CursorBackendCapabilities::for_backend_label(backend_label),
            view_only,
        );
        coordinator.set_peer_supports_cursor_presentation(peer_supported);
        let planned = coordinator
            .plan_capture_mode(requested_mode, privacy_active)
            .capture_mode;
        Self {
            coordinator,
            backend_label: backend_label.to_owned(),
            requested_mode,
            applied_revision: 0,
            applied_mode: planned,
            in_flight: None,
            presented: CursorCaptureBoundary {
                revision: 0,
                capture_mode: planned,
                first_runner_frame_seq: 1,
            },
            presented_requested_mode: requested_mode,
            presented_privacy_active: privacy_active,
            presented_wire_frame_seq: 0,
            mailbox: None,
            boundary_feed: None,
            runner_identity: 0,
            runner_generation: 0,
            publication: PendingPublication::default(),
            prepared_wire_frame_seq: None,
            prepared_wire_generation: 0,
            prepared_wire_boundaries: Vec::new(),
            reconciled_policy_revision: 0,
            superseded_preparations: Vec::new(),
            pending_initial_presentation: None,
            last_observation: None,
            cached_shape: None,
        }
    }

    pub(crate) fn snapshot(&self) -> Option<CursorObservation> {
        let mut observation = self
            .mailbox
            .as_ref()
            .and_then(|mailbox| mailbox.snapshot())
            .or_else(|| self.last_observation.clone())?;
        if observation.shape.is_none()
            && let Some((shape_id, shape)) = &self.cached_shape
            && *shape_id == observation.shape_id
        {
            observation.shape = Some(Arc::clone(shape));
        }
        Some(observation)
    }

    pub(crate) fn cache_observation(&mut self, observation: &CursorObservation) {
        if let Some(shape) = &observation.shape {
            self.cached_shape = Some((observation.shape_id, Arc::clone(shape)));
        }
        self.last_observation = Some(observation.clone());
    }
}

pub(crate) struct PendingDisplaySwitch {
    pub(crate) display_id: u16,
    pub(crate) backend_label: String,
    pub(crate) binding_generation: u64,
    pub(crate) runner_generation: u64,
    pub(crate) snapshot: CursorRunnerSnapshot,
}

#[derive(Default)]
pub(crate) struct CursorRegistryState {
    pub(crate) primary_display_id: Option<u16>,
    pub(crate) primary: Option<CursorStreamState>,
    pub(crate) displays: HashMap<u16, CursorStreamState>,
    pub(crate) peer_supported: bool,
    pub(crate) privacy_active: bool,
    pub(crate) view_only: bool,
    pub(crate) next_binding_generation: u64,
    pub(crate) publisher: Option<CursorPublisher>,
    pub(crate) pending_display_switch: Option<PendingDisplaySwitch>,
    pub(crate) pending_capture_reconcile: bool,
    pub(crate) desired_policy_revision: u64,
}

pub(crate) struct PrimaryCursorConfig<'a> {
    pub(crate) display_id: u16,
    pub(crate) binding_generation: u64,
    pub(crate) requested_mode: CursorMode,
    pub(crate) backend_label: &'a str,
    pub(crate) view_only: bool,
    pub(crate) peer_supported: bool,
    pub(crate) privacy_active: bool,
}

#[derive(Clone)]
pub(crate) struct HostCursorRegistry {
    pub(crate) state: Arc<Mutex<CursorRegistryState>>,
    pub(crate) changed: Arc<Notify>,
    pub(crate) reconcile_notify: Arc<Notify>,
}

impl Default for HostCursorRegistry {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(CursorRegistryState::default())),
            changed: Arc::new(Notify::new()),
            reconcile_notify: Arc::new(Notify::new()),
        }
    }
}

impl HostCursorRegistry {
    pub(crate) fn lock(&self) -> MutexGuard<'_, CursorRegistryState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn stream_mut(
        state: &mut CursorRegistryState,
        display_id: u16,
    ) -> Option<&mut CursorStreamState> {
        if state.primary_display_id == Some(display_id) {
            state.primary.as_mut()
        } else {
            state.displays.get_mut(&display_id)
        }
    }

    pub(crate) fn stream_ref(
        state: &CursorRegistryState,
        display_id: u16,
    ) -> Option<&CursorStreamState> {
        if state.primary_display_id == Some(display_id) {
            state.primary.as_ref()
        } else {
            state.displays.get(&display_id)
        }
    }

    pub(crate) fn configure_primary(&self, config: PrimaryCursorConfig<'_>) -> CursorCaptureMode {
        let PrimaryCursorConfig {
            display_id,
            binding_generation,
            requested_mode,
            backend_label,
            view_only,
            peer_supported,
            privacy_active,
        } = config;
        let mut state = self.lock();
        state.peer_supported = peer_supported;
        state.privacy_active = privacy_active;
        state.view_only = view_only;
        state.primary_display_id = Some(display_id);
        state.next_binding_generation = state
            .next_binding_generation
            .max(binding_generation.saturating_add(1));
        let stream = CursorStreamState::new(
            CursorStreamScope::Display {
                display_id,
                binding_generation,
            },
            requested_mode,
            backend_label,
            view_only,
            peer_supported,
            privacy_active,
        );
        let planned = stream.applied_mode;
        state.primary = Some(stream);
        state.pending_display_switch = None;
        state.pending_capture_reconcile = false;
        planned
    }

    pub(crate) fn prepare_display(
        &self,
        display_id: u16,
        requested_mode: CursorMode,
        backend_label: &str,
    ) -> (CursorCaptureMode, bool) {
        let mut state = self.lock();
        let privacy_active = state.privacy_active;
        let view_only = state.view_only;
        let peer_supported = state.peer_supported;
        if let Some(stream) = Self::stream_mut(&mut state, display_id) {
            let changed = stream.requested_mode != requested_mode;
            stream.requested_mode = requested_mode;
            let planned = stream
                .coordinator
                .plan_capture_mode(requested_mode, privacy_active)
                .capture_mode;
            if changed && stream.mailbox.is_none() {
                stream.applied_mode = planned;
            }
            if changed {
                state.desired_policy_revision = state.desired_policy_revision.saturating_add(1);
                state.pending_capture_reconcile = true;
                self.reconcile_notify.notify_one();
            }
            return (planned, changed);
        }
        state.next_binding_generation = state.next_binding_generation.saturating_add(1).max(1);
        let binding_generation = state.next_binding_generation;
        let stream = CursorStreamState::new(
            CursorStreamScope::Display {
                display_id,
                binding_generation,
            },
            requested_mode,
            backend_label,
            view_only,
            peer_supported,
            privacy_active,
        );
        let planned = stream.applied_mode;
        state.displays.insert(display_id, stream);
        if state.desired_policy_revision > 0 {
            state.pending_capture_reconcile = true;
            self.reconcile_notify.notify_one();
        }
        (planned, true)
    }

    pub(crate) fn primary_display_id(&self) -> Option<u16> {
        self.lock().primary_display_id
    }

    pub(crate) fn runner_generation(&self, display_id: u16) -> Option<u64> {
        let state = self.lock();
        Self::stream_ref(&state, display_id).map(|stream| stream.runner_generation)
    }

    pub(crate) fn set_requested_mode(&self, requested_mode: CursorMode) -> bool {
        let mut state = self.lock();
        let mut changed = false;
        if let Some(stream) = state.primary.as_mut() {
            changed |= stream.requested_mode != requested_mode;
            stream.requested_mode = requested_mode;
        }
        for stream in state.displays.values_mut() {
            changed |= stream.requested_mode != requested_mode;
            stream.requested_mode = requested_mode;
        }
        state.desired_policy_revision = state.desired_policy_revision.saturating_add(1);
        state.pending_capture_reconcile = true;
        drop(state);
        self.changed.notify_one();
        self.reconcile_notify.notify_one();
        changed
    }

    pub(crate) fn set_privacy_active(&self, active: bool) -> bool {
        let mut state = self.lock();
        let changed = state.privacy_active != active;
        state.privacy_active = active;
        state.desired_policy_revision = state.desired_policy_revision.saturating_add(1);
        state.pending_capture_reconcile = true;
        drop(state);
        self.changed.notify_one();
        self.reconcile_notify.notify_one();
        changed
    }

    pub(crate) fn attach_publisher(&self, publisher: CursorPublisher) {
        publisher.attach_recovery(Arc::downgrade(&self.state));
        self.lock().publisher = Some(publisher);
        self.changed.notify_one();
    }
}

include!("../../ghostdesk-host/src/session_cursor_reconciliation.rs");
include!("../../ghostdesk-host/src/session_cursor_publication.rs");
include!("../../ghostdesk-host/src/session_cursor_wire.rs");
include!("../../ghostdesk-host/src/session_cursor.rs");
include!("../../ghostdesk-host/src/session_cursor_primary_attach.rs");
