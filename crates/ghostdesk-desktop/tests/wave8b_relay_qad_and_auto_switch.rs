//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use ghostdesk_application::ports::{storage::SettingsStore, transport::RelayPolicy};
use ghostdesk_desktop::{
    runtime::DesktopRuntime,
    server_client::{ServerHealthResponse, parse_pem_certs_to_der},
};
use ghostdesk_infrastructure::DataDirLayout;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

const SAMPLE_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBCg==\n-----END CERTIFICATE-----\n";
const ADVERTISED_RELAY_URL: &str = "https://relay.example.internal";

#[derive(Default)]
struct RelayMockState {
    users: HashMap<String, String>,
    tokens: HashMap<String, String>,
}

async fn spawn_relay_mock_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind relay mock server");
    let addr = listener.local_addr().expect("mock local addr");
    let state = Arc::new(Mutex::new(RelayMockState::default()));

    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                serve_conn(stream, st).await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

async fn serve_conn(mut stream: TcpStream, state: Arc<Mutex<RelayMockState>>) {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let Ok(n) = stream.read(&mut chunk).await else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head_str.lines();
    let req_line = lines.next().unwrap_or_default();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut content_len = 0usize;
    let mut bearer: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            } else if key == "authorization"
                && let Some(tok) = val.strip_prefix("Bearer ")
            {
                bearer = Some(tok.trim().to_owned());
            }
        }
    }
    let body_start = header_end + 4;
    while buf.len() < body_start + content_len {
        let Ok(n) = stream.read(&mut chunk).await else {
            return;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body: Value =
        serde_json::from_slice(&buf[body_start..(body_start + content_len).min(buf.len())])
            .unwrap_or(Value::Null);

    let (status, resp) = route_req(&method, &path, bearer.as_deref(), &body, &state);
    let payload = serde_json::to_vec(&resp).unwrap_or_default();
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(&payload).await;
    let _ = stream.shutdown().await;
}

fn route_req(
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: &Value,
    state: &Arc<Mutex<RelayMockState>>,
) -> (&'static str, Value) {
    let mut guard = state.lock().unwrap_or_else(|p| p.into_inner());
    match (method, path) {
        ("GET", "/api/v1/health") => (
            "200 OK",
            json!({
                "status": "ok",
                "version": "0.2.0-test",
                "relay_url": ADVERTISED_RELAY_URL,
                "embedded_relay_enabled": true,
                "registration_mode": "open",
                "relay_quic_port": 7842,
                "relay_quic_cert_pem": SAMPLE_CERT_PEM
            }),
        ),
        ("POST", "/api/v1/auth/register") => {
            let username = body["username"].as_str().unwrap_or_default().to_owned();
            let password = body["password"].as_str().unwrap_or_default().to_owned();
            guard.users.insert(username.clone(), password);
            let token = format!("tok-{}", Uuid::new_v4());
            guard.tokens.insert(token.clone(), username.clone());
            (
                "201 Created",
                json!({
                    "token": token,
                    "expires_at": "2030-01-01T00:00:00Z",
                    "user": { "id": "u-8b", "username": username }
                }),
            )
        }
        ("POST", "/api/v1/auth/login") => {
            let username = body["username"].as_str().unwrap_or_default();
            let password = body["password"].as_str().unwrap_or_default();
            if guard.users.get(username).map(String::as_str) != Some(password) {
                return (
                    "401 Unauthorized",
                    json!({ "error": { "code": "unauthorized", "message": "Invalid credentials" } }),
                );
            }
            let token = format!("tok-{}", Uuid::new_v4());
            guard.tokens.insert(token.clone(), username.to_owned());
            (
                "200 OK",
                json!({
                    "token": token,
                    "expires_at": "2030-01-01T00:00:00Z",
                    "user": { "id": "u-8b", "username": username }
                }),
            )
        }
        ("POST", "/api/v1/auth/logout") => {
            if let Some(tok) = bearer {
                guard.tokens.remove(tok);
            }
            ("200 OK", json!({ "ok": true }))
        }
        ("POST", "/api/v1/devices/register") => (
            "200 OK",
            json!({
                "endpoint_id": body["endpoint_id"].as_str().unwrap_or_default(),
                "name": body["name"].as_str().unwrap_or("Host"),
                "os": body["os"].as_str().unwrap_or("windows"),
                "favorite": false,
                "wol_mac": null,
                "wol_broadcast": null,
                "relay_url": ADVERTISED_RELAY_URL,
                "direct_addrs": body["direct_addrs"],
                "last_seen_at": "2026-12-02T00:00:00Z",
                "online": true
            }),
        ),
        ("GET", "/api/v1/devices") => ("200 OK", json!({ "devices": [] })),
        _ => (
            "404 Not Found",
            json!({ "error": { "code": "not_found", "message": "Not found" } }),
        ),
    }
}

#[test]
fn server_health_parses_quic_port_and_pem_to_der() {
    let raw_full = json!({
        "status": "ok",
        "version": "0.2.0",
        "relay_url": ADVERTISED_RELAY_URL,
        "embedded_relay_enabled": true,
        "registration_mode": "open",
        "relay_quic_port": 7842,
        "relay_quic_cert_pem": SAMPLE_CERT_PEM
    });
    let parsed: ServerHealthResponse =
        serde_json::from_value(raw_full).expect("parse health with qad fields");
    assert_eq!(parsed.relay_url.as_deref(), Some(ADVERTISED_RELAY_URL));
    assert_eq!(parsed.relay_quic_port, Some(7842));
    let ders = parse_pem_certs_to_der(parsed.relay_quic_cert_pem.as_deref());
    assert_eq!(ders, vec![vec![0x30, 0x82, 0x01, 0x0A]]);

    let raw_legacy = json!({
        "status": "ok",
        "version": "0.1.0",
        "relay_url": null,
        "embedded_relay_enabled": false,
        "registration_mode": "open"
    });
    let legacy: ServerHealthResponse =
        serde_json::from_value(raw_legacy).expect("parse legacy health");
    assert_eq!(legacy.relay_quic_port, None);
    assert_eq!(legacy.relay_quic_cert_pem, None);
    assert!(parse_pem_certs_to_der(None).is_empty());
    assert!(parse_pem_certs_to_der(Some("not-a-pem")).is_empty());
}

#[test]
fn login_auto_switches_default_n0_to_custom_relay_and_apply_custom_relay_persists() {
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let (server_url, server_task) = tokio_rt.block_on(spawn_relay_mock_server());

    let dir = TempDir::new().expect("temp dir");
    let layout = DataDirLayout::from_root(dir.path()).expect("layout");
    let desktop_rt = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout,
            true,
        ))
        .expect("start desktop runtime");
    let bridge = desktop_rt.ui_bridge();

    assert_eq!(bridge.settings().relay_policy, RelayPolicy::DefaultN0);
    let probe = bridge
        .test_server_connection(&server_url)
        .expect("probe server");
    assert_eq!(probe.relay_url.as_deref(), Some(ADVERTISED_RELAY_URL));
    assert_eq!(probe.relay_quic_port, Some(7842));
    let hint = desktop_rt
        .account_sync
        .custom_relay_hint_for(&[ADVERTISED_RELAY_URL.to_owned()]);
    assert_eq!(
        hint.qad_state(ADVERTISED_RELAY_URL),
        ghostdesk_transport::QadState::Configured {
            host: ADVERTISED_RELAY_URL.to_owned(),
            port: 7842,
        }
    );
    assert_eq!(
        hint.extra_root_certs_der,
        vec![vec![0x30, 0x82, 0x01, 0x0A]]
    );

    let snap = bridge
        .register_account(&server_url, "bob", "secret-pass-8b", None)
        .expect("register account");
    assert!(snap.signed_in);
    assert_eq!(
        snap.advertised_relay_url.as_deref(),
        Some(ADVERTISED_RELAY_URL)
    );
    assert_eq!(snap.relay_quic_port, Some(7842));

    let expected_custom = RelayPolicy::Custom(vec![ADVERTISED_RELAY_URL.to_owned()]);
    assert_eq!(
        bridge.settings().relay_policy,
        expected_custom,
        "cached settings must automatically switch to self-hosted relay after sign-in"
    );
    let persisted = tokio_rt
        .block_on(desktop_rt.settings_store.load())
        .expect("reload settings");
    assert_eq!(persisted.relay_policy, expected_custom);
    assert_eq!(persisted.revision, 1);
    assert_eq!(desktop_rt.endpoint.relay_policy(), expected_custom);

    let mut disabled_draft = persisted.clone();
    disabled_draft.relay_policy = RelayPolicy::Disabled;
    let saved_disabled = bridge
        .save_settings(disabled_draft, persisted.revision)
        .expect("save disabled policy");
    assert_eq!(saved_disabled.relay_policy, RelayPolicy::Disabled);
    bridge.logout_account().expect("logout");
    bridge
        .login_account(&server_url, "bob", "secret-pass-8b")
        .expect("re-login");
    assert_eq!(
        bridge.settings().relay_policy,
        RelayPolicy::Disabled,
        "sign-in must not overwrite relay policy to Custom after user explicitly disabled relay"
    );

    assert!(bridge.apply_custom_relay("not-a-url").is_err());
    let applied = bridge
        .apply_custom_relay("https://relay.example.internal/")
        .expect("apply_custom_relay succeeds");
    assert_eq!(applied.revision, saved_disabled.revision + 1);
    assert_eq!(applied.relay_policy, expected_custom);
    assert_eq!(bridge.settings().relay_policy, expected_custom);
    assert_eq!(desktop_rt.endpoint.relay_policy(), expected_custom);
    let disk_after_apply = tokio_rt
        .block_on(desktop_rt.settings_store.load())
        .expect("reload after apply");
    assert_eq!(disk_after_apply.revision, applied.revision);
    assert_eq!(disk_after_apply.relay_policy, expected_custom);

    tokio_rt
        .block_on(
            desktop_rt.shutdown(ghostdesk_application::ShutdownDeadline::from_timeout(
                std::time::Duration::from_secs(5),
            )),
        )
        .expect("shutdown desktop runtime");
    server_task.abort();
}
