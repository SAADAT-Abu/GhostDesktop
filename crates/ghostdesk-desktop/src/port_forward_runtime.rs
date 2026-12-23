//! @author kongweiguang

#[path = "port_forward_bridge.rs"]
mod bridge;

use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{AppError, ports::transport::PeerTransport};
use ghostdesk_domain::{DeviceId, PortMappingRule, PortProtocol, SessionId};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

pub use bridge::handle_host_port_forward_stream;
use bridge::{ViewerTcpTunnelSpec, run_viewer_tcp_tunnel};

pub type TransportRefreshFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Arc<dyn PeerTransport>, AppError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct ForwardOwnerContext {
    pub device_id: Option<DeviceId>,
    pub session_id: Option<SessionId>,
    pub refresher: Option<TransportRefreshFn>,
}

struct ActiveForwardListener {
    device_id: Option<DeviceId>,
    session_id: Option<SessionId>,
    local_addr: SocketAddr,
    target_host: String,
    target_port: u16,
    transport_slot: Arc<RwLock<Arc<dyn PeerTransport>>>,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

pub struct PortForwardRuntime {
    listeners: Mutex<HashMap<Uuid, ActiveForwardListener>>,
    rule_owners: Mutex<HashMap<Uuid, DeviceId>>,
    next_stream_id: Arc<AtomicU64>,
}

impl Default for PortForwardRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl PortForwardRuntime {
    pub fn new() -> Self {
        Self {
            listeners: Mutex::new(HashMap::new()),
            rule_owners: Mutex::new(HashMap::new()),
            next_stream_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn bind_rule_owner(&self, rule_id: Uuid, device_id: DeviceId) {
        self.rule_owners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(rule_id, device_id);
    }

    pub fn rule_owner(&self, rule_id: Uuid) -> Option<DeviceId> {
        self.rule_owners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&rule_id)
            .copied()
    }

    pub fn remove_rule_owner(&self, rule_id: Uuid) {
        self.rule_owners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&rule_id);
    }

    pub fn start_tcp_forward_with_owner(
        &self,
        runtime_handle: &tokio::runtime::Handle,
        rule: PortMappingRule,
        transport: Arc<dyn PeerTransport>,
        owner: ForwardOwnerContext,
    ) -> Result<SocketAddr, AppError> {
        rule.validate()?;
        if rule.protocol != PortProtocol::Tcp {
            return Err(AppError::InvalidState(
                "The port forwarding runtime currently only supports two-way TCP tunnels"
                    .to_owned(),
            ));
        }
        if let Some(dev_id) = owner.device_id {
            self.bind_rule_owner(rule.id, dev_id);
        }

        if rule.bind_port != 0 {
            let mut guard = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = guard.get_mut(&rule.id)
                && existing.local_addr.port() == rule.bind_port
                && existing.local_addr.ip().to_string() == rule.bind_host
                && existing.target_host == rule.target_host
                && existing.target_port == rule.target_port
                && !existing.task.is_finished()
            {
                if owner.device_id.is_some() {
                    existing.device_id = owner.device_id;
                }
                if owner.session_id.is_some() {
                    existing.session_id = owner.session_id;
                }
                *existing
                    .transport_slot
                    .write()
                    .unwrap_or_else(|p| p.into_inner()) = transport;
                return Ok(existing.local_addr);
            }
        }

        self.stop_tcp_forward_sync(rule.id);

        let bind_target = format!("{}:{}", rule.bind_host, rule.bind_port);
        let std_listener = std::net::TcpListener::bind(&bind_target).map_err(|err| {
            AppError::Transport(format!(
                "Local port {} is in use or cannot be bound ({bind_target}): {err}",
                rule.bind_port
            ))
        })?;
        std_listener.set_nonblocking(true).map_err(|err| {
            AppError::Transport(format!(
                "Failed to set the local listener to non-blocking mode: {err}"
            ))
        })?;
        let local_addr = std_listener.local_addr().map_err(|err| {
            AppError::Transport(format!("Failed to read the local listening address: {err}"))
        })?;

        let listener = {
            let _guard = runtime_handle.enter();
            TcpListener::from_std(std_listener).map_err(|err| {
                AppError::Transport(format!("Failed to register the async TCP listener: {err}"))
            })?
        };

        let transport_slot = Arc::new(RwLock::new(transport));
        let slot_for_loop = Arc::clone(&transport_slot);
        let refresher = owner.refresher;
        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let stream_counter = Arc::clone(&self.next_stream_id);
        let rule_id = rule.id;
        let remote_host = rule.target_host.clone();
        let remote_port = rule.target_port;

        let task = runtime_handle.spawn(async move {
            info!(
                %rule_id,
                %local_addr,
                %remote_host,
                remote_port,
                "Plane 3 local TCP port forwarding listener started"
            );
            loop {
                let (tcp_stream, peer_addr) = tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok(pair) => pair,
                        Err(err) => {
                            warn!(%rule_id, "Local TCP port forwarding accept failed: {err}");
                            tokio::select! {
                                _ = cancel_loop.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                            }
                        }
                    }
                };
                let stream_id = stream_counter.fetch_add(1, Ordering::Relaxed);
                let spec = ViewerTcpTunnelSpec {
                    transport_slot: Arc::clone(&slot_for_loop),
                    refresher: refresher.clone(),
                    stream_id,
                    rule_id,
                    target_host: remote_host.clone(),
                    target_port: remote_port,
                    cancel: cancel_loop.child_token(),
                };
                tokio::spawn(async move {
                    if let Err(err) = run_viewer_tcp_tunnel(tcp_stream, spec).await {
                        debug!(%peer_addr, stream_id, "TCP port forwarding sub-tunnel ended: {err}");
                    }
                });
            }
        });

        let target_host_saved = rule.target_host.clone();
        let target_port_saved = rule.target_port;
        let mut guard = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(old) = guard.insert(
            rule_id,
            ActiveForwardListener {
                device_id: owner.device_id,
                session_id: owner.session_id,
                local_addr,
                target_host: target_host_saved,
                target_port: target_port_saved,
                transport_slot,
                cancel,
                task,
            },
        ) {
            old.cancel.cancel();
            old.task.abort();
        }
        Ok(local_addr)
    }

    pub async fn start_tcp_forward(
        &self,
        rule: PortMappingRule,
        transport: Arc<dyn PeerTransport>,
    ) -> Result<SocketAddr, AppError> {
        let needs_stop = {
            let guard = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
            guard.get(&rule.id).is_some_and(|existing| {
                rule.bind_port == 0
                    || existing.local_addr.port() != rule.bind_port
                    || existing.local_addr.ip().to_string() != rule.bind_host
                    || existing.target_host != rule.target_host
                    || existing.target_port != rule.target_port
                    || existing.task.is_finished()
            })
        };
        if needs_stop {
            self.stop_tcp_forward(rule.id).await;
        }
        self.start_tcp_forward_with_owner(
            &tokio::runtime::Handle::current(),
            rule,
            transport,
            ForwardOwnerContext::default(),
        )
    }

    pub fn rebind_transport_for_session(
        &self,
        session_id: SessionId,
        device_id: Option<DeviceId>,
        fresh_transport: Arc<dyn PeerTransport>,
    ) -> usize {
        let mut rebound = 0usize;
        let mut guard = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
        for listener in guard.values_mut() {
            let matches_session = listener.session_id == Some(session_id);
            let matches_device = device_id.is_some() && listener.device_id == device_id;
            if matches_session || matches_device {
                listener.session_id = Some(session_id);
                *listener
                    .transport_slot
                    .write()
                    .unwrap_or_else(|p| p.into_inner()) = Arc::clone(&fresh_transport);
                rebound += 1;
            }
        }
        rebound
    }

    pub fn active_count_sync(&self) -> usize {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    pub fn active_count_for_session(
        &self,
        session_id: SessionId,
        device_id: Option<DeviceId>,
    ) -> usize {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|item| {
                item.session_id == Some(session_id)
                    || (device_id.is_some() && item.device_id == device_id)
            })
            .count()
    }

    pub async fn active_count(&self) -> usize {
        self.active_count_sync()
    }

    pub fn local_addr_sync(&self, rule_id: Uuid) -> Option<SocketAddr> {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&rule_id)
            .map(|item| item.local_addr)
    }

    pub async fn local_addr(&self, rule_id: Uuid) -> Option<SocketAddr> {
        self.local_addr_sync(rule_id)
    }

    pub fn snapshot_bound_addrs_sync(&self) -> HashMap<Uuid, SocketAddr> {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(id, item)| (*id, item.local_addr))
            .collect()
    }

    pub async fn snapshot_bound_addrs(&self) -> HashMap<Uuid, SocketAddr> {
        self.snapshot_bound_addrs_sync()
    }

    pub fn stop_tcp_forward_sync(&self, rule_id: Uuid) -> bool {
        let removed = self
            .listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&rule_id);
        let Some(item) = removed else {
            return false;
        };
        item.cancel.cancel();
        item.task.abort();
        true
    }

    pub async fn stop_tcp_forward(&self, rule_id: Uuid) -> bool {
        let removed = self
            .listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&rule_id);
        let Some(item) = removed else {
            return false;
        };
        item.cancel.cancel();
        item.task.abort();
        let _ = tokio::time::timeout(Duration::from_millis(500), item.task).await;
        true
    }

    pub async fn shutdown_all(&self) {
        let active: Vec<ActiveForwardListener> = {
            let mut guard = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
            guard.drain().map(|(_, item)| item).collect()
        };
        for item in active {
            item.cancel.cancel();
            item.task.abort();
            let _ = tokio::time::timeout(Duration::from_millis(500), item.task).await;
        }
    }
}
