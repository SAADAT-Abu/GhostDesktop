//! @author kongweiguang

use ghostdesk_domain::EndpointIdentity;
use ghostdesk_infrastructure::{HostServiceConfigPatch, HostServiceSnapshot};

use super::*;

fn make_client() -> (tokio::runtime::Runtime, std::sync::Arc<ServiceHostClient>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let ep = EndpointIdentity::parse("d".repeat(64)).expect("ep");
    let snap = HostServiceSnapshot {
        endpoint_id: ep.clone(),
        direct_addrs: Vec::new(),
        relay_url: None,
        relay_connected: false,
        observed_public_addrs: 0,
        relay_last_error: None,
        host_name: "Floor-Test".to_owned(),
        current_pin: "123456".to_owned(),
        allow_incoming: true,
        allow_file_transfer: true,
        identity_adopted: true,
        incoming_controllers: Vec::new(),
        hardware_codec: None,
        config_revision: Some(1),
        assist_auth_mode: None,
        allow_same_account: None,
        unattended_password_configured: None,
    };
    let (tx, _rx) = crossbeam_channel::unbounded();
    let client = ServiceHostClient::from_test_snapshot_with_convergence(
        r"\\.\pipe\ghostdesk-unit-floor".to_owned(),
        rt.handle().clone(),
        snap,
        ep,
        HostServiceConfigPatch::default(),
        None,
        tx,
    );
    (rt, client)
}

#[test]
fn bump_desired_revision_floor_skips_disconnected_restarting_and_rejected_states() {
    let (_rt, client) = make_client();
    let baseline = client.convergence_snapshot().desired_config_revision;
    assert!(baseline < 100);

    client.transition_connected_online(false);
    assert_eq!(
        client.convergence_snapshot().state,
        ConvergenceState::Disconnected
    );
    client.bump_desired_revision_floor(100);
    let after_disconnected = client.convergence_snapshot();
    assert_eq!(after_disconnected.state, ConvergenceState::Disconnected);
    assert_eq!(after_disconnected.desired_config_revision, baseline);

    client.transition_connected_online(true);
    {
        let mut conn = lock_unpoison(&client.connected_online);
        conn.state = ConvergenceState::IdentityVerified;
        conn.restart_pending = true;
    }
    client.bump_desired_revision_floor(100);
    assert_eq!(
        client.convergence_snapshot().desired_config_revision,
        baseline
    );

    {
        let mut conn = lock_unpoison(&client.connected_online);
        conn.restart_pending = false;
        conn.endpoint_rejected = true;
    }
    client.bump_desired_revision_floor(100);
    assert_eq!(
        client.convergence_snapshot().desired_config_revision,
        baseline
    );

    {
        let mut conn = lock_unpoison(&client.connected_online);
        conn.endpoint_rejected = false;
        conn.state = ConvergenceState::Connected;
    }
    client.bump_desired_revision_floor(100);
    let after_healthy = client.convergence_snapshot();
    assert_eq!(after_healthy.state, ConvergenceState::IdentityVerified);
    assert_eq!(after_healthy.desired_config_revision, 100);
}
