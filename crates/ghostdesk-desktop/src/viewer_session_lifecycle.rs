//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use ghostdesk_application::{
    AppError, ControlMessage, PeerCapabilitiesExtInfo, ShutdownDeadline, ViewerSessionSnapshot,
};
use ghostdesk_domain::{ChromaSubsampling, ColorDepth, VideoCodecKind};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::LiveViewerSession;
use crate::{
    viewer_force_relay::apply_force_relay_to_target, viewer_pumps::start_viewer_pipelines,
};

fn viewer_capabilities_ext() -> PeerCapabilitiesExtInfo {
    PeerCapabilitiesExtInfo {
        feature_bits: ghostdesk_protocol::KNOWN_FEATURE_BITS
            | ghostdesk_protocol::FEAT_CURSOR_PRESENTATION
            | ghostdesk_protocol::FEAT_TRANSFER_RESOLVED_PATH,
        hw_encode: false,
        capture_backend: String::new(),
    }
}

pub(crate) fn should_release_expected_display_after_switch_failure(
    display_id: u16,
    active_display_id: Option<u16>,
    detached_display_ids: &[u16],
) -> bool {
    active_display_id != Some(display_id) && !detached_display_ids.contains(&display_id)
}

impl LiveViewerSession {
    async fn prepare_cancellable_connect(
        &self,
        reset_token: bool,
    ) -> Result<(CancellationToken, tokio::sync::MutexGuard<'_, ()>), AppError> {
        if self.closed_by_user.load(Ordering::Acquire) {
            return Err(AppError::Transport("Session closed".to_owned()));
        }
        let existing_token = self
            .connect_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let guard = tokio::select! {
            biased;
            _ = existing_token.cancelled() => {
                if !reset_token || self.closed_by_user.load(Ordering::Acquire) {
                    return Err(AppError::Transport("User cancelled the connection".to_owned()));
                }
                self.lifecycle_lock.lock().await
            }
            guard = self.lifecycle_lock.lock() => guard,
        };
        if self.closed_by_user.load(Ordering::Acquire) {
            return Err(AppError::Transport("Session closed".to_owned()));
        }
        let token = {
            let mut slot = self
                .connect_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if reset_token {
                *slot = CancellationToken::new();
            } else if slot.is_cancelled() {
                return Err(AppError::Transport(
                    "User cancelled the connection".to_owned(),
                ));
            }
            slot.clone()
        };
        Ok((token, guard))
    }

    pub async fn connect_and_start(
        self: &Arc<Self>,
        deadline: ShutdownDeadline,
    ) -> Result<ViewerSessionSnapshot, AppError> {
        let (connect_token, _lifecycle_guard) = self.prepare_cancellable_connect(false).await?;
        self.clear_remote_failure();
        self.reset_host_mute_state();
        self.reset_voice_state();
        let snapshot = tokio::select! {
            biased;
            _ = connect_token.cancelled() => {
                let _ = self.orchestrator.disconnect("User cancelled the connection", ShutdownDeadline::from_timeout(Duration::from_millis(500))).await;
                return Err(AppError::Transport("User cancelled the connection".to_owned()));
            }
            res = self.connect_or_reconnect_with_fallback(false, "", deadline) => res?,
        };
        self.reset_security_control_session();
        self.reset_cursor_coordinator_for_connection(snapshot.generation);
        if let Some(neg) = &snapshot.negotiated {
            self.sync_profile_from_negotiated(neg);
        }
        if let Some(ref host_name) = snapshot.remote_host_name {
            self.notify_remote_host_name(snapshot.remote_os, host_name);
        }
        let _ = self
            .orchestrator
            .send_peer_capabilities_ext(viewer_capabilities_ext())
            .await;
        self.start_media_and_rx_loops(&snapshot).await?;
        self.notify_all_session_windows();
        self.notify_transport_ready();
        let final_snapshot = self.apply_preferred_display_if_needed(snapshot).await;
        self.resubscribe_detached_displays().await;
        self.dispatch_pending_launch_app().await;
        Ok(final_snapshot)
    }

    pub async fn reconnect_and_restart(
        self: &Arc<Self>,
        reason: &str,
        deadline: ShutdownDeadline,
    ) -> Result<ViewerSessionSnapshot, AppError> {
        let (connect_token, _lifecycle_guard) = self.prepare_cancellable_connect(true).await?;
        self.service_takeover_reconnecting
            .store(false, Ordering::Release);
        self.clear_remote_failure();
        self.reset_host_mute_state();
        self.reset_voice_state();
        self.stop_active_pipelines(deadline).await;
        self.clear_generation_caches();
        let snapshot = tokio::select! {
            biased;
            _ = connect_token.cancelled() => {
                let _ = self.orchestrator.disconnect("User cancelled the reconnection", ShutdownDeadline::from_timeout(Duration::from_millis(500))).await;
                return Err(AppError::Transport("User cancelled the reconnection".to_owned()));
            }
            res = self.connect_or_reconnect_with_fallback(true, reason, deadline) => res?,
        };
        self.reset_security_control_session();
        self.reset_cursor_coordinator_for_connection(snapshot.generation);
        if let Some(neg) = &snapshot.negotiated {
            self.sync_profile_from_negotiated(neg);
        }
        if let Some(ref host_name) = snapshot.remote_host_name {
            self.notify_remote_host_name(snapshot.remote_os, host_name);
        }
        let _ = self
            .orchestrator
            .send_peer_capabilities_ext(viewer_capabilities_ext())
            .await;
        self.start_media_and_rx_loops(&snapshot).await?;
        self.notify_all_session_windows();
        self.notify_transport_ready();
        let final_snapshot = self.apply_preferred_display_if_needed(snapshot).await;
        self.resubscribe_detached_displays().await;
        Ok(final_snapshot)
    }

    pub async fn subscribe_detached_display(&self, display_id: u16) -> Result<(), AppError> {
        let _ = self.ensure_display_slot(display_id);
        self.detached_displays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(display_id);
        if let Some(iroh) = self.current_iroh_transport() {
            iroh.register_expected_video_display(display_id);
        }
        let profile = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile
            .clone();
        if let Err(err) = self
            .orchestrator
            .subscribe_display(display_id, profile)
            .await
        {
            self.detached_displays
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&display_id);
            self.per_display_slots
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&display_id);
            self.per_display_wakeups
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&display_id);
            self.per_display_rendered_images
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&display_id);
            if let Some(iroh) = self.current_iroh_transport() {
                iroh.release_display(display_id);
            }
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn release_unused_expected_video_display(&self, display_id: u16) {
        let active_display_id = self.snapshot().active_display_id;
        let detached = self.detached_display_ids();
        if !should_release_expected_display_after_switch_failure(
            display_id,
            active_display_id,
            &detached,
        ) {
            return;
        }
        if let Some(iroh) = self.current_iroh_transport() {
            iroh.release_display(display_id);
        }
    }

    pub async fn unsubscribe_detached_display(&self, display_id: u16) -> Result<(), AppError> {
        self.detached_displays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&display_id);
        self.per_display_rendered_images
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&display_id);
        self.clear_cursor_display(display_id);
        if let Some(pipelines) = self.active_pipelines.lock().await.as_ref() {
            pipelines.stop_secondary_decoder(display_id).await;
        }
        if self.orchestrator.snapshot().active_display_id == Some(display_id) {
            return Ok(());
        }
        if let Some(iroh) = self.current_iroh_transport() {
            iroh.release_display(display_id);
        }
        self.orchestrator.unsubscribe_display(display_id).await
    }

    pub fn clear_generation_caches(&self) {
        self.display_modes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.reset_security_control_session();
        *self
            .offered_remote_files
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub async fn disconnect_and_stop(
        &self,
        reason: &str,
        deadline: ShutdownDeadline,
    ) -> Result<ViewerSessionSnapshot, AppError> {
        self.closed_by_user.store(true, Ordering::Release);
        self.service_takeover_reconnecting
            .store(false, Ordering::Release);
        self.connect_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cancel();
        let _lifecycle_guard = self.lifecycle_lock.lock().await;
        self.clear_remote_failure();
        self.detached_displays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.stop_active_pipelines(deadline).await;
        *self
            .last_rendered_image
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        *self
            .last_rendered_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.per_display_rendered_images
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        *self
            .offered_remote_files
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.orchestrator.disconnect(reason, deadline).await
    }

    async fn resubscribe_detached_displays(&self) {
        let detached = self.detached_display_ids();
        if detached.is_empty() {
            return;
        }
        let profile = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile
            .clone();
        for display_id in detached {
            if let Some(iroh) = self.current_iroh_transport() {
                iroh.register_expected_video_display(display_id);
            }
            if self
                .orchestrator
                .subscribe_display(display_id, profile.clone())
                .await
                .is_err()
                && let Some(iroh) = self.current_iroh_transport()
            {
                iroh.release_display(display_id);
            }
        }
    }

    fn notify_transport_ready(&self) {
        let Some(transport) = self.active_transport() else {
            return;
        };
        let hook = self
            .on_transport_ready
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(cb) = hook {
            cb(
                self.session_id(),
                Some(self.effective_device_id()),
                transport,
            );
        }
    }

    async fn dispatch_pending_launch_app(&self) {
        let app = self
            .launch_app_on_connect
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let Some(app) = app else {
            return;
        };
        let Some(transport) = self.active_transport() else {
            return;
        };
        if let Err(err) = transport
            .send_control(&ControlMessage::LaunchRemoteApp {
                name: app.name,
                executable_path: app.executable_path,
                args: app.args,
            })
            .await
        {
            warn!(
                "Failed to dispatch the quick launch app command after the link was established: {err}"
            );
        }
    }

    async fn connect_or_reconnect_with_fallback(
        &self,
        is_reconnect: bool,
        reason: &str,
        deadline: ShutdownDeadline,
    ) -> Result<ViewerSessionSnapshot, AppError> {
        let mut req = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if is_reconnect
            && let Some(refresher) = self
                .peer_address_refresher
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        {
            let refreshed = refresher(&req.target);
            req.target = refreshed.clone();
            self.request
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .target = refreshed;
        }
        if self.force_relay.load(Ordering::Acquire) {
            let local_relay = self.local_home_relay();
            let resolution =
                apply_force_relay_to_target(&mut req.target, true, local_relay.as_deref());
            if !resolution.has_relay() {
                return Err(AppError::InvalidState(
                    crate::viewer_force_relay::FORCE_RELAY_UNAVAILABLE_REASON.to_owned(),
                ));
            }
        }
        if !self.prefer_hardware_decoder() && !req.capabilities.supported_codecs.is_empty() {
            req.capabilities.supported_codecs = vec![VideoCodecKind::H264];
            req.capabilities.supports_yuv444 = false;
            req.capabilities.supports_hdr10 = false;
            req.profile.preferred_codec = VideoCodecKind::H264;
            req.profile.chroma = ChromaSubsampling::Yuv420;
            req.profile.color_depth = ColorDepth::Bit8;
        }
        let fallback_method = *self
            .fallback_auth_method
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let first = if is_reconnect && !self.orchestrator.snapshot().phase.is_terminal() {
            self.orchestrator
                .reconnect(reason, req.clone(), deadline)
                .await
        } else {
            self.orchestrator.connect(req.clone(), deadline).await
        };

        let snapshot = match first {
            Ok(snapshot) => Ok(snapshot),
            Err(AppError::AuthFailed(first_err)) => {
                let Some(alt_method) = fallback_method.filter(|m| *m != req.auth_method) else {
                    return Err(AppError::AuthFailed(first_err));
                };
                if deadline.is_expired() {
                    return Err(AppError::AuthFailed(first_err));
                }
                let mut retry_req = req;
                retry_req.auth_method = alt_method;
                match self.orchestrator.connect(retry_req, deadline).await {
                    Ok(snapshot) => {
                        self.request
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .auth_method = alt_method;
                        *self
                            .fallback_auth_method
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) = None;
                        Ok(snapshot)
                    }
                    Err(AppError::AuthFailed(second_err))
                        if second_err
                            .contains("not enabled the selected authentication method") =>
                    {
                        Err(AppError::AuthFailed(first_err))
                    }
                    Err(err) => Err(err),
                }
            }
            Err(other) => Err(other),
        }?;
        if self.active_transport_forced_relay.load(Ordering::Acquire) {
            self.orchestrator.set_force_relay(true).await?;
            return Ok(self.orchestrator.snapshot());
        }
        Ok(snapshot)
    }

    async fn apply_preferred_display_if_needed(
        &self,
        snapshot: ViewerSessionSnapshot,
    ) -> ViewerSessionSnapshot {
        let preferred = *self
            .preferred_display_id
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let Some(target_id) = preferred else {
            return snapshot;
        };
        let needs_switch = snapshot.active_display_id != Some(target_id)
            && (snapshot.displays.is_empty()
                || snapshot.displays.iter().any(|d| d.id == target_id));
        if !needs_switch {
            return snapshot;
        }
        if let Some(iroh) = self.current_iroh_transport() {
            iroh.register_expected_video_display(target_id);
        }
        match self.orchestrator.switch_display(target_id).await {
            Ok(()) => self.orchestrator.snapshot(),
            Err(err) => {
                self.release_unused_expected_video_display(target_id);
                warn!(
                    preferred_display_id = target_id,
                    "Failed to switch to the preset target display after the link was established: {err}"
                );
                snapshot
            }
        }
    }

    fn clear_remote_failure(&self) {
        *self
            .remote_failure
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.uac_warning.store(false, Ordering::Relaxed);
    }

    async fn start_media_and_rx_loops(
        self: &Arc<Self>,
        snapshot: &ViewerSessionSnapshot,
    ) -> Result<(), AppError> {
        self.stop_active_pipelines(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
            .await;
        let pipelines = start_viewer_pipelines(self, snapshot).await?;
        let mut guard = self.active_pipelines.lock().await;
        *guard = Some(pipelines);
        Ok(())
    }

    async fn stop_active_pipelines(&self, deadline: ShutdownDeadline) {
        self.reset_voice_state();
        *self.audio_cmd_tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let active = self.active_pipelines.lock().await.take();
        if let Some(pipelines) = active {
            pipelines.shutdown(deadline).await;
        }
        crate::viewer_virtual_files::clear_offered_remote_files(self);
    }
}
