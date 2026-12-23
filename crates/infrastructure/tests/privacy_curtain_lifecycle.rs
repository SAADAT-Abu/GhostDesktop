//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ghostdesk_application::ports::system::HostPowerControlPort;
use ghostdesk_domain::PrivacyScreenMode;
use ghostdesk_infrastructure::platform::privacy_lifecycle::{
    CurtainSlotInitialVisibility, decide_curtain_slot_initial_visibility,
    plan_curtain_slot_initial_visibilities,
};
use ghostdesk_infrastructure::{
    DisplayCoverageBounds, DisplayTopologyEntry, DisplayTopologySnapshot, InfraError,
    LayoutSyncFailureAction, MAC_PRIVACY_LAYOUT_RESYNC_MAX_ATTEMPTS, MacLayoutResyncStateMachine,
    MacPowerControl, PRIVACY_TRANSITION_TIMEOUT, PhysicalDisplayRecovery,
    PrivacyCompletionDecision, PrivacyLifecycleController, PrivacyLifecyclePhase, PrivacyResource,
    PrivacyStatePushRegistration, advance_physical_display_release_state, can_disarm_ccd_watchdog,
    classify_physical_display_recovery, decide_layout_sync_failure_action,
    execute_emergency_privacy_exit_sequence, mac_privacy_command_revoked,
    notify_mac_layout_topology_changed_for_test, notify_privacy_state_push_callbacks,
    register_mac_privacy_layout_change_callback, release_takeover_with,
    set_simulated_mac_layout_screens_for_test, simulated_mac_layout_snapshot,
};

static PRIVACY_PUSH_AND_LAYOUT_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn failed_takeover_release_retains_active_flag_and_retry_off_succeeds() {
    let active = AtomicBool::new(true);

    let err = release_takeover_with(&active, || {
        Err(InfraError::SystemControl {
            action: "privacy_screen",
            reason: "simulated CCD restore failure".to_owned(),
        })
    })
    .expect_err("release failure must propagate error upward");
    assert!(err.to_string().contains("simulated CCD restore failure"));
    assert!(
        active.load(Ordering::SeqCst),
        "PRIVACY_TAKEOVER_ACTIVE must remain true after release failure for next Off retry"
    );

    release_takeover_with(&active, || Ok(())).expect("retrying Off must rerun release and succeed");
    assert!(
        !active.load(Ordering::SeqCst),
        "active flag may only be cleared after release succeeds"
    );

    let mut called = false;
    release_takeover_with(&active, || {
        called = true;
        Ok(())
    })
    .expect("already-released state should succeed idempotently");
    assert!(
        !called,
        "must not re-invoke underlying release when inactive"
    );
}

#[test]
fn inactive_takeover_release_is_idempotent_noop() {
    let active = AtomicBool::new(false);
    let mut called = false;
    release_takeover_with(&active, || {
        called = true;
        Err(InfraError::SystemControl {
            action: "privacy_screen",
            reason: "should not be called".to_owned(),
        })
    })
    .expect("succeeds immediately when inactive");
    assert!(!called);
    assert!(!active.load(Ordering::SeqCst));
}

#[test]
fn lifecycle_compensates_stale_generation_and_requires_confirmed_recovery() {
    let t0 = Instant::now();
    let mut controller = PrivacyLifecycleController::new();
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::Off);
    assert!(!controller.recovery_pending());

    let token = controller.begin(PrivacyScreenMode::MonitorPowerOff, t0);
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::Enabling);
    assert_eq!(controller.target(), PrivacyScreenMode::MonitorPowerOff);
    for resource in [
        PrivacyResource::CurtainWindows,
        PrivacyResource::PhysicalDisplayTakeover,
        PrivacyResource::VirtualDisplaySlot,
        PrivacyResource::CcdWatchdog,
        PrivacyResource::InputLockReference,
    ] {
        controller.activate_resource(resource);
    }

    let applied = controller.complete(token, Ok(PrivacyScreenMode::MonitorPowerOff), t0);
    assert!(matches!(
        applied,
        PrivacyCompletionDecision::Applied {
            phase: PrivacyLifecyclePhase::Active,
            effective: PrivacyScreenMode::MonitorPowerOff
        }
    ));
    assert_eq!(
        controller.effective_mode(),
        PrivacyScreenMode::MonitorPowerOff
    );
    assert!(
        !controller.recovery_pending(),
        "recovery_pending must be false while normally Active holding resources"
    );
    assert!(controller.ledger().has_active());
    assert!(!controller.ledger().has_recovery());

    let stale = controller.begin(PrivacyScreenMode::BlackoutCurtain, t0);
    let off_token = controller.force_target_off("timeout revocation", t0);
    assert_eq!(off_token.requested, PrivacyScreenMode::Off);
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::RecoveryPending);
    assert_eq!(controller.target(), PrivacyScreenMode::Off);
    assert!(controller.recovery_pending());

    let late = controller.complete(stale, Ok(PrivacyScreenMode::BlackoutCurtain), t0);
    assert!(matches!(
        late,
        PrivacyCompletionDecision::CompensateOff { .. }
    ));
    assert_eq!(controller.target(), PrivacyScreenMode::Off);
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::RecoveryPending);
    assert!(controller.ledger().has_recovery());

    let recorded = [
        PrivacyResource::CurtainWindows,
        PrivacyResource::PhysicalDisplayTakeover,
        PrivacyResource::VirtualDisplaySlot,
        PrivacyResource::CcdWatchdog,
        PrivacyResource::InputLockReference,
    ];
    for resource in recorded {
        assert!(
            controller
                .ledger()
                .pending_recovery_resources()
                .contains(&resource),
            "resource obligation registered before first side effect must not be cleared by timeout: {resource:?}"
        );
    }

    assert_eq!(
        controller.note_recovery_attempt(Err("partial recovery failure".to_owned()), t0),
        PrivacyLifecyclePhase::RecoveryPending
    );
    for resource in recorded {
        controller.confirm_resource_recovered(resource);
    }
    assert!(!controller.ledger().has_recovery());
    assert_eq!(
        controller.phase(),
        PrivacyLifecyclePhase::RecoveryPending,
        "must still require recovery check confirmation to leave RecoveryPending even after resources clear"
    );
    assert_eq!(
        controller.note_recovery_attempt(Ok(()), t0),
        PrivacyLifecyclePhase::Off
    );
    assert!(!controller.recovery_pending());
    assert_eq!(controller.effective_mode(), PrivacyScreenMode::Off);
}

#[test]
fn abort_uncommitted_restores_active_state_without_recovery_pending() {
    let t0 = Instant::now();
    let mut controller = PrivacyLifecycleController::new();
    let active_token = controller.begin(PrivacyScreenMode::BlackoutCurtain, t0);
    controller.activate_resource(PrivacyResource::CurtainWindows);
    let decision = controller.complete(
        active_token,
        Ok(PrivacyScreenMode::BlackoutCurtain),
        t0 + Duration::from_millis(1),
    );
    assert!(matches!(
        decision,
        PrivacyCompletionDecision::Applied {
            phase: PrivacyLifecyclePhase::Active,
            effective: PrivacyScreenMode::BlackoutCurtain,
        }
    ));
    let stale_begin = controller.begin(PrivacyScreenMode::Off, t0 + Duration::from_millis(2));
    controller.abort_uncommitted(stale_begin);
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::Active);
    assert_eq!(controller.target(), PrivacyScreenMode::BlackoutCurtain);
    assert_eq!(
        controller.effective_mode(),
        PrivacyScreenMode::BlackoutCurtain
    );
    assert!(!controller.recovery_pending());
    assert!(controller.has_active_resource(PrivacyResource::CurtainWindows));

    let mut off = PrivacyLifecycleController::new();
    let off_token = off.begin(PrivacyScreenMode::Off, t0);
    off.abort_uncommitted(off_token);
    assert_eq!(off.phase(), PrivacyLifecyclePhase::Off);
    assert!(!off.recovery_pending());
}

#[test]
fn failed_cleanup_after_resource_creation_keeps_recovery_pending() {
    let t0 = Instant::now();
    let mut controller = PrivacyLifecycleController::new();
    let token = controller.begin(PrivacyScreenMode::BlackoutCurtain, t0);
    controller.activate_resource(PrivacyResource::CurtainWindows);
    let decision = controller.complete(token, Err("destroy failed".to_owned()), t0);
    assert!(matches!(decision, PrivacyCompletionDecision::Failed { .. }));
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::RecoveryPending);
    assert!(controller.recovery_pending());
    assert!(controller.ledger().has_recovery());
}

#[test]
fn layout_failure_and_revoked_target_keep_recovery_pending_without_fake_commit() {
    let t0 = Instant::now();
    let mut controller = PrivacyLifecycleController::new();
    let token = controller.begin(PrivacyScreenMode::MonitorPowerOff, t0);
    assert!(controller.layout_commit_allowed());
    controller.activate_resource(PrivacyResource::CurtainWindows);
    assert!(matches!(
        controller.complete(token, Ok(PrivacyScreenMode::MonitorPowerOff), t0),
        PrivacyCompletionDecision::Applied {
            phase: PrivacyLifecyclePhase::Active,
            ..
        }
    ));

    controller.note_layout_failure("display topology update failed", t0);
    assert_eq!(controller.phase(), PrivacyLifecyclePhase::RecoveryPending);
    assert!(controller.ledger().has_recovery());
    assert_eq!(
        controller.last_error(),
        Some("display topology update failed")
    );
    assert_eq!(controller.target(), PrivacyScreenMode::MonitorPowerOff);

    let _ = controller.force_target_off("target switched back to Off", t0);
    assert!(!controller.layout_commit_allowed());
    controller.note_layout_committed(PrivacyScreenMode::BlackoutCurtain, t0);
    assert_eq!(
        controller.effective_mode(),
        PrivacyScreenMode::MonitorPowerOff,
        "late layout commit after target revocation must not overwrite effective mode"
    );
    assert_eq!(controller.target(), PrivacyScreenMode::Off);
}

#[test]
fn physical_display_recovery_classifies_only_confirmed_active_physical_screen() {
    let entry = DisplayTopologyEntry {
        device_name: "\\\\.\\DISPLAY1".to_owned(),
        active: true,
        primary: true,
        width: 1920,
        height: 1080,
        ..DisplayTopologyEntry::default()
    };
    let online = DisplayTopologySnapshot {
        entries: vec![entry],
    };
    assert_eq!(
        classify_physical_display_recovery(Ok(&online)),
        PhysicalDisplayRecovery::ConfirmedOnline
    );
    let empty = DisplayTopologySnapshot::default();
    assert!(matches!(
        classify_physical_display_recovery(Ok(&empty)),
        PhysicalDisplayRecovery::PendingConfirmation(_)
    ));
    assert!(matches!(
        classify_physical_display_recovery(Err("failed to read live display topology")),
        PhysicalDisplayRecovery::PendingConfirmation(_)
    ));
}

#[test]
fn first_macos_privacy_enable_from_off_is_not_treated_as_revoked() {
    let mut controller = PrivacyLifecycleController::new();
    let t0 = Instant::now();
    assert_eq!(controller.effective_mode(), PrivacyScreenMode::Off);
    let token = controller.begin(PrivacyScreenMode::MonitorPowerOff, t0);
    assert!(!mac_privacy_command_revoked(&controller, token));
    let _off_token = controller.force_target_off("test revocation", t0);
    assert!(mac_privacy_command_revoked(&controller, token));
}

#[test]
fn release_pending_survives_consecutive_ok_empty_and_read_failure_until_online_confirmed() {
    let mut pending = true;
    let empty = DisplayTopologySnapshot::default();
    let first = advance_physical_display_release_state(&mut pending, Ok(&empty));
    assert!(matches!(
        first,
        PhysicalDisplayRecovery::PendingConfirmation(_)
    ));
    assert!(pending);
    assert!(!can_disarm_ccd_watchdog(pending, &first));

    let second = advance_physical_display_release_state(&mut pending, Ok(&empty));
    assert!(matches!(
        second,
        PhysicalDisplayRecovery::PendingConfirmation(_)
    ));
    assert!(
        pending,
        "second release success must not clear pending confirmation flag"
    );
    assert!(!can_disarm_ccd_watchdog(pending, &second));

    let failed = advance_physical_display_release_state(&mut pending, Err("topology read failed"));
    assert!(matches!(
        failed,
        PhysicalDisplayRecovery::PendingConfirmation(_)
    ));
    assert!(pending);

    let online = DisplayTopologySnapshot {
        entries: vec![DisplayTopologyEntry {
            device_name: "\\\\.\\DISPLAY1".to_owned(),
            active: true,
            primary: true,
            width: 1920,
            height: 1080,
            ..DisplayTopologyEntry::default()
        }],
    };
    let confirmed = advance_physical_display_release_state(&mut pending, Ok(&online));
    assert_eq!(confirmed, PhysicalDisplayRecovery::ConfirmedOnline);
    assert!(!pending);
    assert!(can_disarm_ccd_watchdog(pending, &confirmed));
}

#[test]
fn emergency_exit_stops_before_lock_and_teardown_when_display_not_confirmed() {
    let mut unlocked = 0usize;
    let mut cursor_restored = 0usize;
    let mut locked = 0usize;
    let mut teardown = 0usize;
    let err = execute_emergency_privacy_exit_sequence(
        || unlocked += 1,
        || Ok(false),
        || cursor_restored += 1,
        || {
            locked += 1;
            Ok(())
        },
        || teardown += 1,
    )
    .expect_err("emergency exit must abort and retain recovery responsibility when physical display is not confirmed online");
    assert!(err.to_string().contains("not confirmed as lit"));
    assert_eq!(unlocked, 1);
    assert_eq!(cursor_restored, 1);
    assert_eq!(
        locked, 0,
        "must not lock screen before physical display is confirmed lit"
    );
    assert_eq!(
        teardown, 0,
        "must not tear down privacy curtain before physical display is confirmed lit"
    );

    let mut locked_after_err = 0usize;
    let mut teardown_after_err = 0usize;
    let err = execute_emergency_privacy_exit_sequence(
        || {},
        || {
            Err(InfraError::SystemControl {
                action: "privacy_screen",
                reason: "simulated physical display recovery read failure".to_owned(),
            })
        },
        || {},
        || {
            locked_after_err += 1;
            Ok(())
        },
        || teardown_after_err += 1,
    )
    .expect_err("recovery error must propagate");
    assert!(
        err.to_string()
            .contains("simulated physical display recovery read failure")
    );
    assert_eq!(locked_after_err, 0);
    assert_eq!(teardown_after_err, 0);
}

#[test]
fn privacy_state_push_registration_notifies_and_unregisters_on_drop() {
    let _serial = PRIVACY_PUSH_AND_LAYOUT_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let hits = Arc::new(AtomicUsize::new(0));
    let guard = PrivacyStatePushRegistration::new(Arc::new({
        let hits = Arc::clone(&hits);
        move || {
            hits.fetch_add(1, Ordering::SeqCst);
        }
    }));
    notify_privacy_state_push_callbacks();
    assert!(hits.load(Ordering::SeqCst) >= 1);
    drop(guard);
    let before = hits.load(Ordering::SeqCst);
    notify_privacy_state_push_callbacks();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        before,
        "must no longer receive proactive security state pushes after unregistration"
    );
}

#[test]
fn uniform_timeout_and_complete_resource_ledger() {
    assert_eq!(PRIVACY_TRANSITION_TIMEOUT, Duration::from_secs(4));
    let mut controller = PrivacyLifecycleController::new();
    let resources = [
        PrivacyResource::CurtainWindows,
        PrivacyResource::PhysicalDisplayTakeover,
        PrivacyResource::VirtualDisplaySlot,
        PrivacyResource::CursorHidden,
        PrivacyResource::InputLockReference,
        PrivacyResource::CcdWatchdog,
        PrivacyResource::CursorWatchdog,
    ];
    for resource in resources {
        controller.activate_resource(resource);
    }
    assert_eq!(
        controller.ledger().active_resources().len(),
        resources.len()
    );
    assert!(!controller.recovery_pending());
    controller.begin_all_recovery();
    assert!(!controller.ledger().has_active());
    assert_eq!(
        controller.ledger().pending_recovery_resources().len(),
        resources.len()
    );
    for resource in &resources[..resources.len() - 1] {
        controller.confirm_resource_recovered(*resource);
        assert!(controller.ledger().has_recovery());
        assert!(controller.recovery_pending());
    }
    controller.confirm_resource_recovered(resources[resources.len() - 1]);
    assert!(!controller.ledger().has_recovery());
}

#[test]
fn coverage_guard_forbids_shrinking_rollback_when_new_display_added() {
    let display_a = DisplayCoverageBounds::new(1001, 0, 0, 1920, 1080);
    let display_b = DisplayCoverageBounds::new(1002, 1920, 0, 2560, 1440);
    let display_a_larger = DisplayCoverageBounds::new(1001, 0, 0, 2560, 1440);

    assert_eq!(
        decide_layout_sync_failure_action(&[display_a], &[display_a, display_b]),
        LayoutSyncFailureAction::PreserveFullCoverageAndResync
    );
    assert_eq!(
        decide_layout_sync_failure_action(&[display_a, display_b], &[display_a]),
        LayoutSyncFailureAction::RollbackToPreviousWindows
    );
    assert_eq!(
        decide_layout_sync_failure_action(&[display_a], &[display_a_larger]),
        LayoutSyncFailureAction::PreserveFullCoverageAndResync
    );
    assert_eq!(
        decide_layout_sync_failure_action(&[display_a], &[display_a]),
        LayoutSyncFailureAction::RollbackToPreviousWindows
    );
    assert_eq!(
        decide_layout_sync_failure_action(
            &[DisplayCoverageBounds::by_display_id(1)],
            &[DisplayCoverageBounds::by_display_id(2)],
        ),
        LayoutSyncFailureAction::PreserveFullCoverageAndResync
    );
}

#[test]
fn layout_resync_state_machine_enforces_bounded_retries_and_epoch_fencing() {
    let mut sm =
        MacLayoutResyncStateMachine::new(3, Duration::from_millis(50), Duration::from_millis(150));
    sm.schedule(10, vec![201, 202], Some("sck timeout".to_owned()));
    assert!(sm.is_pending());
    assert_eq!(sm.next_backoff(), Duration::from_millis(50));
    assert!(sm.mark_failed(10, "err1"));
    assert_eq!(sm.attempts(), 1);
    assert_eq!(sm.next_backoff(), Duration::from_millis(100));
    assert!(sm.mark_failed(10, "err2"));
    assert_eq!(sm.attempts(), 2);
    assert_eq!(sm.next_backoff(), Duration::from_millis(150));
    assert!(!sm.mark_failed(9, "stale"));
    assert!(!sm.mark_succeeded(9));
    assert_eq!(sm.attempts(), 2);
    assert!(!sm.mark_failed(10, "err3"));
    assert!(!sm.is_pending());
    assert_eq!(sm.last_error(), Some("err3"));

    sm.schedule(11, vec![301], None);
    assert!(sm.is_pending());
    assert_eq!(sm.attempts(), 0);
    sm.cancel();
    assert!(!sm.is_pending());
    assert_eq!(MAC_PRIVACY_LAYOUT_RESYNC_MAX_ATTEMPTS, 6);
}

#[test]
fn hotplug_new_display_sync_failure_preserves_full_coverage_pushes_recovery_and_auto_heals() {
    let _serial = PRIVACY_PUSH_AND_LAYOUT_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());

    let display_a = DisplayCoverageBounds::new(1, 0, 0, 1920, 1080);
    let display_b = DisplayCoverageBounds::new(2, 1920, 0, 2560, 1440);

    let sync_calls = Arc::new(AtomicUsize::new(0));
    let synced_batches = Arc::new(Mutex::new(Vec::<Vec<u32>>::new()));
    let (retry_done_tx, retry_done_rx) = mpsc::channel::<()>();
    let retry_done_tx = Mutex::new(Some(retry_done_tx));

    let sync_calls_cb = Arc::clone(&sync_calls);
    let synced_batches_cb = Arc::clone(&synced_batches);
    let mp = Arc::new(MacPowerControl::new().with_privacy_exclusion_synchronizer(
        Arc::new(move |ids| {
            let attempt = sync_calls_cb.fetch_add(1, Ordering::SeqCst) + 1;
            synced_batches_cb
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(ids.to_vec());
            if attempt == 1 {
                return Err(InfraError::InvalidInput {
                    field: "privacy_exclusion",
                    reason: "simulated SCShareableContent hotplug transient timeout".to_owned(),
                });
            }
            if let Ok(mut slot) = retry_done_tx.lock()
                && let Some(tx) = slot.take()
            {
                let _ = tx.send(());
            }
            Ok(())
        }),
        true,
    ));

    let (push_tx, push_rx) = mpsc::channel::<(PrivacyScreenMode, bool, bool)>();
    let mp_for_push = Arc::clone(&mp);
    let _push_reg = PrivacyStatePushRegistration::new(Arc::new(move || {
        let snap = simulated_mac_layout_snapshot();
        let _ = push_tx.send((
            mp_for_push.effective_privacy_mode(),
            mp_for_push.privacy_recovery_pending(),
            snap.curtain_revealed,
        ));
    }));

    mp.set_simulated_privacy_mode_for_test(PrivacyScreenMode::BlackoutCurtain);
    set_simulated_mac_layout_screens_for_test(vec![display_a], vec![101], true);

    notify_mac_layout_topology_changed_for_test(vec![display_a, display_b], vec![201, 202]);

    let first_push = push_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("must immediately push authoritative security state on entering RecoveryPending");
    assert_eq!(first_push, (PrivacyScreenMode::BlackoutCurtain, true, true));

    let after_fail_snap = simulated_mac_layout_snapshot();
    assert_eq!(
        after_fail_snap.active_displays,
        vec![display_a, display_b],
        "must not shrink rollback to single display A; must keep full A+B coverage"
    );
    assert_eq!(after_fail_snap.active_window_ids, vec![201, 202]);
    assert!(
        after_fail_snap.curtain_revealed,
        "coverage guard must immediately reveal new display mask to prevent peeking at B"
    );
    assert_eq!(after_fail_snap.rollback_shrunk_blocked_count, 1);
    assert_eq!(after_fail_snap.rollback_performed_count, 0);

    retry_done_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("bounded background retry must automatically resync SCK exclusion list");
    let second_push = push_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("must push state again to clear recovery_pending after retry self-heal succeeds");
    assert_eq!(
        second_push,
        (PrivacyScreenMode::BlackoutCurtain, false, true)
    );
    assert!(!mp.privacy_recovery_pending());
    assert_eq!(
        mp.effective_privacy_mode(),
        PrivacyScreenMode::BlackoutCurtain
    );
    assert!(!mp.has_pending_layout_resync());

    let batches = synced_batches
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0], vec![201, 202, 101]);
    assert_eq!(batches[1], vec![201, 202]);

    register_mac_privacy_layout_change_callback(None);
}

#[test]
fn rebuild_curtain_visibility_defers_only_previously_covered_screens() {
    let display_a = DisplayCoverageBounds::new(1001, 0, 0, 1920, 1080);
    let display_b = DisplayCoverageBounds::new(1002, 1920, 0, 2560, 1440);
    let display_a_expanded = DisplayCoverageBounds::new(1001, 0, 0, 2560, 1440);
    let display_c_replaced = DisplayCoverageBounds::new(1003, 0, 0, 1920, 1080);

    assert_eq!(
        plan_curtain_slot_initial_visibilities(false, &[], &[display_a, display_b]),
        vec![
            (display_a, CurtainSlotInitialVisibility::DeferredHidden),
            (display_b, CurtainSlotInitialVisibility::DeferredHidden),
        ]
    );
    assert_eq!(
        CurtainSlotInitialVisibility::DeferredHidden.alpha_value(),
        0.0
    );
    assert_eq!(
        CurtainSlotInitialVisibility::ImmediateOpaque.alpha_value(),
        1.0
    );

    assert_eq!(
        plan_curtain_slot_initial_visibilities(true, &[display_a], &[display_a, display_b]),
        vec![
            (display_a, CurtainSlotInitialVisibility::DeferredHidden),
            (display_b, CurtainSlotInitialVisibility::ImmediateOpaque),
        ]
    );

    assert_eq!(
        decide_curtain_slot_initial_visibility(
            true,
            &[DisplayCoverageBounds::by_display_id(1)],
            &DisplayCoverageBounds::by_display_id(1),
        ),
        CurtainSlotInitialVisibility::DeferredHidden
    );
    assert_eq!(
        decide_curtain_slot_initial_visibility(
            true,
            &[DisplayCoverageBounds::by_display_id(1)],
            &DisplayCoverageBounds::by_display_id(2),
        ),
        CurtainSlotInitialVisibility::ImmediateOpaque
    );

    assert_eq!(
        decide_curtain_slot_initial_visibility(true, &[display_a], &display_a_expanded),
        CurtainSlotInitialVisibility::ImmediateOpaque
    );
    assert_eq!(
        decide_curtain_slot_initial_visibility(true, &[display_a], &display_c_replaced),
        CurtainSlotInitialVisibility::ImmediateOpaque
    );

    assert_eq!(
        plan_curtain_slot_initial_visibilities(true, &[display_a, display_b], &[display_a]),
        vec![(display_a, CurtainSlotInitialVisibility::DeferredHidden)]
    );
}

#[test]
fn note_mode_downgraded_updates_effective_without_clearing_recovery_pending() {
    let t0 = Instant::now();
    let mut controller = PrivacyLifecycleController::new();
    let token = controller.begin(PrivacyScreenMode::MonitorPowerOff, t0);
    controller.activate_resource(PrivacyResource::CurtainWindows);
    controller.activate_resource(PrivacyResource::PhysicalDisplayTakeover);
    controller.activate_resource(PrivacyResource::CcdWatchdog);
    assert!(matches!(
        controller.complete(token, Ok(PrivacyScreenMode::MonitorPowerOff), t0),
        PrivacyCompletionDecision::Applied {
            phase: PrivacyLifecyclePhase::Active,
            ..
        }
    ));

    controller.note_layout_failure("hotplug SCK sync failed", t0);
    assert!(controller.recovery_pending());

    controller.note_mode_downgraded(PrivacyScreenMode::BlackoutCurtain, t0);
    assert_eq!(
        controller.effective_mode(),
        PrivacyScreenMode::BlackoutCurtain
    );
    assert!(
        controller.recovery_pending(),
        "Gamma downgrade must never mask unfinished hotplug SCK RecoveryPending"
    );
    assert!(
        controller
            .ledger()
            .pending_recovery_resources()
            .contains(&PrivacyResource::CurtainWindows)
    );
    assert!(
        !controller
            .ledger()
            .has_active_resource(PrivacyResource::PhysicalDisplayTakeover)
    );
}

#[test]
fn mac_power_unsupported_without_sync_and_emergency_hotkey_cancels_resync() {
    let _serial = PRIVACY_PUSH_AND_LAYOUT_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());

    let mp = MacPowerControl::new();
    let err = mp
        .set_privacy_mode(PrivacyScreenMode::BlackoutCurtain)
        .expect_err(
            "must refuse enabling privacy mode when window exclusion synchronizer is unbound",
        );
    assert!(err.to_string().contains("window exclusion coordinator"));
    assert!(
        !mp.privacy_recovery_pending(),
        "rejection before creating any OS resource must not leave RecoveryPending"
    );

    let display_a = DisplayCoverageBounds::new(1, 0, 0, 1920, 1080);
    let display_b = DisplayCoverageBounds::new(2, 1920, 0, 2560, 1440);
    let mp_sync = MacPowerControl::new().with_privacy_exclusion_synchronizer(
        Arc::new(|_| {
            Err(InfraError::InvalidInput {
                field: "privacy_exclusion",
                reason: "simulated hotplug sync failure".to_owned(),
            })
        }),
        true,
    );
    mp_sync.set_simulated_privacy_mode_for_test(PrivacyScreenMode::BlackoutCurtain);
    set_simulated_mac_layout_screens_for_test(vec![display_a], vec![101], true);
    notify_mac_layout_topology_changed_for_test(vec![display_a, display_b], vec![201, 202]);
    assert!(mp_sync.has_pending_layout_resync());

    ghostdesk_infrastructure::handle_mac_emergency_hotkey_reset();
    assert!(
        !mp_sync.has_pending_layout_resync(),
        "Ctrl+Option+P emergency exit must immediately cancel queued topology retry"
    );
    assert_eq!(mp_sync.effective_privacy_mode(), PrivacyScreenMode::Off);
    register_mac_privacy_layout_change_callback(None);
}
