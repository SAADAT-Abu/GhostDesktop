//! @author kongweiguang

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ghostdesk_application::{ControlMessage, SystemControlKind};
use ghostdesk_domain::PrivacyScreenMode;
use ghostdesk_protocol::FEAT_SYSTEM_CONTROL_TRACKED_ACK;
use tokio::{sync::Notify, task::JoinHandle};

use super::ControlRxContext as ControlContext;

#[cfg(test)]
#[path = "../tests/units/proactive_security_mailbox.rs"]
mod mailbox_tests;

const PUSH_RETRY_BACKOFF: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ProactiveSecuritySnapshot {
    pub(super) effective_privacy_mode: PrivacyScreenMode,
    pub(super) input_locked: bool,
    pub(super) privacy_recovery_pending: bool,
    pub(super) input_lock_recovery_pending: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PendingPush {
    snapshot: ProactiveSecuritySnapshot,
    privacy_sent: bool,
    input_sent: bool,
    privacy_generation: u64,
    input_lock_generation: u64,
}

#[derive(Clone, Default)]
pub(crate) struct ProactiveSecurityMailbox {
    pending: Arc<Mutex<Option<PendingPush>>>,
    privacy_dirty_generation: Arc<std::sync::atomic::AtomicU64>,
    privacy_served_generation: Arc<std::sync::atomic::AtomicU64>,
    input_lock_dirty_generation: Arc<std::sync::atomic::AtomicU64>,
    input_lock_served_generation: Arc<std::sync::atomic::AtomicU64>,
    notify: Arc<Notify>,
}

impl ProactiveSecurityMailbox {
    pub(super) fn request_sample(&self) {
        self.privacy_dirty_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.input_lock_dirty_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.notify.notify_one();
    }

    pub(super) fn sample_generation_for(&self, action: SystemControlKind) -> u64 {
        match action {
            SystemControlKind::PrivacyScreen => self
                .privacy_dirty_generation
                .load(std::sync::atomic::Ordering::Acquire),
            SystemControlKind::LockRemoteInput => self
                .input_lock_dirty_generation
                .load(std::sync::atomic::Ordering::Acquire),
            _ => 0,
        }
    }

    fn take_or_sample<F>(&self, snapshot: F) -> Option<(PendingPush, (u64, u64))>
    where
        F: FnOnce() -> ProactiveSecuritySnapshot,
    {
        let privacy_dirty = self
            .privacy_dirty_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let input_lock_dirty = self
            .input_lock_dirty_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if let Some(mut pending) = self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            if privacy_dirty > pending.privacy_generation {
                pending.privacy_generation = privacy_dirty;
                pending.privacy_sent = false;
            }
            if input_lock_dirty > pending.input_lock_generation {
                pending.input_lock_generation = input_lock_dirty;
                pending.input_sent = false;
            }
            if pending.privacy_sent && pending.input_sent {
                return None;
            }
            return Some((
                pending,
                (pending.privacy_generation, pending.input_lock_generation),
            ));
        }
        let privacy_served = self
            .privacy_served_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let input_lock_served = self
            .input_lock_served_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let need_privacy = privacy_dirty > privacy_served;
        let need_input_lock = input_lock_dirty > input_lock_served;
        if !need_privacy && !need_input_lock {
            return None;
        }
        Some((
            PendingPush {
                snapshot: snapshot(),
                privacy_sent: !need_privacy,
                input_sent: !need_input_lock,
                privacy_generation: privacy_dirty,
                input_lock_generation: input_lock_dirty,
            },
            (privacy_dirty, input_lock_dirty),
        ))
    }

    fn confirm_sample_served(&self, generation: (u64, u64)) {
        self.privacy_served_generation
            .fetch_max(generation.0, std::sync::atomic::Ordering::AcqRel);
        self.input_lock_served_generation
            .fetch_max(generation.1, std::sync::atomic::Ordering::AcqRel);
    }

    fn retain_if_empty(&self, pending: PendingPush) {
        let mut guard = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            *guard = Some(pending);
        }
    }

    pub(super) fn acknowledge_tracked_ack(
        &self,
        action: SystemControlKind,
        snapshot: ProactiveSecuritySnapshot,
        observed_generation: u64,
    ) {
        match action {
            SystemControlKind::PrivacyScreen => {
                self.privacy_served_generation
                    .fetch_max(observed_generation, std::sync::atomic::Ordering::AcqRel);
            }
            SystemControlKind::LockRemoteInput => {
                self.input_lock_served_generation
                    .fetch_max(observed_generation, std::sync::atomic::Ordering::AcqRel);
            }
            _ => {}
        }
        let mut guard = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pending) = guard.as_mut() {
            if pending.snapshot != snapshot {
                pending.snapshot = snapshot;
                pending.privacy_sent = false;
                pending.input_sent = false;
            }
            match action {
                SystemControlKind::PrivacyScreen => {
                    pending.privacy_sent = true;
                    pending.privacy_generation =
                        pending.privacy_generation.max(observed_generation);
                }
                SystemControlKind::LockRemoteInput => {
                    pending.input_sent = true;
                    pending.input_lock_generation =
                        pending.input_lock_generation.max(observed_generation);
                }
                _ => {}
            }
        }
    }
}

pub(super) struct ProactivePushTaskGuard(JoinHandle<()>);

impl Drop for ProactivePushTaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn spawn_proactive_security_push_worker(
    ctx: Arc<ControlContext>,
    mailbox: ProactiveSecurityMailbox,
) -> ProactivePushTaskGuard {
    ProactivePushTaskGuard(tokio::spawn(async move {
        loop {
            if ctx.cancel_ctrl.is_cancelled() {
                break;
            }
            let notified = mailbox.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let tx_guard = ctx.security_ack_tx_lock.lock().await;
            let Some((mut pending, sample_generation)) =
                mailbox.take_or_sample(|| snapshot_from_port(ctx.system_control.as_ref()))
            else {
                drop(tx_guard);
                tokio::select! {
                    biased;
                    _ = ctx.cancel_ctrl.cancelled() => break,
                    _ = notified => continue,
                }
            };
            match try_send_pending(&ctx, &mut pending) {
                PushAttempt::Sent => {
                    mailbox.confirm_sample_served(sample_generation);
                    drop(tx_guard);
                    if ctx.cancel_ctrl.is_cancelled()
                        || !ctx.orchestrator.is_session_active(ctx.session_id)
                    {
                        break;
                    }
                }
                PushAttempt::SessionGone => {
                    drop(tx_guard);
                    break;
                }
                PushAttempt::Unsupported => {
                    mailbox.confirm_sample_served(sample_generation);
                    drop(tx_guard);
                    tokio::select! {
                        biased;
                        _ = ctx.cancel_ctrl.cancelled() => break,
                        _ = notified => {}
                    }
                }
                PushAttempt::CapsPending | PushAttempt::Congested => {
                    mailbox.retain_if_empty(pending);
                    drop(tx_guard);
                    let notified = mailbox.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    tokio::select! {
                        biased;
                        _ = ctx.cancel_ctrl.cancelled() => break,
                        _ = notified => {}
                        _ = tokio::time::sleep(PUSH_RETRY_BACKOFF) => {}
                    }
                }
            }
        }
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PushAttempt {
    Sent,
    CapsPending,
    Unsupported,
    Congested,
    SessionGone,
}

fn try_send_pending(ctx: &ControlContext, pending: &mut PendingPush) -> PushAttempt {
    if ctx.cancel_ctrl.is_cancelled() {
        return PushAttempt::SessionGone;
    }
    if !ctx.orchestrator.is_session_active(ctx.session_id) {
        return PushAttempt::SessionGone;
    }
    let Some(caps) = ctx.orchestrator.peer_capabilities_ext(ctx.session_id) else {
        return PushAttempt::CapsPending;
    };
    if !caps.supports(FEAT_SYSTEM_CONTROL_TRACKED_ACK) {
        return PushAttempt::Unsupported;
    }
    let live_snapshot = snapshot_from_port(ctx.system_control.as_ref());
    if live_snapshot != pending.snapshot {
        pending.snapshot = live_snapshot;
        pending.privacy_sent = false;
        pending.input_sent = false;
    }
    let snapshot = pending.snapshot;
    if !pending.privacy_sent {
        let sent = ctx.webrtc_slot.try_enqueue_or_p2p(
            &ctx.peer_ctrl,
            ControlMessage::SystemControlAckTracked {
                action: SystemControlKind::PrivacyScreen,
                request_seq: 0,
                accepted: true,
                effective_privacy_mode: snapshot.effective_privacy_mode,
                input_locked: snapshot.input_locked,
                recovery_pending: snapshot.privacy_recovery_pending,
                detail: Some("Host privacy state pushed proactively".to_owned()),
            },
        );
        if !sent {
            return PushAttempt::Congested;
        }
        pending.privacy_sent = true;
    }
    if !pending.input_sent {
        let sent = ctx.webrtc_slot.try_enqueue_or_p2p(
            &ctx.peer_ctrl,
            ControlMessage::SystemControlAckTracked {
                action: SystemControlKind::LockRemoteInput,
                request_seq: 0,
                accepted: true,
                effective_privacy_mode: snapshot.effective_privacy_mode,
                input_locked: snapshot.input_locked,
                recovery_pending: snapshot.input_lock_recovery_pending,
                detail: Some("Host keyboard & mouse lock state pushed proactively".to_owned()),
            },
        );
        if !sent {
            return PushAttempt::Congested;
        }
        pending.input_sent = true;
    }
    PushAttempt::Sent
}

pub(super) fn snapshot_from_port(
    port: &dyn ghostdesk_application::ports::system::HostPowerControlPort,
) -> ProactiveSecuritySnapshot {
    ProactiveSecuritySnapshot {
        effective_privacy_mode: port.effective_privacy_mode(),
        input_locked: port.input_lock_held(),
        privacy_recovery_pending: port.privacy_recovery_pending(),
        input_lock_recovery_pending: port.input_lock_recovery_pending(),
    }
}
