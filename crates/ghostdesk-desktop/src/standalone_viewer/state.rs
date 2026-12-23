//! @author kongweiguang

use ghostdesk_domain::SessionId;
use ghostdesk_protocol::{AppWindowPauseReason as Pause, RemoteAppWindowDescriptor};
use ghostdesk_ui::{
    AppWindowControlState as Control, AppWindowInputBlock as Block,
    StandaloneAppWindowSnapshot as Snapshot, StandaloneAppWindowStatus as Status,
};

pub(crate) const ACTIVATION_FALLBACK_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(800);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingActivation {
    pub shell: SessionId,
    pub window_id: u64,
    pub generation: u64,
    pub deadline: std::time::Instant,
}

pub(crate) const fn is_soft_pause(reason: Pause) -> bool {
    matches!(reason, Pause::Occluded | Pause::FocusLost)
}

pub(crate) const fn ui_pause_reason(reason: Pause) -> ghostdesk_ui::AppWindowPauseReason {
    match reason {
        Pause::Minimized => ghostdesk_ui::AppWindowPauseReason::Minimized,
        Pause::Occluded => ghostdesk_ui::AppWindowPauseReason::Occluded,
        Pause::FocusLost => ghostdesk_ui::AppWindowPauseReason::FocusLost,
        Pause::UacOrSecureDesktop => ghostdesk_ui::AppWindowPauseReason::UacOrSecureDesktop,
        Pause::Locked => ghostdesk_ui::AppWindowPauseReason::Locked,
        Pause::BudgetSuspended => ghostdesk_ui::AppWindowPauseReason::BudgetSuspended,
        Pause::CaptureError => ghostdesk_ui::AppWindowPauseReason::CaptureError,
    }
}

pub(crate) const fn soft_block(reason: Pause, activation_failed: bool) -> Block {
    match reason {
        Pause::Occluded if activation_failed => Block::ObstructionPersistent,
        Pause::Occluded => Block::Occluded,
        _ => Block::FocusLost,
    }
}

pub(crate) fn apply_soft_pause(
    snapshot: &mut Snapshot,
    generation: u64,
    reason: Pause,
    activation_failed: bool,
) -> bool {
    if snapshot.generation != generation || !is_soft_pause(reason) {
        return false;
    }
    snapshot.control_state = Control::Blocked(soft_block(reason, activation_failed));
    true
}

pub(crate) fn reconcile_catalog_control(
    snapshot: &mut Snapshot,
    item: &RemoteAppWindowDescriptor,
    activation_pending: bool,
) {
    if item.focused {
        snapshot.control_state = Control::Ready;
        return;
    }
    match snapshot.control_state {
        Control::Blocked(_) => {}
        Control::Activating if activation_pending => {}
        _ => snapshot.control_state = Control::Background,
    }
}

pub(crate) const fn generation_not_older(current: u64, incoming: u64) -> bool {
    incoming >= current
}

pub(crate) fn hard_pause_reason(
    remembered: Option<(u64, Pause)>,
    generation: u64,
) -> ghostdesk_ui::AppWindowPauseReason {
    match remembered {
        Some((remembered_generation, reason)) if remembered_generation == generation => {
            ui_pause_reason(reason)
        }
        _ => ghostdesk_ui::AppWindowPauseReason::CaptureError,
    }
}

pub(crate) fn input_allowed(snapshot: &Snapshot, slot_present: bool, release_all: bool) -> bool {
    release_all
        || (snapshot.status == Status::Streaming
            && slot_present
            && snapshot.control_state == Control::Ready)
}

pub(crate) fn expire_activation_control(snapshot: &mut Snapshot, generation: u64) -> bool {
    if snapshot.generation == generation && snapshot.control_state == Control::Activating {
        snapshot.control_state = Control::Blocked(Block::FocusLost);
        return true;
    }
    false
}
