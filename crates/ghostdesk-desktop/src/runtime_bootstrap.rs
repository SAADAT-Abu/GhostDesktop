//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Utc;
use crossbeam_channel::Sender;
use ghostdesk_application::{
    AppError, FileTransferService, HostSessionOrchestrator, PortForwardService,
    ports::{
        audio::AudioEndpointPort,
        media::DisplayInfo,
        storage::{AppSettings, SecretVault},
        system::{ClipboardPort, HostPowerControlPort, PlatformPermissionPort},
        terminal::PersistentTerminalPort,
    },
};
use ghostdesk_domain::{DeviceId, PortMappingRule};
use ghostdesk_infrastructure::{
    DriverHealthReport, EncryptedSecretVault, GHOSTDESK_SERVICE_NAME, HostServiceConfigPatch,
    SystemClipboardPort, SystemVirtualDisplayPort, create_sleep_inhibitor, encode_host_secret_b64,
    probe_driver_health, query_windows_service_status,
};
use ghostdesk_media::{
    CaptureFactory, has_audio_capture_endpoint, has_audio_playback_endpoint,
    has_paired_virtual_mic_endpoint,
};
use ghostdesk_transport::{
    CustomRelayHint, EndpointConfig, IrohTransportEndpoint, LanDiscoveryConfig, MdnsLanDiscovery,
};
use ghostdesk_ui::{PeripheralDriverSnapshot, UiExtraPreferences};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use super::{
    PIN_WATCHDOG_INTERVAL, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY, VIEWER_IDENTITY_SEED_VAULT_KEY,
    WindowCommand, initialize_lan_advertising,
};
use crate::{
    account_sync::{ACCOUNT_SESSION_VAULT_KEY, decode_stored_account_session_json},
    desktop_prefs::DesktopPrefsManager,
    host_service::{HostRuntimeDeps, HostRuntimeService},
    port_forward_runtime::PortForwardRuntime,
    service_host_client::{ServiceHostClient, map_ui_auth_mode_to_dto},
    shared_peer::generate_pin_entropy,
    transfer_manager::TransferManager,
};

pub struct LoadedVaultServiceSecrets {
    pub unattended_secret: Option<zeroize::Zeroizing<Vec<u8>>>,
    pub unattended_secret_patch: ghostdesk_infrastructure::PatchValue<String>,
    pub account_session_json: Option<String>,
    pub account_session_patch: ghostdesk_infrastructure::PatchValue<String>,
}

pub async fn load_vault_service_secrets(vault: &dyn SecretVault) -> LoadedVaultServiceSecrets {
    let (unattended_secret, unattended_secret_patch) = match vault
        .load_secret(UNATTENDED_CHALLENGE_SECRET_VAULT_KEY)
        .await
    {
        Ok(Some(raw)) if !raw.is_empty() => {
            let sec = zeroize::Zeroizing::new(raw);
            let patch =
                ghostdesk_infrastructure::PatchValue::Set(encode_host_secret_b64(sec.as_slice()));
            (Some(sec), patch)
        }
        Ok(_) => (None, ghostdesk_infrastructure::PatchValue::Clear),
        Err(err) => {
            warn!(
                "Failed to read the unattended key from the encrypted Vault; keeping the service's existing key: {err}"
            );
            (None, ghostdesk_infrastructure::PatchValue::Unchanged)
        }
    };
    let (account_session_json, account_session_patch) = match vault
        .load_secret(ACCOUNT_SESSION_VAULT_KEY)
        .await
    {
        Ok(Some(raw)) => match decode_stored_account_session_json(&raw) {
            Ok(Some(text)) => (
                Some(text.clone()),
                ghostdesk_infrastructure::PatchValue::Set(text),
            ),
            Ok(None) => (None, ghostdesk_infrastructure::PatchValue::Clear),
            Err(err) => {
                warn!(
                    "Failed to decode the encrypted Vault cloud session; keeping the service's existing session: {err}"
                );
                (None, ghostdesk_infrastructure::PatchValue::Unchanged)
            }
        },
        Ok(None) => (None, ghostdesk_infrastructure::PatchValue::Clear),
        Err(err) => {
            warn!(
                "Failed to read the encrypted Vault cloud session; keeping the service's existing session: {err}"
            );
            (None, ghostdesk_infrastructure::PatchValue::Unchanged)
        }
    };
    LoadedVaultServiceSecrets {
        unattended_secret,
        unattended_secret_patch,
        account_session_json,
        account_session_patch,
    }
}

pub(crate) fn resolve_startup_assist_auth_mode(
    has_explicit_assist_auth_mode: bool,
    ui_mode: ghostdesk_ui::AssistAuthMode,
    allow_unattended: bool,
    has_unattended_secret: bool,
) -> ghostdesk_ui::AssistAuthMode {
    if has_explicit_assist_auth_mode {
        ui_mode
    } else if allow_unattended && has_unattended_secret {
        ghostdesk_ui::AssistAuthMode::Both
    } else {
        ghostdesk_ui::AssistAuthMode::PinOnly
    }
}

pub(super) struct ServiceHostBootstrapArgs<'a> {
    pub(super) runtime_handle: &'a tokio::runtime::Handle,
    pub(super) isolated_env: bool,
    pub(super) vault: &'a EncryptedSecretVault,
    pub(super) host_seed: zeroize::Zeroizing<[u8; 32]>,
    pub(super) settings: &'a AppSettings,
    pub(super) ui_prefs: &'a UiExtraPreferences,
    pub(super) has_explicit_assist_auth_mode: bool,
    pub(super) has_unattended_secret: bool,
    pub(super) unattended_secret_patch: ghostdesk_infrastructure::PatchValue<String>,
    pub(super) account_session_patch: ghostdesk_infrastructure::PatchValue<String>,
    pub(super) window_cmd_tx: &'a Sender<WindowCommand>,
}

pub(super) async fn connect_service_host_and_select_seed(
    args: ServiceHostBootstrapArgs<'_>,
) -> Result<(Option<Arc<ServiceHostClient>>, zeroize::Zeroizing<[u8; 32]>), AppError> {
    let service_host = if cfg!(windows) && !args.isolated_env {
        let service_active = query_windows_service_status(GHOSTDESK_SERVICE_NAME)
            .map(|state| state.is_active_or_starting())
            .unwrap_or(false);
        if service_active {
            let startup_auth_mode = resolve_startup_assist_auth_mode(
                args.has_explicit_assist_auth_mode,
                args.ui_prefs.assist_auth_mode,
                args.settings.access_policy.allow_unattended,
                args.has_unattended_secret,
            );
            let initial_patch = HostServiceConfigPatch {
                device_name: Some(args.settings.device_name.clone()),
                relay_policy: Some(args.settings.relay_policy.clone()),
                access_policy: Some(args.settings.access_policy.clone()),
                enable_lan_discovery: Some(args.settings.enable_lan_discovery),
                assist_auth_mode: Some(map_ui_auth_mode_to_dto(startup_auth_mode)),
                allow_file_transfer: Some(args.ui_prefs.allow_assist_file_transfer),
                allow_same_account: Some(args.ui_prefs.allow_same_account_control),
                unattended_secret_b64: args.unattended_secret_patch,
                account_session_json: args.account_session_patch,
                preferred_virtual_display: ghostdesk_infrastructure::PatchValue::from_clearable(
                    args.ui_prefs.preferred_virtual_display_driver.clone(),
                ),
                preferred_virtual_audio: ghostdesk_infrastructure::PatchValue::from_clearable(
                    args.ui_prefs.preferred_virtual_audio_driver.clone(),
                ),
                hardware_codec_enabled: Some(args.ui_prefs.hardware_codec_enabled),
                keep_virtual_displays_on_disconnect: Some(
                    args.ui_prefs.keep_virtual_displays_on_disconnect,
                ),
                config_revision: None,
            };
            Some(
                ServiceHostClient::connect_and_adopt(
                    args.runtime_handle.clone(),
                    *args.host_seed,
                    args.settings.device_name.clone(),
                    initial_patch,
                    args.window_cmd_tx.clone(),
                )
                .await,
            )
        } else {
            None
        }
    } else {
        None
    };

    let endpoint_seed = if service_host.is_some() {
        load_or_create_viewer_seed(args.vault).await?
    } else {
        args.host_seed
    };
    Ok((service_host, endpoint_seed))
}

pub(super) async fn probe_drivers_and_apply_host_capabilities(
    ui_prefs: &UiExtraPreferences,
    power_control: &Arc<dyn HostPowerControlPort>,
    permission_checker: &Arc<dyn PlatformPermissionPort>,
    host_orchestrator: &HostSessionOrchestrator,
) -> (PeripheralDriverSnapshot, Option<DriverHealthReport>) {
    let init_pref_display = ui_prefs.preferred_virtual_display_driver.clone();
    let init_pref_audio = ui_prefs.preferred_virtual_audio_driver.clone();
    let (initial_peripheral_drivers, initial_driver_report, media_mic_ok, playback_ok, capture_ok) =
        tokio::task::spawn_blocking(move || {
            let report = probe_driver_health();
            let snapshot = crate::ui_bridge::map_driver_health_to_snapshot_with_prefs(
                &report,
                init_pref_display.as_deref(),
                init_pref_audio.as_deref(),
            );
            (
                snapshot,
                Some(report),
                has_paired_virtual_mic_endpoint(),
                has_audio_playback_endpoint(),
                has_audio_capture_endpoint(),
            )
        })
        .await
        .unwrap_or_else(|_| {
            (
                PeripheralDriverSnapshot::default(),
                None,
                false,
                false,
                false,
            )
        });

    let mut platform_caps = power_control.capabilities();
    if let Some(ref report) = initial_driver_report {
        crate::ui_bridge::sync_host_capabilities_from_driver_report(
            &mut platform_caps,
            report,
            media_mic_ok,
            playback_ok,
            capture_ok,
        );
    } else {
        platform_caps.supports_system_audio = capture_ok;
        platform_caps.supports_mic_passthrough = media_mic_ok;
        platform_caps.supports_voice_intercom = playback_ok;
    }
    platform_caps.supports_clipboard = true;
    platform_caps.supports_remote_terminal = true;
    if platform_caps.missing_permissions.is_empty() {
        platform_caps.missing_permissions =
            permission_checker.check_permissions().missing_permissions;
    }
    host_orchestrator.set_platform_capabilities(platform_caps);

    (initial_peripheral_drivers, initial_driver_report)
}

pub(super) struct HostServiceStartParams {
    pub(super) config_root: std::path::PathBuf,
    pub(super) virtual_display: Arc<SystemVirtualDisplayPort>,
    pub(super) viewport_fit_controller: Arc<ghostdesk_infrastructure::HostViewportFitController>,
    pub(super) runtime_handle: tokio::runtime::Handle,
    pub(super) loopback_only: bool,
    pub(super) isolated_env: bool,
    pub(super) use_acceptance_capturer: bool,
    pub(super) is_service_delegated: bool,
    pub(super) preferred_virtual_audio: Option<String>,
    pub(super) endpoint: Arc<IrohTransportEndpoint>,
    pub(super) host_orchestrator: Arc<HostSessionOrchestrator>,
    pub(super) file_transfer: Arc<FileTransferService>,
    pub(super) clipboard: Arc<SystemClipboardPort>,
    pub(super) power_control: Arc<dyn HostPowerControlPort>,
    pub(super) audio_endpoint: Arc<dyn AudioEndpointPort>,
    pub(super) terminal_port: Arc<dyn PersistentTerminalPort>,
    pub(super) prefs: Arc<DesktopPrefsManager>,
    pub(super) vault: Arc<EncryptedSecretVault>,
    pub(super) cached_settings: Arc<Mutex<AppSettings>>,
    pub(super) displays: Vec<DisplayInfo>,
    pub(super) allow_file_transfer: Arc<AtomicBool>,
    pub(super) window_cmd_tx: Sender<WindowCommand>,
}

pub(super) fn build_and_start_host_service(
    params: HostServiceStartParams,
) -> Arc<HostRuntimeService> {
    let sys_clip = Arc::clone(&params.clipboard);
    if !params.isolated_env {
        ghostdesk_infrastructure::bind_privacy_virtual_display_port(Some(Arc::clone(
            &params.virtual_display,
        )));
    }
    let clip_port: Option<Arc<dyn ClipboardPort>> = Some(params.clipboard);
    let endpoint_for_adopt = Arc::clone(&params.endpoint);
    let orchestrator_for_adopt = Arc::clone(&params.host_orchestrator);
    let prefs_for_adopt = Arc::clone(&params.prefs);
    let vault_for_adopt = Arc::clone(&params.vault);
    let settings_for_adopt = Arc::clone(&params.cached_settings);
    let allow_ft_for_adopt = Arc::clone(&params.allow_file_transfer);

    let mut host_deps = HostRuntimeDeps::production_with_power_control(
        params.endpoint,
        params.host_orchestrator,
        params.file_transfer,
        clip_port,
        params.displays.clone(),
        params.prefs.resolve_download_dir(),
        params.power_control,
    );
    host_deps.audio_endpoint = (!params.loopback_only).then_some(params.audio_endpoint);
    host_deps.terminal_port = Some(params.terminal_port);
    host_deps.sleep_inhibitor = (!params.loopback_only).then(create_sleep_inhibitor);
    let prefs_for_dir = params.prefs;
    host_deps.download_dir_resolver = Arc::new(move || prefs_for_dir.resolve_download_dir());
    host_deps.allow_file_transfer = params.allow_file_transfer;
    host_deps.apply_acceptance_capturer_fallback(params.use_acceptance_capturer);
    let tx_for_service = params.window_cmd_tx.clone();
    let tx_host_state = params.window_cmd_tx;
    host_deps.on_sessions_changed = Some(Arc::new(move || {
        let _ = tx_host_state.send(WindowCommand::SyncIncomingHostState);
    }));

    let host_service = if params.is_service_delegated {
        HostRuntimeService::start_inactive(host_deps)
    } else {
        let svc = HostRuntimeService::start(&params.runtime_handle, host_deps);
        svc.set_preferred_virtual_mic(params.preferred_virtual_audio);
        svc
    };
    host_service.set_config_root(params.config_root);
    host_service.set_system_virtual_display(params.virtual_display);
    host_service.set_viewport_fit_controller(params.viewport_fit_controller);
    host_service.set_system_clipboard(sys_clip);
    host_service.set_window_command_sender(tx_for_service);
    host_service.set_service_adopt_patch_builder(Arc::new(move || {
        let endpoint = Arc::clone(&endpoint_for_adopt);
        let orchestrator = Arc::clone(&orchestrator_for_adopt);
        let prefs = Arc::clone(&prefs_for_adopt);
        let vault = Arc::clone(&vault_for_adopt);
        let cached_settings = Arc::clone(&settings_for_adopt);
        let allow_ft = Arc::clone(&allow_ft_for_adopt);
        Box::pin(async move {
            let ui_prefs = prefs.ui_preferences();
            let (enable_lan_discovery, cached_access_policy) = {
                let guard = cached_settings.lock().unwrap_or_else(|p| p.into_inner());
                (guard.enable_lan_discovery, guard.access_policy.clone())
            };
            let loaded_secrets = load_vault_service_secrets(vault.as_ref()).await;
            let startup_auth_mode = resolve_startup_assist_auth_mode(
                prefs.has_explicit_assist_auth_mode(),
                ui_prefs.assist_auth_mode,
                cached_access_policy.allow_unattended,
                loaded_secrets.unattended_secret.is_some(),
            );

            HostServiceConfigPatch {
                device_name: Some(orchestrator.host_name()),
                relay_policy: Some(endpoint.relay_policy()),
                access_policy: Some(cached_access_policy),
                enable_lan_discovery: Some(enable_lan_discovery),
                assist_auth_mode: Some(map_ui_auth_mode_to_dto(startup_auth_mode)),
                allow_file_transfer: Some(allow_ft.load(Ordering::Relaxed)),
                allow_same_account: Some(ui_prefs.allow_same_account_control),
                unattended_secret_b64: loaded_secrets.unattended_secret_patch,
                account_session_json: loaded_secrets.account_session_patch,
                preferred_virtual_display: ghostdesk_infrastructure::PatchValue::from_clearable(
                    ui_prefs.preferred_virtual_display_driver.clone(),
                ),
                preferred_virtual_audio: ghostdesk_infrastructure::PatchValue::from_clearable(
                    ui_prefs.preferred_virtual_audio_driver.clone(),
                ),
                hardware_codec_enabled: Some(ui_prefs.hardware_codec_enabled),
                keep_virtual_displays_on_disconnect: Some(
                    ui_prefs.keep_virtual_displays_on_disconnect,
                ),
                config_revision: None,
            }
        })
    }));

    if !params.isolated_env && !params.is_service_delegated {
        let fallback_displays = params.displays;
        host_service.set_drop_target_resolver(Arc::new(
            move |display_id, x_norm, y_norm, fallback_dir| {
                let live_displays = CaptureFactory::enumerate_displays()
                    .ok()
                    .filter(|list| !list.is_empty())
                    .unwrap_or_else(|| fallback_displays.clone());
                if let Some((screen_x, screen_y)) =
                    ghostdesk_infrastructure::normalized_drop_to_screen_point(
                        &live_displays,
                        display_id,
                        x_norm,
                        y_norm,
                    )
                {
                    ghostdesk_infrastructure::resolve_drop_target_dir_at_point(
                        screen_x,
                        screen_y,
                        fallback_dir,
                    )
                } else {
                    ghostdesk_infrastructure::resolve_system_default_drop_dir(fallback_dir)
                }
            },
        ));
    }
    host_service
}

pub(super) fn interactive_app_desktop() -> bool {
    crate::host_net_diag::standalone_app_authorized()
}

pub(super) fn build_startup_endpoint_config(
    loopback_only: bool,
    endpoint_seed: [u8; 32],
    relay_policy: ghostdesk_application::ports::transport::RelayPolicy,
    startup_relay_hint: CustomRelayHint,
    is_service_delegated: bool,
) -> EndpointConfig {
    let mut ep_config = if loopback_only {
        EndpointConfig::loopback().with_secret_key(endpoint_seed)
    } else {
        EndpointConfig::default()
            .with_secret_key(endpoint_seed)
            .with_relay_policy(relay_policy)
            .with_custom_relay_hint(startup_relay_hint)
            .with_mdns(false)
            .with_online_timeout(Duration::from_secs(4))
    };
    if is_service_delegated {
        ep_config.accept_incoming = false;
    } else {
        ep_config.accept_standalone_app =
            cfg!(windows) && crate::virtual_clip_bridge::is_interactive_desktop_session();
    }
    ep_config
}

pub(super) async fn init_lan_discovery(
    loopback_only: bool,
    settings: &AppSettings,
    is_service_delegated: bool,
    endpoint: &Arc<IrohTransportEndpoint>,
) -> Option<Arc<MdnsLanDiscovery>> {
    if loopback_only {
        return None;
    }
    match MdnsLanDiscovery::attach_to_transport(endpoint, LanDiscoveryConfig::default()).await {
        Ok(mdns) => {
            if let Err(err) =
                initialize_lan_advertising(mdns.as_ref(), settings, is_service_delegated).await
            {
                warn!("Failed to initialize the LAN mDNS broadcast state: {err}");
            }
            Some(mdns)
        }
        Err(err) => {
            warn!("LAN mDNS discovery failed to initialize; continuing in degraded mode: {err}");
            None
        }
    }
}

pub(super) struct TransferAndPortForwardServices {
    pub(super) file_transfer: Arc<FileTransferService>,
    pub(super) transfer_manager: Arc<TransferManager>,
    pub(super) port_forward: Arc<PortForwardService>,
    pub(super) pf_owners: HashMap<Uuid, DeviceId>,
    pub(super) port_forward_runtime: Arc<PortForwardRuntime>,
}

pub(super) fn init_transfer_and_port_forward(
    prefs: &DesktopPrefsManager,
    window_cmd_tx: &Sender<WindowCommand>,
) -> TransferAndPortForwardServices {
    let file_transfer = Arc::new(FileTransferService::new());
    let transfer_manager = TransferManager::new(Arc::clone(&file_transfer));
    {
        let tx_transfer = window_cmd_tx.clone();
        let last_notified = Mutex::new(Instant::now() - Duration::from_millis(200));
        transfer_manager.set_on_progress_change(Arc::new(move || {
            let mut guard = last_notified.lock().unwrap_or_else(|p| p.into_inner());
            if guard.elapsed() >= Duration::from_millis(80) {
                *guard = Instant::now();
                let _ = tx_transfer.send(WindowCommand::RefreshTransferSnapshots);
            }
        }));
    }

    let port_forward = Arc::new(PortForwardService::new());
    let mut pf_owners = HashMap::new();
    for persisted in prefs.persisted_port_forward_rules() {
        if let Some(dev_id) = persisted.device_id {
            pf_owners.insert(persisted.rule.id, dev_id);
        }
        let restored = PortMappingRule {
            enabled: false,
            ..persisted.rule
        };
        if let Err(err) = port_forward.upsert_rule(restored) {
            warn!("Failed to restore a persisted port forwarding rule; skipped: {err}");
        }
    }
    TransferAndPortForwardServices {
        file_transfer,
        transfer_manager,
        port_forward,
        pf_owners,
        port_forward_runtime: Arc::new(PortForwardRuntime::new()),
    }
}

pub(super) fn spawn_temporary_pin_watchdog(
    runtime_handle: &tokio::runtime::Handle,
    host_orchestrator: Arc<HostSessionOrchestrator>,
    current_pin: Arc<Mutex<String>>,
    cancel: CancellationToken,
) {
    runtime_handle.spawn(async move {
        let mut interval = tokio::time::interval(PIN_WATCHDOG_INTERVAL);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = interval.tick() => {
                    if let Ok(entropy) = generate_pin_entropy()
                        && let Ok(pin) = host_orchestrator.ensure_fresh_temporary_pin(entropy, Utc::now())
                    {
                        *current_pin.lock().unwrap_or_else(|p| p.into_inner()) =
                            pin.code().to_owned();
                    }
                }
            }
        }
    });
}

async fn load_or_create_viewer_seed(
    vault: &EncryptedSecretVault,
) -> Result<zeroize::Zeroizing<[u8; 32]>, AppError> {
    if let Ok(Some(raw)) = vault.load_secret(VIEWER_IDENTITY_SEED_VAULT_KEY).await
        && let Ok(existing) = <[u8; 32]>::try_from(raw.as_slice())
    {
        return Ok(zeroize::Zeroizing::new(existing));
    }
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut_slice()).map_err(|err| {
        AppError::Internal(format!(
            "Failed to generate the desktop controller random identity seed: {err}"
        ))
    })?;
    vault
        .store_secret(VIEWER_IDENTITY_SEED_VAULT_KEY, seed.as_slice())
        .await?;
    Ok(seed)
}
