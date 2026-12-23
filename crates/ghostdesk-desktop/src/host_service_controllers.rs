//! @author kongweiguang

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use chrono::Utc;
use ghostdesk_application::{
    AppError, AuthMethod, ControlMessage, ShutdownDeadline, clean_peer_display_name_for_os,
    ports::transport::PeerTransport,
};
use ghostdesk_domain::SessionId;
use ghostdesk_transport::IrohPeerTransport;
use ghostdesk_ui::IncomingControllerSession;
use tracing::warn;

use super::{HostRuntimeService, PreHandshakeHook, ServiceAdoptPatchBuilder};

impl HostRuntimeService {
    pub fn set_pre_handshake_hook(&self, hook: PreHandshakeHook) {
        *self
            .pre_handshake_hook
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    pub fn set_config_root(&self, root: std::path::PathBuf) {
        *self.config_root.lock().unwrap_or_else(|p| p.into_inner()) = Some(root);
    }

    pub fn set_system_virtual_display(
        &self,
        port: Arc<ghostdesk_infrastructure::SystemVirtualDisplayPort>,
    ) {
        self.headless_display.set_port(port);
    }

    pub(super) async fn prepare_headless_display_after_auth(
        &self,
        record: &mut ghostdesk_application::HostSessionRecord,
        effective_deps: &mut super::HostRuntimeDeps,
        peer: &dyn PeerTransport,
    ) -> Result<(), AppError> {
        super::headless_display::prepare_headless_display_after_auth(
            &self.headless_display,
            &self.deps.orchestrator,
            record,
            effective_deps,
            peer,
        )
        .await
    }

    pub(super) fn release_headless_display_for_session(&self, session_id: SessionId) {
        let orchestrator = Arc::clone(&self.deps.orchestrator);
        let orchestrator_keep = Arc::clone(&self.deps.orchestrator);
        self.headless_display.release_session_with_keep_probe(
            session_id,
            move || orchestrator_keep.keep_virtual_displays_on_disconnect(),
            self.cancel.clone(),
            move || {
                orchestrator
                    .active_sessions()
                    .into_iter()
                    .filter(|r| !r.peer_capabilities.supported_codecs.is_empty())
                    .count()
            },
        );
    }

    pub fn reclaim_deferred_headless_display_if_idle(&self) -> bool {
        let orchestrator = Arc::clone(&self.deps.orchestrator);
        let orchestrator_keep = Arc::clone(&self.deps.orchestrator);
        self.headless_display.schedule_deferred_reclaim_if_idle(
            self.cancel.clone(),
            move || {
                orchestrator
                    .active_sessions()
                    .into_iter()
                    .filter(|r| !r.peer_capabilities.supported_codecs.is_empty())
                    .count()
            },
            move || orchestrator_keep.keep_virtual_displays_on_disconnect(),
        )
    }

    pub(super) async fn reap_stale_sessions(&self) {
        let orchestrator_ids: HashSet<SessionId> = self
            .deps
            .orchestrator
            .active_sessions()
            .into_iter()
            .map(|rec| rec.session_id)
            .collect();
        let (stale, desktop_count): (Vec<crate::host_pumps::RunningHostSession>, usize) = {
            let mut guard = self.active_sessions.lock().await;
            self.starting_peers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|sid, _| orchestrator_ids.contains(sid));
            let stale_ids: Vec<SessionId> = guard
                .iter()
                .filter(|(sid, sess)| !orchestrator_ids.contains(sid) || sess.is_cancelled())
                .map(|(sid, _)| *sid)
                .collect();
            let drained = stale_ids
                .into_iter()
                .filter_map(|sid| guard.remove(&sid))
                .collect();
            let count = guard.values().filter(|s| !s.is_video_free()).count();
            (drained, count)
        };
        self.sync_sleep_inhibition(desktop_count);
        let had_stale = !stale.is_empty();
        for session in stale {
            let sid = session.session_id();
            session
                .shutdown_for_reconnect(ShutdownDeadline::from_timeout(
                    super::SESSION_RECLAIM_TIMEOUT,
                ))
                .await;
            self.release_headless_display_for_session(sid);
        }
        if had_stale {
            self.notify_sessions_changed();
        }
    }

    pub fn set_viewport_fit_controller(
        &self,
        ctrl: Arc<ghostdesk_infrastructure::HostViewportFitController>,
    ) {
        *self.viewport_fit.lock().unwrap_or_else(|p| p.into_inner()) = Some(ctrl);
    }

    pub fn set_system_clipboard(&self, clip: Arc<ghostdesk_infrastructure::SystemClipboardPort>) {
        *self
            .system_clipboard
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(clip);
    }

    pub fn set_window_command_sender(
        &self,
        tx: crossbeam_channel::Sender<crate::runtime::WindowCommand>,
    ) {
        *self.window_cmd_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    }

    pub fn set_service_adopt_patch_builder(&self, builder: ServiceAdoptPatchBuilder) {
        *self
            .service_adopt_patch_builder
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(builder);
    }

    pub fn set_drop_target_resolver(&self, resolver: crate::host_bulk::DropTargetDirResolver) {
        *self
            .drop_target_resolver
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(resolver);
    }

    pub(super) fn snapshot_pump_hooks(&self) -> crate::host_pumps::SessionPumpHooks {
        crate::host_pumps::SessionPumpHooks {
            config_root: self
                .config_root
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            viewport_fit: self
                .viewport_fit
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            drop_target_resolver: self
                .drop_target_resolver
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            system_clipboard: self
                .system_clipboard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            preferred_virtual_mic: Arc::clone(&self.preferred_virtual_mic),
            elevation_in_progress: Arc::clone(&self.elevation_in_progress),
            window_cmd_tx: self
                .window_cmd_tx
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            service_adopt_patch_builder: self
                .service_adopt_patch_builder
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        }
    }

    pub fn set_preferred_virtual_mic(&self, preferred: Option<String>) {
        let normalized = preferred
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));
        *self
            .preferred_virtual_mic
            .write()
            .unwrap_or_else(|p| p.into_inner()) = normalized;
    }

    pub async fn active_session_count(&self) -> usize {
        self.active_sessions.lock().await.len()
    }

    pub async fn broadcast_control_to_active_sessions(&self, msg: &ControlMessage) -> usize {
        let peers: Vec<Arc<IrohPeerTransport>> = {
            let guard = self.active_sessions.lock().await;
            let disconnecting = self
                .disconnecting_ids
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let mut by_id: HashMap<SessionId, Arc<IrohPeerTransport>> = self
                .starting_peers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .filter(|(sid, _)| !disconnecting.contains(sid))
                .map(|(sid, peer)| (*sid, Arc::clone(peer)))
                .collect();
            for (sid, sess) in guard.iter() {
                if sess.is_cancelled() || disconnecting.contains(sid) {
                    by_id.remove(sid);
                } else {
                    by_id.insert(*sid, Arc::clone(sess.peer()));
                }
            }
            by_id.into_values().collect()
        };
        let mut sent = 0usize;
        for peer in peers {
            if matches!(
                tokio::time::timeout(Duration::from_secs(2), peer.send_control(msg)).await,
                Ok(Ok(()))
            ) {
                sent += 1;
            }
        }
        sent
    }

    pub async fn broadcast_host_info(&self) -> usize {
        let msg = ControlMessage::HostInfo {
            host_os: crate::shared_peer::current_device_os(),
            host_name: self.deps.orchestrator.host_name(),
            capabilities: self.deps.orchestrator.platform_capabilities(),
        };
        self.broadcast_control_to_active_sessions(&msg).await
    }

    pub(super) fn sync_sleep_inhibition(&self, active_desktop_count: usize) {
        let Some(ref inhibitor) = self.deps.sleep_inhibitor else {
            return;
        };
        let want_inhibit = active_desktop_count > 0;
        if inhibitor.is_inhibited() == want_inhibit {
            return;
        }
        let reason = if want_inhibit {
            "GhostDesk keeps the system awake and the screen on during active remote control connections"
        } else {
            "All GhostDesk remote control sessions have ended; restoring the normal system sleep policy"
        };
        if let Err(err) = inhibitor.set_inhibited(want_inhibit, reason) {
            warn!(
                want_inhibit,
                "Failed to sync the host sleep inhibition state: {err}"
            );
        }
    }

    pub(super) fn notify_sessions_changed(&self) {
        if let Some(ref cb) = self.deps.on_sessions_changed {
            cb();
        }
    }

    pub fn mark_session_disconnecting(&self, session_id: SessionId) -> bool {
        let is_active_desktop = self
            .deps
            .orchestrator
            .active_sessions()
            .into_iter()
            .any(|rec| {
                rec.session_id == session_id && !rec.peer_capabilities.supported_codecs.is_empty()
            });
        if !is_active_desktop {
            return false;
        }
        self.disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id)
    }

    pub fn mark_all_sessions_disconnecting(&self) -> Vec<SessionId> {
        let ids: Vec<SessionId> = self
            .deps
            .orchestrator
            .active_sessions()
            .into_iter()
            .filter(|rec| !rec.peer_capabilities.supported_codecs.is_empty())
            .map(|rec| rec.session_id)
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

    pub fn incoming_controller_snapshots(&self) -> Vec<IncomingControllerSession> {
        let now = Utc::now();
        let disconnecting: HashSet<SessionId> = self
            .disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut records: Vec<_> = self
            .deps
            .orchestrator
            .active_sessions()
            .into_iter()
            .filter(|rec| {
                !rec.peer_capabilities.supported_codecs.is_empty()
                    && !disconnecting.contains(&rec.session_id)
            })
            .collect();
        records.sort_by_key(|rec| rec.accepted_at);
        records
            .into_iter()
            .map(|record| {
                let connected_secs = now
                    .signed_duration_since(record.accepted_at)
                    .num_seconds()
                    .max(0) as u64;
                IncomingControllerSession {
                    session_id: record.session_id,
                    peer_endpoint: record.peer_endpoint.clone(),
                    client_name: clean_peer_display_name_for_os(
                        &record.client_name,
                        record.client_os,
                    ),
                    client_os: record.client_os,
                    access_mode: record.granted_mode,
                    same_account: record.auth_method == AuthMethod::TrustedPeerKey,
                    connected_secs,
                }
            })
            .collect()
    }

    pub async fn disconnect_incoming_session(
        &self,
        session_id: SessionId,
        reason: &str,
    ) -> Result<bool, AppError> {
        let requested_session_id = session_id;
        let session_id = self
            .deps
            .orchestrator
            .revoke_standalone_session(session_id)
            .await
            .unwrap_or(session_id);
        self.disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id);
        let peer_opt: Option<Arc<IrohPeerTransport>> = {
            let guard = self.active_sessions.lock().await;
            guard
                .get(&session_id)
                .map(|s| Arc::clone(s.peer()))
                .or_else(|| {
                    self.starting_peers
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&session_id)
                        .cloned()
                })
        };
        if let Some(peer) = peer_opt {
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                peer.send_control(&ControlMessage::SessionClosing {
                    reason: reason.to_owned(),
                }),
            )
            .await;
        }
        let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(3));
        let orch_res = self
            .deps
            .orchestrator
            .revoke_session(session_id, reason, deadline)
            .await;
        let pump_removed = self.reclaim_session(session_id).await;
        if requested_session_id != session_id {
            self.reclaim_session(requested_session_id).await;
        }
        self.disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&session_id);
        self.disconnecting_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&requested_session_id);
        let orch_removed = orch_res?;
        if orch_removed && !pump_removed {
            self.notify_sessions_changed();
        }
        Ok(orch_removed || pump_removed)
    }

    pub async fn disconnect_all_incoming_sessions(&self, reason: &str) -> Result<usize, AppError> {
        let ids: Vec<SessionId> = self
            .deps
            .orchestrator
            .active_sessions()
            .into_iter()
            .filter(|r| r.owns_interactive_slot())
            .map(|r| r.session_id)
            .collect();
        {
            let mut guard = self
                .disconnecting_ids
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for &sid in &ids {
                guard.insert(sid);
            }
        }
        let mut count = 0usize;
        for sid in ids {
            if self.disconnect_incoming_session(sid, reason).await? {
                count += 1;
            }
        }
        Ok(count)
    }
}
