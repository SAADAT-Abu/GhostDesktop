//! @author kongweiguang

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ghostdesk_application::{
    DefaultHostAuthVerifier, HostSessionConfig, HostSessionOrchestrator,
    ports::{storage::AppSettings, storage::SecretVault, transport::RelayPolicy},
};
use ghostdesk_desktop::{
    account_sync::{AccountSyncInit, AccountSyncManager},
    runtime::load_vault_service_secrets,
    service_host_client::ServiceHostClient,
};
use ghostdesk_domain::{AccessMode, AccessPolicy, DeviceOs, EndpointIdentity, StreamProfile};
use ghostdesk_infrastructure::{
    DataDirLayout, EncryptedSecretVault, LocalSealedKeyFileProvider, PatchValue,
    SqliteDeviceRepository, TomlSettingsStore,
};
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, oneshot},
};

async fn build_account_manager_with_orchestrator(
    dir: &std::path::Path,
) -> (Arc<AccountSyncManager>, Arc<HostSessionOrchestrator>) {
    build_account_manager_with_service(dir, None).await
}

async fn build_account_manager_with_service(
    dir: &std::path::Path,
    service_host: Option<Arc<ServiceHostClient>>,
) -> (Arc<AccountSyncManager>, Arc<HostSessionOrchestrator>) {
    let layout = DataDirLayout::from_root(dir.to_path_buf()).expect("layout");
    let vault = Arc::new(EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        )),
    ));
    let device_repo =
        Arc::new(SqliteDeviceRepository::open(layout.devices_db_path()).expect("device repo"));
    let settings_store = Arc::new(TomlSettingsStore::from_layout(&layout));
    let cached_settings = Arc::new(Mutex::new(AppSettings::default()));
    let endpoint = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("bind loopback endpoint"),
    );
    let orchestrator = Arc::new(
        HostSessionOrchestrator::new(
            AccessPolicy::default(),
            HostSessionConfig {
                host_name: "Desktop-Test".to_owned(),
                host_os: DeviceOs::Windows,
                capabilities: Default::default(),
                displays: Vec::new(),
                default_profile: StreamProfile::balanced(),
            },
            Arc::new(DefaultHostAuthVerifier),
            None,
        )
        .expect("create HostSessionOrchestrator"),
    );
    let manager = AccountSyncManager::new(AccountSyncInit {
        runtime_handle: tokio::runtime::Handle::current(),
        vault,
        device_repo,
        settings_store,
        cached_settings,
        endpoint,
        host_orchestrator: Arc::clone(&orchestrator),
        initial_policy: AccessPolicy::default(),
        allow_same_account: true,
        device_name: "Desktop-Test".to_owned(),
        service_host,
    })
    .expect("create AccountSyncManager");
    (manager, orchestrator)
}

async fn build_account_manager(dir: &std::path::Path) -> Arc<AccountSyncManager> {
    build_account_manager_with_orchestrator(dir).await.0
}

fn device_view_json(endpoint_id: &str, name: &str) -> String {
    format!(
        r#"{{"endpoint_id":"{endpoint_id}","name":"{name}","os":"windows","role":"host","favorite":false,"wol_mac":null,"wol_broadcast":null,"relay_url":null,"direct_addrs":[],"last_seen_at":"2026-01-01T00:00:00Z","online":true}}"#
    )
}

fn devices_response_json(devices: &[(&str, &str)]) -> String {
    let items = devices
        .iter()
        .map(|(endpoint_id, name)| device_view_json(endpoint_id, name))
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"devices":[{items}],"controller_endpoint_ids":[]}}"#)
}

fn login_response_json(token: &str, username: &str) -> String {
    format!(
        r#"{{"token":"{token}","expires_at":"2099-01-01T00:00:00Z","user":{{"id":"u-{username}","username":"{username}"}}}}"#
    )
}

fn policy_has_trusted_peer(orchestrator: &HostSessionOrchestrator, endpoint_id: &str) -> bool {
    let Ok(endpoint) = EndpointIdentity::parse(endpoint_id) else {
        return false;
    };
    orchestrator
        .access_policy()
        .trusted_peers
        .iter()
        .any(|record| record.peer_endpoint == endpoint && !record.revoked)
}

async fn read_request_line(stream: &mut TcpStream) -> String {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk).await.expect("read req");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

async fn write_json(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await.expect("write resp");
}

#[cfg(windows)]
fn spawn_account_http_server(
    listener: TcpListener,
    username: String,
    token: String,
    devices_json: String,
    delete_gate: Option<(oneshot::Sender<()>, Arc<Notify>)>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut delete_gate = delete_gate;
        loop {
            let (mut stream, _) = listener.accept().await.expect("accept account http");
            let line = read_request_line(&mut stream).await;
            if line.starts_with("POST /api/v1/auth/login") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &login_response_json(&token, &username),
                )
                .await;
            } else if line.starts_with("GET /api/v1/health") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"status":"ok","version":"0.1.29","relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open"}"#,
                )
                .await;
            } else if line.starts_with("POST /api/v1/devices") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &device_view_json("register-http", "Desktop-Test"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/devices") {
                write_json(&mut stream, "200 OK", &devices_json).await;
            } else if line.starts_with("DELETE /api/v1/devices/") {
                if let Some((entered_tx, release)) = delete_gate.take() {
                    let _ = entered_tx.send(());
                    release.notified().await;
                }
                write_json(&mut stream, "200 OK", "{}").await;
            } else if line.starts_with("POST /api/v1/auth/logout") {
                write_json(&mut stream, "200 OK", "{}").await;
            } else {
                write_json(&mut stream, "404 Not Found", "{}").await;
            }
        }
    })
}

#[cfg(windows)]
fn spawn_service_request_recorder(
    pipe_name: String,
    snapshot: ghostdesk_infrastructure::HostServiceSnapshot,
) -> (
    Arc<Mutex<Vec<ghostdesk_infrastructure::HostServiceRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    use ghostdesk_infrastructure::{
        HostServiceRequest, HostServiceResponse, create_host_control_pipe_server,
        read_host_ipc_frame, verify_host_control_pipe_client, write_host_ipc_frame,
    };

    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let mut server = create_host_control_pipe_server(&pipe_name, true).expect("create test pipe");
    let join = tokio::spawn(async move {
        loop {
            server.connect().await.expect("connect test pipe");
            verify_host_control_pipe_client(&server, true).expect("verify test client");
            let request: HostServiceRequest = read_host_ipc_frame(&mut server)
                .await
                .expect("read test request")
                .expect("request present");
            recorded
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(request.clone());
            let response = match request {
                HostServiceRequest::GetSnapshot => {
                    HostServiceResponse::Snapshot(Box::new(snapshot.clone()))
                }
                HostServiceRequest::UpdateConfig(_) => HostServiceResponse::Error {
                    message: "test recorder stops convergence".to_owned(),
                },
                HostServiceRequest::ClearCloudSession => HostServiceResponse::Ok,
                other => HostServiceResponse::Error {
                    message: format!("unexpected test request: {other:?}"),
                },
            };
            write_host_ipc_frame(&mut server, &response)
                .await
                .expect("write test response");
            server = create_host_control_pipe_server(&pipe_name, false).expect("next test pipe");
        }
    });
    (requests, join)
}

#[cfg(windows)]
fn service_request_sets_token(
    request: &ghostdesk_infrastructure::HostServiceRequest,
    token: &str,
) -> bool {
    match request {
        ghostdesk_infrastructure::HostServiceRequest::UpdateConfig(patch) => matches!(
            &patch.account_session_json,
            PatchValue::Set(json) if json.contains(token)
        ),
        _ => false,
    }
}

#[cfg(windows)]
fn service_request_clears_account_session(
    request: &ghostdesk_infrastructure::HostServiceRequest,
) -> bool {
    match request {
        ghostdesk_infrastructure::HostServiceRequest::ClearCloudSession => true,
        ghostdesk_infrastructure::HostServiceRequest::UpdateConfig(patch) => {
            matches!(patch.account_session_json, PatchValue::Clear)
        }
        _ => false,
    }
}

#[cfg(windows)]
async fn wait_for_service_request_index(
    requests: &Arc<Mutex<Vec<ghostdesk_infrastructure::HostServiceRequest>>>,
    predicate: impl Fn(&ghostdesk_infrastructure::HostServiceRequest) -> bool,
) -> usize {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let index = {
                let recorded = requests.lock().unwrap_or_else(|p| p.into_inner());
                recorded.iter().position(&predicate)
            };
            if let Some(index) = index {
                break index;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for service request")
}

#[tokio::test]
async fn logout_marker_bootstrap_loads_clear_instead_of_set() {
    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let vault = EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        )),
    );
    vault
        .store_secret("ghostdesk/account/session/v1", br#"{"state":"logged_out"}"#)
        .await
        .expect("seed logout marker");

    let loaded = load_vault_service_secrets(&vault).await;

    assert!(loaded.account_session_json.is_none());
    assert!(
        matches!(loaded.account_session_patch, PatchValue::Clear),
        "logout tombstone must translate to PatchValue::Clear, got {:?}",
        loaded.account_session_patch
    );
}

#[tokio::test]
async fn stale_restore_unauthorized_cannot_wipe_newer_logged_in_session() {
    let dir = tempdir().expect("tempdir");
    let mgr = build_account_manager(dir.path()).await;

    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind A");
    let url_a = format!("http://{}", listener_a.local_addr().expect("addr A"));
    let (me_entered_tx, me_entered_rx) = oneshot::channel::<()>();
    let release_me = Arc::new(Notify::new());
    let release_me_srv = Arc::clone(&release_me);
    let srv_a = tokio::spawn(async move {
        let (mut stream, _) = listener_a.accept().await.expect("accept A /auth/me");
        let line = read_request_line(&mut stream).await;
        assert!(
            line.starts_with("GET /api/v1/auth/me"),
            "unexpected request line: {line}"
        );
        let _ = me_entered_tx.send(());
        release_me_srv.notified().await;
        write_json(
            &mut stream,
            "401 Unauthorized",
            r#"{"error":{"code":"unauthorized","message":"expired"}}"#,
        )
        .await;
    });

    let seeded = serde_json::json!({
        "server_url": url_a,
        "username": "old-alice",
        "token": "old-token",
        "relay_url": null
    })
    .to_string();
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let seed_vault = EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        )),
    );
    seed_vault
        .store_secret("ghostdesk/account/session/v1", seeded.as_bytes())
        .await
        .expect("seed old session");

    let restore_mgr = Arc::clone(&mgr);
    let restore_task = tokio::spawn(async move {
        restore_mgr.restore_saved_session().await;
    });
    tokio::time::timeout(Duration::from_secs(3), me_entered_rx)
        .await
        .expect("restore reaches /api/v1/me")
        .expect("me_entered");

    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind B");
    let url_b = format!("http://{}", listener_b.local_addr().expect("addr B"));
    let srv_b = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut stream, _) = listener_b.accept().await.expect("accept B");
            let line = read_request_line(&mut stream).await;
            if line.starts_with("POST /api/v1/auth/login") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"token":"new-bob-token","expires_at":"2099-01-01T00:00:00Z","user":{"id":"u-bob","username":"bob"}}"#,
                )
                .await;
            } else if line.starts_with("GET /api/v1/health") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"status":"ok","version":"0.1.29","relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open","nat_discovery":{"version":2,"stun_sites":[{"id":"edge","host":"198.51.100.7","ports":[3478,3479],"supports_rfc5780":false}],"qad":[]}}"#,
                )
                .await;
            } else if line.starts_with("POST /api/v1/devices") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"endpoint_id":"b","name":"Desktop-Test","os":"windows","favorite":false,"wol_mac":null,"wol_broadcast":null,"relay_url":null,"direct_addrs":[],"last_seen_at":"2026-01-01T00:00:00Z","online":true}"#,
                )
                .await;
            } else if line.starts_with("GET /api/v1/devices") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"devices":[],"controller_endpoint_ids":[]}"#,
                )
                .await;
            } else {
                write_json(&mut stream, "404 Not Found", "{}").await;
            }
        }
    });

    let logged_in = mgr
        .login(&url_b, "bob", "StrongPass!2026")
        .await
        .expect("login bob");
    assert!(logged_in.signed_in);
    assert_eq!(logged_in.username.as_deref(), Some("bob"));

    release_me.notify_one();
    restore_task.await.expect("restore task join");
    srv_a.await.expect("srv_a join");
    srv_b.await.expect("srv_b join");

    let current = mgr.snapshot();
    assert!(
        current.signed_in,
        "stale session 401 must not clear a newer signed-in session"
    );
    assert_eq!(current.username.as_deref(), Some("bob"));

    let default_hint = mgr.nat_discovery_hint_for(&RelayPolicy::DefaultN0);
    assert_eq!(
        default_hint.stun_addrs,
        [
            "198.51.100.7:3478".parse().unwrap(),
            "198.51.100.7:3479".parse().unwrap(),
        ]
    );
    let disabled_hint = mgr.nat_discovery_hint_for(&RelayPolicy::Disabled);
    assert!(disabled_hint.stun_addrs.is_empty());

    mgr.shutdown().await;
}

#[tokio::test]
async fn stale_successful_cloud_response_cannot_leak_previous_account_trust() {
    let dir = tempdir().expect("tempdir");
    let (mgr, orchestrator) = build_account_manager_with_orchestrator(dir.path()).await;
    let endpoint_a = "aaaa1111aaaa1111";
    let endpoint_b = "bbbb2222bbbb2222";
    let a_devices = devices_response_json(&[(endpoint_a, "Alice Workstation")]);
    let b_devices = devices_response_json(&[(endpoint_b, "Bob Workstation")]);

    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind A");
    let url_a = format!("http://{}", listener_a.local_addr().expect("addr A"));
    let (stale_list_entered_tx, stale_list_entered_rx) = oneshot::channel::<()>();
    let release_stale = Arc::new(Notify::new());
    let release_stale_srv = Arc::clone(&release_stale);
    let a_devices_srv = a_devices.clone();
    let srv_a = tokio::spawn(async move {
        let mut stale_list_entered_tx = Some(stale_list_entered_tx);
        let mut request_index = 0usize;
        loop {
            let (mut stream, _) = listener_a.accept().await.expect("accept A");
            request_index += 1;
            let line = read_request_line(&mut stream).await;
            if line.starts_with("POST /api/v1/auth/login") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &login_response_json("alice-token", "alice"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/health") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"status":"ok","version":"0.1.29","relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open"}"#,
                )
                .await;
            } else if line.starts_with("POST /api/v1/devices") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &device_view_json("register0001", "Desktop-Test"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/devices") {
                if request_index == 4 {
                    write_json(&mut stream, "200 OK", &a_devices_srv).await;
                } else {
                    if let Some(tx) = stale_list_entered_tx.take() {
                        let _ = tx.send(());
                    }
                    release_stale_srv.notified().await;
                    write_json(&mut stream, "200 OK", &a_devices_srv).await;
                }
            } else {
                write_json(&mut stream, "404 Not Found", "{}").await;
            }
            if request_index >= 6 {
                break;
            }
        }
    });

    let logged_in_a = mgr
        .login(&url_a, "alice", "StrongPass!2026")
        .await
        .expect("login alice");
    assert!(logged_in_a.signed_in);
    assert!(
        policy_has_trusted_peer(&orchestrator, endpoint_a),
        "alice's cloud devices should enter dynamic trust after signing in"
    );

    let sync_mgr = Arc::clone(&mgr);
    let sync_task = tokio::spawn(async move { sync_mgr.sync_devices().await });
    tokio::time::timeout(Duration::from_secs(3), stale_list_entered_rx)
        .await
        .expect("stale A list_devices entered")
        .expect("stale list signal");

    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind B");
    let url_b = format!("http://{}", listener_b.local_addr().expect("addr B"));
    let b_devices_srv = b_devices.clone();
    let srv_b = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut stream, _) = listener_b.accept().await.expect("accept B");
            let line = read_request_line(&mut stream).await;
            if line.starts_with("POST /api/v1/auth/login") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &login_response_json("bob-token", "bob"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/health") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"status":"ok","version":"0.1.29","relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open"}"#,
                )
                .await;
            } else if line.starts_with("POST /api/v1/devices") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &device_view_json("register0002", "Desktop-Test"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/devices") {
                write_json(&mut stream, "200 OK", &b_devices_srv).await;
            } else {
                write_json(&mut stream, "404 Not Found", "{}").await;
            }
        }
    });

    let login_mgr = Arc::clone(&mgr);
    let login_url_b = url_b.clone();
    let login_task = tokio::spawn(async move {
        login_mgr
            .login(&login_url_b, "bob", "StrongPass!2026")
            .await
    });

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if mgr.snapshot().username.as_deref() == Some("bob") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("bob session installed while A response is stale");
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if !policy_has_trusted_peer(&orchestrator, endpoint_a) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("switching account immediately clears previous dynamic trust");
    assert!(!policy_has_trusted_peer(&orchestrator, endpoint_a));

    release_stale.notify_one();
    let stale_count = tokio::time::timeout(Duration::from_secs(3), sync_task)
        .await
        .expect("stale sync timeout")
        .expect("stale sync task panicked")
        .expect("stale sync should complete");
    assert_eq!(
        stale_count, 0,
        "stale session response must not be counted in current account sync results"
    );

    let logged_in_b = tokio::time::timeout(Duration::from_secs(3), login_task)
        .await
        .expect("login bob timeout")
        .expect("login bob task panicked")
        .expect("login bob");
    assert!(logged_in_b.signed_in);
    assert_eq!(logged_in_b.username.as_deref(), Some("bob"));

    let policy = orchestrator.access_policy();
    assert!(
        !policy
            .trusted_peers
            .iter()
            .any(|record| record.peer_endpoint.as_str() == endpoint_a && !record.revoked),
        "account A's devices must never gain trust under account B's session"
    );
    assert!(
        policy.trusted_peers.iter().any(|record| {
            record.peer_endpoint.as_str() == endpoint_b
                && record.granted_mode == AccessMode::FullControl
                && !record.revoked
        }),
        "account B's own devices should normally receive dynamic trust"
    );

    srv_a.await.expect("srv_a join");
    srv_b.await.expect("srv_b join");
    mgr.shutdown().await;
}

#[tokio::test]
async fn logout_surfaces_vault_delete_failure_after_revoking_memory_trust() {
    let dir = tempdir().expect("tempdir");
    let (mgr, orchestrator) = build_account_manager_with_orchestrator(dir.path()).await;
    let endpoint_a = "cccc3333cccc3333";
    let a_devices = devices_response_json(&[(endpoint_a, "Alice Workstation")]);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind logout server");
    let url = format!(
        "http://{}",
        listener.local_addr().expect("addr logout server")
    );
    let srv = tokio::spawn(async move {
        for _ in 0..5 {
            let (mut stream, _) = listener.accept().await.expect("accept logout server");
            let line = read_request_line(&mut stream).await;
            if line.starts_with("POST /api/v1/auth/login") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &login_response_json("alice-token", "alice"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/health") {
                write_json(
                    &mut stream,
                    "200 OK",
                    r#"{"status":"ok","version":"0.1.29","relay_url":null,"embedded_relay_enabled":false,"registration_mode":"open"}"#,
                )
                .await;
            } else if line.starts_with("POST /api/v1/devices") {
                write_json(
                    &mut stream,
                    "200 OK",
                    &device_view_json("register0003", "Desktop-Test"),
                )
                .await;
            } else if line.starts_with("GET /api/v1/devices") {
                write_json(&mut stream, "200 OK", &a_devices).await;
            } else if line.starts_with("POST /api/v1/auth/logout") {
                write_json(&mut stream, "200 OK", r#"{"status":"ok"}"#).await;
            } else {
                write_json(&mut stream, "404 Not Found", "{}").await;
            }
        }
    });

    mgr.login(&url, "alice", "StrongPass!2026")
        .await
        .expect("login alice");
    assert!(
        policy_has_trusted_peer(&orchestrator, endpoint_a),
        "dynamic trust should exist after sign-in to verify logout revocation"
    );

    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let vault_path = layout.vault_path();
    std::fs::remove_file(&vault_path).expect("remove vault file before fault injection");
    std::fs::create_dir(&vault_path).expect("replace vault file with directory");

    let logout_result = mgr.logout().await;
    assert!(
        logout_result.is_err(),
        "Vault deletion failure must propagate to caller instead of returning Ok(()): {logout_result:?}"
    );
    assert!(
        !mgr.snapshot().signed_in,
        "in-memory session must be cleared immediately even when Vault deletion fails"
    );
    assert!(
        !policy_has_trusted_peer(&orchestrator, endpoint_a),
        "previous account's dynamic trust must be revoked immediately even when Vault deletion fails"
    );

    srv.await.expect("logout server join");
    mgr.shutdown().await;
}

#[tokio::test]
async fn logged_out_vault_marker_prevents_stale_session_restore() {
    let dir = tempdir().expect("tempdir");
    let mgr = build_account_manager(dir.path()).await;
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let seed_vault = EncryptedSecretVault::new(
        layout.vault_path(),
        Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        )),
    );
    let marker = br#"{"state":"logged_out","server_url":"stale","username":"stale-alice","token":"stale-token","relay_url":null}"#;
    seed_vault
        .store_secret("ghostdesk/account/session/v1", marker)
        .await
        .expect("seed logout marker");

    mgr.restore_saved_session().await;

    assert!(
        !mgr.snapshot().signed_in,
        "explicit logout tombstone must not be silently restored as a signed-in session"
    );
    mgr.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn slow_remote_logout_cannot_clear_newer_login() {
    use ghostdesk_infrastructure::HostServiceSnapshot;

    let dir = tempdir().expect("tempdir");
    let pipe_name = format!(
        r"\\.\pipe\ghostdesk-test-account-logout-{}",
        uuid::Uuid::new_v4()
    );
    let snapshot = HostServiceSnapshot {
        endpoint_id: EndpointIdentity::parse("e".repeat(64)).expect("service endpoint"),
        direct_addrs: Vec::new(),
        relay_url: None,
        relay_connected: false,
        observed_public_addrs: 0,
        relay_last_error: None,
        host_name: "Desktop-Test".to_owned(),
        current_pin: "123456".to_owned(),
        allow_incoming: true,
        allow_file_transfer: true,
        identity_adopted: true,
        incoming_controllers: Vec::new(),
        hardware_codec: None,
        config_revision: None,
        assist_auth_mode: None,
        allow_same_account: None,
        unattended_password_configured: None,
    };
    let (requests, service_join) =
        spawn_service_request_recorder(pipe_name.clone(), snapshot.clone());
    let (service_tx, _service_rx) = crossbeam_channel::unbounded();
    let service = ServiceHostClient::from_test_snapshot(
        pipe_name,
        tokio::runtime::Handle::current(),
        snapshot,
        service_tx,
    );
    let (mgr, _orchestrator) =
        build_account_manager_with_service(dir.path(), Some(Arc::clone(&service))).await;

    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind A");
    let url_a = format!("http://{}", listener_a.local_addr().expect("addr A"));
    let (delete_entered_tx, delete_entered_rx) = oneshot::channel::<()>();
    let release_delete = Arc::new(Notify::new());
    let http_a = spawn_account_http_server(
        listener_a,
        "alice".to_owned(),
        "alice-token".to_owned(),
        devices_response_json(&[]),
        Some((delete_entered_tx, Arc::clone(&release_delete))),
    );
    mgr.login(&url_a, "alice", "StrongPass!2026")
        .await
        .expect("login alice");
    wait_for_service_request_index(&requests, |request| {
        service_request_sets_token(request, "alice-token")
    })
    .await;

    let logout_mgr = Arc::clone(&mgr);
    let logout_task = tokio::spawn(async move { logout_mgr.logout().await });
    tokio::time::timeout(Duration::from_secs(3), delete_entered_rx)
        .await
        .expect("old logout reached slow DELETE")
        .expect("DELETE gate signal");

    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind B");
    let url_b = format!("http://{}", listener_b.local_addr().expect("addr B"));
    let http_b = spawn_account_http_server(
        listener_b,
        "bob".to_owned(),
        "bob-token".to_owned(),
        devices_response_json(&[]),
        None,
    );
    let logged_in_b = mgr
        .login(&url_b, "bob", "StrongPass!2026")
        .await
        .expect("login bob during old logout");
    assert_eq!(logged_in_b.username.as_deref(), Some("bob"));
    let bob_request_index = wait_for_service_request_index(&requests, |request| {
        service_request_sets_token(request, "bob-token")
    })
    .await;

    release_delete.notify_one();
    let logout_result = tokio::time::timeout(Duration::from_secs(5), logout_task)
        .await
        .expect("old logout timeout")
        .expect("old logout task panicked");
    assert!(
        logout_result.is_ok(),
        "old logout should finish cleanly: {logout_result:?}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    let late_clears = {
        let recorded = requests.lock().unwrap_or_else(|p| p.into_inner());
        recorded
            .iter()
            .skip(bob_request_index + 1)
            .filter(|request| service_request_clears_account_session(request))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(
        late_clears.is_empty(),
        "stale logout must not clear the service session after a new sign-in: {late_clears:?}"
    );
    assert_eq!(mgr.snapshot().username.as_deref(), Some("bob"));

    http_a.abort();
    http_b.abort();
    service_join.abort();
    service.shutdown();
    mgr.shutdown().await;
}
