//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, AuthMethod, ControlMessage, InstalledAppDescriptor, ShutdownDeadline,
    ViewerConnectRequest,
    ports::{
        storage::DeviceRepository,
        system::RemoteAppCatalogEntry,
        transport::{PeerAddress, PeerTransport, TransportEndpoint},
    },
    viewer::handshake::{execute_viewer_auth, execute_viewer_stream_negotiation},
};
use ghostdesk_domain::{AccessMode, DeviceId, EndpointIdentity, StreamProfile};
use tokio_util::sync::CancellationToken;

use super::{CachedFileTransport, DesktopRuntime};
use crate::shared_peer::{current_device_os, now_unix_us};

impl DesktopRuntime {
    pub fn evict_file_transport(&self, endpoint_id: &EndpointIdentity) {
        let removed = self
            .file_transports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(endpoint_id);
        if let Some(entry) = removed {
            entry.cancel.cancel();
            let transport = entry.transport;
            self.runtime_handle.spawn(async move {
                let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
                let _ = transport
                    .close("evict lightweight transport", deadline.as_instant())
                    .await;
            });
        }
    }

    pub fn reclaim_idle_file_transport(&self, device_id: DeviceId) {
        let has_active_pf_listener = self
            .port_forward_runtime
            .active_count_for_session(ghostdesk_domain::SessionId(device_id.0), Some(device_id))
            > 0;
        if has_active_pf_listener {
            return;
        }
        let has_enabled_pf_rule = {
            let owners = self
                .port_forward_owners
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.port_forward
                .list_rules()
                .into_iter()
                .any(|rule| rule.enabled && owners.get(&rule.id) == Some(&device_id))
        };
        if has_enabled_pf_rule {
            return;
        }
        if self
            .active_terminal_devices
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&device_id)
        {
            return;
        }
        if self
            .active_transfer_devices
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&device_id)
        {
            return;
        }
        if self
            .transfer_manager
            .has_active_transfers_for_device(device_id)
        {
            return;
        }
        self.app_resources.with_idle_device(device_id, || {
            self.force_evict_file_transport_for_device(device_id);
            true
        });
    }

    pub fn evict_file_transport_for_device(&self, device_id: DeviceId) {
        self.reclaim_idle_file_transport(device_id);
    }

    pub fn force_evict_file_transport_for_device(&self, device_id: DeviceId) -> usize {
        let removed: Vec<CachedFileTransport> = {
            let mut guard = self
                .file_transports
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let matched_keys: Vec<EndpointIdentity> = guard
                .iter()
                .filter(|(_, entry)| entry.device_id == device_id)
                .map(|(ep, _)| ep.clone())
                .collect();
            matched_keys
                .into_iter()
                .filter_map(|ep| guard.remove(&ep))
                .collect()
        };
        let count = removed.len();
        for entry in removed {
            entry.cancel.cancel();
            let transport = entry.transport;
            self.runtime_handle.spawn(async move {
                let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
                let _ = transport
                    .close("lightweight transport evicted", deadline.as_instant())
                    .await;
            });
        }
        count
    }

    pub fn cached_lightweight_installed_apps(
        &self,
        device_id: DeviceId,
    ) -> Vec<InstalledAppDescriptor> {
        self.cached_lightweight_apps_v2(device_id)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    pub fn cached_lightweight_apps_v2(&self, device_id: DeviceId) -> Vec<RemoteAppCatalogEntry> {
        let guard = self
            .file_transports
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard
            .values()
            .find(|entry| entry.device_id == device_id && !entry.cancel.is_cancelled())
            .map(|entry| entry.catalog.cached())
            .unwrap_or_default()
    }

    pub async fn query_installed_apps_via_lightweight(
        self: &Arc<Self>,
        device_id: DeviceId,
    ) -> Result<Vec<InstalledAppDescriptor>, String> {
        Ok(self
            .query_apps_v2(device_id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub async fn query_apps_v2(
        self: &Arc<Self>,
        device_id: DeviceId,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String> {
        let _guard = self.app_resources.for_device(device_id).await;
        self.with_catalog(device_id, |catalog, transport| {
            Box::pin(async move { catalog.query(transport.as_ref()).await })
        })
        .await
    }

    pub async fn query_standalone_apps(
        self: &Arc<Self>,
        device_id: DeviceId,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String> {
        let _guard = self.app_resources.for_device(device_id).await;
        self.with_catalog(device_id, |catalog, transport| {
            Box::pin(async move { catalog.query_standalone(transport.as_ref()).await })
        })
        .await
    }

    pub async fn query_app_icons(
        self: &Arc<Self>,
        device_id: DeviceId,
        paths: Vec<String>,
    ) -> Result<crate::app_catalog::Icons, String> {
        let mut cache = self.app_resources.for_device(device_id).await;
        crate::app_catalog::cached_icons(&mut cache, paths, |missing| async move {
            self.with_catalog(device_id, move |catalog, transport| {
                Box::pin(async move {
                    catalog
                        .request_icons(missing, |request| {
                            let transport = transport.clone();
                            async move { transport.send_control(&request).await }
                        })
                        .await
                })
            })
            .await
        })
        .await
    }

    async fn with_catalog<Output>(
        self: &Arc<Self>,
        device_id: DeviceId,
        query: impl for<'request> FnOnce(
            &'request crate::app_catalog::AppCatalog,
            Arc<dyn PeerTransport>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<Output, String>> + Send + 'request>,
        >,
    ) -> Result<Output, String> {
        let _lease = self.app_resource_lease(device_id);
        let (endpoint_id, transport, lightweight) = self
            .get_or_connect_file_transport(device_id)
            .await
            .map_err(|err| format!("Cannot connect to the remote app directory: {err}"))?;
        if !lightweight {
            let session = self
                .find_viewer_session_for_effective_device(device_id)
                .into_iter()
                .chain(self.active_sessions_for_device(device_id, endpoint_id.as_str()))
                .find(|session| {
                    session
                        .active_transport()
                        .is_some_and(|active| Arc::ptr_eq(&active, &transport))
                })
                .ok_or_else(|| "Desktop session disconnected".to_owned())?;
            session.catalog.capabilities.send_replace(
                session
                    .orchestrator
                    .remote_capabilities_ext()
                    .map(|info| info.feature_bits),
            );
            return query(&session.catalog, transport).await;
        }

        async {
            let catalog = {
                let guard = self
                    .file_transports
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let entry = guard
                    .get(&endpoint_id)
                    .filter(|entry| {
                        !entry.cancel.is_cancelled() && Arc::ptr_eq(&entry.transport, &transport)
                    })
                    .ok_or_else(|| "The lightweight session connection was disconnected. Please retry or fill in the app path manually".to_owned())?;
                Arc::clone(&entry.catalog)
            };
            query(&catalog, transport).await
        }
        .await
    }

    pub(crate) fn app_resource_lease(
        self: &Arc<Self>,
        device_id: DeviceId,
    ) -> crate::app_catalog::AppResourceLease {
        let runtime = Arc::downgrade(self);
        self.app_resources.lease(device_id, move || {
            if let Some(runtime) = runtime.upgrade() {
                runtime.reclaim_idle_file_transport(device_id);
            }
        })
    }

    pub async fn get_or_connect_file_transport(
        self: &Arc<Self>,
        device_id: DeviceId,
    ) -> Result<(EndpointIdentity, Arc<dyn PeerTransport>, bool), String> {
        let _connection_guard = self.app_resources.connect_device(device_id).await;
        if let Some(session) = self.find_viewer_session_for_effective_device(device_id)
            && let Some(transport) = session.active_transport()
        {
            return Ok((session.snapshot().target_endpoint, transport, false));
        }

        let device = match self
            .device_repo
            .get_device(device_id)
            .await
            .map_err(|err| err.to_string())?
        {
            Some(dev) => dev,
            None if let Some(dev) = self.resolve_device_record(device_id) => dev,
            None => self
                .directory
                .list_merged_devices()
                .await
                .map_err(|err| format!("Failed to query the target device: {err}"))?
                .into_iter()
                .find(|dev| dev.id == device_id)
                .ok_or_else(|| {
                    "The target device was not found or the one-time remote assistance session was disconnected. Please connect again".to_owned()
                })?,
        };
        let endpoint_id = device.endpoint_id.clone();

        if let Some(session) = self
            .active_sessions_for_device(device_id, endpoint_id.as_str())
            .into_iter()
            .rev()
            .find(|s| s.active_transport().is_some())
            && let Some(transport) = session.active_transport()
        {
            return Ok((endpoint_id, transport, false));
        }

        if self.is_local_self_endpoint(&endpoint_id) {
            return Err(
                "The target device points to this computer's own node. Establish a loopback desktop session with this computer's assist code first, then open file transfer, port forwarding or the remote terminal"
                    .to_owned(),
            );
        }

        if let Some(cached) = self
            .file_transports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&endpoint_id)
            .filter(|entry| !entry.cancel.is_cancelled())
            .map(|entry| Arc::clone(&entry.transport))
        {
            return Ok((endpoint_id, cached, true));
        }

        let mut peer_addr = PeerAddress::from_endpoint(endpoint_id.clone());
        peer_addr.direct_addrs = device.lan_addresses.clone();
        let cloud_hint = self.account_sync.peer_address_hint(endpoint_id.as_str());
        let mdns_lan_addrs = self
            .lan_discovery
            .as_ref()
            .and_then(|mdns| {
                mdns.discovered_peers_at(Instant::now())
                    .into_iter()
                    .find(|p| p.endpoint_id == endpoint_id)
            })
            .map(|p| p.addresses)
            .unwrap_or_default();
        crate::shared_peer::enrich_peer_address_with_hints(
            &mut peer_addr,
            cloud_hint.as_ref(),
            &mdns_lan_addrs,
        );

        let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(12));
        let endpoint_port: Arc<dyn TransportEndpoint> = self.endpoint.clone();
        let transport: Arc<dyn PeerTransport> = Arc::from(
            endpoint_port
                .connect(peer_addr.clone(), deadline.as_instant())
                .await
                .map_err(|err| {
                    format!("Failed to establish the lightweight Plane 0+3 session: {err}")
                })?,
        );

        let settings = self.cached_settings();
        let mut light_profile = StreamProfile::balanced();
        light_profile.target_fps = 30;
        light_profile.audio_enabled = false;
        light_profile.clipboard_sync = false;
        let mut headless_caps = self.codec_report().viewer_capabilities();
        headless_caps.supported_codecs.clear();

        let connect_req = ViewerConnectRequest {
            target: peer_addr,
            device_id: Some(device_id),
            access_mode: AccessMode::FullControl,
            profile: light_profile,
            auth_method: AuthMethod::TrustedPeerKey,
            credential: b"trusted-peer".to_vec(),
            capabilities: headless_caps,
            client_name: settings.device_name,
            client_os: current_device_os(),
        };

        let handshake = async {
            let granted = execute_viewer_auth(&transport, &connect_req, deadline).await?;
            if granted != AccessMode::FullControl {
                return Err(AppError::PermissionDenied(
                    "The peer only granted view permission, so file transfer, port forwarding and the remote terminal cannot be opened".to_owned(),
                ));
            }
            transport
                .send_control(&ControlMessage::PeerCapabilitiesExt {
                    feature_bits: ghostdesk_application::FEAT_APPS_CATALOG_V2
                        | ghostdesk_protocol::FEAT_APP_ICONS
                        | ghostdesk_protocol::FEAT_STANDALONE_APP_CATALOG
                        | ghostdesk_protocol::FEAT_TRANSFER_RESOLVED_PATH,
                    hw_encode: false,
                    capture_backend: String::new(),
                })
                .await?;
            execute_viewer_stream_negotiation(&transport, &connect_req, deadline).await
        }
        .await;

        let bootstrap = match handshake {
            Ok(b) => b,
            Err(err) => {
                let _ = transport
                    .close(
                        "lightweight session handshake failed",
                        deadline.as_instant(),
                    )
                    .await;
                return Err(format!(
                    "Lightweight session channel authentication failed (if not paired and trusted yet, establish one remote control connection first): {err}"
                ));
            }
        };
        if let Some(real_host_name) = bootstrap.remote_host_name {
            self.heal_peer_device_name(endpoint_id.clone(), bootstrap.remote_os, real_host_name);
        }

        self.port_forward_runtime.rebind_transport_for_session(
            ghostdesk_domain::SessionId(device_id.0),
            Some(device_id),
            Arc::clone(&transport),
        );

        let cancel = CancellationToken::new();
        let catalog = Arc::new(crate::app_catalog::AppCatalog::new(
            bootstrap
                .remote_capabilities_ext
                .map(|info| info.feature_bits),
        ));
        let my_generation = self
            .file_transport_generation
            .fetch_add(1, Ordering::AcqRel);
        let previous = self
            .file_transports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                endpoint_id.clone(),
                CachedFileTransport {
                    generation: my_generation,
                    device_id,
                    transport: Arc::clone(&transport),
                    cancel: cancel.clone(),
                    catalog: Arc::clone(&catalog),
                },
            );
        if let Some(old) = previous {
            old.cancel.cancel();
            let old_transport = old.transport;
            self.runtime_handle.spawn(async move {
                let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
                let _ = old_transport
                    .close("replaced lightweight transport", deadline.as_instant())
                    .await;
            });
        }

        let drain_cancel = cancel;
        let drain_transport = Arc::clone(&transport);
        let rt_weak = Arc::downgrade(self);
        let ep_for_drain = endpoint_id.clone();
        self.runtime_handle.spawn(async move {
            loop {
                tokio::select! {
                    _ = drain_cancel.cancelled() => break,
                    res = drain_transport.recv_video_frame() => {
                        if !matches!(res, Ok(Some(_))) {
                            break;
                        }
                    }
                    res = drain_transport.recv_control() => match res {
                        Ok(Some(ControlMessage::InstalledAppsList { apps })) => catalog.publish(apps),
                        Ok(Some(ControlMessage::AppsCatalogV2 { apps })) => catalog.publish(apps),
                        Ok(Some(ControlMessage::StandaloneApps { request_id, apps, error })) => catalog.publish_standalone(request_id, apps, error),
                        Ok(Some(ControlMessage::AppIconsResponse { icons })) => catalog.publish_icons(icons),
                        Ok(Some(ControlMessage::PeerCapabilitiesExt { feature_bits, .. })) => {
                            catalog.capabilities.send_replace(Some(feature_bits));
                        }
                        Ok(Some(ControlMessage::HostInfo {
                            host_os,
                            host_name,
                            ..
                        })) => {
                            if let Some(rt) = rt_weak.upgrade() {
                                rt.heal_peer_device_name(
                                    ep_for_drain.clone(),
                                    Some(host_os),
                                    host_name,
                                );
                            }
                        }
                        Ok(Some(ControlMessage::Ping { seq, client_ts_us })) => {
                            let _ = drain_transport
                                .send_control(&ControlMessage::Pong {
                                    seq,
                                    client_ts_us,
                                    host_rx_us: now_unix_us(),
                                })
                                .await;
                        }
                        Ok(Some(_)) => {}
                        _ => break,
                    },
                }
            }
            drain_cancel.cancel();
            if let Some(rt) = rt_weak.upgrade() {
                let mut guard = rt.file_transports.lock().unwrap_or_else(|p| p.into_inner());
                if guard
                    .get(&ep_for_drain)
                    .is_some_and(|entry| entry.generation == my_generation)
                {
                    guard.remove(&ep_for_drain);
                }
            }
        });

        Ok((endpoint_id, transport, true))
    }
}
