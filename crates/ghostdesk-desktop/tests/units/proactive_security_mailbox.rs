//! @author kongweiguang

use super::*;

fn publish_for_test(mailbox: &ProactiveSecurityMailbox, snapshot: ProactiveSecuritySnapshot) {
    *mailbox.pending.lock().unwrap_or_else(|p| p.into_inner()) = Some(PendingPush {
        snapshot,
        privacy_sent: false,
        input_sent: false,
        privacy_generation: 0,
        input_lock_generation: 0,
    });
    mailbox.notify.notify_one();
}

#[test]
fn congestion_interleaving_reopen_and_lock_is_not_overwritten_by_inflight_old_snapshot() {
    let mailbox = ProactiveSecurityMailbox::default();
    let old_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    publish_for_test(&mailbox, old_snapshot);
    let (mut in_flight, _) = mailbox
        .take_or_sample(|| {
            panic!("should not resample when an explicit snapshot is already queued")
        })
        .expect("previous state should enter send flow");
    in_flight.privacy_sent = true;
    in_flight.input_sent = false;

    let reopened_and_locked = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::MonitorPowerOff,
        input_locked: true,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    publish_for_test(&mailbox, reopened_and_locked);
    mailbox.retain_if_empty(in_flight);
    let (latest, _) = mailbox
        .take_or_sample(|| {
            panic!("new event snapshot already queued; should not fall back to sampling")
        })
        .expect("congestion resend must obtain the latest state");
    assert_eq!(latest.snapshot, reopened_and_locked);
    assert!(!latest.privacy_sent && !latest.input_sent);
    assert!(
        mailbox
            .take_or_sample(|| panic!("mailbox is empty with no dirty generation"))
            .is_none()
    );
}

#[test]
fn tracked_ack_success_refreshes_snapshot_and_clears_stale_dirty_flag() {
    let mailbox = ProactiveSecurityMailbox::default();
    let old_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: true,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    publish_for_test(&mailbox, old_snapshot);
    let (mut pending, _) = mailbox
        .take_or_sample(|| panic!("explicit snapshot already present"))
        .expect("previous state should exist");
    pending.input_sent = true;
    mailbox.retain_if_empty(pending);

    let fresh_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    mailbox.request_sample();
    let observed = mailbox.sample_generation_for(SystemControlKind::PrivacyScreen);
    mailbox.acknowledge_tracked_ack(SystemControlKind::PrivacyScreen, fresh_snapshot, observed);
    let (latest, generations) = mailbox
        .take_or_sample(|| panic!("ACK already cleared old dirty generation; should not resample"))
        .expect("mailbox should preserve latest snapshot");
    assert_eq!(latest.snapshot, fresh_snapshot);
    assert!(latest.privacy_sent);
    assert!(!latest.input_sent);
    mailbox.confirm_sample_served(generations);
    assert!(mailbox.take_or_sample(|| panic!("empty")).is_none());
}

#[test]
fn event_after_ack_sampling_remains_dirty_after_ack_success() {
    let mailbox = ProactiveSecurityMailbox::default();
    mailbox.request_sample();
    let observed_before_ack = mailbox.sample_generation_for(SystemControlKind::PrivacyScreen);
    let ack_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    mailbox.request_sample();
    mailbox.acknowledge_tracked_ack(
        SystemControlKind::PrivacyScreen,
        ack_snapshot,
        observed_before_ack,
    );
    let new_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    let (pending, generation) = mailbox
        .take_or_sample(|| new_snapshot)
        .expect("new event during send must remain as a pending dirty generation to sample");
    assert_eq!(pending.snapshot, new_snapshot);
    assert!(generation.0 > observed_before_ack);
    mailbox.confirm_sample_served(generation);
    assert!(
        mailbox
            .take_or_sample(|| panic!("no new events after service ack"))
            .is_none()
    );
}

#[test]
fn privacy_ack_preserves_input_lock_dirty_generation_for_proactive_push() {
    let mailbox = ProactiveSecurityMailbox::default();
    mailbox.request_sample();
    let snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::Off,
        input_locked: false,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    let observed = mailbox.sample_generation_for(SystemControlKind::PrivacyScreen);
    mailbox.acknowledge_tracked_ack(SystemControlKind::PrivacyScreen, snapshot, observed);
    let (pending, generations) = mailbox
        .take_or_sample(|| snapshot)
        .expect("proactive push for input unlock should still be retained");
    assert_eq!(generations, (1, 1));
    assert!(pending.privacy_sent);
    assert!(!pending.input_sent);
    assert_eq!(pending.snapshot, snapshot);
    mailbox.confirm_sample_served(generations);
    assert!(mailbox.take_or_sample(|| panic!("all served")).is_none());
}

#[test]
fn recovery_pending_transition_pushes_true_then_false_authoritatively() {
    let mailbox = ProactiveSecurityMailbox::default();
    mailbox.request_sample();
    let pending_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        privacy_recovery_pending: true,
        input_lock_recovery_pending: false,
    };
    let (first, gen1) = mailbox
        .take_or_sample(|| pending_snapshot)
        .expect("must sample proactive push upon entering recovery_pending");
    assert_eq!(first.snapshot, pending_snapshot);
    assert!(!first.privacy_sent);
    mailbox.confirm_sample_served(gen1);

    mailbox.request_sample();
    let recovered_snapshot = ProactiveSecuritySnapshot {
        effective_privacy_mode: PrivacyScreenMode::BlackoutCurtain,
        input_locked: false,
        privacy_recovery_pending: false,
        input_lock_recovery_pending: false,
    };
    let (second, gen2) = mailbox
        .take_or_sample(|| recovered_snapshot)
        .expect("must resample push after recovery clears to clear recovery_pending");
    assert_eq!(second.snapshot, recovered_snapshot);
    assert!(!second.privacy_sent);
    assert!(gen2.0 > gen1.0);
    mailbox.confirm_sample_served(gen2);
    assert!(mailbox.take_or_sample(|| panic!("all served")).is_none());
}
