//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use ghostdesk_application::{
    AuthMethod, ControlMessage, FileTransferService, StreamNegotiation, ViewerSessionSnapshot,
    ports::{media::VirtualDisplaySpec, transport::PeerTransport},
};
use ghostdesk_domain::{DeviceId, QuickLaunchApp, SessionId, SessionPhase, StreamProfile};
use ghostdesk_ui::MacKeyMapping;

use super::{LiveViewerSession, MacKeyMappingReader, OPTIMISTIC_PROFILE_GUARD_WINDOW};
use crate::shared_peer::now_unix_us;

impl LiveViewerSession {
    pub fn session_id(&self) -> SessionId {
        self.orchestrator.snapshot().session_id
    }

    pub fn device_id(&self) -> Option<DeviceId> {
        self.device_id
    }

    pub fn effective_device_id(&self) -> DeviceId {
        self.device_id
            .unwrap_or_else(|| DeviceId(self.session_id().0))
    }

    pub fn record_user_interaction(&self) {
        self.last_interaction_us
            .store(now_unix_us(), Ordering::Release);
    }

    pub fn last_interaction_us(&self) -> u64 {
        self.last_interaction_us.load(Ordering::Acquire)
    }

    pub fn prefer_hardware_decoder(&self) -> bool {
        self.prefer_hardware_decoder.load(Ordering::Relaxed)
    }

    pub fn set_prefer_hardware_decoder(&self, enabled: bool) {
        self.prefer_hardware_decoder
            .store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn propagate_hardware_decode_preference(&self, enabled: bool) {
        if self
            .prefer_hardware_decoder
            .swap(enabled, Ordering::Relaxed)
            == enabled
        {
            return;
        }
        if let Some(transport) = self.active_transport() {
            self.runtime.spawn(async move {
                if let Err(err) = transport
                    .send_control(&ControlMessage::SetHardwareCodec { enabled })
                    .await
                {
                    tracing::warn!("Failed to sync the active session hardware decoding preference to the host: {err}");
                }
            });
        }
    }

    pub fn is_force_relay_enabled(&self) -> bool {
        self.force_relay.load(Ordering::Acquire)
    }

    pub(crate) fn record_remote_failure_once(
        &self,
        generation: ghostdesk_domain::SessionGeneration,
        reason: String,
    ) -> bool {
        let mut guard = self
            .remote_failure
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guard
            .as_ref()
            .is_some_and(|(existing_gen, _)| *existing_gen == generation)
        {
            return false;
        }
        *guard = Some((generation, reason));
        true
    }

    pub fn set_lock_on_disconnect(&self, enabled: bool) {
        self.lock_on_disconnect.store(enabled, Ordering::Release);
    }

    pub fn lock_on_disconnect(&self) -> bool {
        self.lock_on_disconnect.load(Ordering::Acquire)
    }

    pub fn take_lock_on_disconnect(&self) -> bool {
        self.lock_on_disconnect.swap(false, Ordering::AcqRel)
    }

    pub fn sync_profile_from_negotiated(&self, negotiated: &StreamNegotiation) {
        *self
            .optimistic_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        *self
            .synced_negotiated_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(negotiated.clone());
        let mut req = self.request.lock().unwrap_or_else(|p| p.into_inner());
        req.profile.preferred_codec = negotiated.selected_codec;
        req.profile.chroma = negotiated.chroma;
        req.profile.color_depth = negotiated.color_depth;
        req.profile.target_fps = negotiated.target_fps;
        req.profile.audio_enabled = negotiated.audio_enabled;
    }

    pub fn apply_negotiated_stream(&self, negotiation: StreamNegotiation) {
        let generation = self.snapshot().generation;
        self.sync_profile_from_negotiated(&negotiation);
        let _ = self.orchestrator.update_negotiated(generation, negotiation);
        self.notify_all_session_windows();
    }

    pub fn set_launch_app_on_connect(&self, app: Option<QuickLaunchApp>) {
        *self
            .launch_app_on_connect
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = app;
    }

    pub fn set_preferred_display_id(&self, display_id: Option<u16>) {
        *self
            .preferred_display_id
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = display_id;
    }

    pub fn set_fallback_auth_method(&self, method: Option<AuthMethod>) {
        *self
            .fallback_auth_method
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = method;
    }

    pub fn set_local_display_spec(&self, spec: Option<VirtualDisplaySpec>) {
        *self
            .local_display_spec
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = spec;
    }

    pub fn local_display_spec(&self) -> Option<VirtualDisplaySpec> {
        *self
            .local_display_spec
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub fn set_mac_key_mapping_reader(&self, reader: MacKeyMappingReader) {
        *self
            .mac_key_mapping_reader
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(reader);
    }

    pub fn mac_key_mapping(&self) -> MacKeyMapping {
        self.mac_key_mapping_reader
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|reader| reader())
            .unwrap_or_default()
    }

    pub fn file_transfer(&self) -> &Arc<FileTransferService> {
        &self.file_transfer
    }

    pub fn is_host_muted(&self) -> bool {
        self.host_muted.load(Ordering::Relaxed)
    }

    pub fn uac_warning(&self) -> bool {
        self.uac_warning.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> ViewerSessionSnapshot {
        let mut snap = self.orchestrator.snapshot();
        snap.force_relay = if snap.phase == SessionPhase::Streaming {
            self.active_transport_forced_relay.load(Ordering::Acquire)
        } else {
            self.force_relay.load(Ordering::Acquire)
        };
        let optimistic = self
            .optimistic_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .filter(|(ts, _)| ts.elapsed() < OPTIMISTIC_PROFILE_GUARD_WINDOW);
        if let Some((_, opt_profile)) = optimistic {
            snap.profile = opt_profile;
        } else if snap.negotiated.is_some()
            && let Some(neg) = self
                .synced_negotiated_profile
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
        {
            snap.profile.preferred_codec = neg.selected_codec;
            snap.profile.chroma = neg.chroma;
            snap.profile.color_depth = neg.color_depth;
            snap.profile.target_fps = neg.target_fps;
            snap.profile.audio_enabled = neg.audio_enabled;
        }
        if snap.phase == SessionPhase::Closed {
            if self.service_takeover_reconnecting.load(Ordering::Acquire) {
                snap.phase = SessionPhase::Reconnecting { attempt: 1 };
                snap.last_error = Some("The host is switching to the elevated system service; reconnecting automatically…".to_owned());
            } else if let Some((failed_gen, reason)) = self
                .remote_failure
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                && *failed_gen == snap.generation
            {
                snap.phase = SessionPhase::Failed;
                snap.last_error = Some(reason.clone());
            }
        }
        snap
    }

    pub async fn is_decoder_running(&self) -> bool {
        let guard = self.active_pipelines.lock().await;
        guard.as_ref().is_some_and(|pipelines| {
            pipelines
                .decoder_runner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some()
        })
    }

    pub fn current_profile(&self) -> StreamProfile {
        self.request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile
            .clone()
    }

    pub fn remember_profile(&self, profile: StreamProfile) {
        let mut reconciliation = self
            .cursor_mode_reconciliation
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let previous_mode = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile
            .cursor_mode;
        if previous_mode != profile.cursor_mode {
            let primary_display_id = self.orchestrator.snapshot().active_display_id.unwrap_or(0);
            let identity = self
                .cursor_coordinator
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .confirmed_presentation_identity(primary_display_id);
            reconciliation.request_floor = identity.map(|identity| super::CursorModeRequestFloor {
                connection_generation: identity.connection_generation,
                display_id: identity.display_id,
                stream_binding_generation: identity.stream_binding_generation,
                epoch: identity.epoch,
            });
        }

        *self
            .synced_negotiated_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        *self
            .optimistic_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), profile.clone()));
        self.audio_enabled.store(
            profile.audio_enabled && self.enable_audio_playback,
            Ordering::Relaxed,
        );
        self.clipboard_sync
            .store(profile.clipboard_sync, Ordering::Relaxed);
        self.request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile = profile;
        drop(reconciliation);
    }

    pub fn has_cursor_mode_request_floor(&self) -> bool {
        self.cursor_mode_reconciliation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .request_floor
            .is_some()
    }

    pub fn clear_optimistic_profile(&self) {
        *self
            .optimistic_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub fn reconcile_committed_cursor_presentation(
        &self,
        committed: &ghostdesk_application::CommittedCursorPresentation,
    ) -> bool {
        let mut reconciliation = self
            .cursor_mode_reconciliation
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let current_connection_generation = self
            .cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .connection_generation();
        if committed.connection_generation != current_connection_generation {
            return false;
        }

        let update_binding = !matches!(
            reconciliation.observed_bindings.get(&committed.display_id),
            Some(existing)
                if existing.connection_generation == committed.connection_generation
                    && existing.stream_binding_generation
                        >= committed.stream_binding_generation
        );
        if update_binding {
            reconciliation.observed_bindings.insert(
                committed.display_id,
                super::ObservedDisplayBinding {
                    connection_generation: committed.connection_generation,
                    stream_binding_generation: committed.stream_binding_generation,
                },
            );
        }

        let primary_display_id = self.orchestrator.snapshot().active_display_id.unwrap_or(0);
        if committed.display_id != primary_display_id {
            return false;
        }

        if let Some(last) = reconciliation.last_reconciled
            && last.connection_generation == committed.connection_generation
        {
            let older_binding =
                committed.stream_binding_generation < last.stream_binding_generation;
            let superseded_epoch = committed.stream_binding_generation
                == last.stream_binding_generation
                && committed.epoch <= last.epoch;
            if older_binding || superseded_epoch {
                return false;
            }
        }

        if let Some(floor) = reconciliation.request_floor
            && floor.connection_generation == committed.connection_generation
            && floor.display_id == committed.display_id
        {
            if committed.stream_binding_generation < floor.stream_binding_generation {
                return false;
            }
            if committed.stream_binding_generation == floor.stream_binding_generation
                && committed.epoch <= floor.epoch
            {
                return false;
            }
        }
        if let Some(floor) = reconciliation.request_floor
            && floor.connection_generation == committed.connection_generation
            && (floor.display_id != committed.display_id
                || floor.stream_binding_generation < committed.stream_binding_generation)
        {
            reconciliation.request_floor = None;
        }

        reconciliation.last_reconciled = Some(super::LastReconciledCursorPresentation {
            connection_generation: committed.connection_generation,
            stream_binding_generation: committed.stream_binding_generation,
            epoch: committed.epoch,
        });
        reconciliation.request_floor = None;

        let host_requested_mode = committed.requested_mode;
        let current_mode = self
            .request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile
            .cursor_mode;
        if current_mode == host_requested_mode {
            return false;
        }

        self.orchestrator
            .reconcile_confirmed_cursor_mode(host_requested_mode);
        self.request
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .profile
            .cursor_mode = host_requested_mode;
        let mut optimistic = self
            .optimistic_profile
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some((_, profile)) = optimistic.as_mut()
            && profile.cursor_mode != host_requested_mode
        {
            profile.cursor_mode = host_requested_mode;
        }
        drop(optimistic);
        true
    }

    pub fn active_transport(&self) -> Option<Arc<dyn PeerTransport>> {
        self.orchestrator.active_transport()
    }
}
