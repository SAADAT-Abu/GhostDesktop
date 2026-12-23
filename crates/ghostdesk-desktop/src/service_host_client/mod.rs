//! @author kongweiguang

mod adopt;
mod api;
mod convergence;
mod identity;
mod ipc;
mod revision;
mod rollback;
mod snapshot;
mod state;

pub use ipc::CODEC_PROBE_IPC_TIMEOUT;
pub use state::{ConfigConvergenceSnapshot, ConvergenceState};

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use crossbeam_channel::Sender;
use ghostdesk_application::ports::transport::PeerAddress;
use ghostdesk_domain::{EndpointIdentity, SessionId};
use ghostdesk_infrastructure::{
    HostAssistAuthModeDto, HostIncomingControllerDto, HostServiceAdoptPayload,
    HostServiceConfigPatch, HostServiceSnapshot,
};
use ghostdesk_ui::{AssistAuthMode as UiAssistAuthMode, IncomingControllerSession};
use tokio_util::sync::CancellationToken;

use crate::runtime::WindowCommand;
use state::ConnectionState;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ConnectionTransition {
    pub prev_online: bool,
    pub changed: bool,
}

pub(super) struct ServiceHostClientInit {
    pub(super) pipe_name: String,
    pub(super) runtime_handle: tokio::runtime::Handle,
    pub(super) initial_snapshot: HostServiceSnapshot,
    pub(super) transport_connected: bool,
    pub(super) connection_failed: bool,
    pub(super) pending_adopt: Option<HostServiceAdoptPayload>,
    pub(super) initial_config: HostServiceConfigPatch,
    pub(super) config_revisioned: bool,
    pub(super) allow_legacy_fallback: bool,
    pub(super) expected_endpoint_id: EndpointIdentity,
    pub(super) assume_ready: bool,
    pub(super) window_cmd_tx: Sender<WindowCommand>,
}

pub struct ServiceHostClient {
    pub(super) pipe_name: String,
    pub(super) runtime_handle: tokio::runtime::Handle,
    pub(super) snapshot: Arc<Mutex<HostServiceSnapshot>>,
    pub(super) snapshot_epoch: Arc<AtomicU64>,
    connected_online: Arc<Mutex<ConnectionState>>,
    pub(super) pending_adopt: Arc<Mutex<Option<HostServiceAdoptPayload>>>,
    pub(super) disconnecting_ids: Arc<Mutex<HashSet<SessionId>>>,
    pub(super) mutation_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) expected_endpoint_id: EndpointIdentity,
    pub(super) allow_legacy_fallback: bool,
    pub(super) window_cmd_tx: Sender<WindowCommand>,
    pub(super) poll_cancel: CancellationToken,
}

impl ServiceHostClient {
    pub fn from_test_snapshot(
        pipe_name: String,
        runtime_handle: tokio::runtime::Handle,
        initial_snapshot: HostServiceSnapshot,
        window_cmd_tx: Sender<WindowCommand>,
    ) -> Arc<Self> {
        let expected_endpoint_id = initial_snapshot.endpoint_id.clone();
        let assume_ready = initial_snapshot.identity_adopted;
        Self::assemble(ServiceHostClientInit {
            pipe_name,
            runtime_handle,
            initial_snapshot,
            transport_connected: true,
            connection_failed: false,
            pending_adopt: None,
            initial_config: HostServiceConfigPatch::default(),
            config_revisioned: false,
            allow_legacy_fallback: true,
            expected_endpoint_id,
            assume_ready,
            window_cmd_tx,
        })
    }

    pub fn from_test_snapshot_with_pending_adopt(
        pipe_name: String,
        runtime_handle: tokio::runtime::Handle,
        initial_snapshot: HostServiceSnapshot,
        pending_adopt: HostServiceAdoptPayload,
        desired_hardware_codec_enabled: Option<bool>,
        window_cmd_tx: Sender<WindowCommand>,
    ) -> Arc<Self> {
        let expected_endpoint_id = initial_snapshot.endpoint_id.clone();
        let mut initial_config = pending_adopt.config.clone();
        if let Some(enabled) = desired_hardware_codec_enabled {
            initial_config.hardware_codec_enabled = Some(enabled);
        }
        Self::assemble(ServiceHostClientInit {
            pipe_name,
            runtime_handle,
            initial_snapshot,
            transport_connected: true,
            connection_failed: false,
            pending_adopt: Some(pending_adopt),
            initial_config,
            config_revisioned: false,
            allow_legacy_fallback: true,
            expected_endpoint_id,
            assume_ready: false,
            window_cmd_tx,
        })
    }

    pub fn from_test_snapshot_with_convergence(
        pipe_name: String,
        runtime_handle: tokio::runtime::Handle,
        initial_snapshot: HostServiceSnapshot,
        expected_endpoint_id: EndpointIdentity,
        initial_config: HostServiceConfigPatch,
        pending_adopt: Option<HostServiceAdoptPayload>,
        window_cmd_tx: Sender<WindowCommand>,
    ) -> Arc<Self> {
        Self::assemble(ServiceHostClientInit {
            pipe_name,
            runtime_handle,
            initial_snapshot,
            transport_connected: true,
            connection_failed: false,
            pending_adopt,
            initial_config,
            config_revisioned: true,
            allow_legacy_fallback: false,
            expected_endpoint_id,
            assume_ready: false,
            window_cmd_tx,
        })
    }

    pub fn from_test_snapshot_with_legacy_fallback_convergence(
        pipe_name: String,
        runtime_handle: tokio::runtime::Handle,
        initial_snapshot: HostServiceSnapshot,
        expected_endpoint_id: EndpointIdentity,
        initial_config: HostServiceConfigPatch,
        pending_adopt: Option<HostServiceAdoptPayload>,
        window_cmd_tx: Sender<WindowCommand>,
    ) -> Arc<Self> {
        Self::assemble(ServiceHostClientInit {
            pipe_name,
            runtime_handle,
            initial_snapshot,
            transport_connected: true,
            connection_failed: false,
            pending_adopt,
            initial_config,
            config_revisioned: true,
            allow_legacy_fallback: true,
            expected_endpoint_id,
            assume_ready: false,
            window_cmd_tx,
        })
    }

    fn assemble(init: ServiceHostClientInit) -> Arc<Self> {
        let initial_identity_verified = init.transport_connected
            && !init.connection_failed
            && init.pending_adopt.is_none()
            && init.initial_snapshot.identity_adopted
            && init.initial_snapshot.endpoint_id == init.expected_endpoint_id;
        let connection = ConnectionState::new(
            init.transport_connected,
            init.connection_failed,
            init.initial_config,
            init.config_revisioned,
            init.assume_ready && init.initial_snapshot.identity_adopted,
            initial_identity_verified,
        );
        Arc::new(Self {
            pipe_name: init.pipe_name,
            runtime_handle: init.runtime_handle,
            snapshot: Arc::new(Mutex::new(init.initial_snapshot)),
            snapshot_epoch: Arc::new(AtomicU64::new(0)),
            connected_online: Arc::new(Mutex::new(connection)),
            pending_adopt: Arc::new(Mutex::new(init.pending_adopt)),
            disconnecting_ids: Arc::new(Mutex::new(HashSet::new())),
            mutation_lock: Arc::new(tokio::sync::Mutex::new(())),
            expected_endpoint_id: init.expected_endpoint_id,
            allow_legacy_fallback: init.allow_legacy_fallback,
            window_cmd_tx: init.window_cmd_tx,
            poll_cancel: CancellationToken::new(),
        })
    }

    pub fn snapshot(&self) -> HostServiceSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn convergence_snapshot(&self) -> ConfigConvergenceSnapshot {
        self.connected_online
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot()
    }

    pub fn is_online(&self) -> bool {
        self.convergence_snapshot().state == ConvergenceState::Ready
    }

    pub fn is_transport_connected(&self) -> bool {
        self.convergence_snapshot().state != ConvergenceState::Disconnected
    }

    pub fn connection_failed(&self) -> bool {
        self.connected_online
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .connection_failed
    }

    pub fn connection_generation(&self) -> u64 {
        self.connected_online
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .connection_gen
    }

    pub(self) fn capture_snapshot_stamp(&self) -> state::SnapshotStamp {
        let _snapshot_guard = lock_unpoison(&self.snapshot);
        let connection = lock_unpoison(&self.connected_online);
        state::SnapshotStamp {
            epoch: self.snapshot_epoch.load(SNAPSHOT_ORDERING),
            generation: connection.connection_gen,
        }
    }

    pub fn expected_endpoint_id(&self) -> EndpointIdentity {
        self.expected_endpoint_id.clone()
    }

    pub fn endpoint_id(&self) -> EndpointIdentity {
        self.snapshot().endpoint_id
    }

    pub fn peer_address(&self) -> PeerAddress {
        let snap = self.snapshot();
        PeerAddress {
            endpoint_id: snap.endpoint_id,
            relay_url: snap.relay_url,
            direct_addrs: snap.direct_addrs,
        }
    }

    pub fn temporary_pin(&self) -> String {
        self.snapshot().current_pin
    }

    pub fn incoming_controllers(&self) -> Vec<IncomingControllerSession> {
        let disconnecting = self
            .disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        self.snapshot()
            .incoming_controllers
            .into_iter()
            .filter(|dto| !disconnecting.contains(&dto.session_id))
            .map(dto_to_incoming_session)
            .collect()
    }

    pub fn mark_session_disconnecting(&self, session_id: SessionId) -> bool {
        let exists = self
            .snapshot()
            .incoming_controllers
            .iter()
            .any(|c| c.session_id == session_id);
        if !exists {
            return false;
        }
        self.disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id)
    }

    pub fn mark_all_sessions_disconnecting(&self) -> Vec<SessionId> {
        let ids: Vec<SessionId> = self
            .snapshot()
            .incoming_controllers
            .into_iter()
            .map(|c| c.session_id)
            .collect();
        if !ids.is_empty() {
            let mut guard = self
                .disconnecting_ids
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for &sid in &ids {
                guard.insert(sid);
            }
        }
        ids
    }

    pub fn shutdown(&self) {
        self.poll_cancel.cancel();
    }
}

pub fn map_ui_auth_mode_to_dto(mode: UiAssistAuthMode) -> HostAssistAuthModeDto {
    match mode {
        UiAssistAuthMode::PinOnly => HostAssistAuthModeDto::PinOnly,
        UiAssistAuthMode::UnattendedOnly => HostAssistAuthModeDto::UnattendedOnly,
        UiAssistAuthMode::Both => HostAssistAuthModeDto::Both,
    }
}

fn dto_to_incoming_session(dto: HostIncomingControllerDto) -> IncomingControllerSession {
    IncomingControllerSession {
        session_id: dto.session_id,
        peer_endpoint: dto.peer_endpoint,
        client_name: dto.client_name,
        client_os: dto.client_os,
        access_mode: dto.access_mode,
        same_account: dto.same_account,
        connected_secs: dto.connected_secs,
    }
}

pub(super) fn lock_unpoison<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

pub(super) const SNAPSHOT_ORDERING: Ordering = Ordering::SeqCst;
