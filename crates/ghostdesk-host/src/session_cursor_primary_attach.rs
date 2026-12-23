// @author kongweiguang

pub(crate) struct PreparedWireReservation {
    pub(crate) runner_generation: u64,
    pub(crate) runner_frame_seq: u64,
    pub(crate) presentations: Vec<PendingPresentation>,
}

impl HostCursorRegistry {
    pub(crate) fn can_attach_primary_runner(&self, target_display_id: u16) -> bool {
        let state = self.lock();
        let Some(primary_display_id) = state.primary_display_id else {
            return false;
        };
        if target_display_id != primary_display_id {
            return state.primary.is_some();
        }
        state
            .primary
            .as_ref()
            .is_some_and(|stream| stream.pending_initial_presentation.is_none())
    }

    fn retire_uncommitted_preparation_locked(stream: &mut CursorStreamState) {
        let (Some(runner_frame_seq), prepared_generation) = (
            stream.prepared_wire_frame_seq,
            stream.prepared_wire_generation,
        ) else {
            stream.prepared_wire_generation = 0;
            stream.prepared_wire_boundaries.clear();
            return;
        };
        let mut presentations = Vec::new();
        stream.publication.presentations.retain(|pending| {
            if pending.runner_generation == prepared_generation
                && is_presentation_eligible_for_prepared_frame(pending, runner_frame_seq)
            {
                presentations.push(pending.clone());
                false
            } else {
                true
            }
        });
        stream
            .superseded_preparations
            .push(PreparedWireReservation {
                runner_generation: prepared_generation,
                runner_frame_seq,
                presentations,
            });
        stream.prepared_wire_frame_seq = None;
        stream.prepared_wire_generation = 0;
        stream.prepared_wire_boundaries.clear();
    }

    pub(crate) fn attach_primary_runner_with_generation(
        &self,
        target_display_id: u16,
        generation: u64,
        snapshot: CursorRunnerSnapshot,
    ) -> bool {
        let mut state = self.lock();
        let Some(primary_display_id) = state.primary_display_id else {
            return false;
        };
        let Some(old_generation) =
            Self::stream_ref(&state, primary_display_id).map(|stream| stream.runner_generation)
        else {
            return false;
        };
        if generation == 0 || generation < old_generation {
            return false;
        }
        if target_display_id == primary_display_id {
            if state
                .primary
                .as_ref()
                .is_some_and(|stream| stream.pending_initial_presentation.is_some())
            {
                return false;
            }
            self.install_runner_locked(&mut state, primary_display_id, generation, snapshot);
            self.changed.notify_one();
            return true;
        }
        let pending_matches = state
            .pending_display_switch
            .as_ref()
            .is_some_and(|pending| pending.display_id == target_display_id);
        let previous_backend = state
            .primary
            .as_ref()
            .map(|stream| stream.backend_label.clone())
            .unwrap_or_default();
        let Some(old_primary) = state.primary.as_mut() else {
            return false;
        };
        Self::retire_uncommitted_preparation_locked(old_primary);
        old_primary.runner_generation = generation;
        old_primary.runner_identity = snapshot.identity;
        if pending_matches && let Some(pending) = state.pending_display_switch.as_mut() {
            pending.runner_generation = generation;
            pending.snapshot = snapshot;
        } else {
            state.next_binding_generation = state.next_binding_generation.saturating_add(1).max(1);
            let binding_generation = state.next_binding_generation;
            state.pending_display_switch = Some(PendingDisplaySwitch {
                display_id: target_display_id,
                backend_label: previous_backend,
                binding_generation,
                runner_generation: generation,
                snapshot,
            });
        }
        state.desired_policy_revision = state.desired_policy_revision.saturating_add(1);
        state.pending_capture_reconcile = true;
        drop(state);
        self.changed.notify_one();
        self.reconcile_notify.notify_one();
        true
    }
}
