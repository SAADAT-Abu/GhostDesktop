// @author kongweiguang

fn primary_switch_pending(state: &CursorRegistryState, display_id: u16) -> bool {
    state.primary_display_id == Some(display_id) && state.pending_display_switch.is_some()
}

#[derive(Clone, Copy)]
enum CaptureDecision {
    Wait,
    Reconcile,
    Send(CursorCaptureMode),
}

fn update_applied(stream: &mut CursorStreamState, revision: u64, mode: CursorCaptureMode) {
    if revision >= stream.applied_revision {
        stream.applied_revision = revision;
        stream.applied_mode = mode;
    }
}

impl HostCursorRegistry {
    pub(crate) fn plan_capture_mode_for(
        &self,
        display_id: u16,
        requested_mode: CursorMode,
    ) -> CursorCaptureMode {
        let state = self.lock();
        let Some(stream) = Self::stream_ref(&state, display_id) else {
            return CursorCaptureMode::Excluded;
        };
        stream
            .coordinator
            .plan_capture_mode(requested_mode, state.privacy_active)
            .capture_mode
    }

    pub(crate) fn requested_mode_changed(&self, requested_mode: CursorMode) -> bool {
        let state = self.lock();
        state
            .primary
            .as_ref()
            .is_some_and(|stream| stream.requested_mode != requested_mode)
            || state
                .displays
                .values()
                .any(|stream| stream.requested_mode != requested_mode)
    }

    pub(crate) fn actual_capture_mode(&self, display_id: u16) -> CursorCaptureMode {
        let state = self.lock();
        Self::stream_ref(&state, display_id)
            .map_or(CursorCaptureMode::Excluded, |stream| stream.applied_mode)
    }

    pub(crate) fn ensure_subordinate_display(&self, display_id: u16) {
        let mut state = self.lock();
        if state.primary_display_id == Some(display_id)
            || Self::stream_ref(&state, display_id).is_some()
        {
            return;
        }
        state.next_binding_generation = state.next_binding_generation.saturating_add(1).max(1);
        let binding_generation = state.next_binding_generation;
        let stream = CursorStreamState::new(
            CursorStreamScope::Display {
                display_id,
                binding_generation,
            },
            CursorMode::default(),
            "",
            state.view_only,
            state.peer_supported,
            state.privacy_active,
        );
        state.displays.insert(display_id, stream);
        if state.desired_policy_revision > 0 {
            state.pending_capture_reconcile = true;
            self.reconcile_notify.notify_one();
        }
    }

    pub(crate) fn runner_binding_matches(
        &self,
        display_id: u16,
        generation: u64,
        identity: u64,
    ) -> bool {
        let state = self.lock();
        Self::stream_ref(&state, display_id).is_some_and(|stream| {
            stream.runner_generation == generation && stream.runner_identity == identity
        })
    }

    pub(crate) fn attach_runner_with_generation(
        &self,
        display_id: u16,
        generation: u64,
        snapshot: CursorRunnerSnapshot,
    ) -> bool {
        let mut state = self.lock();
        let Some(current) = Self::stream_ref(&state, display_id) else {
            return false;
        };
        if current.pending_initial_presentation.is_some() {
            return false;
        }
        if generation == 0
            || generation < current.runner_generation
            || (generation == current.runner_generation
                && current.runner_identity != snapshot.identity)
        {
            return false;
        }
        if generation == current.runner_generation {
            return true;
        }
        let forwarded = current
            .publication
            .presentations
            .iter()
            .filter(|pending| {
                pending.wire_frame_seq.is_some() || pending.wire_runner_frame_seq.is_some()
            })
            .count();
        if forwarded >= MAX_PENDING_PRESENTATIONS {
            return false;
        }
        self.install_runner_locked(&mut state, display_id, generation, snapshot);
        self.changed.notify_one();
        true
    }

    fn install_runner_locked(
        &self,
        state: &mut CursorRegistryState,
        display_id: u16,
        generation: u64,
        snapshot: CursorRunnerSnapshot,
    ) {
        let installs_primary = state.primary_display_id == Some(display_id);
        let desired_policy_revision = state.desired_policy_revision;
        let supersedes_primary = installs_primary
            && Self::stream_ref(state, display_id)
                .is_some_and(|stream| stream.runner_generation != generation);
        let boundary = snapshot.boundary_feed.latest();
        let privacy_active = state.privacy_active;
        let Some(stream) = Self::stream_mut(state, display_id) else {
            return;
        };
        Self::retire_uncommitted_preparation_locked(stream);
        stream.reconciled_policy_revision = 0;
        stream.applied_revision = snapshot.applied_revision;
        stream.applied_mode = snapshot.applied_mode;
        stream.in_flight = None;
        stream.presented = boundary;
        stream.presented_requested_mode = stream.requested_mode;
        stream.presented_privacy_active = privacy_active;
        stream.presented_wire_frame_seq = 0;
        stream.mailbox = Some(Arc::clone(&snapshot.mailbox));
        stream.boundary_feed = Some(snapshot.boundary_feed.clone());
        stream.runner_identity = snapshot.identity;
        stream.runner_generation = generation;
        stream.last_observation = None;
        stream.cached_shape = None;
        stream.publication.presentations.retain(|pending| {
            pending.wire_frame_seq.is_some() || pending.wire_runner_frame_seq.is_some()
        });
        if installs_primary {
            state.desired_policy_revision = state.desired_policy_revision.saturating_add(1);
            state.pending_capture_reconcile = true;
            self.reconcile_notify.notify_one();
        } else if desired_policy_revision > 0 {
            state.pending_capture_reconcile = true;
            self.reconcile_notify.notify_one();
        }
        stage_initial_publication_locked(state, display_id, generation, boundary);
        if supersedes_primary {
            state.pending_display_switch = None;
        }
    }

    pub(crate) fn prepare_primary_display_switch(
        &self,
        display_id: u16,
        backend_label: &str,
        generation: u64,
        snapshot: CursorRunnerSnapshot,
    ) -> bool {
        let mut state = self.lock();
        let Some(primary) = state.primary.as_ref() else {
            return false;
        };
        if primary.runner_generation != generation || primary.runner_identity != snapshot.identity {
            return false;
        }
        let previous_backend = primary.backend_label.clone();
        state.next_binding_generation = state.next_binding_generation.saturating_add(1).max(1);
        let binding_generation = state.next_binding_generation;
        state.pending_display_switch = Some(PendingDisplaySwitch {
            display_id,
            backend_label: if backend_label.is_empty() {
                previous_backend
            } else {
                backend_label.to_owned()
            },
            binding_generation,
            runner_generation: generation,
            snapshot,
        });
        self.changed.notify_one();
        true
    }

    pub(crate) fn accepts_video_frame(&self, display_id: u16, generation: u64) -> bool {
        let state = self.lock();
        if let Some(pending) = state.pending_display_switch.as_ref() {
            if display_id == pending.display_id {
                return pending.runner_generation == generation;
            }
            if state.primary_display_id == Some(display_id) {
                return false;
            }
        }
        Self::stream_ref(&state, display_id)
            .is_some_and(|stream| stream.runner_generation == generation && generation != 0)
    }

    pub(crate) fn primary_cursor_route_needs_recovery(&self, target_display_id: u16) -> bool {
        let state = self.lock();
        match state.pending_display_switch.as_ref() {
            Some(pending) => pending.display_id != target_display_id,
            None => state
                .primary_display_id
                .is_some_and(|display_id| display_id != target_display_id),
        }
    }

    fn install_display_switch_locked(
        &self,
        state: &mut CursorRegistryState,
        display_id: u16,
        generation: u64,
        runner_frame_seq: u64,
    ) -> bool {
        if state.primary.as_ref().is_some_and(|stream| {
            stream.publication.presentations.iter().any(|pending| {
                pending.wire_frame_seq.is_some() || pending.wire_runner_frame_seq.is_some()
            })
        }) {
            return false;
        }
        let Some(pending) = state.pending_display_switch.as_ref() else {
            return false;
        };
        if pending.display_id != display_id
            || pending.runner_generation != generation
            || runner_frame_seq == 0
        {
            return false;
        }
        let Some(pending) = state.pending_display_switch.take() else {
            return false;
        };
        let Some(previous) = state.primary.as_ref() else {
            return false;
        };
        let stream = CursorStreamState::new(
            CursorStreamScope::Display {
                display_id,
                binding_generation: pending.binding_generation,
            },
            previous.requested_mode,
            &pending.backend_label,
            state.view_only,
            state.peer_supported,
            state.privacy_active,
        );
        state.primary_display_id = Some(display_id);
        state.primary = Some(stream);
        self.install_runner_locked(state, display_id, generation, pending.snapshot);
        if let Some(stream) = Self::stream_mut(state, display_id)
            && let Some(presentation) = stream.publication.presentations.back_mut()
        {
            presentation.first_runner_frame_seq =
                presentation.first_runner_frame_seq.max(runner_frame_seq);
        }
        true
    }

    fn begin_capture_command(
        state: &mut CursorRegistryState,
        display_id: u16,
        generation: u64,
        applied: (u64, CursorCaptureMode),
    ) -> CaptureDecision {
        if primary_switch_pending(state, display_id) {
            state.pending_capture_reconcile = true;
            return CaptureDecision::Wait;
        }
        let privacy_active = state.privacy_active;
        let desired_policy_revision = state.desired_policy_revision;
        let Some(stream) = Self::stream_mut(state, display_id) else {
            return CaptureDecision::Wait;
        };
        if stream.runner_generation != generation {
            return CaptureDecision::Wait;
        }
        update_applied(stream, applied.0, applied.1);
        if stream.in_flight.is_some() {
            return CaptureDecision::Wait;
        }
        let desired = stream
            .coordinator
            .plan_capture_mode(stream.requested_mode, privacy_active)
            .capture_mode;
        if stream.reconciled_policy_revision >= desired_policy_revision
            || desired == stream.applied_mode
        {
            stage_requested_publication_locked(state, display_id);
            return CaptureDecision::Reconcile;
        }
        stream.in_flight = Some(InFlightCommand {
            target_mode: desired,
        });
        CaptureDecision::Send(desired)
    }

    fn complete_capture_command(
        state: &mut CursorRegistryState,
        display_id: u16,
        generation: u64,
        applied: (u64, CursorCaptureMode),
        succeeded: bool,
    ) {
        let Some(stream) = Self::stream_mut(state, display_id) else {
            return;
        };
        if stream.runner_generation != generation {
            return;
        }
        let command = stream.in_flight.take();
        update_applied(stream, applied.0, applied.1);
        if succeeded {
            return;
        }
        if let Some(command) = command {
            tracing::warn!(
                target = ?command.target_mode,
                applied = ?applied.1,
                "The cursor capture command was not confirmed as applied; keeping the last presentation and waiting for a fresh boundary"
            );
        }
        if stream.publication.presentations.iter().any(|pending| {
            pending.wire_frame_seq.is_some() || pending.wire_runner_frame_seq.is_some()
        }) {
            return;
        }
        if stream.presented_wire_frame_seq == 0 {
            stream.publication.presentations.clear();
            let boundary = CursorCaptureBoundary {
                revision: stream.applied_revision,
                capture_mode: stream.applied_mode,
                first_runner_frame_seq: stream.presented.first_runner_frame_seq.max(1),
            };
            stage_initial_publication_locked(state, display_id, generation, boundary);
        } else {
            stream.publication.presentations.clear();
        }
    }

    pub(crate) fn set_peer_supports_cursor_presentation(
        &self,
        supported: bool,
    ) -> Vec<ControlMessage> {
        let mut messages = Vec::new();
        let mut state = self.lock();
        state.peer_supported = supported;
        let ids: Vec<u16> = state
            .primary_display_id
            .into_iter()
            .chain(state.displays.keys().copied())
            .collect();
        for display_id in ids {
            if primary_switch_pending(&state, display_id) {
                continue;
            }
            let Some(stream) = Self::stream_mut(&mut state, display_id) else {
                continue;
            };
            stream
                .coordinator
                .set_peer_supports_cursor_presentation(supported);
            stage_reannounce_locked(&mut state, display_id);
            let _ = flush_publication_locked(&mut state, display_id, &mut messages);
        }
        drop(state);
        self.changed.notify_one();
        messages
    }

    pub(crate) fn reannounce_all(&self) -> Vec<ControlMessage> {
        let mut messages = Vec::new();
        let mut state = self.lock();
        let ids: Vec<u16> = state
            .primary_display_id
            .into_iter()
            .chain(state.displays.keys().copied())
            .collect();
        for display_id in ids {
            if !primary_switch_pending(&state, display_id) {
                stage_reannounce_locked(&mut state, display_id);
                let _ = flush_publication_locked(&mut state, display_id, &mut messages);
            }
        }
        drop(state);
        self.changed.notify_one();
        messages
    }

    pub(crate) fn remove_display(&self, display_id: u16) {
        let mut state = self.lock();
        state.displays.remove(&display_id);
        refresh_pending_capture_reconcile_locked(&mut state);
        drop(state);
        self.changed.notify_one();
    }
}
