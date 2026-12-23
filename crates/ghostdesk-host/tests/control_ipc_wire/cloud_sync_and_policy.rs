//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::{
    AssistAuthMode,
    ports::storage::{SecretVault, SettingsStore},
};
use ghostdesk_domain::{AccessPolicy, EndpointIdentity};
use ghostdesk_host::{
    HeadlessHostRuntime,
    cloud_sync::{HOST_ACCOUNT_SESSION_VAULT_KEY, HostCloudSyncManager, StoredHostAccountSession},
};
use ghostdesk_infrastructure::{
    DataDirLayout, HostAssistAuthModeDto, HostServiceConfigPatch, HostServiceRequest,
    HostServiceResponse, PatchValue, encode_host_secret_b64,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use super::{CONTROL_IPC_TEST_LOCK, execute_wire, shutdown, test_config};

async fn read_http_request_line(stream: &mut TcpStream) -> String {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk).await.expect("read http request");
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = header_text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end.saturating_add(content_len) {
        let n = stream.read(&mut chunk).await.expect("read http body");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    header_text.lines().next().unwrap_or_default().to_owned()
}

async fn write_json_response(stream: &mut TcpStream, status_line: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

fn make_stored_session(
    server_url: String,
    username: &str,
    token: &str,
) -> StoredHostAccountSession {
    StoredHostAccountSession {
        server_url,
        username: username.to_owned(),
        token: token.to_owned(),
        relay_url: None,
        relay_quic_port: None,
        relay_stun_ports: None,
        relay_quic_cert_pem: None,
        nat_discovery: None,
    }
}

async fn spawn_target_account_server(
    trusted_endpoint: String,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind target cloud listener");
    let url = format!("http://{}", listener.local_addr().expect("listener addr"));
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                res = listener.accept() => {
                    let Ok((mut stream, _)) = res else {
                        break;
                    };
                    let req_line = read_http_request_line(&mut stream).await;
                    if req_line.starts_with("POST /api/v1/devices/register") {
                        let body = serde_json::json!({
                            "endpoint_id": "node-self-host-01",
                            "name": "Target-Host",
                            "os": "windows",
                            "role": "host",
                            "favorite": false,
                            "wol_mac": null,
                            "wol_broadcast": null,
                            "relay_url": null,
                            "direct_addrs": [],
                            "last_seen_at": "2026-01-01T00:00:00Z",
                            "online": true
                        })
                        .to_string();
                        write_json_response(&mut stream, "200 OK", &body).await;
                    } else if req_line.starts_with("GET /api/v1/devices") {
                        let body = serde_json::json!({
                            "devices": [],
                            "controller_endpoint_ids": [trusted_endpoint]
                        })
                        .to_string();
                        write_json_response(&mut stream, "200 OK", &body).await;
                    } else {
                        write_json_response(&mut stream, "404 Not Found", "{}").await;
                    }
                }
            }
        }
    });
    (url, stop_tx, task)
}

async fn wait_for_trusted_peer(
    host: &Arc<HeadlessHostRuntime>,
    expected_peer: &EndpointIdentity,
    timeout: Duration,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let trusted = host.orchestrator().access_policy().trusted_peers;
        if trusted
            .iter()
            .any(|tp| &tp.peer_endpoint == expected_peer && !tp.revoked)
        {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "timed out waiting for same-account endpoint {expected_peer} to sync to orchestrator, current allowlist: {trusted:?}"
            );
        }
        tokio::task::yield_now().await;
    }
}

struct VaultDeleteBlocker {
    #[cfg(windows)]
    _file_lock: std::fs::File,
    #[cfg(not(windows))]
    vault_path: std::path::PathBuf,
    #[cfg(not(windows))]
    original_bytes: Vec<u8>,
}

impl VaultDeleteBlocker {
    fn engage(vault_path: &std::path::Path) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let file_lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(vault_path)
                .expect("exclusively lock vault file on windows");
            Self {
                _file_lock: file_lock,
            }
        }
        #[cfg(not(windows))]
        {
            let original_bytes = std::fs::read(vault_path).expect("read original vault");
            std::fs::write(vault_path, b"corrupted = [").expect("corrupt vault for delete error");
            Self {
                vault_path: vault_path.to_path_buf(),
                original_bytes,
            }
        }
    }
}

impl Drop for VaultDeleteBlocker {
    fn drop(&mut self) {
        #[cfg(not(windows))]
        {
            let _ = std::fs::write(&self.vault_path, &self.original_bytes);
        }
    }
}

#[tokio::test]
async fn account_switch_blocks_stale_list_devices_and_unauthorized_from_overwriting_or_clearing_new_session()
 {
    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;

    let ep_a_stale = EndpointIdentity::parse("a".repeat(64)).expect("ep_a_stale");
    let ep_b_active = EndpointIdentity::parse("b".repeat(64)).expect("ep_b_active");
    let probe_peer = EndpointIdentity::parse("c".repeat(64)).expect("probe_peer");

    {
        let a_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stale account A listener");
        let server_a_url = format!("http://{}", a_listener.local_addr().expect("a addr"));
        let (a_arrived_tx, a_arrived_rx) = tokio::sync::oneshot::channel::<()>();
        let (a_release_tx, a_release_rx) = tokio::sync::oneshot::channel::<()>();
        let ep_a_for_srv = ep_a_stale.as_str().to_owned();
        let a_task = tokio::spawn(async move {
            let (mut stream, _) = a_listener.accept().await.expect("accept A list_devices");
            let req_line = read_http_request_line(&mut stream).await;
            assert!(
                req_line.starts_with("GET /api/v1/devices"),
                "expected request GET /api/v1/devices, got: {req_line}"
            );
            let _ = a_arrived_tx.send(());
            let _ = a_release_rx.await;
            let body = serde_json::json!({
                "devices": [],
                "controller_endpoint_ids": [ep_a_for_srv]
            })
            .to_string();
            write_json_response(&mut stream, "200 OK", &body).await;
        });

        let (server_b_url, stop_b_tx, b_task) =
            spawn_target_account_server(ep_b_active.as_str().to_owned()).await;

        let dir = tempdir().expect("tempdir");
        let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
        let host =
            HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), test_config(&layout))
                .await
                .expect("start host");

        let mgr = HostCloudSyncManager::new(
            tokio::runtime::Handle::current(),
            Arc::clone(host.vault()),
            Arc::clone(host.endpoint()),
            Arc::clone(host.orchestrator()),
            AccessPolicy::default(),
            true,
            "Switch-List-Host".to_owned(),
        )
        .expect("create mgr");

        mgr.store_session_without_sync(make_stored_session(server_a_url, "user-a", "token-a"))
            .await
            .expect("store account A");

        let mgr_refresh = Arc::clone(&mgr);
        let probe = probe_peer.clone();
        let refresh_task = tokio::spawn(async move {
            mgr_refresh.refresh_trust_for_incoming_peer(&probe).await;
        });

        tokio::time::timeout(Duration::from_secs(3), a_arrived_rx)
            .await
            .expect("timed out waiting for account A list_devices to arrive")
            .expect("a_arrived_tx dropped");

        mgr.apply_session(Some(make_stored_session(server_b_url, "user-b", "token-b")))
            .await
            .expect("switch A -> B");

        let _ = a_release_tx.send(());
        tokio::time::timeout(Duration::from_secs(3), refresh_task)
            .await
            .expect("timed out waiting for account A refresh_trust to finish")
            .expect("refresh_task join");

        wait_for_trusted_peer(&host, &ep_b_active, Duration::from_secs(4)).await;
        assert!(mgr.has_session());
        let trusted = host.orchestrator().access_policy().trusted_peers;
        assert!(
            trusted
                .iter()
                .any(|tp| tp.peer_endpoint == ep_b_active && !tp.revoked),
            "account B endpoint must take effect: {trusted:?}"
        );
        assert!(
            !trusted.iter().any(|tp| tp.peer_endpoint == ep_a_stale),
            "late list_devices from account A must not pollute account B allowlist: {trusted:?}"
        );

        let _ = stop_b_tx.send(());
        let _ = a_task.await;
        let _ = b_task.await;
        mgr.shutdown().await;
        shutdown(&host).await;
    }

    {
        let a_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 401 account A listener");
        let server_a_url = format!("http://{}", a_listener.local_addr().expect("a 401 addr"));
        let (a_arrived_tx, a_arrived_rx) = tokio::sync::oneshot::channel::<()>();
        let (a_release_tx, a_release_rx) = tokio::sync::oneshot::channel::<()>();
        let a_task = tokio::spawn(async move {
            let (mut stream, _) = a_listener
                .accept()
                .await
                .expect("accept A 401 list_devices");
            let req_line = read_http_request_line(&mut stream).await;
            assert!(req_line.starts_with("GET /api/v1/devices"));
            let _ = a_arrived_tx.send(());
            let _ = a_release_rx.await;
            let body = serde_json::json!({
                "error": {
                    "code": "unauthorized",
                    "message": "Account A token expired"
                }
            })
            .to_string();
            write_json_response(&mut stream, "401 Unauthorized", &body).await;
        });

        let (server_b_url, stop_b_tx, b_task) =
            spawn_target_account_server(ep_b_active.as_str().to_owned()).await;

        let dir = tempdir().expect("tempdir");
        let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
        let host =
            HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), test_config(&layout))
                .await
                .expect("start host");

        let mgr = HostCloudSyncManager::new(
            tokio::runtime::Handle::current(),
            Arc::clone(host.vault()),
            Arc::clone(host.endpoint()),
            Arc::clone(host.orchestrator()),
            AccessPolicy::default(),
            true,
            "Switch-401-Host".to_owned(),
        )
        .expect("create mgr");

        mgr.store_session_without_sync(make_stored_session(server_a_url, "user-a", "token-a"))
            .await
            .expect("store account A");

        let mgr_refresh = Arc::clone(&mgr);
        let refresh_task = tokio::spawn(async move {
            mgr_refresh
                .refresh_trust_for_incoming_peer(&probe_peer)
                .await;
        });

        tokio::time::timeout(Duration::from_secs(3), a_arrived_rx)
            .await
            .expect("timed out waiting for account A 401 request to arrive")
            .expect("a_arrived_tx dropped");

        mgr.apply_session(Some(make_stored_session(server_b_url, "user-b", "token-b")))
            .await
            .expect("switch A -> B");

        let _ = a_release_tx.send(());
        tokio::time::timeout(Duration::from_secs(3), refresh_task)
            .await
            .expect("timed out waiting for account A 401 handling to finish")
            .expect("refresh_task join");

        wait_for_trusted_peer(&host, &ep_b_active, Duration::from_secs(4)).await;
        assert!(
            mgr.has_session(),
            "late 401 from account A must not clear account B in-memory session"
        );
        let raw_vault = host
            .vault()
            .load_secret(HOST_ACCOUNT_SESSION_VAULT_KEY)
            .await
            .expect("load vault session")
            .expect("late 401 from account A must not delete account B Vault session");
        let saved: StoredHostAccountSession =
            serde_json::from_slice(&raw_vault).expect("decode stored session");
        assert_eq!(saved.username, "user-b");

        let _ = stop_b_tx.send(());
        let _ = a_task.await;
        let _ = b_task.await;
        mgr.shutdown().await;
        shutdown(&host).await;
    }
}

#[tokio::test]
async fn clear_session_and_clear_session_if_generation_propagate_vault_delete_errors() {
    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;

    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), test_config(&layout))
        .await
        .expect("start host");

    let mgr = HostCloudSyncManager::new(
        tokio::runtime::Handle::current(),
        Arc::clone(host.vault()),
        Arc::clone(host.endpoint()),
        Arc::clone(host.orchestrator()),
        AccessPolicy::default(),
        true,
        "Vault-Err-Host".to_owned(),
    )
    .expect("create mgr");

    let sess_a = make_stored_session(
        "http://127.0.0.1:9".to_owned(),
        "vault-clear-user-a",
        "token-a",
    );
    mgr.store_session_without_sync(sess_a)
        .await
        .expect("store session a");

    {
        let _blocker = VaultDeleteBlocker::engage(host.vault().vault_path());
        let err = mgr
            .clear_session()
            .await
            .expect_err("clear_session must not silently return Ok on Vault delete failure");
        assert!(
            err.contains("Failed to clear the cloud session from the service Vault"),
            "error message should include clear context, got: {err}"
        );
    }
    mgr.clear_session()
        .await
        .expect("clear_session should succeed after unblocking Vault");
    assert!(
        host.vault()
            .load_secret(HOST_ACCOUNT_SESSION_VAULT_KEY)
            .await
            .expect("load after clear")
            .is_none()
    );

    let sess_b = make_stored_session(
        "http://127.0.0.1:9".to_owned(),
        "vault-clear-user-b",
        "token-b",
    );
    let encoded_b = serde_json::to_vec(&sess_b).expect("encode sess_b");
    host.vault()
        .store_secret(HOST_ACCOUNT_SESSION_VAULT_KEY, &encoded_b)
        .await
        .expect("seed vault with sess_b");

    let mgr_gen0 = HostCloudSyncManager::new(
        tokio::runtime::Handle::current(),
        Arc::clone(host.vault()),
        Arc::clone(host.endpoint()),
        Arc::clone(host.orchestrator()),
        AccessPolicy::default(),
        true,
        "Vault-Gen0-Host".to_owned(),
    )
    .expect("create mgr_gen0");
    {
        let _blocker = VaultDeleteBlocker::engage(host.vault().vault_path());
        let err = mgr_gen0.clear_session_if_generation(0).await.expect_err(
            "clear_session_if_generation must not silently return Ok on Vault delete failure",
        );
        assert!(
            err.contains("Failed to clear the cloud session from the service Vault"),
            "error message should include clear context, got: {err}"
        );
    }

    mgr_gen0
        .store_session_without_sync(sess_b)
        .await
        .expect("store sess_b on mgr_gen0");
    assert!(
        !mgr_gen0
            .clear_session_if_generation(0)
            .await
            .expect("stale generation returns Ok(false)")
    );
    assert!(mgr_gen0.has_session());
    assert!(
        host.vault()
            .load_secret(HOST_ACCOUNT_SESSION_VAULT_KEY)
            .await
            .expect("load preserved session")
            .is_some()
    );

    mgr.shutdown().await;
    mgr_gen0.shutdown().await;
    shutdown(&host).await;
}

#[tokio::test]
async fn partial_access_policy_patch_keeps_settings_toml_and_orchestrator_allow_unattended_in_sync()
{
    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;

    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), test_config(&layout))
        .await
        .expect("start host");

    let (resp, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            assist_auth_mode: Some(HostAssistAuthModeDto::Both),
            unattended_secret_b64: PatchValue::Set(encode_host_secret_b64(b"sync-pass-1")),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(resp, HostServiceResponse::Ok);
    assert_eq!(host.assist_auth_mode(), AssistAuthMode::Both);
    assert!(host.orchestrator().access_policy().allow_unattended);
    assert!(
        host.settings_store()
            .load()
            .await
            .expect("load settings")
            .access_policy
            .allow_unattended
    );

    let (resp, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            access_policy: Some(AccessPolicy {
                allow_incoming: false,
                allow_unattended: false,
                ..AccessPolicy::default()
            }),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(resp, HostServiceResponse::Ok);
    assert_eq!(host.assist_auth_mode(), AssistAuthMode::Both);
    let orch_policy = host.orchestrator().access_policy();
    assert!(!orch_policy.allow_incoming);
    assert!(orch_policy.allow_unattended);
    let disk_settings = host.settings_store().load().await.expect("load settings");
    assert!(!disk_settings.access_policy.allow_incoming);
    assert!(
        disk_settings.access_policy.allow_unattended,
        "partial access_policy patch in Both mode must not desync allow_unattended between settings.toml and orchestrator"
    );

    let (resp, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            assist_auth_mode: Some(HostAssistAuthModeDto::PinOnly),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(resp, HostServiceResponse::Ok);
    assert_eq!(host.assist_auth_mode(), AssistAuthMode::TempPinOnly);
    assert!(!host.orchestrator().access_policy().allow_unattended);
    assert!(
        !host
            .settings_store()
            .load()
            .await
            .expect("load settings")
            .access_policy
            .allow_unattended
    );

    let (resp, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            access_policy: Some(AccessPolicy {
                allow_incoming: true,
                allow_unattended: true,
                ..AccessPolicy::default()
            }),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(resp, HostServiceResponse::Ok);
    assert_eq!(host.assist_auth_mode(), AssistAuthMode::TempPinOnly);
    let orch_policy_pin = host.orchestrator().access_policy();
    assert!(orch_policy_pin.allow_incoming);
    assert!(!orch_policy_pin.allow_unattended);
    let disk_settings_pin = host.settings_store().load().await.expect("load settings");
    assert!(disk_settings_pin.access_policy.allow_incoming);
    assert!(
        !disk_settings_pin.access_policy.allow_unattended,
        "partial access_policy patch in PinOnly mode must not overwrite settings.toml allow_unattended to true"
    );

    let (resp, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            assist_auth_mode: Some(HostAssistAuthModeDto::UnattendedOnly),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(resp, HostServiceResponse::Ok);
    shutdown(&host).await;

    let restarted =
        HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), test_config(&layout))
            .await
            .expect("restart host");
    assert_eq!(restarted.assist_auth_mode(), AssistAuthMode::UnattendedOnly);
    assert!(restarted.orchestrator().access_policy().allow_unattended);
    assert!(
        restarted
            .settings_store()
            .load()
            .await
            .expect("load restarted settings")
            .access_policy
            .allow_unattended
    );
    shutdown(&restarted).await;
}

#[tokio::test]
async fn wire_clear_cloud_session_strips_stale_custom_relay_hint_via_relay_rebind() {
    use ghostdesk_application::ports::transport::RelayPolicy;
    use ghostdesk_host::HeadlessHostConfig;
    use ghostdesk_infrastructure::LocalSealedKeyFileProvider;
    use ghostdesk_transport::QadState;

    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;
    let _guard_reset = super::codec_generation::CodecGuardReset::new();
    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let mut cfg = HeadlessHostConfig::production(layout.clone(), false);
    cfg.master_key_provider = Some(Arc::new(LocalSealedKeyFileProvider::new(
        layout.local_vault_key_path(),
    )));
    cfg.displays_override = Some(Vec::new());
    cfg.enable_audio_capture = false;

    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg)
        .await
        .expect("start non-loopback host");

    let relay_url = "https://127.0.0.1:19443/relay";
    let session_json = serde_json::json!({
        "server_url": "http://127.0.0.1:9",
        "username": "clear-relay-user",
        "token": "tok-1",
        "relay_url": relay_url,
        "relay_quic_port": 17842
    })
    .to_string();

    let (set_resp, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            relay_policy: Some(RelayPolicy::Custom(vec![relay_url.to_owned()])),
            enable_lan_discovery: Some(false),
            account_session_json: PatchValue::Set(session_json),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(set_resp, HostServiceResponse::Ok);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let state = host.endpoint().custom_relay_hint().qad_state(relay_url);
        if matches!(state, QadState::Configured { port: 17842, .. }) {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for custom relay with QAD hint to apply, current: {state:?}");
        }
        tokio::task::yield_now().await;
    }

    let (clear_resp, _) = execute_wire(&host, HostServiceRequest::ClearCloudSession).await;
    assert_eq!(clear_resp, HostServiceResponse::Ok);
    assert!(
        host.vault()
            .load_secret(HOST_ACCOUNT_SESSION_VAULT_KEY)
            .await
            .expect("load vault after ClearCloudSession")
            .is_none()
    );

    let clear_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let state = host.endpoint().custom_relay_hint().qad_state(relay_url);
        if state == QadState::Unknown {
            break;
        }
        if tokio::time::Instant::now() >= clear_deadline {
            panic!(
                "stale account QAD hint was not stripped after ClearCloudSession, current: {state:?}"
            );
        }
        tokio::task::yield_now().await;
    }

    shutdown(&host).await;
}
