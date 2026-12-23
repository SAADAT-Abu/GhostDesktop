//! @author kongweiguang

#[path = "../src/standalone_viewer/policy.rs"]
mod policy;

use ghostdesk_application::ControlMessage;
use ghostdesk_domain::{QuickAppLaunchMode, QuickLaunchApp};
use policy::Capability;

fn app() -> QuickLaunchApp {
    QuickLaunchApp {
        id: uuid::Uuid::nil(),
        launch_mode: QuickAppLaunchMode::StandaloneApp,
        app_id: Some("app-stable".into()),
        name: "Example".into(),
        executable_path: "C:\\Example.exe".into(),
        args: vec!["--example".into()],
        icon_key: None,
    }
}

#[test]
fn old_peer_and_unknown_capability_are_distinct() {
    assert_eq!(policy::capability(None), Capability::Unknown);
    assert_eq!(policy::capability(Some(0)), Capability::UpgradeRequired);
    assert_eq!(
        policy::capability(Some(ghostdesk_protocol::FEAT_STANDALONE_APP)),
        Capability::Supported
    );
}

#[test]
fn candidate_selection_produces_new_targeted_request() {
    assert!(policy::candidate_allowed(&[4, 7], 7));
    assert!(!policy::candidate_allowed(&[4, 7], 8));
    assert!(
        matches!(policy::request(2, &app(), Some(7), false), ControlMessage::AppLaunchOrAttach { request_id: 2, app_id, target_window_id: Some(7), .. } if app_id == "app-stable")
    );
}

#[test]
fn reconnect_requests_reattach_without_launching() {
    assert!(
        matches!(policy::request(3, &app(), None, true), ControlMessage::AppReattach { request_id: 3, app_id, .. } if app_id == "app-stable")
    );
}

#[test]
fn reconnect_claims_keep_identity_and_increase_generation() {
    let logical_id = ghostdesk_domain::SessionId::new();
    let first = policy::reconnect_claim(logical_id, 1);
    let second = policy::reconnect_claim(logical_id, 2);
    assert!(
        matches!(first, ControlMessage::SessionReconnectClaim { logical_session_id, session_generation: 1 } if logical_session_id == logical_id.0)
    );
    assert!(
        matches!(second, ControlMessage::SessionReconnectClaim { logical_session_id, session_generation: 2 } if logical_session_id == logical_id.0)
    );
}

#[test]
fn desktop_session_conflict_is_visible() {
    assert!(
        matches!(policy::conflict_status("Device already has a remote desktop session".into()), ghostdesk_ui::StandaloneAppWindowStatus::Conflict { message } if message.contains("remote desktop session"))
    );
}

#[tokio::test]
async fn video_disconnect_waits_for_session_closing() {
    let mut messages = std::collections::VecDeque::from([
        Ok(Some(ControlMessage::Ping {
            seq: 1,
            client_ts_us: 0,
        })),
        Ok(Some(ControlMessage::SessionClosing {
            reason: "Permission revoked".into(),
        })),
    ]);
    let reason = policy::video_disconnect_reason(
        || std::future::ready(messages.pop_front().unwrap_or(Ok(None))),
        std::time::Duration::from_millis(100),
    )
    .await;
    assert_eq!(reason.as_deref(), Some("Permission revoked"));
}

#[tokio::test]
async fn video_disconnect_preserves_auth_rejection() {
    let reason = policy::video_disconnect_reason(
        || {
            std::future::ready(Err(ghostdesk_application::AppError::PermissionDenied(
                "Access revoked".into(),
            )))
        },
        std::time::Duration::from_millis(100),
    )
    .await;
    assert!(reason.is_some_and(|message| message.contains("Access revoked")));
}

#[tokio::test]
async fn video_disconnect_eof_and_timeout_allow_reconnect() {
    let eof = policy::video_disconnect_reason(
        || std::future::ready(Ok(None)),
        std::time::Duration::from_millis(100),
    )
    .await;
    assert_eq!(eof, None);
    let timeout = policy::video_disconnect_reason(
        std::future::pending::<Result<Option<ControlMessage>, ghostdesk_application::AppError>>,
        std::time::Duration::from_millis(1),
    )
    .await;
    assert_eq!(timeout, None);
}

#[tokio::test]
async fn control_write_times_out() {
    let result = policy::bounded_control_write(
        std::future::pending::<Result<(), ghostdesk_application::AppError>>(),
        std::time::Duration::from_millis(1),
    )
    .await;
    assert!(matches!(
        result,
        Err(ghostdesk_application::AppError::Timeout(_))
    ));
}

#[test]
fn paused_window_requires_a_new_slot() {
    assert!(policy::paused_slot_is_stale(Some(7), Some(7)));
    assert!(!policy::paused_slot_is_stale(Some(7), Some(8)));
    assert!(!policy::paused_slot_is_stale(Some(7), None));
    assert!(!policy::paused_slot_is_stale(None, Some(7)));
}

#[test]
fn local_close_disconnects_on_write_failure_or_last_shell() {
    assert!(policy::close_requires_disconnect(true, true));
    assert!(policy::close_requires_disconnect(true, false));
    assert!(policy::close_requires_disconnect(false, false));
    assert!(!policy::close_requires_disconnect(false, true));
}

#[test]
fn reconnect_keeps_new_apps_launchable_and_old_apps_attach_only() {
    assert!(!policy::reconnect_reattach(false, false, false));
    assert!(policy::reconnect_reattach(false, true, false));
    assert!(policy::reconnect_reattach(false, false, true));
    assert!(policy::reconnect_reattach(true, false, false));
    assert!(matches!(
        policy::request(1, &app(), None, false),
        ControlMessage::AppLaunchOrAttach { .. }
    ));
    assert!(matches!(
        policy::request(2, &app(), None, true),
        ControlMessage::AppReattach { .. }
    ));
}

#[test]
fn candidate_request_identity_must_match() {
    assert!(!policy::candidate_request_allowed(Some(11), Some(10)));
    assert!(policy::candidate_request_allowed(Some(11), Some(11)));
    assert!(!policy::candidate_request_allowed(None, None));
}

#[test]
fn restore_bounds_availability_changes_only_for_committed_commands() {
    use ghostdesk_protocol::RemoteAppWindowCommand as Command;
    assert_eq!(
        policy::restore_bounds_after_command(&Command::Resize {
            width: 640,
            height: 480,
            commit: false
        }),
        None
    );
    assert_eq!(
        policy::restore_bounds_after_command(&Command::Resize {
            width: 640,
            height: 480,
            commit: true
        }),
        Some(true)
    );
    assert_eq!(
        policy::restore_bounds_after_command(&Command::RestoreOriginalBounds),
        Some(false)
    );
}

#[test]
fn candidates_permanently_change_retry_to_reattach() {
    let mode = policy::request_mode_after_result(
        false,
        ghostdesk_protocol::AppLaunchStatus::MultipleCandidates,
    );
    let mode_after_failure =
        policy::request_mode_after_result(mode, ghostdesk_protocol::AppLaunchStatus::Rejected);
    assert!(matches!(
        policy::request(3, &app(), None, mode_after_failure),
        ControlMessage::AppReattach { .. }
    ));
}

#[test]
fn failure_is_preserved_and_only_terminal_apps_can_retry() {
    use ghostdesk_ui::StandaloneAppWindowStatus as Status;
    let failed = Status::LaunchFailed {
        message: "failed".into(),
    };
    let closed = Status::RemoteClosed {
        app_name: "app".into(),
    };
    let connecting = Status::Connecting {
        stage: "connecting".into(),
    };
    assert!(policy::preserve_launch_failure(&failed));
    assert!(!policy::preserve_launch_failure(&connecting));
    assert!(policy::may_retry_app(&failed, false));
    assert!(policy::may_retry_app(&closed, false));
    assert!(!policy::may_retry_app(&failed, true));
    assert!(!policy::may_retry_app(&connecting, false));
    assert!(!policy::may_retry_app(&Status::Streaming, false));
}

#[test]
fn focus_never_implies_keyframe_request() {
    use ghostdesk_protocol::RemoteAppWindowCommand as Command;
    assert_ne!(Command::Focus, Command::RequestIdr);
}
