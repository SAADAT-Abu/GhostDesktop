//! @author kongweiguang

use chrono::Utc;
use ghostdesk_application::ports::{storage::AppSettings, transport::RelayPolicy};
use ghostdesk_domain::{
    DEFAULT_TRANSFER_CHUNK_SIZE, Device, DeviceId, PortForwardDirection, PortMappingRule,
    PortProtocol, QuickLaunchApp, QuickLaunchPreset, TransferDirection, TransferId, TransferState,
    TransferTask, TransferTaskSpec, TransportPathKind,
};
use uuid::Uuid;

use super::{
    AccountSessionSnapshot, InMemoryBridgeState, InstalledAppDescriptor, PortForwardRuleView,
    ServerProbeResult, TransferProgressItem, UiExtraPreferences,
};
use crate::RegistrationMode;

#[path = "bridge_memory_fs.rs"]
pub(super) mod fs;

pub(super) fn login_account(
    state: &mut InMemoryBridgeState,
    server_url: &str,
    username: &str,
    password: &str,
) -> Result<AccountSessionSnapshot, String> {
    let server = server_url.trim();
    let user = username.trim();
    if server.is_empty() {
        return Err(
            "Please configure a self-hosted server address in “Settings → Network” first"
                .to_owned(),
        );
    }
    if user.is_empty() || password.is_empty() {
        return Err("Please enter a username and password".to_owned());
    }
    let advertised_relay_url = Some(server.trim_end_matches('/').to_owned());
    let snap = AccountSessionSnapshot {
        signed_in: true,
        username: Some(user.to_owned()),
        server_url: server.to_owned(),
        sync_summary: format!("Synced {} devices", state.devices.len()),
        last_synced_at: Some(Utc::now().format("%H:%M:%S").to_string()),
        advertised_relay_url,
        relay_quic_port: Some(7842),
    };
    state.account = snap.clone();
    state.ui_prefs.server_url = server.to_owned();
    Ok(snap)
}

pub(super) fn logout_account(state: &mut InMemoryBridgeState) {
    let server_url = state.ui_prefs.server_url.clone();
    state.account = AccountSessionSnapshot {
        server_url,
        ..AccountSessionSnapshot::default()
    };
}

pub(super) fn sync_account_devices(state: &mut InMemoryBridgeState) -> Result<usize, String> {
    if !state.account.signed_in {
        return Err("Please sign in before syncing devices".to_owned());
    }
    let count = state.devices.len();
    state.account.sync_summary = format!("Synced {count} devices");
    state.account.last_synced_at = Some(Utc::now().format("%H:%M:%S").to_string());
    Ok(count)
}

pub(super) fn test_server_connection(server_url: &str) -> Result<ServerProbeResult, String> {
    let trimmed = server_url.trim();
    if trimmed.is_empty() {
        return Err(
            "Enter a self-hosted server address (such as https://ghostdesk.example.com or 192.168.1.10:8787)".to_owned(),
        );
    }
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") && !trimmed.contains(':')
    {
        return Err(
            "The server address must start with http:// or https:// or contain IP:port".to_owned(),
        );
    }
    Ok(ServerProbeResult {
        latency_ms: 8,
        relay_status: "Self-hosted relay ready".to_owned(),
        relay_url: Some(trimmed.trim_end_matches('/').to_owned()),
        relay_quic_port: Some(7842),
        registration_mode: RegistrationMode::Open,
        embedded_relay_enabled: false,
    })
}

pub(super) fn probe_server_registration_policy(
    server_url: &str,
) -> Result<ServerProbeResult, String> {
    test_server_connection(server_url)
}

pub(super) fn apply_custom_relay(
    state: &mut InMemoryBridgeState,
    relay_url: &str,
) -> Result<AppSettings, String> {
    let trimmed = relay_url.trim();
    if trimmed.is_empty() {
        return Err("The self-hosted relay address cannot be empty".to_owned());
    }
    state.settings.relay_policy = RelayPolicy::Custom(vec![trimmed.to_owned()]);
    state.settings.revision = state.settings.revision.saturating_add(1);
    Ok(state.settings.clone())
}

pub(super) fn save_ui_preferences(state: &mut InMemoryBridgeState, prefs: UiExtraPreferences) {
    state.account.server_url = prefs.server_url.clone();
    state.ui_prefs = prefs;
}

pub(super) fn add_port_forward_rule(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    custom_name: Option<String>,
    local_port: u16,
    remote_host: String,
    remote_port: u16,
) -> Result<PortForwardRuleView, String> {
    if !state.devices.iter().any(|item| item.id == device_id) {
        return Err("Target device not found".to_owned());
    }
    let target_host = remote_host.trim().to_owned();
    let name = custom_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect())
        .unwrap_or_else(|| format!("TCP :{local_port} → {target_host}:{remote_port}"));
    let rule = PortMappingRule {
        id: Uuid::new_v4(),
        name,
        protocol: PortProtocol::Tcp,
        direction: PortForwardDirection::LocalToRemote,
        bind_host: "127.0.0.1".to_owned(),
        bind_port: local_port,
        target_host,
        target_port: remote_port,
        enabled: true,
    };
    rule.validate().map_err(|err| err.to_string())?;
    if state
        .port_forward_rules
        .iter()
        .any(|existing| existing.rule.conflicts_with(&rule))
    {
        return Err(format!(
            "Local port {local_port} is already used by another forwarding rule. Please choose a different listening port"
        ));
    }
    let active_local_addr = Some(format!("{}:{}", rule.bind_host, rule.bind_port));
    let rule_id = rule.id;
    let view = PortForwardRuleView {
        rule,
        active_local_addr,
    };
    state.port_forward_owners.insert(rule_id, device_id);
    state.port_forward_rules.push(view.clone());
    Ok(view)
}

pub(super) fn toggle_port_forward_rule(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    rule_id: Uuid,
    enabled: bool,
) -> Result<PortForwardRuleView, String> {
    if !state.devices.iter().any(|item| item.id == device_id) {
        return Err("Target device not found".to_owned());
    }
    let entry = state
        .port_forward_rules
        .iter_mut()
        .find(|item| item.rule.id == rule_id)
        .ok_or_else(|| "Target port forwarding rule not found".to_owned())?;
    entry.rule.enabled = enabled;
    entry.active_local_addr = if enabled {
        Some(format!("{}:{}", entry.rule.bind_host, entry.rule.bind_port))
    } else {
        None
    };
    Ok(entry.clone())
}

pub(super) fn disconnect_incoming_controller(
    state: &mut InMemoryBridgeState,
    session_id: ghostdesk_domain::SessionId,
) -> Result<(), String> {
    let before = state.incoming_controllers.len();
    state
        .incoming_controllers
        .retain(|item| item.session_id != session_id);
    if state.incoming_controllers.len() == before {
        return Err("No matching inbound remote control connection found".to_owned());
    }
    Ok(())
}

pub(super) fn toggle_recent_target_favorite(
    state: &mut InMemoryBridgeState,
    target_input: &str,
) -> Result<Option<Device>, String> {
    let ticket = if target_input
        .trim()
        .starts_with(ghostdesk_application::directory::device_service::SHARE_TICKET_PREFIX)
    {
        ghostdesk_application::ShareTicket::decode(target_input.trim())
            .map_err(|e| e.to_string())?
    } else {
        let ep = ghostdesk_domain::EndpointIdentity::parse(target_input.trim())
            .map_err(|e| e.to_string())?;
        ghostdesk_application::ShareTicket {
            address: ghostdesk_application::ports::transport::PeerAddress::from_endpoint(ep),
            device_name: None,
            os: None,
        }
    };
    if let Some(existing) = state
        .devices
        .iter_mut()
        .find(|d| d.endpoint_id == ticket.address.endpoint_id)
    {
        existing.favorite = !existing.favorite;
        return Ok(Some(existing.clone()));
    }
    let resolved_os = ticket.os.unwrap_or(ghostdesk_domain::DeviceOs::Unknown);
    let name = ticket
        .device_name
        .as_deref()
        .filter(|n| !ghostdesk_application::is_placeholder_device_name(n))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            ghostdesk_application::default_device_display_name(resolved_os).to_owned()
        });
    let mut created = Device::new(name, ticket.address.endpoint_id, resolved_os, Utc::now())
        .map_err(|e| e.to_string())?;
    created.favorite = true;
    state.devices.push(created.clone());
    Ok(Some(created))
}

pub(super) fn remove_port_forward_rule(
    state: &mut InMemoryBridgeState,
    rule_id: Uuid,
) -> Result<(), String> {
    let before = state.port_forward_rules.len();
    state
        .port_forward_rules
        .retain(|item| item.rule.id != rule_id);
    state.port_forward_owners.remove(&rule_id);
    if state.port_forward_rules.len() == before {
        return Err("Target port forwarding rule not found".to_owned());
    }
    Ok(())
}

pub(super) fn default_remote_installed_apps() -> Vec<InstalledAppDescriptor> {
    vec![
        InstalledAppDescriptor {
            name: "Microsoft Edge".to_owned(),
            executable_path: r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
                .to_owned(),
            icon_key: Some("edge".to_owned()),
        },
        InstalledAppDescriptor {
            name: "Visual Studio Code".to_owned(),
            executable_path: r"C:\Users\Remote\AppData\Local\Programs\Microsoft VS Code\Code.exe"
                .to_owned(),
            icon_key: Some("code".to_owned()),
        },
        InstalledAppDescriptor {
            name: "Windows Terminal".to_owned(),
            executable_path: "wt.exe".to_owned(),
            icon_key: Some("terminal".to_owned()),
        },
    ]
}

pub(super) fn upsert_quick_app(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    app: QuickLaunchApp,
) -> Result<Device, String> {
    let device = state
        .devices
        .iter_mut()
        .find(|item| item.id == device_id)
        .ok_or_else(|| "Target device not found".to_owned())?;
    device
        .upsert_quick_app(app, Utc::now())
        .map_err(|err| err.to_string())?;
    Ok(device.clone())
}

pub(super) fn remove_quick_app(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    app_id: Uuid,
) -> Result<Device, String> {
    let device = state
        .devices
        .iter_mut()
        .find(|item| item.id == device_id)
        .ok_or_else(|| "Target device not found".to_owned())?;
    if !device.remove_quick_app(app_id, Utc::now()) {
        return Err("Target quick launch app not found".to_owned());
    }
    Ok(device.clone())
}

pub(super) fn list_remote_installed_apps(
    state: &InMemoryBridgeState,
    device_id: DeviceId,
) -> Result<Vec<InstalledAppDescriptor>, String> {
    if !state.devices.iter().any(|item| item.id == device_id) {
        return Err("Target device not found".to_owned());
    }
    Ok(state.remote_installed_apps.clone())
}

pub(super) fn launch_quick_app(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    app: QuickLaunchApp,
) -> Result<(), String> {
    if !state.devices.iter().any(|item| item.id == device_id) {
        return Err("Target device not found".to_owned());
    }
    app.validate().map_err(|err| err.to_string())?;
    state.launched_quick_apps.push((device_id, app));
    Ok(())
}

pub(super) fn start_file_upload(
    state: &mut InMemoryBridgeState,
    local_paths: Vec<String>,
) -> Result<Vec<TransferProgressItem>, String> {
    if local_paths.is_empty() {
        return Err("Please select at least one file to send on the desktop".to_owned());
    }
    let now = Utc::now();
    let mut created = Vec::new();
    for path in local_paths {
        let file_name = path
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("file.bin")
            .to_owned();
        let task = TransferTask::new(
            TransferTaskSpec {
                direction: TransferDirection::Upload,
                file_name: file_name.clone(),
                local_path: path,
                remote_path: format!("Downloads/{file_name}"),
                total_bytes: 1_048_576,
                chunk_size: DEFAULT_TRANSFER_CHUNK_SIZE,
                expected_blake3: None,
            },
            now,
        )
        .map_err(|err| err.to_string())?;
        let item = TransferProgressItem {
            task,
            throughput_bytes_per_sec: 0,
            path_kind: TransportPathKind::DirectLan,
        };
        state.transfers.push(item.clone());
        created.push(item);
    }
    Ok(created)
}

pub(super) fn transition_transfer(
    state: &mut InMemoryBridgeState,
    transfer_id: TransferId,
    target: TransferState,
) -> Result<(), String> {
    let item = state
        .transfers
        .iter_mut()
        .find(|entry| entry.task.id == transfer_id)
        .ok_or_else(|| "Target transfer task not found".to_owned())?;
    item.task
        .transition_to(target, Utc::now())
        .map_err(|err| err.to_string())
}

pub(super) fn retry_transfer(
    state: &mut InMemoryBridgeState,
    transfer_id: TransferId,
) -> Result<TransferProgressItem, String> {
    let previous = state
        .transfers
        .iter()
        .find(|entry| entry.task.id == transfer_id)
        .cloned()
        .ok_or_else(|| "Target transfer task not found".to_owned())?;
    let retried = TransferTask::new(
        TransferTaskSpec {
            direction: previous.task.direction,
            file_name: previous.task.file_name,
            local_path: previous.task.local_path,
            remote_path: previous.task.remote_path,
            total_bytes: previous.task.total_bytes,
            chunk_size: previous.task.chunk_size,
            expected_blake3: previous.task.expected_blake3,
        },
        Utc::now(),
    )
    .map_err(|err| err.to_string())?;
    let item = TransferProgressItem {
        task: retried,
        throughput_bytes_per_sec: 0,
        path_kind: previous.path_kind,
    };
    state.transfers.push(item.clone());
    Ok(item)
}

pub(super) fn wake_device(state: &InMemoryBridgeState, device_id: DeviceId) -> Result<(), String> {
    let device = state
        .devices
        .iter()
        .find(|item| item.id == device_id)
        .ok_or_else(|| "Target device not found".to_owned())?;
    if device.wol.is_none() {
        return Err("This device has no Wake-on-LAN MAC address configured".to_owned());
    }
    Ok(())
}

pub(super) fn rename_device(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    new_name: String,
) -> Result<Device, String> {
    let device = state
        .devices
        .iter_mut()
        .find(|item| item.id == device_id)
        .ok_or_else(|| "Target device not found".to_owned())?;
    device
        .rename(new_name, Utc::now())
        .map_err(|e| e.to_string())?;
    Ok(device.clone())
}

pub(super) fn toggle_favorite(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
) -> Result<Device, String> {
    let device = state
        .devices
        .iter_mut()
        .find(|item| item.id == device_id)
        .ok_or_else(|| "Target device not found".to_owned())?;
    device.favorite = !device.favorite;
    device.updated_at = Utc::now();
    Ok(device.clone())
}

pub(super) fn upsert_preset(
    state: &mut InMemoryBridgeState,
    device_id: DeviceId,
    preset: QuickLaunchPreset,
) -> Result<Device, String> {
    let device = state
        .devices
        .iter_mut()
        .find(|item| item.id == device_id)
        .ok_or_else(|| "Target device not found".to_owned())?;
    device
        .upsert_preset(preset, Utc::now())
        .map_err(|e| e.to_string())?;
    Ok(device.clone())
}
