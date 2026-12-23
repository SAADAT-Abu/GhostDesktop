//! @author kongweiguang

use super::*;

pub(crate) async fn send_input_with_paste_sync(
    transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    pre_paste: bool,
    sync: impl std::future::Future<Output = ()>,
    message: &ControlMessage,
) -> Result<(), ghostdesk_application::AppError> {
    if pre_paste {
        sync.await;
    }
    send_control(transport, message).await
}

impl Actor {
    pub(super) fn input_message(
        &self,
        shell: SessionId,
        ticket: Option<Ticket>,
        continuity: Option<InputContinuity>,
        event: ghostdesk_ui::AppWindowInputEvent,
    ) -> Option<ControlMessage> {
        let release_all = matches!(
            event,
            ghostdesk_ui::AppWindowInputEvent::ReleaseAllModifiers
        );
        let is_release = release_all
            || matches!(
                event,
                ghostdesk_ui::AppWindowInputEvent::Button {
                    state: ghostdesk_protocol::KeyState::Released,
                    ..
                } | ghostdesk_ui::AppWindowInputEvent::Key {
                    state: ghostdesk_protocol::KeyState::Released,
                    ..
                }
            );
        let continuity = continuity.filter(|incoming| {
            self.windows.get(&shell).is_some_and(|state| {
                state.continuity == Some(*incoming)
                    && state.snapshot.input_epoch == incoming.input_epoch
            })
        })?;
        let exact_match = ticket.is_some_and(|ticket| {
            ticket.input_epoch == continuity.input_epoch
                && self.windows.get(&shell).is_some_and(|state| {
                    state.ticket == Some(ticket)
                        && state::input_allowed(
                            &state.snapshot,
                            ticket.stream_slot.is_some(),
                            release_all,
                        )
                })
        });
        if !exact_match && (!is_release || !self.supports_input_epoch) {
            return None;
        }
        let effective_ticket = self.windows.get(&shell).and_then(|state| {
            state
                .ticket
                .filter(|ticket| {
                    ticket.input_epoch == continuity.input_epoch
                        && ticket.connection_generation == continuity.connection_generation
                        && ticket.window_id == continuity.window_id
                })
                .or(Some(Ticket {
                    connection_generation: continuity.connection_generation,
                    window_id: continuity.window_id,
                    generation: state.snapshot.generation,
                    stream_slot: state.snapshot.stream_slot,
                    input_epoch: continuity.input_epoch,
                }))
        })?;
        let slot = effective_ticket.stream_slot?;
        let event = wire_input(event);
        Some(if self.supports_input_epoch {
            ControlMessage::AppWindowInputEpoch {
                window_id: effective_ticket.window_id,
                stream_slot: slot,
                generation: effective_ticket.generation,
                input_epoch: continuity.input_epoch,
                event,
            }
        } else {
            ControlMessage::AppWindowInput {
                window_id: effective_ticket.window_id,
                stream_slot: slot,
                generation: effective_ticket.generation,
                event,
            }
        })
    }

    pub(super) async fn write_activation_command(
        &mut self,
        shell: SessionId,
        ticket: Ticket,
        command: ghostdesk_protocol::RemoteAppWindowCommand,
        write: impl std::future::Future<Output = Result<(), ghostdesk_application::AppError>>,
    ) -> bool {
        let activates = matches!(
            command,
            ghostdesk_protocol::RemoteAppWindowCommand::Focus
                | ghostdesk_protocol::RemoteAppWindowCommand::Restore
        );
        if activates && self.pending_activation_matches(shell, ticket.window_id, ticket.generation)
        {
            return true;
        }
        let restore = policy::restore_bounds_after_command(&command);
        let activation = activates
            .then(|| self.begin_pending_activation(shell, ticket.window_id, ticket.generation));
        if write.await.is_err() {
            if let Some(transition) = activation {
                self.rollback_pending_activation(transition);
            }
            return false;
        }
        if let Some(value) = restore
            && let Some(state) = self.windows.get_mut(&shell)
        {
            state.snapshot.can_restore_original_bounds = value;
            self.publish(shell);
        }
        true
    }

    pub(super) async fn intent(
        &mut self,
        intent: Intent,
        transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
        clipboard: &mut clipboard::StandaloneClipboard,
        video: &mut video::Video,
    ) -> bool {
        match intent {
            Intent::Launch(app) => {
                let existing = self
                    .router
                    .find_app(app.app_id.as_deref().unwrap_or_default());
                let shell = self.add(app);
                if existing.is_none()
                    && (self.request(shell, None, false, transport).await.is_err()
                        || self.request_icons(transport).await.is_err())
                {
                    return false;
                }
            }
            Intent::Input {
                shell,
                ticket,
                continuity,
                event,
                pre_paste,
            } => {
                let Some(message) = self.input_message(shell, ticket, continuity, event) else {
                    return true;
                };
                if send_input_with_paste_sync(
                    transport,
                    pre_paste,
                    clipboard.paste_sync(&self.cancel),
                    &message,
                )
                .await
                .is_err()
                {
                    return false;
                }
                if self.cancel.is_cancelled() {
                    return false;
                }
            }
            Intent::Command(shell, ticket, command) => {
                if let Some(ticket) = ticket
                    && self
                        .windows
                        .get(&shell)
                        .is_some_and(|state| state.command_ticket_matches(ticket))
                {
                    let message = ControlMessage::AppWindowCommand {
                        window_id: ticket.window_id,
                        generation: ticket.generation,
                        command: command.clone(),
                    };
                    let write = send_control(transport, &message);
                    if !self
                        .write_activation_command(shell, ticket, command, write)
                        .await
                    {
                        return false;
                    }
                }
            }
            Intent::RequestIdr(shell, ticket) => {
                if let Some(ticket) = ticket
                    && self
                        .windows
                        .get(&shell)
                        .is_some_and(|state| state.command_ticket_matches(ticket))
                    && send_control(
                        transport,
                        &ControlMessage::AppWindowCommand {
                            window_id: ticket.window_id,
                            generation: ticket.generation,
                            command: ghostdesk_protocol::RemoteAppWindowCommand::RequestIdr,
                        },
                    )
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            Intent::Select(shell, candidate_request, target) => {
                if self.windows.get(&shell).is_some_and(|state| {
                    policy::candidate_request_allowed(state.candidate_request, candidate_request)
                        && policy::candidate_allowed(&state.candidates, target)
                }) && self
                    .request(shell, Some(target), false, transport)
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            Intent::Cancel(shell) | Intent::Detach(shell) => {
                self.retire_pending_for_shell(shell);
                let mut write_failed = false;
                if let Some(state) = self.windows.remove(&shell) {
                    if state.request.is_some() || state.candidate_request.is_some() {
                        self.close_unattached_siblings(shell);
                    }
                    if let Some(id) = state.request.or(state.candidate_request) {
                        self.requests.remove(&id);
                        self.cancelled_requests.insert(id);
                        if let Err(error) = send_control(
                            transport,
                            &ControlMessage::AppCancelLaunch { request_id: id },
                        )
                        .await
                        {
                            tracing::warn!(%error, "Failed to cancel the single app request");
                            write_failed = true;
                        }
                    }
                    if let Some(remote_id) =
                        self.router.shell(shell).and_then(|entry| entry.remote_id)
                    {
                        self.detached_windows.insert(remote_id);
                        video.unbind(remote_id);
                        let generation = state
                            .ticket
                            .map_or(state.snapshot.generation, |ticket| ticket.generation);
                        if let Err(error) = send_control(
                            transport,
                            &ControlMessage::AppWindowCommand {
                                window_id: remote_id,
                                generation,
                                command: ghostdesk_protocol::RemoteAppWindowCommand::Detach,
                            },
                        )
                        .await
                        {
                            tracing::warn!(%error, "Failed to unbind the single app window");
                            write_failed = true;
                        }
                    }
                    self.router.remove(shell);
                    let _ = self
                        .runtime
                        .window_command_sender()
                        .send(WindowCommand::Standalone(Box::new(
                            StandaloneCommand::Close { shell_id: shell },
                        )));
                }
                if policy::close_requires_disconnect(write_failed, self.has_active_shells()) {
                    return false;
                }
            }
            Intent::Clipboard(enabled) => {
                self.profile.clipboard_sync = enabled;
                clipboard.set_enabled(enabled);
                for state in self.windows.values_mut() {
                    state.snapshot.clipboard_enabled = enabled;
                }
                for shell in self.windows.keys().copied().collect::<Vec<_>>() {
                    self.publish(shell);
                }
                if send_control(
                    transport,
                    &ControlMessage::UpdateProfile(self.profile.clone()),
                )
                .await
                .is_err()
                {
                    return false;
                }
            }
            Intent::Relaunch(shell) => {
                let Some(retry_reattach) = self.prepare_retry(shell) else {
                    return true;
                };
                if let Some(remote_id) = self.router.detach(shell) {
                    video.unbind(remote_id);
                }
                if self
                    .request(shell, None, retry_reattach, transport)
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            Intent::Reconnect(shell) => {
                if self.windows.contains_key(&shell) {
                    return false;
                }
            }
            Intent::Quality(shell, quality) => {
                if self.windows.contains_key(&shell) {
                    use ghostdesk_ui::AppWindowQualityPreset as Quality;
                    let preset = match quality {
                        Quality::Auto | Quality::Balanced => {
                            ghostdesk_domain::StreamProfile::balanced()
                        }
                        Quality::Smooth => ghostdesk_domain::StreamProfile::high_refresh_game(),
                        Quality::High => ghostdesk_domain::StreamProfile::office_true_color(),
                    };
                    self.profile.quality_preset = preset.quality_preset;
                    self.profile.target_fps = preset.target_fps;
                    self.profile.min_bitrate_kbps = preset.min_bitrate_kbps;
                    self.profile.max_bitrate_kbps = preset.max_bitrate_kbps;
                    for state in self.windows.values_mut() {
                        state.snapshot.quality_preset = quality;
                    }
                    for shell in self.windows.keys().copied().collect::<Vec<_>>() {
                        self.publish(shell);
                    }
                    if send_control(
                        transport,
                        &ControlMessage::UpdateProfile(self.profile.clone()),
                    )
                    .await
                    .is_err()
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub(super) async fn wait_retry(&mut self) -> bool {
        loop {
            tokio::select! {
                _ = self.cancel.cancelled() => return false,
                intent = self.receiver.recv() => match intent {
                    Some(Intent::Reconnect(shell)) if self.windows.contains_key(&shell) && self.has_active_shells() => return true,
                    Some(Intent::Relaunch(shell)) => if self.prepare_retry(shell).is_some() { return true; },
                    Some(Intent::Launch(app)) => { self.add(app); if self.has_active_shells() { return true; } },
                    Some(Intent::Detach(shell) | Intent::Cancel(shell)) => {
                        self.retire_pending_for_shell(shell);
                        self.router.remove(shell);
                        self.windows.remove(&shell);
                        let _ = self.runtime.window_command_sender().send(WindowCommand::Standalone(Box::new(StandaloneCommand::Close { shell_id: shell })));
                        if self.router.is_empty() { return false; }
                    }
                    None => return false,
                    _ => {}
                }
            }
        }
    }
}
