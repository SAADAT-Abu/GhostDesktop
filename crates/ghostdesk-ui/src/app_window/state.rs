//! @author kongweiguang

use std::{cell::Cell, rc::Rc, sync::Arc};

use super::{AppWindowInputEvent, StandaloneAppWindowBridge};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppWindowCandidate {
    pub window_id: u64,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppWindowInputBlock {
    #[default]
    FocusLost,
    Occluded,
    ObstructionPersistent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppWindowControlState {
    #[default]
    Background,
    Activating,
    Ready,
    Blocked(AppWindowInputBlock),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StandaloneCapturePolicy {
    Active,
    ReleaseOnly,
    #[default]
    Inactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasPressOutcome {
    Sent,
    Activate,
    Consumed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppWindowQualityPreset {
    #[default]
    Auto,
    Smooth,
    Balanced,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandaloneAppLocalAction {
    ToggleMenu,
    DetachWindow,
    ToggleFullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppWindowPauseReason {
    Minimized,
    Occluded,
    FocusLost,
    UacOrSecureDesktop,
    Locked,
    BudgetSuspended,
    CaptureError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StandaloneAppWindowStatus {
    Connecting {
        stage: String,
    },
    Launching {
        app_name: String,
        can_cancel: bool,
    },
    SelectCandidate {
        app_name: String,
        candidates: Vec<AppWindowCandidate>,
    },
    Streaming,
    Paused {
        reason: AppWindowPauseReason,
        can_restore: bool,
    },
    Reconnecting {
        attempt: u32,
        max_attempts: u32,
    },
    RemoteClosed {
        app_name: String,
    },
    Conflict {
        message: String,
    },
    UpgradeRequired {
        message: String,
    },
    SessionEnded {
        message: String,
    },
    LaunchFailed {
        message: String,
    },
    Failed {
        message: String,
    },
}

impl Default for StandaloneAppWindowStatus {
    fn default() -> Self {
        Self::Connecting {
            stage: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StandaloneAppWindowSnapshot {
    pub status: StandaloneAppWindowStatus,
    pub window_id: u64,
    pub stream_slot: Option<u16>,
    pub generation: u64,
    pub input_epoch: u64,
    pub app_name: String,
    pub window_title: String,
    pub device_name: String,
    pub icon_png: Option<Arc<[u8]>>,
    pub quality_preset: AppWindowQualityPreset,
    pub clipboard_enabled: bool,
    pub rtt_ms: Option<u32>,
    pub fps: Option<u32>,
    pub path_label: String,
    pub remote_width: u32,
    pub remote_height: u32,
    pub dpi_scale_percent: u16,
    pub can_restore_original_bounds: bool,
    pub control_state: AppWindowControlState,
}

impl StandaloneAppWindowSnapshot {
    pub fn binding(&self) -> (u64, Option<u16>, u64) {
        (self.window_id, self.stream_slot, self.generation)
    }

    pub fn is_same_window_rebind(&self, next: &Self) -> bool {
        let rebindable = |status: &StandaloneAppWindowStatus| {
            matches!(
                status,
                StandaloneAppWindowStatus::Streaming | StandaloneAppWindowStatus::Launching { .. }
            )
        };
        self.input_epoch != 0
            && self.input_epoch == next.input_epoch
            && self.window_id != 0
            && self.window_id == next.window_id
            && self.binding() != next.binding()
            && rebindable(&self.status)
            && rebindable(&next.status)
    }
}

#[derive(Clone, Default)]
pub struct Presentation(Rc<Cell<bool>>);

impl Presentation {
    pub fn mark_painted(&self) {
        self.0.set(true);
    }

    pub fn is_painted(&self) -> bool {
        self.0.get()
    }

    pub fn same_generation(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotTransition {
    pub presentation_reset: bool,
    pub input_reset: bool,
    pub auto_activation: bool,
}

pub struct WindowInteraction {
    pub(super) bridge: Arc<dyn StandaloneAppWindowBridge>,
    pub(super) snapshot: StandaloneAppWindowSnapshot,
    pub(super) menu_open: bool,
    focused: bool,
    presentation: Presentation,
    closed: bool,
    capture_observer: Option<Rc<dyn Fn(StandaloneCapturePolicy)>>,
    capture_epoch: Cell<Option<u64>>,
    auto_activate_on_stream: bool,
    optimistic_activating: bool,
}

impl WindowInteraction {
    pub fn select_candidate_from(
        &self,
        bridge: &Arc<dyn StandaloneAppWindowBridge>,
        window_id: u64,
    ) -> bool {
        if self.closed || !Arc::ptr_eq(&self.bridge, bridge) {
            return false;
        }
        if let StandaloneAppWindowStatus::SelectCandidate { candidates, .. } = &self.snapshot.status
            && candidates
                .iter()
                .any(|candidate| candidate.window_id == window_id)
        {
            bridge.select_candidate(window_id);
            return true;
        }
        false
    }

    fn plan_snapshot(
        &self,
        next: &StandaloneAppWindowSnapshot,
        force_input_reset: bool,
        force_presentation_reset: bool,
    ) -> SnapshotTransition {
        let binding_changed = self.snapshot.binding() != next.binding();
        let status_changed = self.snapshot.status != next.status;
        let rebindable = |status: &StandaloneAppWindowStatus| {
            matches!(
                status,
                StandaloneAppWindowStatus::Streaming | StandaloneAppWindowStatus::Launching { .. }
            )
        };
        let preserve_input = self.snapshot.input_epoch != 0
            && self.snapshot.input_epoch == next.input_epoch
            && self.snapshot.window_id == next.window_id
            && rebindable(&self.snapshot.status)
            && rebindable(&next.status);
        let continuity_changed = binding_changed
            || status_changed
            || self.snapshot.input_epoch != next.input_epoch
            || self.snapshot.window_id != next.window_id;
        let leaving_ready = self.snapshot.control_state == AppWindowControlState::Ready
            && next.control_state != AppWindowControlState::Ready;
        SnapshotTransition {
            presentation_reset: force_presentation_reset || binding_changed || status_changed,
            input_reset: force_input_reset
                || leaving_ready
                || (continuity_changed && !preserve_input),
            auto_activation: false,
        }
    }

    pub fn apply_binding(
        &mut self,
        next: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        force_input_reset: bool,
        force_presentation_reset: bool,
    ) -> SnapshotTransition {
        self.apply_binding_impl(
            next,
            bridge,
            force_input_reset,
            force_presentation_reset,
            false,
        )
    }

    pub(super) fn apply_binding_deferred(
        &mut self,
        next: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        force_input_reset: bool,
        force_presentation_reset: bool,
    ) -> SnapshotTransition {
        self.apply_binding_impl(
            next,
            bridge,
            force_input_reset,
            force_presentation_reset,
            true,
        )
    }

    fn apply_binding_impl(
        &mut self,
        mut next: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        force_input_reset: bool,
        force_presentation_reset: bool,
        defer_auto_activation: bool,
    ) -> SnapshotTransition {
        let mut transition = self.plan_snapshot(&next, force_input_reset, force_presentation_reset);
        if self.optimistic_activating && !transition.presentation_reset && !transition.input_reset {
            if self.focused
                && next.status == StandaloneAppWindowStatus::Streaming
                && next.control_state == AppWindowControlState::Background
            {
                next.control_state = AppWindowControlState::Activating;
            } else {
                self.optimistic_activating = false;
            }
        }
        let was_streaming = self.streaming();
        let was_accepting = self.accepts_input();
        if !self.closed && was_streaming && transition.input_reset {
            self.bridge
                .send_input(AppWindowInputEvent::ReleaseAllModifiers);
        }
        if transition.input_reset {
            self.capture_epoch.set(None);
        } else if was_accepting && self.snapshot.input_epoch != 0 {
            self.capture_epoch.set(Some(self.snapshot.input_epoch));
        }
        if transition.input_reset || transition.presentation_reset {
            self.optimistic_activating = false;
        }
        if transition.presentation_reset {
            self.presentation = Presentation::default();
            self.menu_open = false;
        }
        self.bridge = bridge;
        self.snapshot = next;
        if transition.input_reset
            && self.accepts_input()
            && let Some(observer) = &self.capture_observer
        {
            observer(StandaloneCapturePolicy::Inactive);
        }
        self.notify_capture_observer();
        transition.auto_activation =
            defer_auto_activation && self.auto_activate_on_stream && self.streaming();
        if !defer_auto_activation {
            let _ = self.consume_auto_activation();
        }
        transition
    }

    pub fn apply_snapshot(&mut self, next: StandaloneAppWindowSnapshot) -> bool {
        self.apply_snapshot_transition(next).presentation_reset
    }

    pub fn apply_snapshot_transition(
        &mut self,
        next: StandaloneAppWindowSnapshot,
    ) -> SnapshotTransition {
        let bridge = self.bridge.clone();
        self.apply_binding(next, bridge, false, false)
    }

    pub fn replace_bridge(&mut self, bridge: Arc<dyn StandaloneAppWindowBridge>) -> bool {
        if Arc::ptr_eq(&self.bridge, &bridge) {
            return false;
        }
        let snapshot = self.snapshot.clone();
        self.apply_binding(snapshot, bridge, true, true);
        true
    }

    pub fn replace_bridge_with_flag(
        &mut self,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        preserve_input: bool,
    ) -> bool {
        if Arc::ptr_eq(&self.bridge, &bridge) {
            return false;
        }
        let snapshot = self.snapshot.clone();
        self.apply_binding(snapshot, bridge, !preserve_input, true);
        true
    }

    pub fn new(
        snapshot: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
    ) -> Self {
        Self {
            snapshot,
            bridge,
            menu_open: false,
            focused: false,
            presentation: Presentation::default(),
            closed: false,
            capture_observer: None,
            capture_epoch: Cell::new(None),
            auto_activate_on_stream: true,
            optimistic_activating: false,
        }
    }

    pub fn capture_policy(&self) -> StandaloneCapturePolicy {
        if self.accepts_input() {
            if self.snapshot.input_epoch != 0 {
                self.capture_epoch.set(Some(self.snapshot.input_epoch));
            }
            return StandaloneCapturePolicy::Active;
        }
        let same_epoch_rebind = !self.closed
            && self.focused
            && !self.menu_open
            && self.snapshot.input_epoch != 0
            && self.capture_epoch.get() == Some(self.snapshot.input_epoch)
            && self.snapshot.control_state == AppWindowControlState::Ready
            && matches!(
                self.snapshot.status,
                StandaloneAppWindowStatus::Streaming | StandaloneAppWindowStatus::Launching { .. }
            );
        if same_epoch_rebind {
            StandaloneCapturePolicy::ReleaseOnly
        } else {
            StandaloneCapturePolicy::Inactive
        }
    }

    pub fn set_capture_policy_observer(&mut self, observer: Rc<dyn Fn(StandaloneCapturePolicy)>) {
        let policy = self.capture_policy();
        observer(policy);
        self.capture_observer = Some(observer);
    }

    pub fn set_capture_observer(&mut self, observer: Rc<dyn Fn(bool)>) {
        self.set_capture_policy_observer(Rc::new(move |policy| {
            observer(policy == StandaloneCapturePolicy::Active);
        }));
    }

    pub fn sync_capture_observer(&self) {
        self.notify_capture_observer();
    }

    fn notify_capture_observer(&self) {
        let policy = self.capture_policy();
        if let Some(observer) = &self.capture_observer {
            observer(policy);
        }
    }

    pub fn arm_auto_activation(&mut self) {
        self.auto_activate_on_stream = true;
    }

    pub fn consume_auto_activation(&mut self) -> bool {
        if !self.auto_activate_on_stream || !self.streaming() {
            return false;
        }
        self.auto_activate_on_stream = false;
        self.focused
            && self.snapshot.control_state == AppWindowControlState::Background
            && self.begin_activation()
    }

    pub fn soft_recovery_block(
        &self,
        waiting_for_frame: bool,
        activation_hint_visible: bool,
    ) -> Option<Option<AppWindowInputBlock>> {
        if !self.streaming() || waiting_for_frame || !self.focused {
            return None;
        }
        match self.snapshot.control_state {
            AppWindowControlState::Activating if activation_hint_visible => Some(None),
            AppWindowControlState::Background => Some(Some(AppWindowInputBlock::FocusLost)),
            AppWindowControlState::Blocked(block) => Some(Some(block)),
            _ => None,
        }
    }

    pub fn can_request_activation(&self) -> bool {
        self.streaming()
            && matches!(
                self.snapshot.control_state,
                AppWindowControlState::Background | AppWindowControlState::Blocked(_)
            )
    }

    pub fn begin_activation(&mut self) -> bool {
        if !self.can_request_activation() {
            return false;
        }
        self.snapshot.control_state = AppWindowControlState::Activating;
        self.optimistic_activating = true;
        self.capture_epoch.set(None);
        self.bridge.request_focus();
        self.notify_capture_observer();
        true
    }

    pub fn activating(&self) -> bool {
        self.snapshot.control_state == AppWindowControlState::Activating
    }

    pub fn control_state(&self) -> AppWindowControlState {
        self.snapshot.control_state
    }

    pub fn canvas_press(
        &mut self,
        pos: Option<ghostdesk_application::NormalizedCoord>,
        button: ghostdesk_application::MouseButton,
        painted: bool,
        local_active: bool,
    ) -> CanvasPressOutcome {
        let Some(pos) = pos else {
            return CanvasPressOutcome::Consumed;
        };
        if self.accepts_input() {
            if self.press_button(pos, button) {
                return CanvasPressOutcome::Sent;
            }
            return CanvasPressOutcome::Consumed;
        }
        if self.streaming() && painted && local_active && self.focused && self.begin_activation() {
            return CanvasPressOutcome::Activate;
        }
        CanvasPressOutcome::Consumed
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn presentation(&self) -> Option<Presentation> {
        self.streaming().then(|| self.presentation.clone())
    }

    pub fn streaming(&self) -> bool {
        !self.closed && self.snapshot.status == StandaloneAppWindowStatus::Streaming
    }

    pub fn accepts_input(&self) -> bool {
        self.streaming()
            && self.focused
            && !self.menu_open
            && self.presentation.0.get()
            && self.snapshot.control_state == AppWindowControlState::Ready
    }

    pub fn press_button(
        &self,
        pos: ghostdesk_application::NormalizedCoord,
        button: ghostdesk_application::MouseButton,
    ) -> bool {
        if !self.accepts_input() {
            return false;
        }
        self.bridge.send_input(AppWindowInputEvent::Button {
            pos,
            button,
            state: ghostdesk_application::KeyState::Pressed,
        });
        true
    }

    pub fn send_input(&self, event: AppWindowInputEvent) {
        if self.accepts_input() {
            self.bridge.send_input(event);
        }
    }

    pub fn send_paired_release(&self, event: AppWindowInputEvent) {
        let paired = matches!(
            event,
            AppWindowInputEvent::Key {
                state: ghostdesk_application::KeyState::Released,
                ..
            } | AppWindowInputEvent::Button {
                state: ghostdesk_application::KeyState::Released,
                ..
            }
        );
        if paired && !self.closed && self.snapshot.input_epoch != 0 {
            self.bridge.send_input(event);
        }
    }

    pub fn set_focused(&mut self, focused: bool) {
        if self.focused && !focused {
            self.release();
            self.menu_open = false;
        }
        if !focused {
            self.optimistic_activating = false;
            self.capture_epoch.set(None);
        }
        self.focused = focused;
        self.notify_capture_observer();
    }

    pub fn set_menu_open(&mut self, open: bool) {
        if open && !self.menu_open {
            self.release();
        }
        if open {
            self.capture_epoch.set(None);
        }
        self.menu_open = open;
        self.notify_capture_observer();
    }

    pub(super) fn release(&self) {
        if !self.closed {
            self.bridge
                .send_input(AppWindowInputEvent::ReleaseAllModifiers);
        }
    }

    pub fn close(&mut self) {
        if !self.closed {
            self.release();
            self.closed = true;
            self.optimistic_activating = false;
            self.capture_epoch.set(None);
            self.bridge.detach_and_close();
            self.notify_capture_observer();
        }
    }
}

impl super::StandaloneAppWindowView {
    pub fn set_capture_policy_observer(
        &mut self,
        observer: impl Fn(StandaloneCapturePolicy) + 'static,
    ) {
        self.interaction
            .set_capture_policy_observer(Rc::new(observer));
    }
}
