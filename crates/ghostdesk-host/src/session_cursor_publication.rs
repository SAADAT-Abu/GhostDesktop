// @author kongweiguang

#[derive(Default)]
pub(crate) struct CursorWireOutcome {
    pub(crate) messages: Vec<ControlMessage>,
    pub(crate) display_switched: bool,
    pub(crate) backpressured: bool,
    pub(crate) needs_capture_reconcile: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CursorPumpStep {
    Published,
    Idle,
    Held,
    Backpressured,
    Stale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FlushOutcome {
    Flushed,
    Waiting,
    Backpressured,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EnqueueOutcome {
    Sent,
    Empty,
    Backpressured,
}

fn reserve_permit(
    publisher: Option<&CursorPublisher>,
) -> Option<Option<mpsc::Permit<'_, ControlMessage>>> {
    match publisher {
        Some(publisher) => publisher.try_reserve().map(Some),
        None => Some(None),
    }
}

fn enqueue_with_permit(
    stream: &mut CursorStreamState,
    permit: Option<mpsc::Permit<'_, ControlMessage>>,
    observation: &CursorObservation,
    force_snapshot: bool,
    messages: &mut Vec<ControlMessage>,
) -> EnqueueOutcome {
    let force_snapshot = force_snapshot || observation.shape.is_some();
    let Some(mut prepared) = stream
        .coordinator
        .prepare_state_update(observation, force_snapshot)
    else {
        return EnqueueOutcome::Empty;
    };
    let (modern, legacy) = prepared.take_messages();
    let message = modern
        .map(ControlMessage::CursorState)
        .or_else(|| legacy.map(ControlMessage::CursorShape));
    let sent = message.is_some();
    if let Some(permit) = permit {
        if let Some(message) = message {
            permit.send(message);
        }
    } else {
        messages.extend(message);
    }
    if stream.coordinator.commit_state_update(&prepared) {
        if sent {
            EnqueueOutcome::Sent
        } else {
            EnqueueOutcome::Empty
        }
    } else {
        EnqueueOutcome::Backpressured
    }
}

fn flush_forced_snapshot_locked(
    state: &mut CursorRegistryState,
    display_id: u16,
    messages: &mut Vec<ControlMessage>,
) -> FlushOutcome {
    let publisher = state.publisher.clone();
    let Some(stream) = HostCursorRegistry::stream_ref(state, display_id) else {
        return FlushOutcome::Flushed;
    };
    if !stream.publication.needs_forced_snapshot {
        return FlushOutcome::Flushed;
    }
    let mode = stream.presented.capture_mode;
    let observation = stream.snapshot();
    if observation.is_none() && mode != CursorCaptureMode::Separate {
        let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
            return FlushOutcome::Flushed;
        };
        stream.publication.needs_forced_snapshot = false;
        return FlushOutcome::Flushed;
    }
    let Some(observation) = observation else {
        return FlushOutcome::Waiting;
    };
    let Some(permit) = reserve_permit(publisher.as_ref()) else {
        return FlushOutcome::Backpressured;
    };
    let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
        return FlushOutcome::Flushed;
    };
    match enqueue_with_permit(stream, permit, &observation, true, messages) {
        EnqueueOutcome::Sent => {
            stream.publication.needs_forced_snapshot = false;
            FlushOutcome::Flushed
        }
        EnqueueOutcome::Empty if mode != CursorCaptureMode::Separate => {
            stream.publication.needs_forced_snapshot = false;
            FlushOutcome::Flushed
        }
        EnqueueOutcome::Empty => FlushOutcome::Waiting,
        EnqueueOutcome::Backpressured => FlushOutcome::Backpressured,
    }
}

fn promote_pending_initial_locked(stream: &mut CursorStreamState) {
    if stream.publication.presentations.len() < MAX_PENDING_PRESENTATIONS
        && let Some(initial) = stream.pending_initial_presentation.take()
    {
        stream.publication.presentations.push_back(initial);
    }
}

fn flush_publication_locked(
    state: &mut CursorRegistryState,
    display_id: u16,
    messages: &mut Vec<ControlMessage>,
) -> FlushOutcome {
    if let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) {
        promote_pending_initial_locked(stream);
    }
    loop {
        let pending = {
            let Some(stream) = HostCursorRegistry::stream_ref(state, display_id) else {
                return FlushOutcome::Flushed;
            };
            let Some(pending) = stream.publication.presentations.front().cloned() else {
                return flush_forced_snapshot_locked(state, display_id, messages);
            };
            pending
        };
        let Some(wire_frame_seq) = pending.wire_frame_seq else {
            return FlushOutcome::Waiting;
        };
        let publisher = state.publisher.clone();
        let peer_supported = state.peer_supported;
        let privacy_active = state.privacy_active;
        let presentation_permit = if peer_supported {
            let Some(permit) = reserve_permit(publisher.as_ref()) else {
                return FlushOutcome::Backpressured;
            };
            permit
        } else {
            None
        };
        let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
            return FlushOutcome::Flushed;
        };
        let presentation = stream.coordinator.commit_capture_mode(
            pending.requested_mode,
            pending.actual_mode,
            wire_frame_seq,
            privacy_active,
        );
        if let Some(update) = presentation {
            if let Some(permit) = presentation_permit {
                permit.send(ControlMessage::CursorPresentationChanged(update));
            } else {
                messages.push(ControlMessage::CursorPresentationChanged(update));
            }
        }
        stream.presented = CursorCaptureBoundary {
            revision: pending.revision,
            capture_mode: pending.actual_mode,
            first_runner_frame_seq: pending.first_runner_frame_seq,
        };
        stream.presented_requested_mode = pending.requested_mode;
        stream.presented_privacy_active = privacy_active;
        stream.presented_wire_frame_seq = wire_frame_seq;
        stream.publication.presentations.pop_front();
        promote_pending_initial_locked(stream);
        stream.publication.needs_forced_snapshot = true;
    }
}

fn stage_initial_publication_locked(
    state: &mut CursorRegistryState,
    display_id: u16,
    generation: u64,
    boundary: CursorCaptureBoundary,
) {
    let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
        return;
    };
    stream.pending_initial_presentation = Some(PendingPresentation {
        requested_mode: stream.requested_mode,
        actual_mode: boundary.capture_mode,
        revision: boundary.revision,
        first_runner_frame_seq: boundary.first_runner_frame_seq,
        wire_frame_seq: None,
        wire_runner_frame_seq: None,
        runner_generation: generation,
        force_epoch: true,
    });
    promote_pending_initial_locked(stream);
}

fn stage_requested_publication_locked(state: &mut CursorRegistryState, display_id: u16) -> bool {
    let privacy_active = state.privacy_active;
    let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
        return false;
    };
    if stream.presented.revision != stream.applied_revision
        || stream.prepared_wire_frame_seq.is_some()
    {
        return false;
    }
    if let Some(initial) = stream.pending_initial_presentation.as_mut() {
        initial.requested_mode = stream.requested_mode;
        initial.force_epoch = true;
        return true;
    }
    if let Some(pending) = stream.publication.presentations.back_mut()
        && pending.wire_runner_frame_seq.is_none()
        && pending.wire_frame_seq.is_none()
    {
        pending.requested_mode = stream.requested_mode;
        return true;
    }
    if stream.publication.presentations.is_empty()
        && stream.presented_requested_mode == stream.requested_mode
        && stream.presented_privacy_active == privacy_active
        && stream.presented.capture_mode == stream.applied_mode
    {
        return false;
    }
    if stream.publication.presentations.len() >= MAX_PENDING_PRESENTATIONS {
        return false;
    }
    let (revision, actual_mode, first_runner_frame_seq) =
        stream.publication.presentations.back().map_or(
            (
                stream.presented.revision,
                stream.presented.capture_mode,
                stream.presented.first_runner_frame_seq,
            ),
            |pending| {
                (
                    pending.revision,
                    pending.actual_mode,
                    pending.first_runner_frame_seq,
                )
            },
        );
    stream
        .publication
        .presentations
        .push_back(PendingPresentation {
            requested_mode: stream.requested_mode,
            actual_mode,
            revision,
            first_runner_frame_seq,
            wire_frame_seq: None,
            wire_runner_frame_seq: None,
            runner_generation: stream.runner_generation,
            force_epoch: true,
        });
    true
}

fn stage_reannounce_locked(state: &mut CursorRegistryState, display_id: u16) {
    let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
        return;
    };
    if let Some(initial) = stream.pending_initial_presentation.as_mut() {
        initial.requested_mode = stream.requested_mode;
        initial.force_epoch = true;
        return;
    }
    if let Some(pending) = stream.publication.presentations.back_mut() {
        pending.requested_mode = stream.requested_mode;
        pending.force_epoch = true;
        return;
    }
    let boundary = stream.presented;
    let wire = (stream.presented_wire_frame_seq != 0).then_some(stream.presented_wire_frame_seq);
    stream
        .publication
        .presentations
        .push_back(PendingPresentation {
            requested_mode: stream.requested_mode,
            actual_mode: boundary.capture_mode,
            revision: boundary.revision,
            first_runner_frame_seq: boundary.first_runner_frame_seq,
            wire_frame_seq: wire,
            wire_runner_frame_seq: None,
            runner_generation: stream.runner_generation,
            force_epoch: true,
        });
    stream.publication.needs_forced_snapshot = false;
}

fn stage_boundary_locked(
    state: &mut CursorRegistryState,
    display_id: u16,
    generation: u64,
    boundary: CursorCaptureBoundary,
    runner_frame_seq: u64,
) -> bool {
    let Some(stream) = HostCursorRegistry::stream_mut(state, display_id) else {
        return false;
    };
    let last_revision =
        stream
            .publication
            .presentations
            .back()
            .map_or(stream.presented.revision, |pending| {
                if pending.runner_generation == generation {
                    pending.revision
                } else {
                    0
                }
            });
    let reserved_initial = usize::from(stream.pending_initial_presentation.is_some());
    if stream.runner_generation != generation
        || boundary.revision < last_revision
        || stream.publication.presentations.len() + reserved_initial >= MAX_PENDING_PRESENTATIONS
    {
        return false;
    }
    update_applied(stream, boundary.revision, boundary.capture_mode);
    stream
        .publication
        .presentations
        .push_back(PendingPresentation {
            requested_mode: stream.requested_mode,
            actual_mode: boundary.capture_mode,
            revision: boundary.revision,
            first_runner_frame_seq: boundary.first_runner_frame_seq,
            wire_frame_seq: None,
            wire_runner_frame_seq: Some(runner_frame_seq),
            runner_generation: generation,
            force_epoch: false,
        });
    true
}

impl HostCursorRegistry {
    pub(crate) fn pump_next(&self, display_id: u16, generation: u64) -> CursorPumpStep {
        let mut state = self.lock();
        let Some(stream) = Self::stream_ref(&state, display_id) else {
            return CursorPumpStep::Stale;
        };
        if stream.runner_generation != generation {
            return CursorPumpStep::Stale;
        }
        let publisher = state.publisher.clone();
        if publisher.is_none() {
            return CursorPumpStep::Backpressured;
        }
        match flush_publication_locked(&mut state, display_id, &mut Vec::new()) {
            FlushOutcome::Backpressured => return CursorPumpStep::Backpressured,
            FlushOutcome::Waiting => return CursorPumpStep::Held,
            FlushOutcome::Flushed => {}
        }
        let Some(stream) = Self::stream_mut(&mut state, display_id) else {
            return CursorPumpStep::Stale;
        };
        let Some(publisher) = publisher else {
            return CursorPumpStep::Backpressured;
        };
        let Some(permit) = publisher.try_reserve() else {
            return CursorPumpStep::Backpressured;
        };
        let Some(mailbox) = stream.mailbox.clone() else {
            return CursorPumpStep::Stale;
        };
        let Some(observation) = mailbox.take_pending() else {
            return CursorPumpStep::Idle;
        };
        stream.cache_observation(&observation);
        match enqueue_with_permit(stream, Some(permit), &observation, false, &mut Vec::new()) {
            EnqueueOutcome::Backpressured => CursorPumpStep::Backpressured,
            _ => CursorPumpStep::Published,
        }
    }

    pub(crate) fn spawn_pump(
        &self,
        display_id: u16,
        cancel: CancellationToken,
    ) -> Option<JoinHandle<()>> {
        let state = self.lock();
        let stream = Self::stream_ref(&state, display_id)?;
        let generation = stream.runner_generation;
        let mailbox = stream.mailbox.clone()?;
        let publisher = state.publisher.clone()?;
        drop(state);
        let registry = self.clone();
        Some(tokio::spawn(async move {
            loop {
                let observed_seq = mailbox.publish_seq();
                let step = registry.pump_next(display_id, generation);
                match step {
                    CursorPumpStep::Published => continue,
                    CursorPumpStep::Stale => break,
                    _ => {}
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = mailbox.wait_for_update(observed_seq) => {},
                    _ = registry.changed.notified() => {},
                    _ = async {
                        if step == CursorPumpStep::Backpressured {
                            publisher.wait_for_capacity().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {},
                }
            }
        }))
    }
}
