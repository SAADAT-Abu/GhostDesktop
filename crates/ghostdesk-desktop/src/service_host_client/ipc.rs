//! @author kongweiguang

use std::time::Duration;

use ghostdesk_domain::EndpointIdentity;
use ghostdesk_infrastructure::{
    HOST_CONTROL_PIPE_NAME, HostServiceRequest, HostServiceResponse, HostServiceSnapshot,
    send_host_control_request,
};

pub(super) const INITIAL_PIPE_WAIT_BUDGET: Duration = Duration::from_secs(6);
pub(super) const ADOPT_RESPAWN_WAIT_BUDGET: Duration = Duration::from_secs(8);
pub(super) const IPC_CALL_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const SNAPSHOT_POLL_INTERVAL: Duration = Duration::from_secs(1);
pub const CODEC_PROBE_IPC_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn default_pipe_name() -> String {
    HOST_CONTROL_PIPE_NAME.to_owned()
}

pub(super) async fn send_request(
    pipe_name: &str,
    request: &HostServiceRequest,
    timeout: Duration,
) -> Result<HostServiceResponse, String> {
    send_host_control_request(pipe_name, request, timeout)
        .await
        .map_err(|err| err.to_string())
}

pub(super) async fn get_snapshot(
    pipe_name: &str,
    timeout: Duration,
) -> Result<HostServiceSnapshot, String> {
    match send_request(pipe_name, &HostServiceRequest::GetSnapshot, timeout).await? {
        HostServiceResponse::Snapshot(snapshot) => Ok(*snapshot),
        other => Err(format!(
            "The system service returned an abnormal snapshot response: {other:?}"
        )),
    }
}

pub(super) async fn wait_for_snapshot(
    pipe_name: &str,
    budget: Duration,
) -> Option<HostServiceSnapshot> {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        if let Ok(snapshot) = get_snapshot(pipe_name, Duration::from_millis(700)).await {
            return Some(snapshot);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub(super) async fn wait_for_adopted_snapshot(
    pipe_name: &str,
    expected_endpoint_id: &EndpointIdentity,
    budget: Duration,
) -> Option<HostServiceSnapshot> {
    let deadline = tokio::time::Instant::now() + budget;
    tokio::time::sleep(Duration::from_millis(300)).await;
    loop {
        if let Ok(snapshot) = get_snapshot(pipe_name, Duration::from_millis(700)).await
            && snapshot.identity_adopted
            && snapshot.endpoint_id == *expected_endpoint_id
        {
            return Some(snapshot);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
