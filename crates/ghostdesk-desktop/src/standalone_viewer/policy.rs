//! @author kongweiguang

use ghostdesk_application::ControlMessage;
use ghostdesk_domain::QuickLaunchApp;

pub(crate) fn paused_slot_is_stale(paused_slot: Option<u16>, incoming_slot: Option<u16>) -> bool {
    paused_slot.is_some() && paused_slot == incoming_slot
}

pub(crate) fn close_requires_disconnect(write_failed: bool, has_remaining: bool) -> bool {
    write_failed || !has_remaining
}

pub(crate) fn reconnect_reattach(previous: bool, requested: bool, attached: bool) -> bool {
    previous || requested || attached
}

pub(crate) fn request_mode_after_result(
    previous: bool,
    status: ghostdesk_protocol::AppLaunchStatus,
) -> bool {
    previous
        || matches!(
            status,
            ghostdesk_protocol::AppLaunchStatus::MultipleCandidates
        )
}

pub(crate) fn preserve_launch_failure(status: &ghostdesk_ui::StandaloneAppWindowStatus) -> bool {
    matches!(
        status,
        ghostdesk_ui::StandaloneAppWindowStatus::LaunchFailed { .. }
    )
}

pub(crate) fn may_retry_app(
    status: &ghostdesk_ui::StandaloneAppWindowStatus,
    pending: bool,
) -> bool {
    !pending
        && matches!(
            status,
            ghostdesk_ui::StandaloneAppWindowStatus::LaunchFailed { .. }
                | ghostdesk_ui::StandaloneAppWindowStatus::RemoteClosed { .. }
        )
}

pub(crate) fn candidate_request_allowed(current: Option<u64>, callback: Option<u64>) -> bool {
    current.is_some() && current == callback
}

pub(crate) fn restore_bounds_after_command(
    command: &ghostdesk_protocol::RemoteAppWindowCommand,
) -> Option<bool> {
    match command {
        ghostdesk_protocol::RemoteAppWindowCommand::Resize { commit: true, .. } => Some(true),
        ghostdesk_protocol::RemoteAppWindowCommand::RestoreOriginalBounds => Some(false),
        _ => None,
    }
}

pub(crate) async fn bounded_control_write<F>(
    write: F,
    timeout: std::time::Duration,
) -> Result<(), ghostdesk_application::AppError>
where
    F: std::future::Future<Output = Result<(), ghostdesk_application::AppError>>,
{
    tokio::time::timeout(timeout, write).await.map_err(|_| {
        ghostdesk_application::AppError::Timeout("Timed out sending the control message".into())
    })?
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capability {
    Supported,
    UpgradeRequired,
    Unknown,
}

pub(crate) fn capability(bits: Option<u64>) -> Capability {
    match bits {
        Some(value) if value & ghostdesk_protocol::FEAT_STANDALONE_APP != 0 => {
            Capability::Supported
        }
        Some(_) => Capability::UpgradeRequired,
        None => Capability::Unknown,
    }
}

pub(crate) fn request(
    id: u64,
    app: &QuickLaunchApp,
    target: Option<u64>,
    reattach: bool,
) -> ControlMessage {
    let app_id = app.app_id.clone().unwrap_or_default();
    if reattach {
        ControlMessage::AppReattach {
            request_id: id,
            app_id,
            executable_path: app.executable_path.clone(),
        }
    } else {
        ControlMessage::AppLaunchOrAttach {
            request_id: id,
            app_id,
            executable_path: app.executable_path.clone(),
            args: app.args.clone(),
            target_window_id: target,
        }
    }
}

pub(crate) fn candidate_allowed(candidates: &[u64], target: u64) -> bool {
    candidates.contains(&target)
}

pub(crate) fn reconnect_claim(id: ghostdesk_domain::SessionId, generation: u64) -> ControlMessage {
    ControlMessage::SessionReconnectClaim {
        logical_session_id: id.0,
        session_generation: generation,
    }
}

pub(crate) fn conflict_status(reason: String) -> ghostdesk_ui::StandaloneAppWindowStatus {
    ghostdesk_ui::StandaloneAppWindowStatus::Conflict { message: reason }
}

pub(crate) async fn video_disconnect_reason<F, Fut>(
    mut receive: F,
    wait: std::time::Duration,
) -> Option<String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<
            Output = Result<Option<ControlMessage>, ghostdesk_application::AppError>,
        >,
{
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match tokio::time::timeout_at(deadline, receive()).await {
            Ok(Ok(Some(ControlMessage::SessionClosing { reason }))) => return Some(reason),
            Ok(Ok(Some(ControlMessage::AuthResult {
                accepted: false,
                reason,
                ..
            }))) => {
                return Some(reason.unwrap_or_else(|| "The remote refused authorization".into()));
            }
            Ok(Err(
                error @ (ghostdesk_application::AppError::AuthFailed(_)
                | ghostdesk_application::AppError::PermissionDenied(_)),
            )) => return Some(error.to_string()),
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => return None,
        }
    }
}
