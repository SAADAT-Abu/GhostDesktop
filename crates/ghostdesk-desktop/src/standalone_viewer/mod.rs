//! @author kongweiguang

mod actor;
mod bridge;
mod clipboard;
mod connection;
mod intent;
mod policy;
mod routing;
mod state;
mod video;

#[cfg(test)]
#[path = "../../tests/suites/standalone_viewer_candidate_epoch.rs"]
mod candidate_tests;
#[cfg(test)]
#[path = "../../tests/suites/standalone_viewer_state.rs"]
mod state_tests;

use self::{
    bridge::{Bridge, InputContinuity, Intent, Ticket, wire_input},
    routing::{Binding, Router},
};
use crate::{
    runtime::{DesktopRuntime, WindowCommand},
    windowing::StandaloneCommand,
};
use ghostdesk_application::{ControlMessage, ports::media::DecodedFrame};
use ghostdesk_domain::{DeviceId, QuickLaunchApp, SessionId};
use ghostdesk_media::AtomicLatestFrameSlot;
use ghostdesk_protocol::{
    AppLaunchStatus, AppWindowPauseReason, RemoteAppWindowDescriptor, RemoteAppWindowState,
};
use ghostdesk_ui::{
    AppWindowCandidate, StandaloneAppWindowSnapshot as Snapshot,
    StandaloneAppWindowStatus as Status,
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

type FrameSlot = Arc<AtomicLatestFrameSlot<DecodedFrame>>;

async fn send_control(
    transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    message: &ControlMessage,
) -> Result<(), ghostdesk_application::AppError> {
    policy::bounded_control_write(
        transport.send_control(message),
        std::time::Duration::from_secs(2),
    )
    .await
}

pub(crate) struct Session {
    sender: UnboundedSender<Intent>,
    accepting: Arc<AtomicBool>,
    cancel: CancellationToken,
    done: tokio::sync::watch::Receiver<bool>,
}

struct ActivationTransition {
    previous: Option<state::PendingActivation>,
    previous_controls: BTreeMap<SessionId, ghostdesk_ui::AppWindowControlState>,
}

struct WindowState {
    app: QuickLaunchApp,
    snapshot: Snapshot,
    frames: Option<FrameSlot>,
    ticket: Option<Ticket>,
    continuity: Option<InputContinuity>,
    paused_slot: Option<u16>,
    request: Option<u64>,
    request_reattach: bool,
    candidate_request: Option<u64>,
    candidates: Vec<u64>,
    bridge: Arc<Bridge>,
}

impl WindowState {
    fn set_continuity(&mut self, continuity: Option<InputContinuity>) {
        if let Some(current) = continuity {
            self.snapshot.input_epoch = current.input_epoch;
            if let Some(ticket) = &mut self.ticket {
                ticket.input_epoch = current.input_epoch;
            }
        } else {
            self.snapshot.input_epoch = 0;
            if let Some(ticket) = &mut self.ticket {
                ticket.input_epoch = 0;
            }
        }
        self.continuity = continuity;
    }

    fn command_ticket_matches(&self, ticket: Ticket) -> bool {
        self.ticket == Some(ticket)
    }

    fn set_candidates(&mut self, request_id: u64, list: Vec<RemoteAppWindowDescriptor>) {
        self.candidate_request = Some(request_id);
        self.candidates = list.iter().map(|item| item.window_id).collect();
        self.snapshot.status = Status::SelectCandidate {
            app_name: self.app.name.clone(),
            candidates: list
                .into_iter()
                .map(|item| AppWindowCandidate {
                    window_id: item.window_id,
                    title: item.title,
                })
                .collect(),
        };
    }

    fn expire_candidates(&mut self) -> bool {
        let expired = self.candidate_request.take().is_some();
        if expired {
            self.candidates.clear();
            self.snapshot.status = Status::LaunchFailed {
                message: "The window selection expired. Please retry".into(),
            };
        }
        expired
    }

    fn prepare_retry(&mut self) -> Option<bool> {
        if !policy::may_retry_app(&self.snapshot.status, self.request.is_some()) {
            return None;
        }
        if matches!(self.snapshot.status, Status::RemoteClosed { .. }) {
            self.request_reattach = false;
        }
        let reattach = self.request_reattach;
        self.snapshot.status = Status::Connecting {
            stage: "Connecting to device".into(),
        };
        Some(reattach)
    }
}

fn take_unattached_siblings(
    router: &mut Router,
    windows: &mut BTreeMap<SessionId, WindowState>,
    root: SessionId,
) -> Vec<SessionId> {
    let siblings = router.unattached_siblings(root);
    for shell in &siblings {
        router.remove(*shell);
        windows.remove(shell);
    }
    siblings
}

fn request_roots(windows: &BTreeMap<SessionId, WindowState>) -> Vec<(SessionId, bool)> {
    let mut selected = std::collections::HashSet::new();
    windows
        .iter()
        .filter_map(|(id, state)| {
            (!policy::preserve_launch_failure(&state.snapshot.status)
                && selected.insert(state.app.app_id.clone()))
            .then_some((*id, state.request_reattach))
        })
        .collect()
}

struct Actor {
    runtime: Arc<DesktopRuntime>,
    device: DeviceId,
    logical_id: SessionId,
    generation: u64,
    sender: UnboundedSender<Intent>,
    accepting: Arc<AtomicBool>,
    receiver: UnboundedReceiver<Intent>,
    router: Router,
    windows: BTreeMap<SessionId, WindowState>,
    requests: HashMap<u64, SessionId>,
    cancelled_requests: std::collections::HashSet<u64>,
    detached_windows: std::collections::HashSet<u64>,
    requested_icons: std::collections::HashSet<String>,
    supports_icons: bool,
    supports_input_epoch: bool,
    next_input_epoch: u64,
    next_request: u64,
    cancel: CancellationToken,
    done: tokio::sync::watch::Sender<bool>,
    profile: ghostdesk_domain::StreamProfile,
    hard_pauses: BTreeMap<SessionId, (u64, AppWindowPauseReason)>,
    pending_activation: Option<state::PendingActivation>,
}

impl Session {
    pub(crate) fn start(
        runtime: Arc<DesktopRuntime>,
        device: DeviceId,
        app: QuickLaunchApp,
    ) -> Arc<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let accepting = Arc::new(AtomicBool::new(true));
        let (done, done_rx) = tokio::sync::watch::channel(false);
        let session = Arc::new(Self {
            sender: sender.clone(),
            accepting: accepting.clone(),
            cancel: cancel.clone(),
            done: done_rx,
        });
        let mut profile = runtime
            .resolve_device_record(device)
            .map(|record| record.default_profile)
            .unwrap_or_else(ghostdesk_domain::StreamProfile::balanced);
        profile.audio_enabled = false;
        let mut actor = Actor {
            runtime: runtime.clone(),
            device,
            logical_id: SessionId::new(),
            generation: 0,
            sender,
            accepting,
            receiver,
            router: Router::default(),
            windows: BTreeMap::new(),
            requests: HashMap::new(),
            cancelled_requests: Default::default(),
            detached_windows: Default::default(),
            requested_icons: Default::default(),
            supports_icons: false,
            supports_input_epoch: false,
            next_input_epoch: 0,
            next_request: 0,
            cancel,
            done,
            profile,
            hard_pauses: BTreeMap::new(),
            pending_activation: None,
        };
        actor.add(app);
        runtime.runtime_handle.spawn(actor.run());
        session
    }

    pub(crate) fn cancel(&self) {
        self.cancel.cancel();
    }

    pub(crate) async fn shutdown(&self, deadline: std::time::Instant) {
        self.cancel.cancel();
        let mut done = self.done.clone();
        if !*done.borrow() {
            let _ = tokio::time::timeout_at(deadline.into(), done.changed()).await;
        }
    }
    pub(crate) fn launch(&self, app: QuickLaunchApp) -> Result<(), String> {
        if !self.accepting.load(Ordering::Acquire) {
            return Err(
                "The app session is closing. Please reopen it from the device list later".into(),
            );
        }
        self.sender
            .send(Intent::Launch(app))
            .map_err(|_| "The app session is closed. Please retry".into())
    }
}

impl Actor {
    fn pending_activation_matches(
        &self,
        shell: SessionId,
        window_id: u64,
        generation: u64,
    ) -> bool {
        self.pending_activation.as_ref().is_some_and(|pending| {
            pending.shell == shell
                && pending.window_id == window_id
                && pending.generation == generation
                && std::time::Instant::now() < pending.deadline
        })
    }

    fn begin_pending_activation(
        &mut self,
        shell: SessionId,
        window_id: u64,
        generation: u64,
    ) -> ActivationTransition {
        let previous = self.pending_activation;
        let mut previous_controls = BTreeMap::new();
        let mut changed = Vec::new();
        if let Some(old) = previous {
            let replaced =
                old.shell != shell || old.window_id != window_id || old.generation != generation;
            if replaced && let Some(state) = self.windows.get_mut(&old.shell) {
                previous_controls.insert(old.shell, state.snapshot.control_state);
                if state.snapshot.control_state == ghostdesk_ui::AppWindowControlState::Activating {
                    state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
                    changed.push(old.shell);
                }
            }
        }
        if let Some(state) = self.windows.get_mut(&shell) {
            previous_controls
                .entry(shell)
                .or_insert(state.snapshot.control_state);
            if state.snapshot.status == Status::Streaming
                && state.snapshot.window_id == window_id
                && state.snapshot.generation == generation
            {
                state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Activating;
                changed.push(shell);
            }
        }
        self.pending_activation = Some(state::PendingActivation {
            shell,
            window_id,
            generation,
            deadline: std::time::Instant::now() + state::ACTIVATION_FALLBACK_TIMEOUT,
        });
        let mut published = Vec::new();
        for shell in changed {
            if !published.contains(&shell) {
                published.push(shell);
                self.publish(shell);
            }
        }
        ActivationTransition {
            previous,
            previous_controls,
        }
    }

    fn rollback_pending_activation(&mut self, transition: ActivationTransition) {
        self.pending_activation = transition.previous;
        let mut changed = Vec::new();
        for (shell, control) in transition.previous_controls {
            if let Some(state) = self.windows.get_mut(&shell) {
                state.snapshot.control_state = control;
                changed.push(shell);
            }
        }
        for shell in changed {
            self.publish(shell);
        }
    }

    fn retire_pending_for_shell(&mut self, shell: SessionId) {
        if self
            .pending_activation
            .is_some_and(|pending| pending.shell == shell)
        {
            self.pending_activation = None;
        }
    }

    fn clear_pending_target(&mut self, shell: SessionId, window_id: u64, generation: u64) {
        if self.pending_activation.is_some_and(|pending| {
            pending.shell == shell
                && pending.window_id == window_id
                && pending.generation == generation
        }) {
            self.pending_activation = None;
        }
    }

    fn retire_pending_generation(&mut self, shell: SessionId, window_id: u64, generation: u64) {
        if self.pending_activation.is_some_and(|pending| {
            pending.shell == shell
                && (pending.window_id != window_id || generation > pending.generation)
        }) {
            self.pending_activation = None;
            if let Some(state) = self.windows.get_mut(&shell)
                && state.snapshot.generation == generation
                && state.snapshot.control_state == ghostdesk_ui::AppWindowControlState::Activating
            {
                state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
            }
        }
    }

    pub(super) fn expire_activation(&mut self, now: std::time::Instant) -> bool {
        let Some((shell, window_id, generation)) = self
            .pending_activation
            .as_ref()
            .filter(|pending| now >= pending.deadline)
            .map(|pending| (pending.shell, pending.window_id, pending.generation))
        else {
            return false;
        };
        self.pending_activation = None;
        let changed = self.windows.get_mut(&shell).is_some_and(|state| {
            state.snapshot.generation == generation
                && window_id == state.snapshot.window_id
                && state::expire_activation_control(&mut state.snapshot, generation)
        });
        if changed {
            self.publish(shell);
        }
        changed
    }

    fn stop_accepting(&mut self) {
        {
            let _sessions = self
                .runtime
                .standalone_sessions
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            self.accepting.store(false, Ordering::Release);
        }
        while let Ok(intent) = self.receiver.try_recv() {
            match intent {
                Intent::Launch(app) => {
                    let shell = self.add(app);
                    if let Some(state) = self.windows.get_mut(&shell) {
                        state.snapshot.status = Status::SessionEnded {
                            message:
                                "The app session is closing. Please reopen it from the device list"
                                    .into(),
                        };
                    }
                    self.publish(shell);
                }
                Intent::Cancel(shell) | Intent::Detach(shell) => {
                    self.retire_pending_for_shell(shell);
                    self.router.remove(shell);
                    self.windows.remove(&shell);
                    let _ = self
                        .runtime
                        .window_command_sender()
                        .send(WindowCommand::Standalone(Box::new(
                            StandaloneCommand::Close { shell_id: shell },
                        )));
                }
                _ => {}
            }
        }
    }

    fn end_revoked(&mut self, message: String) {
        self.stop_accepting();
        self.revoke_bindings();
        for state in self.windows.values_mut() {
            state.snapshot.status = Status::SessionEnded {
                message: format!("{message}. To reconnect, reopen the app from the device list"),
            };
        }
        for shell in self.windows.keys().copied().collect::<Vec<_>>() {
            self.publish(shell);
        }
    }

    fn close_unattached_siblings(&mut self, root: SessionId) {
        for shell in take_unattached_siblings(&mut self.router, &mut self.windows, root) {
            self.retire_pending_for_shell(shell);
            let _ = self
                .runtime
                .window_command_sender()
                .send(WindowCommand::Standalone(Box::new(
                    StandaloneCommand::Close { shell_id: shell },
                )));
        }
    }

    fn has_active_shells(&self) -> bool {
        self.windows
            .values()
            .any(|state| !policy::preserve_launch_failure(&state.snapshot.status))
    }

    fn publish_connection_status(&mut self, status: Status) {
        let failed = matches!(&status, Status::Failed { .. });
        for state in self.windows.values_mut() {
            if failed {
                state.set_continuity(None);
                state.ticket = None;
            }
            if !policy::preserve_launch_failure(&state.snapshot.status) {
                state.snapshot.status = status.clone();
            }
        }
        for shell in self.windows.keys().copied().collect::<Vec<_>>() {
            self.publish(shell);
        }
    }

    fn prepare_retry(&mut self, shell: SessionId) -> Option<bool> {
        self.retire_pending_for_shell(shell);
        let state = self.windows.get_mut(&shell)?;
        let reattach = state.prepare_retry()?;
        self.publish(shell);
        Some(reattach)
    }

    fn add(&mut self, app: QuickLaunchApp) -> SessionId {
        let app_id = app.app_id.clone().unwrap_or_default();
        if let Some(shell) = self.router.find_app(&app_id) {
            let _ = self
                .runtime
                .window_command_sender()
                .send(WindowCommand::Standalone(Box::new(
                    StandaloneCommand::Focus { shell_id: shell },
                )));
            return shell;
        }
        let shell = self.router.create_shell(app_id);
        let quality_preset = self
            .windows
            .values()
            .next()
            .map_or_else(ghostdesk_ui::AppWindowQualityPreset::default, |state| {
                state.snapshot.quality_preset
            });
        let snapshot = Snapshot {
            app_name: app.name.clone(),
            device_name: self.runtime.resolve_device_display_name(self.device),
            status: Status::Connecting {
                stage: "Connecting to device".into(),
            },
            clipboard_enabled: self.profile.clipboard_sync,
            quality_preset,
            ..Default::default()
        };
        self.windows.insert(
            shell,
            WindowState {
                app,
                snapshot,
                frames: None,
                ticket: None,
                continuity: None,
                paused_slot: None,
                request: None,
                request_reattach: false,
                candidate_request: None,
                candidates: Vec::new(),
                bridge: Bridge::new(shell, None, None, None, self.sender.clone()),
            },
        );
        self.publish(shell);
        shell
    }

    fn publish(&mut self, shell: SessionId) {
        let Some(state) = self.windows.get_mut(&shell) else {
            return;
        };
        if state.bridge.ticket != state.ticket
            || state.bridge.continuity != state.continuity
            || state.bridge.candidate_request != state.candidate_request
        {
            state.bridge = Bridge::new(
                shell,
                state.ticket,
                state.continuity,
                state.candidate_request,
                self.sender.clone(),
            );
        }
        let bridge = state.bridge.clone();
        let _ = self
            .runtime
            .window_command_sender()
            .send(WindowCommand::Standalone(Box::new(
                StandaloneCommand::Upsert {
                    shell_id: shell,
                    snapshot: Box::new(state.snapshot.clone()),
                    bridge,
                    frames: state.frames.clone(),
                },
            )));
    }

    fn disconnected(&mut self, attempt: u32) {
        self.revoke_bindings();
        const MAX_ATTEMPTS: u32 = 3;
        let clamped_attempt = attempt.clamp(1, MAX_ATTEMPTS);
        for state in self.windows.values_mut() {
            if !matches!(state.snapshot.status, Status::LaunchFailed { .. }) {
                state.snapshot.status = Status::Reconnecting {
                    attempt: clamped_attempt,
                    max_attempts: MAX_ATTEMPTS,
                };
            }
        }
        for shell in self.windows.keys().copied().collect::<Vec<_>>() {
            self.publish(shell);
        }
    }

    fn revoke_bindings(&mut self) {
        for state in self.windows.values_mut() {
            state.request_reattach = policy::reconnect_reattach(
                state.request_reattach,
                state.request.is_some(),
                state.snapshot.window_id != 0,
            );
            state.expire_candidates();
            state.candidates.clear();
            state.request = None;
            state.set_continuity(None);
            state.ticket = None;
            state.frames = None;
            state.paused_slot = None;
            state.snapshot.window_id = 0;
            state.snapshot.stream_slot = None;
            state.snapshot.generation = 0;
            state.snapshot.can_restore_original_bounds = false;
            state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
        }
        self.requests.clear();
        self.cancelled_requests.clear();
        self.detached_windows.clear();
        self.requested_icons.clear();
        self.supports_icons = false;
        self.supports_input_epoch = false;
        self.hard_pauses.clear();
        self.pending_activation = None;
        for shell in self.windows.keys().copied().collect::<Vec<_>>() {
            self.publish(shell);
        }
    }

    async fn request(
        &mut self,
        shell: SessionId,
        target: Option<u64>,
        reattach: bool,
        transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    ) -> Result<(), ghostdesk_application::AppError> {
        let Some(state) = self.windows.get_mut(&shell) else {
            return Ok(());
        };
        self.next_request = self.next_request.saturating_add(1);
        let id = self.next_request;
        state.request = Some(id);
        if target.is_none() {
            state.request_reattach = reattach;
        }
        state.candidate_request = None;
        state.candidates.clear();
        state.snapshot.status = Status::Launching {
            app_name: state.app.name.clone(),
            can_cancel: true,
        };
        let message = policy::request(id, &state.app, target, reattach);
        self.requests.insert(id, shell);
        self.publish(shell);
        send_control(transport, &message).await
    }

    fn launch_result(
        &mut self,
        request_id: u64,
        status: AppLaunchStatus,
        list: Vec<RemoteAppWindowDescriptor>,
        message: Option<String>,
    ) {
        let Some(shell) = self.requests.remove(&request_id) else {
            return;
        };
        let Some(state) = self.windows.get_mut(&shell) else {
            return;
        };
        if state.request != Some(request_id) {
            return;
        }
        state.request = None;
        state.request_reattach = policy::request_mode_after_result(state.request_reattach, status);
        match status {
            AppLaunchStatus::Attached | AppLaunchStatus::StartedAndAttached if list.len() == 1 => {
                if self.router.attach(shell, list[0].window_id) {
                    self.next_input_epoch = self.next_input_epoch.saturating_add(1);
                    state.set_continuity(Some(InputContinuity {
                        connection_generation: self.generation,
                        window_id: list[0].window_id,
                        input_epoch: self.next_input_epoch,
                    }));
                    state.snapshot.window_id = list[0].window_id;
                    state.snapshot.generation = list[0].generation;
                    state.snapshot.status = Status::Launching {
                        app_name: state.app.name.clone(),
                        can_cancel: false,
                    };
                } else {
                    state.snapshot.status = Status::LaunchFailed {
                        message: "Remote window binding conflict".into(),
                    };
                }
            }
            AppLaunchStatus::MultipleCandidates if !list.is_empty() => {
                state.set_candidates(request_id, list);
            }
            _ => {
                state.snapshot.status = Status::LaunchFailed {
                    message: message.unwrap_or_else(|| {
                        "The remote app could not be opened or was cancelled".into()
                    }),
                }
            }
        }
        if matches!(
            state.snapshot.status,
            Status::LaunchFailed { .. } | Status::SelectCandidate { .. }
        ) {
            self.close_unattached_siblings(shell);
        }
        self.publish(shell);
    }

    fn catalog(&mut self, list: Vec<RemoteAppWindowDescriptor>, video: &mut video::Video) {
        self.catalog_with(list, |window_id| video.unbind(window_id));
    }

    fn catalog_with(
        &mut self,
        mut list: Vec<RemoteAppWindowDescriptor>,
        mut unbind: impl FnMut(u64),
    ) {
        self.detached_windows
            .retain(|id| list.iter().any(|item| item.window_id == *id));
        list.retain(|item| !self.detached_windows.contains(&item.window_id));
        for state in self.windows.values() {
            if let Some(ticket) = state.ticket
                && !list.iter().any(|item| item.window_id == ticket.window_id)
            {
                unbind(ticket.window_id);
            }
        }
        let (created, removed) = self.router.reconcile(&list);
        for shell in removed {
            self.retire_pending_for_shell(shell);
            self.windows.remove(&shell);
            let _ = self
                .runtime
                .window_command_sender()
                .send(WindowCommand::Standalone(Box::new(
                    StandaloneCommand::Close { shell_id: shell },
                )));
        }
        let mut retire_generation = Vec::new();
        let mut clear_pending = Vec::new();
        for shell in created {
            let Some(item) = list
                .iter()
                .find(|item| self.router.shell_for_window(item.window_id) == Some(shell))
            else {
                continue;
            };
            let Some((template, icon_png)) = self
                .windows
                .values()
                .find(|state| state.app.app_id.as_deref() == Some(&item.app_id))
                .map(|state| (state.app.clone(), state.snapshot.icon_png.clone()))
            else {
                self.router.remove(shell);
                continue;
            };
            let snapshot = Snapshot {
                app_name: template.name.clone(),
                device_name: self.runtime.resolve_device_display_name(self.device),
                clipboard_enabled: self.profile.clipboard_sync,
                quality_preset: self
                    .windows
                    .values()
                    .next()
                    .map_or_else(ghostdesk_ui::AppWindowQualityPreset::default, |state| {
                        state.snapshot.quality_preset
                    }),
                icon_png,
                ..Default::default()
            };
            self.windows.insert(
                shell,
                WindowState {
                    app: template,
                    snapshot,
                    frames: None,
                    ticket: None,
                    continuity: None,
                    paused_slot: None,
                    request: None,
                    request_reattach: false,
                    candidate_request: None,
                    candidates: Vec::new(),
                    bridge: Bridge::new(shell, None, None, None, self.sender.clone()),
                },
            );
        }
        for item in list {
            let Some(shell) = self.router.shell_for_window(item.window_id) else {
                continue;
            };
            let Some(state) = self.windows.get_mut(&shell) else {
                continue;
            };
            if item.state == RemoteAppWindowState::Streaming
                && state.snapshot.generation == item.generation
                && policy::paused_slot_is_stale(state.paused_slot, item.stream_slot)
            {
                continue;
            }
            if !state::generation_not_older(state.snapshot.generation, item.generation) {
                continue;
            }
            let next_binding = (item.window_id, item.stream_slot, item.generation);
            let binding_changed = state.snapshot.binding() != next_binding;
            let generation_changed = state.snapshot.generation != item.generation;
            let stays_blocked = !item.focused
                && !generation_changed
                && matches!(
                    state.snapshot.control_state,
                    ghostdesk_ui::AppWindowControlState::Blocked(_)
                );
            let continuous_rebind = item.state == RemoteAppWindowState::Streaming
                && (!binding_changed || self.supports_input_epoch)
                && state.continuity.is_some_and(|continuity| {
                    continuity.connection_generation == self.generation
                        && continuity.window_id == item.window_id
                })
                && matches!(
                    state.snapshot.status,
                    Status::Streaming | Status::Launching { .. }
                );
            if item.state == RemoteAppWindowState::Streaming && !continuous_rebind && !stays_blocked
            {
                self.next_input_epoch = self.next_input_epoch.saturating_add(1);
                state.set_continuity(Some(InputContinuity {
                    connection_generation: self.generation,
                    window_id: item.window_id,
                    input_epoch: self.next_input_epoch,
                }));
            }
            if binding_changed || item.state != RemoteAppWindowState::Streaming {
                unbind(item.window_id);
                self.router.unbind(item.window_id);
                state.frames = None;
            }
            if item.state != RemoteAppWindowState::Streaming {
                state.set_continuity(None);
            }
            let pending = self.pending_activation.as_ref().is_some_and(|pending| {
                pending.shell == shell
                    && pending.window_id == item.window_id
                    && pending.generation == item.generation
            });
            let hard_reason = self.hard_pauses.get(&shell).copied();
            state.snapshot.window_id = item.window_id;
            state.snapshot.generation = item.generation;
            state.snapshot.stream_slot = item.stream_slot;
            state.snapshot.window_title = item.title.clone();
            state.snapshot.remote_width = item.width;
            state.snapshot.remote_height = item.height;
            state.snapshot.dpi_scale_percent = item.dpi_scale_percent;
            if generation_changed {
                state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
            }
            state.ticket = match item.state {
                RemoteAppWindowState::Streaming => Some(Ticket {
                    connection_generation: self.generation,
                    window_id: item.window_id,
                    generation: item.generation,
                    stream_slot: item.stream_slot,
                    input_epoch: state.snapshot.input_epoch,
                }),
                RemoteAppWindowState::PausedMinimized
                | RemoteAppWindowState::PausedBudget
                | RemoteAppWindowState::PausedBlocked => Some(Ticket {
                    connection_generation: self.generation,
                    window_id: item.window_id,
                    generation: item.generation,
                    stream_slot: None,
                    input_epoch: 0,
                }),
                RemoteAppWindowState::Closed => None,
            };
            state.snapshot.status = match item.state {
                RemoteAppWindowState::Streaming if !binding_changed && state.frames.is_some() => {
                    Status::Streaming
                }
                RemoteAppWindowState::Streaming => Status::Launching {
                    app_name: state.app.name.clone(),
                    can_cancel: false,
                },
                RemoteAppWindowState::PausedMinimized => Status::Paused {
                    reason: ghostdesk_ui::AppWindowPauseReason::Minimized,
                    can_restore: true,
                },
                RemoteAppWindowState::PausedBudget => Status::Paused {
                    reason: ghostdesk_ui::AppWindowPauseReason::BudgetSuspended,
                    can_restore: true,
                },
                RemoteAppWindowState::PausedBlocked => Status::Paused {
                    reason: state::hard_pause_reason(hard_reason, item.generation),
                    can_restore: true,
                },
                RemoteAppWindowState::Closed => Status::RemoteClosed {
                    app_name: state.app.name.clone(),
                },
            };
            state::reconcile_catalog_control(&mut state.snapshot, &item, pending);
            if item.state != RemoteAppWindowState::Streaming {
                state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
            }
            if self.pending_activation.is_some_and(|pending| {
                pending.shell == shell
                    && (pending.window_id != item.window_id || item.generation > pending.generation)
            }) {
                retire_generation.push((shell, item.window_id, item.generation));
            }
            if pending && item.focused {
                clear_pending.push((shell, item.window_id, item.generation));
            }
            self.publish(shell);
        }
        for (shell, window_id, generation) in retire_generation {
            self.retire_pending_generation(shell, window_id, generation);
        }
        for (shell, window_id, generation) in clear_pending {
            self.clear_pending_target(shell, window_id, generation);
        }
    }

    async fn bound(
        &mut self,
        binding: Binding,
        dimensions: (u32, u32, u16),
        video: &mut video::Video,
    ) {
        self.bound_with(
            binding,
            dimensions,
            |window_id, slot, generation, width, height| {
                video.bind(window_id, slot, generation, width, height)
            },
        )
        .await;
    }

    async fn bound_with<F, Fut>(&mut self, binding: Binding, dimensions: (u32, u32, u16), bind: F)
    where
        F: FnOnce(u64, u16, u64, u32, u32) -> Fut,
        Fut: std::future::Future<Output = Result<FrameSlot, ghostdesk_application::AppError>>,
    {
        let Binding {
            window_id: id,
            stream_slot: slot,
            generation,
            ..
        } = binding;
        let (width, height, dpi) = dimensions;
        if self
            .router
            .shell_for_window(id)
            .and_then(|shell| self.windows.get(&shell))
            .is_some_and(|state| {
                policy::paused_slot_is_stale(state.paused_slot, Some(slot))
                    || state.snapshot.binding() != (id, Some(slot), generation)
                    || !state.continuity.is_some_and(|continuity| {
                        continuity.connection_generation == self.generation
                            && continuity.window_id == id
                            && continuity.input_epoch == state.snapshot.input_epoch
                    })
            })
        {
            return;
        }
        let Some(shell) = self.router.bind(binding) else {
            return;
        };
        if self.router.frame_binding(self.generation, slot) != Some((shell, binding)) {
            return;
        }
        match bind(id, slot, generation, width, height).await {
            Ok(frames) => {
                if let Some(state) = self.windows.get_mut(&shell) {
                    state.frames = Some(frames);
                    state.paused_slot = None;
                    state.ticket = Some(Ticket {
                        connection_generation: self.generation,
                        window_id: id,
                        generation,
                        stream_slot: Some(slot),
                        input_epoch: state.snapshot.input_epoch,
                    });
                    state.snapshot.remote_width = width;
                    state.snapshot.remote_height = height;
                    state.snapshot.dpi_scale_percent = dpi;
                    state.snapshot.status = Status::Streaming;
                    self.hard_pauses.remove(&shell);
                }
            }
            Err(error) => {
                self.router.unbind(id);
                if let Some(state) = self.windows.get_mut(&shell) {
                    state.frames = None;
                    state.set_continuity(None);
                    state.ticket = None;
                    state.snapshot.status = Status::Failed {
                        message: error.to_string(),
                    };
                }
            }
        }
        self.publish(shell);
    }
    async fn request_icons(
        &mut self,
        transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
    ) -> Result<(), ghostdesk_application::AppError> {
        if !self.supports_icons {
            return Ok(());
        }
        let mut paths = Vec::new();
        for state in self.windows.values() {
            let path = state.app.executable_path.clone();
            if !path.is_empty() && self.requested_icons.insert(path.clone()) {
                paths.push(path);
            }
        }
        for batch in paths.chunks(ghostdesk_protocol::MAX_APP_ICONS) {
            send_control(
                transport,
                &ControlMessage::GetAppIcons {
                    paths: batch.to_vec(),
                },
            )
            .await?;
        }
        Ok(())
    }
}
