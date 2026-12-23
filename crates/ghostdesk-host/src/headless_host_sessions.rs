//! @author kongweiguang

use std::{
    collections::HashSet,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use chrono::Utc;
use ghostdesk_application::{
    AppError, ControlMessage, ShutdownDeadline,
    ports::transport::{LanDiscovery, PeerTransport, TransportEndpoint},
};
use ghostdesk_domain::SessionId;
use ghostdesk_media::{
    CaptureFactory, has_audio_capture_endpoint, has_audio_playback_endpoint,
    has_paired_virtual_mic_endpoint,
};
use ghostdesk_transport::IrohPeerTransport;
use tracing::{debug, warn};

use super::{HeadlessHostRuntime, SESSION_RECLAIM_TIMEOUT};
use crate::{
    session_pumps::{RunningHostSession, spawn_session_pumps},
    shared_peer::{SharedPeerTransport, display_infos_to_descriptors, format_media_start_failure},
};

impl HeadlessHostRuntime {
    pub(super) async fn run_accept_loop(self: Arc<Self>) {
        loop {
            let peer = tokio::select! {
                _ = self.cancel.cancelled() => break,
                accepted = self.endpoint.accept_peer() => match accepted {
                    Ok(peer) => Arc::new(peer),
                    Err(err) => {
                        if self.cancel.is_cancelled() || self.endpoint.is_closed() {
                            break;
                        }
                        warn!("The headless host failed to accept an inbound connection: {err}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                }
            };

            let host = Arc::clone(&self);
            let task = tokio::spawn(async move {
                host.handle_accepted_peer(peer).await;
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
        if let Some(ref mgr) = self.cloud_sync {
            mgr.refresh_trust_for_incoming_peer(&peer.remote_endpoint_id())
                .await;
        }
        let deadline = ShutdownDeadline::from_timeout(Duration::from_secs(10));
        let shared = Box::new(SharedPeerTransport::new(Arc::clone(&peer)));
        let mut record = match self
            .orchestrator
            .handle_incoming_peer(shared, Utc::now(), deadline)
            .await
        {
            Ok(record) => record,
            Err(err) => {
                debug!("The headless host inbound handshake or authentication did not pass: {err}");
                return;
            }
        };
        let is_desktop_video_session = record.is_desktop_video_session();
        if record.owns_interactive_slot() {
            self.reap_stale_sessions().await;
            self.sync_interactive_sleep();
        }
        let mut effective_deps = self.pump_deps.clone();
        effective_deps.allow_file_transfer = self.allow_file_transfer.load(Ordering::Relaxed);
        let hw_enabled = self.effective_session_prefer_hardware_encoder();
        effective_deps.prefer_hardware_encoder = hw_enabled;
        effective_deps.prefer_vram_zero_copy = self.pump_deps.prefer_vram_zero_copy && hw_enabled;
        if !self.loopback_only {
            effective_deps.download_dir =
                resolve_runtime_download_dir(&self.pump_deps.download_dir);
        }
        if is_desktop_video_session && self.sleep_inhibitor.is_some() {
            let refresh_displays = effective_deps.displays_override.is_none();
            let enable_audio = effective_deps.enable_audio_capture;
            if let Ok((live_displays, sys_audio, mic_ok, intercom_ok)) =
                tokio::task::spawn_blocking(move || {
                    let _ = ghostdesk_media::wake_windows_display();
                    let displays = if refresh_displays {
                        CaptureFactory::enumerate_displays().unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (
                        displays,
                        enable_audio && has_audio_capture_endpoint(),
                        has_paired_virtual_mic_endpoint(),
                        has_audio_playback_endpoint(),
                    )
                })
                .await
            {
                if refresh_displays && !live_displays.is_empty() {
                    self.orchestrator
                        .update_displays(display_infos_to_descriptors(&live_displays));
                    effective_deps.displays = live_displays;
                }
                let mut caps = self.orchestrator.platform_capabilities();
                caps.supports_system_audio = sys_audio;
                let sound_allowed = !effective_deps.screen_only;
                caps.supports_mic_passthrough = sound_allowed && mic_ok;
                caps.supports_voice_intercom = sound_allowed && intercom_ok;
                self.orchestrator.set_platform_capabilities(caps);
            }
        }

        if is_desktop_video_session {
            peer.set_video_backpressure_hub(Arc::clone(&self.video_backpressure_hub));
            if let Err(err) = self
                .prepare_headless_display_after_auth(
                    &mut record,
                    &mut effective_deps,
                    peer.as_ref(),
                )
                .await
            {
                self.release_headless_display_for_session(record.session_id);
                let readable_reason = format_media_start_failure(&err);
                warn!(session_id = %record.session_id, "Failed to prepare the headless host virtual display: {err}");
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    peer.send_control(&ControlMessage::SessionClosing {
                        reason: readable_reason.clone(),
                    }),
                )
                .await;
                let _ = self
                    .orchestrator
                    .disconnect_session(
                        record.session_id,
                        &readable_reason,
                        ShutdownDeadline::from_timeout(Duration::from_secs(2)),
                    )
                    .await;
                if record.owns_interactive_slot() {
                    self.sync_interactive_sleep();
                }
                return;
            }
        }

        match spawn_session_pumps(
            &effective_deps,
            &self.cancel,
            record.clone(),
            Arc::clone(&peer),
        )
        .await
        {
            Ok(running) => {
                let sid = running.session_id();
                let reclaim_notify = running.reclaim_token();
                let previous = self.active_sessions.lock().await.insert(sid, running);
                if let Some(old) = previous {
                    old.shutdown(ShutdownDeadline::from_timeout(SESSION_RECLAIM_TIMEOUT))
                        .await;
                }
                let host_reap = Arc::clone(&self);
                tokio::spawn(async move {
                    reclaim_notify.cancelled().await;
                    host_reap.reclaim_session(sid).await;
                });
            }
            Err(err) => {
                if is_desktop_video_session {
                    self.release_headless_display_for_session(record.session_id);
                }
                let readable_reason = format_media_start_failure(&err);
                warn!(session_id = %record.session_id, "Failed to start the headless host session media pipeline: {err}");
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    peer.send_control(&ControlMessage::SessionClosing {
                        reason: readable_reason.clone(),
                    }),
                )
                .await;
                let _ = self
                    .orchestrator
                    .disconnect_session(
                        record.session_id,
                        &readable_reason,
                        ShutdownDeadline::from_timeout(Duration::from_secs(2)),
                    )
                    .await;
                if record.owns_interactive_slot() {
                    self.sync_interactive_sleep();
                }
            }
        }
    }

    fn sync_interactive_sleep(&self) {
        let count = self
            .orchestrator
            .active_sessions()
            .iter()
            .filter(|record| record.owns_interactive_slot())
            .count();
        self.sync_sleep_inhibition(count);
    }

    pub(crate) async fn reclaim_session(&self, session_id: SessionId) {
        let removed = self.active_sessions.lock().await.remove(&session_id);
        if let Some(session) = removed {
            if session.interactive {
                self.sync_interactive_sleep();
                self.release_headless_display_for_session(session_id);
            }
            session
                .shutdown(ShutdownDeadline::from_timeout(SESSION_RECLAIM_TIMEOUT))
                .await;
        }
    }

    async fn reap_stale_sessions(&self) {
        let live_ids: HashSet<SessionId> = self
            .orchestrator
            .active_sessions()
            .into_iter()
            .map(|rec| rec.session_id)
            .collect();
        let stale: Vec<RunningHostSession> = {
            let mut guard = self.active_sessions.lock().await;
            let stale_ids: Vec<SessionId> = guard
                .iter()
                .filter(|(sid, sess)| !live_ids.contains(sid) || sess.is_cancelled())
                .map(|(sid, _)| *sid)
                .collect();
            stale_ids
                .into_iter()
                .filter_map(|sid| guard.remove(&sid))
                .collect()
        };
        for session in stale {
            let sid = session.session_id();
            session
                .shutdown_for_reconnect(ShutdownDeadline::from_timeout(SESSION_RECLAIM_TIMEOUT))
                .await;
            self.release_headless_display_for_session(sid);
        }
    }

    async fn prepare_headless_display_after_auth(
        &self,
        record: &mut ghostdesk_application::HostSessionRecord,
        effective_deps: &mut crate::session_pumps::SessionPumpDeps,
        peer: &dyn PeerTransport,
    ) -> Result<(), AppError> {
        if effective_deps.displays_override.is_some() || !effective_deps.displays.is_empty() {
            return Ok(());
        }
        let live_before = tokio::task::spawn_blocking(CaptureFactory::enumerate_displays)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        if !live_before.is_empty() {
            self.orchestrator
                .update_displays(display_infos_to_descriptors(&live_before));
            effective_deps.displays = live_before;
            return Ok(());
        }
        match self
            .headless_display
            .ensure_display_after_auth(
                record.session_id,
                record.negotiated.width,
                record.negotiated.height,
                record.negotiated.target_fps,
                false,
            )
            .await
        {
            Ok(true) => {
                let latest = crate::headless_display_guard::wait_and_publish_headless_displays(
                    &self.orchestrator,
                    peer,
                )
                .await?;
                let first = latest.first().ok_or_else(|| {
                    AppError::Media("No usable display was enumerated after mounting the headless virtual primary display".to_owned())
                })?;
                record.negotiated.display_id = first.id;
                effective_deps.displays = latest;
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(err) => Err(crate::headless_display_guard::map_headless_mount_failure(
                &err,
            )),
        }
    }

    fn release_headless_display_for_session(&self, session_id: SessionId) {
        let orchestrator = Arc::clone(&self.orchestrator);
        let orchestrator_keep = Arc::clone(&self.orchestrator);
        self.headless_display.release_session_with_keep_probe(
            session_id,
            move || orchestrator_keep.keep_virtual_displays_on_disconnect(),
            self.cancel.clone(),
            move || {
                orchestrator
                    .active_sessions()
                    .into_iter()
                    .filter(|r| r.is_desktop_video_session())
                    .count()
            },
        );
    }

    pub(crate) fn reclaim_deferred_headless_display_if_idle(&self) -> bool {
        let orchestrator = Arc::clone(&self.orchestrator);
        let orchestrator_keep = Arc::clone(&self.orchestrator);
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

    pub async fn shutdown(&self, deadline: ShutdownDeadline) -> Result<(), AppError> {
        self.cancel.cancel();
        if let Some(handle) = self.accept_task.lock().await.take() {
            handle.abort();
            let remaining = deadline.remaining();
            if !remaining.is_zero() {
                let _ = tokio::time::timeout(remaining, handle).await;
            }
        }

        let accepted_tasks: Vec<tokio::task::JoinHandle<()>> = self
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
            guard.drain().map(|(_, sess)| sess).collect()
        };
        self.headless_display.clear_all();
        self.sync_sleep_inhibition(0);
        for session in sessions {
            session.shutdown(deadline).await;
        }

        let orch_res = self.orchestrator.shutdown_all(deadline).await;
        if let Some(ref mgr) = self.cloud_sync {
            mgr.shutdown().await;
        }
        if let Some(mdns) = &self.lan_discovery {
            let _ = mdns.stop_advertising().await;
        }
        let ep_res = self.endpoint.shutdown(deadline.as_instant()).await;
        if let Some(ref audio_ep) = self.audio_endpoint {
            let _ = audio_ep.restore_original_default_mic();
        }
        let vdisp_res = self.virtual_display.restore_all();
        let sec_res = self.system_control.reconcile_security_resources();
        self.shutdown_completed.store(true, Ordering::SeqCst);

        orch_res.and(ep_res).and(vdisp_res).and(sec_res)
    }
}

impl Drop for HeadlessHostRuntime {
    fn drop(&mut self) {
        if !self.shutdown_completed.load(Ordering::SeqCst) {
            if let Some(ref inh) = self.sleep_inhibitor {
                let _ = inh.set_inhibited(false, "host runtime dropped");
            }
            if let Some(ref audio_ep) = self.audio_endpoint {
                let _ = audio_ep.restore_original_default_mic();
            }
            let _ = self.virtual_display.restore_all();
            if let Err(err) = self.system_control.force_release_input_lock() {
                tracing::warn!(
                    "The headless host failed to force-release the physical input lock on exit; keeping the restore responsibility: {err}"
                );
            }
            if let Err(err) = self.system_control.reconcile_security_resources() {
                tracing::warn!(
                    "The headless host fallback restore of security resources on exit failed; keeping the restore responsibility: {err}"
                );
            }
            let _ = self.system_control.restore_display_settings();
        }
    }
}

fn resolve_runtime_download_dir(fallback: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Some(dirs) = ghostdesk_infrastructure::resolve_active_console_user_known_dirs() {
            if let Some(desktop) = dirs.desktop.filter(|p| p.is_dir()) {
                return desktop;
            }
            if let Some(downloads) = dirs.downloads.filter(|p| p.is_dir()) {
                return downloads;
            }
        }
        let public_downloads = std::path::PathBuf::from(r"C:\Users\Public\Downloads");
        if public_downloads.is_dir() {
            return public_downloads;
        }
    }
    ghostdesk_infrastructure::resolve_system_default_drop_dir(fallback)
}
