//! @author kongweiguang

#![cfg(windows)]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use crossbeam_channel::unbounded;
use ghostdesk_application::ports::transport::RelayPolicy;
use ghostdesk_desktop::service_host_client::{ConvergenceState, ServiceHostClient};
use ghostdesk_domain::{AccessPolicy, EndpointIdentity};
use ghostdesk_infrastructure::{
    HostAssistAuthModeDto, HostHardwareCodecDto, HostHardwareCodecModeDto, HostServiceAdoptPayload,
    HostServiceConfigPatch, HostServiceRequest, HostServiceResponse, HostServiceSnapshot,
    PatchValue, create_host_control_pipe_server, encode_host_secret_b64, read_host_ipc_frame,
    verify_host_control_pipe_client, write_host_ipc_frame,
};
use tokio::sync::{Notify, oneshot};

fn endpoint(byte: char) -> EndpointIdentity {
    EndpointIdentity::parse(byte.to_string().repeat(64)).expect("endpoint")
}

fn full_config() -> HostServiceConfigPatch {
    let access_policy = AccessPolicy {
        allow_incoming: false,
        ..AccessPolicy::default()
    };
    HostServiceConfigPatch {
        device_name: Some("Converged-PC".to_owned()),
        relay_policy: Some(RelayPolicy::Disabled),
        access_policy: Some(access_policy),
        enable_lan_discovery: Some(false),
        assist_auth_mode: Some(HostAssistAuthModeDto::UnattendedOnly),
        allow_file_transfer: Some(false),
        allow_same_account: Some(false),
        unattended_secret_b64: PatchValue::Set(encode_host_secret_b64(b"unattended-pass")),
        account_session_json: PatchValue::Clear,
        preferred_virtual_display: PatchValue::Set("mtt_vdd".to_owned()),
        preferred_virtual_audio: PatchValue::Set("virtual-mic".to_owned()),
        hardware_codec_enabled: Some(false),
        keep_virtual_displays_on_disconnect: Some(true),
        config_revision: None,
    }
}

fn snapshot(
    endpoint_id: EndpointIdentity,
    revision: u64,
    config: &HostServiceConfigPatch,
) -> HostServiceSnapshot {
    let user_enabled = config.hardware_codec_enabled.unwrap_or(true);
    HostServiceSnapshot {
        endpoint_id,
        direct_addrs: Vec::new(),
        relay_url: None,
        relay_connected: false,
        observed_public_addrs: 0,
        relay_last_error: None,
        host_name: config
            .device_name
            .clone()
            .unwrap_or_else(|| "Converged-PC".to_owned()),
        current_pin: "123456".to_owned(),
        allow_incoming: config
            .access_policy
            .as_ref()
            .is_none_or(|policy| policy.allow_incoming),
        allow_file_transfer: config.allow_file_transfer.unwrap_or(true),
        identity_adopted: true,
        incoming_controllers: Vec::new(),
        hardware_codec: Some(HostHardwareCodecDto {
            mode: if user_enabled {
                HostHardwareCodecModeDto::Active
            } else {
                HostHardwareCodecModeDto::DisabledByUser
            },
            user_enabled,
            hw_encoder: false,
            fault_code_hex: None,
            fault_stage: None,
            fault_reason: None,
            fault_recorded_at_unix: None,
            freshly_tripped_fault: false,
            platform_unsupported: None,
        }),
        config_revision: Some(revision),
        assist_auth_mode: config.assist_auth_mode,
        allow_same_account: config.allow_same_account,
        unattended_password_configured: match &config.unattended_secret_b64 {
            PatchValue::Set(_) => Some(true),
            PatchValue::Clear => Some(false),
            PatchValue::Unchanged => None,
        },
    }
}

fn spawn_sequence<F, Fut>(
    pipe_name: String,
    count: usize,
    mut handler: F,
) -> (
    oneshot::Receiver<()>,
    tokio::task::JoinHandle<Vec<HostServiceRequest>>,
)
where
    F: FnMut(HostServiceRequest, usize) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = HostServiceResponse> + Send + 'static,
{
    let servers = (0..count)
        .map(|index| {
            create_host_control_pipe_server(&pipe_name, index == 0).expect("create test pipe")
        })
        .collect::<Vec<_>>();
    let (ready_tx, ready_rx) = oneshot::channel();
    let join = tokio::spawn(async move {
        let _ = ready_tx.send(());
        let mut recorded = Vec::with_capacity(count);
        for (index, mut server) in servers.into_iter().enumerate() {
            server.connect().await.expect("connect test pipe");
            verify_host_control_pipe_client(&server, true).expect("verify test client");
            let request: HostServiceRequest = read_host_ipc_frame(&mut server)
                .await
                .expect("read test request")
                .expect("request present");
            let response = handler(request.clone(), index).await;
            recorded.push(request);
            write_host_ipc_frame(&mut server, &response)
                .await
                .expect("write test response");
        }
        recorded
    });
    (ready_rx, join)
}

fn client(
    pipe_name: String,
    initial: HostServiceSnapshot,
    expected: EndpointIdentity,
    config: HostServiceConfigPatch,
) -> Arc<ServiceHostClient> {
    client_with_pending(pipe_name, initial, expected, config, None)
}

fn client_with_pending(
    pipe_name: String,
    initial: HostServiceSnapshot,
    expected: EndpointIdentity,
    config: HostServiceConfigPatch,
    pending: Option<HostServiceAdoptPayload>,
) -> Arc<ServiceHostClient> {
    let (tx, _rx) = unbounded();
    ServiceHostClient::from_test_snapshot_with_convergence(
        pipe_name,
        tokio::runtime::Handle::current(),
        initial,
        expected,
        config,
        pending,
        tx,
    )
}

#[tokio::test]
async fn delayed_identity_adopted_snapshot_still_syncs_complete_config_before_ready() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-converge-full-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('a');
    let config = full_config();
    let mut initial = snapshot(expected.clone(), 0, &config);
    initial.host_name = "Stale-Name".to_owned();
    let updated = snapshot(expected.clone(), 1, &config);
    let client = client(pipe_name.clone(), initial.clone(), expected, config.clone());
    client.transition_connected_online(false);

    let initial_for_server = initial.clone();
    let updated_for_server = updated.clone();
    let (ready, join) = spawn_sequence(pipe_name, 3, move |request, index| {
        let initial = initial_for_server.clone();
        let updated = updated_for_server.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(initial))
                }
                (1, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Ok,
                (2, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(updated))
                }
                (_, other) => panic!("unexpected request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("pipe sequence ready");
    assert!(client.refresh_snapshot_now().await);
    let recorded = join.await.expect("join pipe sequence");
    let convergence = client.convergence_snapshot();
    assert!(client.is_online());
    assert_eq!(convergence.state, ConvergenceState::Ready);
    assert_eq!(convergence.desired_config_revision, 1);
    assert_eq!(convergence.synced_config_revision, 1);
    let patch = match &recorded[1] {
        HostServiceRequest::UpdateConfig(patch) => patch,
        other => panic!("expected full UpdateConfig, got {other:?}"),
    };
    let mut expected_patch = config;
    expected_patch.config_revision = Some(1);
    assert_eq!(patch, &expected_patch);
}

#[tokio::test]
async fn adopted_restarting_never_marks_ready_before_identity_and_config_confirm() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-converge-restart-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('b');
    let config = full_config();
    let mut initial = snapshot(expected.clone(), 0, &config);
    initial.identity_adopted = false;
    let mut restarted = initial.clone();
    restarted.identity_adopted = true;
    let updated = snapshot(expected.clone(), 1, &config);
    let client = client_with_pending(
        pipe_name.clone(),
        initial.clone(),
        expected,
        config.clone(),
        Some(HostServiceAdoptPayload {
            node_seed_b64: encode_host_secret_b64(&[0x11; 32]),
            config: config.clone(),
        }),
    );
    let waiting_tx = Arc::new(Mutex::new(None));
    let waiting_rx = {
        let (tx, rx) = oneshot::channel();
        *waiting_tx.lock().expect("waiting sender") = Some(tx);
        rx
    };
    let release = Arc::new(Notify::new());
    let initial_for_server = initial.clone();
    let restarted_for_server = restarted.clone();
    let updated_for_server = updated.clone();
    let waiting_for_server = Arc::clone(&waiting_tx);
    let release_for_server = Arc::clone(&release);
    let (ready, join) = spawn_sequence(pipe_name, 5, move |request, index| {
        let initial = initial_for_server.clone();
        let restarted = restarted_for_server.clone();
        let updated = updated_for_server.clone();
        let waiting = Arc::clone(&waiting_for_server);
        let release = Arc::clone(&release_for_server);
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(initial))
                }
                (1, HostServiceRequest::AdoptAndSync(_)) => HostServiceResponse::AdoptedRestarting,
                (2, HostServiceRequest::GetSnapshot) => {
                    if let Some(tx) = waiting.lock().expect("waiting sender").take() {
                        let _ = tx.send(());
                    }
                    release.notified().await;
                    HostServiceResponse::Snapshot(Box::new(restarted))
                }
                (3, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Ok,
                (4, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(updated))
                }
                (_, other) => panic!("unexpected request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("pipe sequence ready");
    let task_client = Arc::clone(&client);
    let task = tokio::spawn(async move { task_client.refresh_snapshot_now().await });
    tokio::time::timeout(Duration::from_secs(3), waiting_rx)
        .await
        .expect("restart wait reaches snapshot gate")
        .expect("waiting sender");
    assert!(!client.is_online());
    assert!(client.convergence_snapshot().restart_pending);
    let generation = client.connection_generation();
    let transition = client.transition_connected_online(false);
    assert!(
        !transition.changed,
        "temporary disconnect during restart grace period must not alter state"
    );
    assert!(client.convergence_snapshot().restart_pending);
    assert_eq!(client.connection_generation(), generation);
    release.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("restart convergence finishes")
            .expect("join refresh task")
    );
    let _recorded = join.await.expect("join pipe sequence");
    assert!(client.is_online());
    assert!(!client.convergence_snapshot().restart_pending);
}

#[tokio::test]
async fn wrong_endpoint_is_rejected_even_when_identity_adopted() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-converge-endpoint-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('c');
    let config = full_config();
    let initial = snapshot(expected.clone(), 0, &config);
    let wrong = snapshot(endpoint('d'), 0, &config);
    let client = client(pipe_name.clone(), initial, expected, config.clone());
    let wrong_for_server = wrong.clone();
    let (ready, join) = spawn_sequence(pipe_name, 1, move |request, index| {
        let wrong = wrong_for_server.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(wrong))
                }
                (_, other) => panic!("unexpected request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("pipe sequence ready");
    assert!(!client.refresh_snapshot_now().await);
    let recorded = join.await.expect("join pipe sequence");
    assert_eq!(
        recorded.len(),
        1,
        "must not send config after mismatched Endpoint"
    );
    assert!(!client.is_online());
    assert_eq!(
        client.convergence_snapshot().state,
        ConvergenceState::Connected
    );
    assert_eq!(client.convergence_snapshot().synced_config_revision, 0);
}

#[tokio::test]
async fn offline_changes_converge_to_latest_revision_with_full_snapshot() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-converge-offline-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('e');
    let config = full_config();
    let initial = snapshot(expected.clone(), 0, &config);
    let client = client(
        pipe_name.clone(),
        initial.clone(),
        expected.clone(),
        config.clone(),
    );
    client.transition_connected_online(false);

    assert!(
        client
            .update_config(HostServiceConfigPatch {
                device_name: Some("Offline-First".to_owned()),
                ..HostServiceConfigPatch::default()
            })
            .await
            .is_err()
    );
    assert!(
        client
            .update_config(HostServiceConfigPatch {
                device_name: Some("Offline-Latest".to_owned()),
                preferred_virtual_display: PatchValue::Clear,
                keep_virtual_displays_on_disconnect: Some(false),
                ..HostServiceConfigPatch::default()
            })
            .await
            .is_err()
    );
    assert_eq!(client.convergence_snapshot().desired_config_revision, 3);

    let mut latest = config.clone();
    latest.device_name = Some("Offline-Latest".to_owned());
    latest.preferred_virtual_display = PatchValue::Clear;
    latest.keep_virtual_displays_on_disconnect = Some(false);
    let updated = snapshot(expected.clone(), 3, &latest);
    let initial_for_server = initial.clone();
    let updated_for_server = updated.clone();
    let (ready, join) = spawn_sequence(pipe_name, 3, move |request, index| {
        let initial = initial_for_server.clone();
        let updated = updated_for_server.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(initial))
                }
                (1, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Ok,
                (2, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(updated))
                }
                (_, other) => panic!("unexpected request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("pipe sequence ready");
    assert!(client.refresh_snapshot_now().await);
    let recorded = join.await.expect("join pipe sequence");
    let patch = match &recorded[1] {
        HostServiceRequest::UpdateConfig(patch) => patch,
        other => panic!("expected full UpdateConfig, got {other:?}"),
    };
    let mut expected_patch = latest;
    expected_patch.config_revision = Some(3);
    assert_eq!(patch, &expected_patch);
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().synced_config_revision, 3);
}

#[tokio::test]
async fn endpoint_mismatch_blocks_subsequent_config_push_and_never_leaks_credentials() {
    use ghostdesk_desktop::runtime::WindowCommand;

    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-a01-endpoint-leak-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('a');
    let wrong_ep = endpoint('b');
    let config = full_config();
    let snap_a_0 = snapshot(expected.clone(), 0, &config);
    let snap_a_1 = snapshot(expected.clone(), 1, &config);
    let snap_b = snapshot(wrong_ep, 1, &config);

    let (tx, rx) = unbounded();
    let client = ServiceHostClient::from_test_snapshot_with_convergence(
        pipe_name.clone(),
        tokio::runtime::Handle::current(),
        snap_a_0.clone(),
        expected.clone(),
        config.clone(),
        None,
        tx,
    );
    client.transition_connected_online(false);

    let a0 = snap_a_0.clone();
    let a1 = snap_a_1.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 3, move |request, index| {
        let a0 = a0.clone();
        let a1 = a1.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(a0)),
                (1, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Ok,
                (2, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(a1)),
                (_, other) => panic!("unexpected initial A request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("initial A pipe ready");
    assert!(client.refresh_snapshot_now().await);
    let _ = join.await.expect("join initial A");
    assert!(client.is_online());

    let b_poll = snap_b.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 1, move |request, index| {
        let b = b_poll.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(b)),
                (_, other) => panic!("unexpected mismatch poll #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("mismatch poll pipe ready");
    assert!(!client.refresh_snapshot_now().await);
    let recorded = join.await.expect("join mismatch poll");
    assert_eq!(recorded.len(), 1);
    assert!(!client.is_online());

    let b_upd = snap_b.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 1, move |request, index| {
        let b = b_upd.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(b)),
                (_, other) => panic!("must never send {other:?} to wrong service B"),
            }
        }
    });
    ready.await.expect("update_config mismatch pipe ready");
    let secret_patch_1 = HostServiceConfigPatch {
        unattended_secret_b64: PatchValue::Set(encode_host_secret_b64(b"leaked-secret-1")),
        ..HostServiceConfigPatch::default()
    };
    let err = client
        .update_config(secret_patch_1)
        .await
        .expect_err("update_config must return error when Endpoint does not match");
    assert!(err.contains("does not match"), "{err}");
    let recorded = join.await.expect("join update_config mismatch");
    assert_eq!(recorded.len(), 1);
    assert!(!client.is_online());

    while rx.try_recv().is_ok() {}
    let b_push = snap_b.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 1, move |request, index| {
        let b = b_push.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(b)),
                (_, other) => {
                    panic!("push_config_async must never send {other:?} to wrong service B")
                }
            }
        }
    });
    ready.await.expect("push_config_async mismatch pipe ready");
    client.push_config_async(HostServiceConfigPatch {
        unattended_secret_b64: PatchValue::Set(encode_host_secret_b64(b"leaked-secret-2")),
        ..HostServiceConfigPatch::default()
    });
    let recorded = join.await.expect("join push_config_async mismatch");
    assert_eq!(recorded.len(), 1);
    assert!(!client.is_online());

    let sync_result = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            while let Ok(cmd) = rx.try_recv() {
                if let WindowCommand::ConfigSyncResult { result, .. } = cmd {
                    return result;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("ConfigSyncResult arrives");
    assert!(sync_result.is_err());
    assert!(!client.is_online());

    let mut final_cfg = config;
    final_cfg.unattended_secret_b64 = PatchValue::Set(encode_host_secret_b64(b"leaked-secret-2"));
    let snap_a_3 = snapshot(expected, 3, &final_cfg);
    let a1_recover = snap_a_1;
    let a3_recover = snap_a_3;
    let (ready, join) = spawn_sequence(pipe_name, 3, move |request, index| {
        let a1 = a1_recover.clone();
        let a3 = a3_recover.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(a1)),
                (1, HostServiceRequest::UpdateConfig(patch)) => {
                    assert_eq!(patch.config_revision, Some(3));
                    assert_eq!(
                        patch.unattended_secret_b64,
                        PatchValue::Set(encode_host_secret_b64(b"leaked-secret-2"))
                    );
                    HostServiceResponse::Ok
                }
                (2, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(a3)),
                (_, other) => panic!("unexpected recovery A request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("recovery A pipe ready");
    assert!(client.refresh_snapshot_now().await);
    let _ = join.await.expect("join recovery A");
    assert!(client.is_online());
}

#[tokio::test]
async fn persistent_rejection_preserves_exponential_backoff_across_polls() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-a08-backoff-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('k');
    let config = full_config();
    let stale_server = snapshot(expected.clone(), 0, &config);
    let client = client(pipe_name.clone(), stale_server.clone(), expected, config);

    let s1 = stale_server.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 2, move |request, index| {
        let s1 = s1.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s1)),
                (1, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Error {
                    message: "persistent rejection".to_owned(),
                },
                (_, other) => panic!("unexpected poll 1 request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("poll 1 pipe ready");
    assert!(client.refresh_snapshot_now().await);
    let recorded1 = join.await.expect("join poll 1");
    assert_eq!(recorded1.len(), 2);
    assert!(!client.is_online());

    let s2 = stale_server.clone();
    let (ready, join) = spawn_sequence(pipe_name, 2, move |request, index| {
        let s2 = s2.clone();
        async move {
            match (index, request) {
                (0 | 1, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(s2))
                }
                (_, other) => panic!("must not send {other:?} during backoff window"),
            }
        }
    });
    ready.await.expect("backoff polls pipe ready");
    assert!(client.refresh_snapshot_now().await);
    assert!(client.refresh_snapshot_now().await);
    let recorded2 = join.await.expect("join backoff polls");
    assert_eq!(recorded2.len(), 2);
    assert!(
        recorded2
            .iter()
            .all(|req| matches!(req, HostServiceRequest::GetSnapshot))
    );
    assert!(!client.is_online());
}

#[tokio::test]
async fn whitespace_unattended_secret_patch_normalizes_to_clear_without_convergence_deadlock() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-whitespace-clear-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('s');
    let mut initial_cfg = full_config();
    initial_cfg.unattended_secret_b64 = PatchValue::Set("  ".to_owned());

    let mut cleared_cfg = full_config();
    cleared_cfg.unattended_secret_b64 = PatchValue::Clear;

    let mut initial_snap = snapshot(expected.clone(), 0, &cleared_cfg);
    initial_snap.unattended_password_configured = Some(true);
    let snap_rev1 = snapshot(expected.clone(), 1, &cleared_cfg);
    let snap_rev2 = snapshot(expected.clone(), 2, &cleared_cfg);

    let client = client(
        pipe_name.clone(),
        initial_snap.clone(),
        expected,
        initial_cfg,
    );
    client.transition_connected_online(false);

    let s0 = initial_snap;
    let s1 = snap_rev1.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 3, move |request, index| {
        let s0 = s0.clone();
        let s1 = s1.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s0)),
                (1, HostServiceRequest::UpdateConfig(patch)) => {
                    assert_eq!(patch.config_revision, Some(1));
                    assert_eq!(patch.unattended_secret_b64, PatchValue::Clear);
                    HostServiceResponse::Ok
                }
                (2, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s1)),
                (_, other) => panic!("unexpected init whitespace request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("init whitespace pipe ready");
    assert!(client.refresh_snapshot_now().await);
    join.await.expect("join init whitespace");
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().desired_config_revision, 1);
    assert_eq!(client.convergence_snapshot().synced_config_revision, 1);

    let s2 = snap_rev2.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 2, move |request, index| {
        let s2 = s2.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::UpdateConfig(patch)) => {
                    assert_eq!(patch.config_revision, Some(2));
                    assert_eq!(patch.unattended_secret_b64, PatchValue::Clear);
                    HostServiceResponse::Ok
                }
                (1, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s2)),
                (_, other) => panic!("unexpected strong whitespace request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("strong whitespace pipe ready");
    client
        .update_unattended_config_strong(HostServiceConfigPatch {
            unattended_secret_b64: PatchValue::Set(" \t ".to_owned()),
            ..HostServiceConfigPatch::default()
        })
        .await
        .expect("strong whitespace secret converges as Clear");
    join.await.expect("join strong whitespace");
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().desired_config_revision, 2);
    assert_eq!(client.convergence_snapshot().synced_config_revision, 2);

    let s2_poll = snap_rev2;
    let (ready, join) = spawn_sequence(pipe_name, 1, move |request, index| {
        let s2 = s2_poll.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s2)),
                (_, other) => panic!("deadlock-free steady-state poll should not send {other:?}"),
            }
        }
    });
    ready.await.expect("steady whitespace poll pipe ready");
    assert!(client.refresh_snapshot_now().await);
    let recorded = join.await.expect("join steady whitespace poll");
    assert_eq!(recorded.len(), 1);
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().state, ConvergenceState::Ready);
}

#[tokio::test]
async fn same_revision_config_drift_revokes_ready_on_fast_path_and_resyncs() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-same-rev-drift-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('d');
    let config = full_config();
    let initial = snapshot(expected.clone(), 0, &config);
    let converged = snapshot(expected.clone(), 1, &config);
    let mut drifted = converged.clone();
    drifted.host_name = "Drifted-By-Service".to_owned();
    drifted.allow_incoming = true;

    let client = client(pipe_name.clone(), initial.clone(), expected, config);
    client.transition_connected_online(false);

    let s0 = initial;
    let s1 = converged.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 3, move |request, index| {
        let s0 = s0.clone();
        let s1 = s1.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s0)),
                (1, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Ok,
                (2, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s1)),
                (_, other) => panic!("unexpected setup drift request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("setup drift pipe ready");
    assert!(client.refresh_snapshot_now().await);
    join.await.expect("join setup drift");
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().state, ConvergenceState::Ready);
    assert_eq!(client.convergence_snapshot().synced_config_revision, 1);

    let d1 = drifted.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 2, move |request, index| {
        let d1 = d1.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(d1)),
                (1, HostServiceRequest::UpdateConfig(patch)) => {
                    assert_eq!(patch.config_revision, Some(1));
                    HostServiceResponse::Error {
                        message: "simulated drift resync failure".to_owned(),
                    }
                }
                (_, other) => panic!("unexpected drift fail request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("drift fail pipe ready");
    assert!(client.refresh_snapshot_now().await);
    let recorded = join.await.expect("join drift fail");
    assert_eq!(recorded.len(), 2);
    assert!(
        !client.is_online(),
        "Ready must be withdrawn after same-revision config drift"
    );
    let snap_after_drift = client.convergence_snapshot();
    assert_eq!(snap_after_drift.state, ConvergenceState::IdentityVerified);
    assert_eq!(snap_after_drift.synced_config_revision, 0);

    let d2 = drifted;
    let s1_recover = converged;
    let (ready, join) = spawn_sequence(pipe_name, 3, move |request, index| {
        let d2 = d2.clone();
        let s1 = s1_recover.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(d2)),
                (1, HostServiceRequest::UpdateConfig(patch)) => {
                    assert_eq!(patch.config_revision, Some(1));
                    HostServiceResponse::Ok
                }
                (2, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s1)),
                (_, other) => panic!("unexpected drift recover request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("drift recover pipe ready");
    client
        .retry_connect_await()
        .await
        .expect("drift recovery succeeds");
    join.await.expect("join drift recover");
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().state, ConvergenceState::Ready);
    assert_eq!(client.convergence_snapshot().synced_config_revision, 1);
}

#[tokio::test]
async fn stale_poll_before_endpoint_rejected_or_reconnect_cannot_overwrite_newer_state() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-p0-01-poll-race-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('a');
    let wrong_ep = endpoint('b');
    let config = full_config();
    let snap_a = snapshot(expected.clone(), 1, &config);
    let mut stale_poll_a = snap_a.clone();
    stale_poll_a.host_name = "Stale-Poll-A".to_owned();
    let snap_b = snapshot(wrong_ep, 1, &config);

    let (tx, _rx) = unbounded();
    let client = ServiceHostClient::from_test_snapshot_with_convergence(
        pipe_name.clone(),
        tokio::runtime::Handle::current(),
        snap_a.clone(),
        expected.clone(),
        config.clone(),
        None,
        tx,
    );

    let s1 = snap_a.clone();
    let (ready, join) = spawn_sequence(pipe_name.clone(), 3, move |request, index| {
        let s1 = s1.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s1)),
                (1, HostServiceRequest::UpdateConfig(_)) => HostServiceResponse::Ok,
                (2, HostServiceRequest::GetSnapshot) => HostServiceResponse::Snapshot(Box::new(s1)),
                (_, other) => panic!("unexpected setup request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("setup pipe ready");
    assert!(client.refresh_snapshot_now().await);
    join.await.expect("join setup");
    assert!(client.is_online());

    let mut server_0 = create_host_control_pipe_server(&pipe_name, true).expect("pipe 0");
    let (poll_entered_tx, poll_entered_rx) = oneshot::channel::<()>();
    let release_poll = Arc::new(Notify::new());
    let release_poll_srv = Arc::clone(&release_poll);
    let stale_poll_srv = stale_poll_a.clone();
    let srv_0 = tokio::spawn(async move {
        server_0.connect().await.expect("connect pipe 0");
        verify_host_control_pipe_client(&server_0, true).expect("verify client 0");
        let req: HostServiceRequest = read_host_ipc_frame(&mut server_0)
            .await
            .expect("read req 0")
            .expect("req 0 present");
        assert!(matches!(req, HostServiceRequest::GetSnapshot));
        let _ = poll_entered_tx.send(());
        release_poll_srv.notified().await;
        write_host_ipc_frame(
            &mut server_0,
            &HostServiceResponse::Snapshot(Box::new(stale_poll_srv)),
        )
        .await
        .expect("write stale poll 0");
    });

    let poll_client = Arc::clone(&client);
    let poll_task = tokio::spawn(async move { poll_client.refresh_snapshot_now().await });
    tokio::time::timeout(Duration::from_secs(3), poll_entered_rx)
        .await
        .expect("poll reaches pipe 0")
        .expect("poll entered tx");

    let snap_b_srv = snap_b.clone();
    let mut server_1 = create_host_control_pipe_server(&pipe_name, false).expect("pipe 1");
    let (ready_1_tx, ready_1_rx) = oneshot::channel::<()>();
    let srv_1 = tokio::spawn(async move {
        let _ = ready_1_tx.send(());
        server_1.connect().await.expect("connect pipe 1");
        verify_host_control_pipe_client(&server_1, true).expect("verify client 1");
        let req: HostServiceRequest = read_host_ipc_frame(&mut server_1)
            .await
            .expect("read req 1")
            .expect("req 1 present");
        assert!(matches!(req, HostServiceRequest::GetSnapshot));
        write_host_ipc_frame(
            &mut server_1,
            &HostServiceResponse::Snapshot(Box::new(snap_b_srv)),
        )
        .await
        .expect("write snap_b 1");
    });
    ready_1_rx.await.expect("mismatch pipe 1 ready");
    let err = client
        .retry_connect_await()
        .await
        .expect_err("wrong endpoint must fail retry_connect_await");
    assert!(err.contains("does not match"), "{err}");
    srv_1.await.expect("join mismatch pipe 1");
    assert!(!client.is_online());

    release_poll.notify_one();
    let poll_ok = tokio::time::timeout(Duration::from_secs(3), poll_task)
        .await
        .expect("stale poll finishes")
        .expect("join stale poll");
    srv_0.await.expect("join server 0");
    assert!(
        !poll_ok,
        "stale poll during endpoint_rejected must not return online"
    );
    assert!(
        !client.is_online(),
        "stale poll must never clear endpoint_rejected to restore online state"
    );
    assert_ne!(
        client.snapshot().host_name,
        "Stale-Poll-A",
        "stale poll must never overwrite cached snapshot"
    );

    let snap_b_check = snap_b;
    let mut server_2 = create_host_control_pipe_server(&pipe_name, false).expect("pipe 2");
    let (ready_2_tx, ready_2_rx) = oneshot::channel::<()>();
    let srv_2 = tokio::spawn(async move {
        let _ = ready_2_tx.send(());
        server_2.connect().await.expect("connect pipe 2");
        verify_host_control_pipe_client(&server_2, true).expect("verify client 2");
        let req: HostServiceRequest = read_host_ipc_frame(&mut server_2)
            .await
            .expect("read req 2")
            .expect("req 2 present");
        assert!(
            matches!(req, HostServiceRequest::GetSnapshot),
            "must not send {req:?} while endpoint_rejected is active"
        );
        write_host_ipc_frame(
            &mut server_2,
            &HostServiceResponse::Snapshot(Box::new(snap_b_check)),
        )
        .await
        .expect("write snap_b 2");
    });
    ready_2_rx.await.expect("check pipe 2 ready");
    assert!(
        client
            .update_config(HostServiceConfigPatch {
                device_name: Some("Must-Not-Send".to_owned()),
                ..HostServiceConfigPatch::default()
            })
            .await
            .is_err()
    );
    srv_2.await.expect("join check pipe 2");

    let mut server_err = create_host_control_pipe_server(&pipe_name, false).expect("pipe err");
    let (err_entered_tx, err_entered_rx) = oneshot::channel::<()>();
    let release_err = Arc::new(Notify::new());
    let release_err_srv = Arc::clone(&release_err);
    let srv_err = tokio::spawn(async move {
        server_err.connect().await.expect("connect pipe err");
        verify_host_control_pipe_client(&server_err, true).expect("verify client err");
        let _req: HostServiceRequest = read_host_ipc_frame(&mut server_err)
            .await
            .expect("read req err")
            .expect("req err present");
        let _ = err_entered_tx.send(());
        release_err_srv.notified().await;
        drop(server_err);
    });

    let err_poll_client = Arc::clone(&client);
    let err_poll_task = tokio::spawn(async move { err_poll_client.refresh_snapshot_now().await });
    tokio::time::timeout(Duration::from_secs(3), err_entered_rx)
        .await
        .expect("err poll reaches pipe")
        .expect("err entered tx");

    client.transition_connected_online(false);
    client.transition_connected_online(true);
    let new_gen = client.connection_generation();
    assert!(client.is_transport_connected());

    release_err.notify_one();
    assert!(
        !tokio::time::timeout(Duration::from_secs(3), err_poll_task)
            .await
            .expect("err poll finishes")
            .expect("join err poll")
    );
    srv_err.await.expect("join srv err");
    assert_eq!(client.connection_generation(), new_gen);
    assert!(
        client.is_transport_connected(),
        "in-flight poll failure from before reconnect must never mark the new connection generation offline"
    );
}

#[tokio::test]
async fn adopt_pending_bumps_desired_revision_above_service_revision_before_adopt_and_sync() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-p1-01-adopt-rev-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('m');
    let config = full_config();
    let mut initial = snapshot(expected.clone(), 5, &config);
    initial.identity_adopted = false;
    let mut restarted = initial.clone();
    restarted.identity_adopted = true;
    let updated = snapshot(expected.clone(), 6, &config);

    let client = client_with_pending(
        pipe_name.clone(),
        initial.clone(),
        expected,
        config.clone(),
        Some(HostServiceAdoptPayload {
            node_seed_b64: encode_host_secret_b64(&[0x22; 32]),
            config: config.clone(),
        }),
    );
    assert_eq!(client.convergence_snapshot().desired_config_revision, 1);

    let s_init = initial;
    let s_restarted = restarted;
    let s_updated = updated;
    let (ready, join) = spawn_sequence(pipe_name, 5, move |request, index| {
        let s_init = s_init.clone();
        let s_restarted = s_restarted.clone();
        let s_updated = s_updated.clone();
        async move {
            match (index, request) {
                (0, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(s_init))
                }
                (1, HostServiceRequest::AdoptAndSync(payload)) => {
                    assert_eq!(
                        payload.config.config_revision,
                        Some(6),
                        "AdoptAndSync must first raise expected revision above the service's current rev 5"
                    );
                    HostServiceResponse::AdoptedRestarting
                }
                (2, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(s_restarted))
                }
                (3, HostServiceRequest::UpdateConfig(patch)) => {
                    assert_eq!(patch.config_revision, Some(6));
                    HostServiceResponse::Ok
                }
                (4, HostServiceRequest::GetSnapshot) => {
                    HostServiceResponse::Snapshot(Box::new(s_updated))
                }
                (_, other) => panic!("unexpected adopt-rev request #{index}: {other:?}"),
            }
        }
    });
    ready.await.expect("adopt-rev pipe ready");
    assert!(client.refresh_snapshot_now().await);
    join.await.expect("join adopt-rev");
    assert!(client.is_online());
    assert_eq!(client.convergence_snapshot().synced_config_revision, 6);
}

#[tokio::test]
async fn adopt_pending_against_legacy_v0_1_29_host_converts_clear_to_empty_string() {
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-p1-08-legacy-adopt-{}",
        uuid::Uuid::new_v4()
    );
    let expected = endpoint('n');
    let mut config = full_config();
    config.unattended_secret_b64 = PatchValue::Clear;
    config.account_session_json = PatchValue::Clear;
    config.preferred_virtual_display = PatchValue::Clear;
    config.preferred_virtual_audio = PatchValue::Clear;

    let legacy_unadopted = HostServiceSnapshot {
        endpoint_id: expected.clone(),
        direct_addrs: Vec::new(),
        relay_url: None,
        relay_connected: false,
        observed_public_addrs: 0,
        relay_last_error: None,
        host_name: "Legacy-PreAdopt".to_owned(),
        current_pin: "123456".to_owned(),
        allow_incoming: true,
        allow_file_transfer: true,
        identity_adopted: false,
        incoming_controllers: Vec::new(),
        hardware_codec: None,
        config_revision: None,
        assist_auth_mode: None,
        allow_same_account: None,
        unattended_password_configured: None,
    };
    let mut legacy_adopted = legacy_unadopted.clone();
    legacy_adopted.identity_adopted = true;
    legacy_adopted.host_name = "Converged-PC".to_owned();
    legacy_adopted.allow_incoming = false;
    legacy_adopted.allow_file_transfer = false;

    let (tx, _rx) = unbounded();
    let client = ServiceHostClient::from_test_snapshot_with_legacy_fallback_convergence(
        pipe_name.clone(),
        tokio::runtime::Handle::current(),
        legacy_unadopted.clone(),
        expected,
        config.clone(),
        Some(HostServiceAdoptPayload {
            node_seed_b64: encode_host_secret_b64(&[0x33; 32]),
            config,
        }),
        tx,
    );

    let servers = (0..4)
        .map(|index| {
            create_host_control_pipe_server(&pipe_name, index == 0).expect("create legacy pipe")
        })
        .collect::<Vec<_>>();
    let (ready_tx, ready_rx) = oneshot::channel();
    let join = tokio::spawn(async move {
        let _ = ready_tx.send(());
        for (idx, mut server) in servers.into_iter().enumerate() {
            server.connect().await.expect("connect legacy adopt pipe");
            verify_host_control_pipe_client(&server, true).expect("verify legacy adopt client");
            let mut len_buf = [0u8; 4];
            tokio::io::AsyncReadExt::read_exact(&mut server, &mut len_buf)
                .await
                .expect("read frame len");
            let len = u32::from_le_bytes(len_buf) as usize;
            let mut body = vec![0u8; len];
            tokio::io::AsyncReadExt::read_exact(&mut server, &mut body)
                .await
                .expect("read frame body");
            let json: serde_json::Value = serde_json::from_slice(&body).expect("parse raw json");
            let resp = match (idx, json.get("op").and_then(|v| v.as_str())) {
                (0, Some("get_snapshot")) => {
                    HostServiceResponse::Snapshot(Box::new(legacy_unadopted.clone()))
                }
                (1, Some("adopt_and_sync")) => {
                    let cfg = json.get("config").expect("adopt config");
                    assert_eq!(
                        cfg.get("unattended_secret_b64"),
                        Some(&serde_json::Value::String(String::new()))
                    );
                    assert_eq!(
                        cfg.get("account_session_json"),
                        Some(&serde_json::Value::String(String::new()))
                    );
                    assert_eq!(
                        cfg.get("preferred_virtual_display"),
                        Some(&serde_json::Value::String(String::new()))
                    );
                    assert_eq!(
                        cfg.get("preferred_virtual_audio"),
                        Some(&serde_json::Value::String(String::new()))
                    );
                    HostServiceResponse::Snapshot(Box::new(legacy_adopted.clone()))
                }
                (2, Some("update_config")) => HostServiceResponse::Ok,
                (3, Some("get_snapshot")) => {
                    HostServiceResponse::Snapshot(Box::new(legacy_adopted.clone()))
                }
                (other_idx, other_op) => {
                    panic!("unexpected legacy adopt request #{other_idx}: {other_op:?}")
                }
            };
            write_host_ipc_frame(&mut server, &resp)
                .await
                .expect("write legacy adopt resp");
        }
    });

    ready_rx.await.expect("legacy adopt pipe ready");
    assert!(client.refresh_snapshot_now().await);
    join.await.expect("join legacy adopt server");
    assert!(client.is_online());
}
