//! @author kongweiguang

use super::{Action, action_arms_auto_activation, connection_summary, first_frame_actions};
use crate::app_window::StandaloneAppWindowSnapshot;

#[test]
fn menu_summary_shows_only_available_measurements() {
    let mut snapshot = StandaloneAppWindowSnapshot::default();
    assert_eq!(connection_summary(&snapshot), None);
    snapshot.rtt_ms = Some(0);
    assert_eq!(connection_summary(&snapshot).as_deref(), Some("0 ms"));
    snapshot.path_label = "Direct".into();
    snapshot.fps = Some(60);
    assert_eq!(
        connection_summary(&snapshot).as_deref(),
        Some("Direct · 0 ms · 60 FPS")
    );
}

#[test]
fn explicit_recovery_actions_rearm_auto_activation() {
    let paused_budget = crate::app_window::StandaloneAppWindowStatus::Paused {
        reason: crate::app_window::AppWindowPauseReason::BudgetSuspended,
        can_restore: true,
    };
    let streaming = crate::app_window::StandaloneAppWindowStatus::Streaming;
    assert!(action_arms_auto_activation(Action::Restore, &paused_budget));
    assert!(action_arms_auto_activation(
        Action::Relaunch,
        &paused_budget
    ));
    assert!(action_arms_auto_activation(
        Action::Reconnect,
        &paused_budget
    ));
    assert!(action_arms_auto_activation(Action::Focus, &paused_budget));
    assert!(!action_arms_auto_activation(Action::Focus, &streaming));
    assert!(!action_arms_auto_activation(
        Action::Quality(crate::app_window::AppWindowQualityPreset::Auto),
        &paused_budget
    ));
}

#[test]
fn first_frame_timeout_offers_keyboard_retry_action() {
    assert!(first_frame_actions(false).is_empty());
    let rows = first_frame_actions(true);
    assert!(matches!(rows.as_slice(), [(Action::Focus, label)] if label == "Retry"));
}
