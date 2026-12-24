//! @author kongweiguang

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock, Weak, atomic::Ordering},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender};
use ghostdesk_application::{
    AppError, AssistAuthMode as AppAssistAuthMode, AuthMethod, is_placeholder_device_name,
    ports::{
        media::{DisplayInfo, VirtualDisplaySpec},
        storage::{AppSettings, DeviceRepository, SettingsStore, ThemePreference},
        transport::{LanDiscovery, TransportEndpoint},
    },
};
use ghostdesk_domain::{Device, DeviceId, DeviceOs, EndpointIdentity, SessionId};
use ghostdesk_ui::{AssistAuthMode as UiAssistAuthMode, UiAppBridge};
use tracing::warn;

use super::DesktopRuntime;
use crate::{
    device_hygiene::{extract_local_physical_unicast_ips, is_ghost_local_device},
    shared_peer::current_device_os,
    ui_bridge::DesktopUiBridge,
    viewer_session::LiveViewerSession,
};

pub(crate) struct PendingSettingsSave {
    pub(crate) draft: AppSettings,
    pub(crate) expected_revision: u64,
    pub(crate) prev_launch_on_startup: bool,
}

pub const fn should_advertise_lan(
    enable_lan_discovery: bool,
    allow_incoming: bool,
    service_delegated: bool,
) -> bool {
    enable_lan_discovery && allow_incoming && !service_delegated
}

pub async fn initialize_lan_advertising(
    discovery: &dyn LanDiscovery,
    settings: &AppSettings,
    service_delegated: bool,
) -> Result<(), AppError> {
    if !should_advertise_lan(
        settings.enable_lan_discovery,
        settings.access_policy.allow_incoming,
        service_delegated,
    ) {
        return Ok(());
    }
    discovery
        .start_advertising(&settings.device_name, current_device_os())
        .await
}

pub async fn sync_lan_advertising(
    discovery: &dyn LanDiscovery,
    device_name: &str,
    enable_lan_discovery: bool,
    allow_incoming: bool,
    service_delegated: bool,
) -> Result<(), AppError> {
    if should_advertise_lan(enable_lan_discovery, allow_incoming, service_delegated) {
        discovery
            .start_advertising(device_name, current_device_os())
            .await
    } else {
        discovery.stop_advertising().await
    }
}

struct ConfirmedSettingsEntry {
    cache: Weak<Mutex<AppSettings>>,
    settings: AppSettings,
}

static CONFIRMED_SETTINGS: OnceLock<Mutex<Vec<ConfirmedSettingsEntry>>> = OnceLock::new();

fn confirmed_settings_registry() -> &'static Mutex<Vec<ConfirmedSettingsEntry>> {
    CONFIRMED_SETTINGS.get_or_init(|| Mutex::new(Vec::new()))
}

type GuiOptimisticTransactionHook = Arc<dyn Fn() + Send + Sync + 'static>;
static GUI_OPTIMISTIC_TRANSACTION_HOOK: OnceLock<Mutex<Option<GuiOptimisticTransactionHook>>> =
    OnceLock::new();

fn gui_optimistic_transaction_hook() -> &'static Mutex<Option<GuiOptimisticTransactionHook>> {
    GUI_OPTIMISTIC_TRANSACTION_HOOK.get_or_init(|| Mutex::new(None))
}

pub enum WindowCommand {
    Standalone(Box<crate::windowing::StandaloneCommand>),
    OpenSessionWindow {
        session: Arc<LiveViewerSession>,
    },
    OpenSecondaryDisplayWindow {
        session: Arc<LiveViewerSession>,
        display_id: u16,
    },
    CloseSecondaryDisplayWindow {
        session_id: SessionId,
        display_id: u16,
    },
    FocusSessionWindow {
        session_id: SessionId,
    },
    CloseSessionWindow {
        session_id: SessionId,
    },
    FocusConsoleWindow,
    OpenConsoleShortcutSettings,
    RefreshConsoleSnapshots,
    ConfigSyncResult {
        revision: u64,
        result: Result<(), String>,
    },
    UnattendedPasswordResult {
        operation_id: u64,
        cleared: bool,
        result: Result<(), String>,
    },
    AppEditFailed(String),
    SettingsSaveFailed(String),
    RefreshTransferSnapshots,
    OpenFileTransferWindow {
        device_id: DeviceId,
    },
    OpenTerminalWindow {
        device_id: DeviceId,
    },
    OpenConsoleFileDrawer {
        device_id: Option<DeviceId>,
    },
    OpenConsolePortForwardDrawer {
        device_id: Option<DeviceId>,
    },
    RefreshAllThemes {
        preference: ThemePreference,
        reduce_motion: bool,
    },
    SyncSystemCursorVisibility,
    SyncIncomingHostState,
    SetControlledBannerCollapsed {
        collapsed: bool,
    },
    OpenBeingControlledConsole,
    SessionLocalShortcut {
        session_id: SessionId,
        secondary_display_id: Option<u16>,
        action: ghostdesk_ui::LocalShortcutAction,
    },
    QuitApplication,
}

pub fn map_ui_assist_auth_mode(mode: UiAssistAuthMode) -> AppAssistAuthMode {
    match mode {
        UiAssistAuthMode::PinOnly => AppAssistAuthMode::TempPinOnly,
        UiAssistAuthMode::UnattendedOnly => AppAssistAuthMode::UnattendedOnly,
        UiAssistAuthMode::Both => AppAssistAuthMode::Both,
    }
}

pub fn resolve_launch_auth_strategy(
    credential: Option<&str>,
) -> (AuthMethod, Option<AuthMethod>, Vec<u8>) {
    match credential.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) if secret.len() == 6 && secret.bytes().all(|b| b.is_ascii_digit()) => (
            AuthMethod::TemporaryPin,
            Some(AuthMethod::UnattendedPassword),
            secret.as_bytes().to_vec(),
        ),
        Some(password) => (
            AuthMethod::UnattendedPassword,
            None,
            password.as_bytes().to_vec(),
        ),
        None => (AuthMethod::TrustedPeerKey, None, b"trusted-peer".to_vec()),
    }
}

pub fn select_auth_method_for_challenge(
    credential: Option<&str>,
    allowed_methods: &[AuthMethod],
) -> Option<AuthMethod> {
    match credential.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) if secret.len() == 6 && secret.bytes().all(|b| b.is_ascii_digit()) => {
            if allowed_methods.contains(&AuthMethod::TemporaryPin) {
                Some(AuthMethod::TemporaryPin)
            } else if allowed_methods.contains(&AuthMethod::UnattendedPassword) {
                Some(AuthMethod::UnattendedPassword)
            } else {
                None
            }
        }
        Some(_) => allowed_methods
            .contains(&AuthMethod::UnattendedPassword)
            .then_some(AuthMethod::UnattendedPassword),
        None => allowed_methods
            .contains(&AuthMethod::TrustedPeerKey)
            .then_some(AuthMethod::TrustedPeerKey),
    }
}

pub fn primary_local_display_spec(displays: &[DisplayInfo]) -> Option<VirtualDisplaySpec> {
    let primary = displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())?;
    if primary.width == 0 || primary.height == 0 {
        return None;
    }
    Some(VirtualDisplaySpec::super_screen(
        primary.width,
        primary.height,
        primary.refresh_hz.max(30),
    ))
}

impl DesktopRuntime {
    pub fn take_window_command_receiver(&self) -> Option<Receiver<WindowCommand>> {
        self.window_cmd_rx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    pub fn window_command_sender(&self) -> Sender<WindowCommand> {
        self.window_cmd_tx.clone()
    }

    pub fn is_service_delegated(&self) -> bool {
        self.service_host.is_some()
    }

    pub fn effective_host_endpoint_id(&self) -> EndpointIdentity {
        self.service_host
            .as_ref()
            .map(|svc| svc.endpoint_id())
            .unwrap_or_else(|| self.endpoint.local_endpoint_id())
    }

    pub fn is_local_self_endpoint(&self, ep: &EndpointIdentity) -> bool {
        *ep == self.endpoint.local_endpoint_id()
            || self
                .service_host
                .as_ref()
                .is_some_and(|svc| svc.endpoint_id() == *ep)
    }

    pub fn incoming_controller_snapshots(&self) -> Vec<ghostdesk_ui::IncomingControllerSession> {
        if let Some(ref svc) = self.service_host {
            return svc.incoming_controllers();
        }
        self.host_service.incoming_controller_snapshots()
    }

    pub fn ui_bridge(self: &Arc<Self>) -> Arc<dyn UiAppBridge> {
        DesktopUiBridge::new(Arc::clone(self))
    }

    pub fn cached_settings(&self) -> AppSettings {
        self.cached_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    #[doc(hidden)]
    pub fn set_gui_optimistic_transaction_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *gui_optimistic_transaction_hook()
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = hook;
    }

    pub(crate) fn run_gui_optimistic_transaction_hook_for_test(&self) {
        let hook = gui_optimistic_transaction_hook()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn ensure_confirmed_settings_baseline(&self) {
        let current = self
            .cached_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let cache = Arc::downgrade(&self.cached_settings);
        let cache_ptr = cache.as_ptr();
        let mut registry = confirmed_settings_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        registry.retain(|entry| entry.cache.strong_count() > 0);
        if !registry
            .iter()
            .any(|entry| entry.cache.as_ptr() == cache_ptr)
        {
            registry.push(ConfirmedSettingsEntry {
                cache,
                settings: current,
            });
        }
    }

    #[doc(hidden)]
    pub fn last_confirmed_settings(&self) -> AppSettings {
        self.ensure_confirmed_settings_baseline();
        let cache_ptr = Arc::as_ptr(&self.cached_settings);
        let registry = confirmed_settings_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        registry
            .iter()
            .find(|entry| entry.cache.as_ptr() == cache_ptr && entry.cache.strong_count() > 0)
            .map(|entry| entry.settings.clone())
            .unwrap_or_else(|| {
                self.cached_settings
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            })
    }

    fn record_confirmed_settings(&self, settings: &AppSettings, force: bool) {
        let cache = Arc::downgrade(&self.cached_settings);
        let cache_ptr = cache.as_ptr();
        let mut registry = confirmed_settings_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        registry.retain(|entry| entry.cache.strong_count() > 0);
        if let Some(entry) = registry
            .iter_mut()
            .find(|entry| entry.cache.as_ptr() == cache_ptr)
        {
            if force || settings.revision >= entry.settings.revision {
                entry.settings = settings.clone();
            }
        } else {
            registry.push(ConfirmedSettingsEntry {
                cache,
                settings: settings.clone(),
            });
        }
    }

    pub fn update_cached_settings(&self, settings: AppSettings) {
        let _queue = self
            .settings_save_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        {
            *self
                .cached_settings
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = settings.clone();
        }
        self.record_confirmed_settings(&settings, true);
    }

    pub(crate) fn update_cached_settings_if_not_stale(&self, saved: &AppSettings) {
        let _queue = self
            .settings_save_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        {
            let mut cached = self
                .cached_settings
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if saved.revision >= cached.revision {
                *cached = saved.clone();
            }
        }
        self.record_confirmed_settings(saved, false);
    }

    pub fn update_cached_settings_if_newer(&self, saved: &AppSettings) {
        let _queue = self
            .settings_save_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        {
            let mut cached = self
                .cached_settings
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if saved.revision > cached.revision {
                *cached = saved.clone();
            }
        }
        self.record_confirmed_settings(saved, false);
    }

    pub(crate) fn commit_advertised_relay_settings(&self, mut saved: AppSettings) {
        let queue = self
            .settings_save_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut cached = self
            .cached_settings
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cache_ptr = Arc::as_ptr(&self.cached_settings);
        let mut registry = confirmed_settings_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        registry.retain(|entry| entry.cache.strong_count() > 0);

        let confirmed_launch_on_startup = registry
            .iter()
            .find(|entry| entry.cache.as_ptr() == cache_ptr)
            .map(|entry| entry.settings.launch_on_startup)
            .unwrap_or(cached.launch_on_startup);
        saved.launch_on_startup = confirmed_launch_on_startup;

        if let Some(entry) = registry
            .iter_mut()
            .find(|entry| entry.cache.as_ptr() == cache_ptr)
        {
            if saved.revision >= entry.settings.revision {
                entry.settings = saved.clone();
            }
        } else {
            registry.push(ConfirmedSettingsEntry {
                cache: Arc::downgrade(&self.cached_settings),
                settings: saved.clone(),
            });
        }

        if queue.is_empty() && saved.revision >= cached.revision {
            *cached = saved;
        }
    }

    fn restore_confirmed_settings_transaction(&self, confirmed: AppSettings) {
        let mut queue = self
            .settings_save_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        self.restore_confirmed_settings_transaction_locked(confirmed, &mut queue);
    }

    #[doc(hidden)]
    pub fn try_restore_confirmed_settings_for_test(&self, confirmed: AppSettings) -> bool {
        let mut queue = match self.settings_save_queue.try_lock() {
            Ok(queue) => queue,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        self.restore_confirmed_settings_transaction_locked(confirmed, &mut queue);
        true
    }

    fn restore_confirmed_settings_transaction_locked(
        &self,
        confirmed: AppSettings,
        queue: &mut VecDeque<PendingSettingsSave>,
    ) {
        queue.clear();
        {
            let mut cached = self
                .cached_settings
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *cached = confirmed.clone();
        }
        self.record_confirmed_settings(&confirmed, true);
        self.host_orchestrator
            .update_host_name(&confirmed.device_name);
        if let Err(err) = self
            .account_sync
            .update_base_policy_and_name_with_service_sync(
                confirmed.access_policy.clone(),
                confirmed.device_name.clone(),
                false,
            )
        {
            warn!(
                "Failed to roll back the host policy and device name after a settings save failure: {err}"
            );
        }
        self.notify_theme_changed(confirmed.theme, confirmed.reduce_motion);
    }

    pub async fn wait_for_settings_saves_idle(&self) {
        let _save_guard = self.settings_save_lock.lock().await;
        self.drain_settings_save_queue_locked().await;
    }

    pub(crate) async fn drain_settings_save_queue_locked(&self) {
        loop {
            let job = {
                self.settings_save_queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .pop_front()
            };
            let Some(job) = job else {
                break;
            };
            let auto_start_changed = job.prev_launch_on_startup != job.draft.launch_on_startup;
            let mut auto_start_applied = false;
            let persist_res: Result<AppSettings, String> = async {
                if auto_start_changed {
                    let prefs = Arc::clone(&self.prefs);
                    let target_auto = job.draft.launch_on_startup;
                    tokio::task::spawn_blocking(move || prefs.apply_auto_start(target_auto))
                        .await
                        .map_err(|err| format!("The background task writing start-at-login failed: {err}"))??;
                    auto_start_applied = true;
                }
                match self
                    .settings_store
                    .save_if_revision_matches(&job.draft, job.expected_revision)
                    .await
                {
                    Ok(saved) => Ok(saved),
                    Err(err) => {
                        if auto_start_applied {
                            let prefs = Arc::clone(&self.prefs);
                            let prev_auto = job.prev_launch_on_startup;
                            if let Err(rollback_err) = tokio::task::spawn_blocking(move || {
                                prefs.apply_auto_start(prev_auto)
                            })
                            .await
                            .map_err(|e| format!("The background task rolling back start-at-login failed: {e}"))
                            .and_then(|r| r)
                            {
                                warn!("Failed to roll back the start-at-login state after the settings write failed: {rollback_err}");
                            }
                        }
                        Err(err.to_string())
                    }
                }
            }
            .await;

            match persist_res {
                Ok(saved) => {
                    self.update_cached_settings_if_not_stale(&saved);
                    self.host_orchestrator.update_host_name(&saved.device_name);
                    let relay_hint = self
                        .account_sync
                        .nat_discovery_hint_for(&saved.relay_policy);
                    if let Err(err) = self
                        .endpoint
                        .apply_relay_policy_with_hint(saved.relay_policy.clone(), relay_hint)
                        .await
                    {
                        warn!("Failed to apply the custom relay policy asynchronously: {err}");
                    }
                    if let Some(ref svc) = self.service_host {
                        svc.push_config_async(ghostdesk_infrastructure::HostServiceConfigPatch {
                            device_name: Some(saved.device_name.clone()),
                            relay_policy: Some(saved.relay_policy.clone()),
                            access_policy: Some(saved.access_policy.clone()),
                            enable_lan_discovery: Some(saved.enable_lan_discovery),
                            ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
                        });
                    } else if let Some(mdns) = &self.lan_discovery
                        && let Err(err) = sync_lan_advertising(
                            mdns.as_ref(),
                            &saved.device_name,
                            saved.enable_lan_discovery,
                            saved.access_policy.allow_incoming,
                            false,
                        )
                        .await
                    {
                        warn!(
                            "Failed to update the LAN mDNS broadcast state after saving settings in the background: {err}"
                        );
                    }
                    let _ = self
                        .window_cmd_tx
                        .send(WindowCommand::RefreshConsoleSnapshots);
                }
                Err(err) => {
                    warn!("Failed to save settings asynchronously in the background: {err}");
                    let user_err = err.clone();
                    match self.settings_store.load().await {
                        Ok(mut authoritative) => {
                            if !self.isolated_env
                                && let Ok(actual) = self.prefs.is_auto_start_enabled()
                            {
                                authoritative.launch_on_startup = actual;
                            }
                            self.restore_confirmed_settings_transaction(authoritative);
                        }
                        Err(load_err) => {
                            warn!(
                                "Failed to reread the authoritative config from disk after the settings save failed: {load_err}"
                            );
                            let confirmed = self.last_confirmed_settings();
                            self.restore_confirmed_settings_transaction(confirmed);
                        }
                    }
                    let _ = self
                        .window_cmd_tx
                        .send(WindowCommand::RefreshConsoleSnapshots);
                    let _ = self
                        .window_cmd_tx
                        .send(WindowCommand::SettingsSaveFailed(user_err));
                }
            }
        }
    }

    pub fn set_allow_file_transfer(&self, allow: bool) {
        self.allow_file_transfer.store(allow, Ordering::Relaxed);
    }

    pub fn apply_preferred_drivers(
        &self,
        preferred_display: Option<String>,
        preferred_audio: Option<String>,
    ) {
        self.apply_preferred_drivers_with_service_sync(preferred_display, preferred_audio, true);
    }

    pub(crate) fn apply_preferred_drivers_with_service_sync(
        &self,
        preferred_display: Option<String>,
        preferred_audio: Option<String>,
        push_to_service: bool,
    ) {
        self.virtual_display
            .set_preferred_driver(preferred_display.clone());
        self.host_service
            .set_preferred_virtual_mic(preferred_audio.clone());
        if push_to_service && let Some(ref svc) = self.service_host {
            svc.push_config_async(ghostdesk_infrastructure::HostServiceConfigPatch {
                preferred_virtual_display: ghostdesk_infrastructure::PatchValue::from_clearable(
                    preferred_display.clone(),
                ),
                preferred_virtual_audio: ghostdesk_infrastructure::PatchValue::from_clearable(
                    preferred_audio.clone(),
                ),
                ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
            });
        }
        if let Some(report) = self
            .cached_driver_report
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            let projected = crate::ui_bridge::map_driver_health_to_snapshot_with_prefs(
                &report,
                preferred_display.as_deref(),
                preferred_audio.as_deref(),
            );
            *self
                .cached_peripheral_drivers
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = projected;
        }
    }

    pub fn notify_theme_changed(&self, preference: ThemePreference, reduce_motion: bool) {
        let _ = self.window_cmd_tx.send(WindowCommand::RefreshAllThemes {
            preference,
            reduce_motion,
        });
    }

    pub fn cached_devices(&self) -> Vec<Device> {
        self.cached_devices
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn filter_out_self_devices(&self, devices: Vec<Device>) -> Vec<Device> {
        let effective_host_id = self.effective_host_endpoint_id();
        let local_os = current_device_os();
        let local_name = self.cached_settings().device_name;
        let local_ips = self
            .endpoint
            .local_peer_address()
            .map(|addr| extract_local_physical_unicast_ips(&addr.direct_addrs))
            .unwrap_or_default();

        let mut kept = Vec::with_capacity(devices.len());
        let mut stale_self_ids = Vec::new();
        let mut ghost_ids = Vec::new();
        let mut sanitized_legacy = Vec::new();
        for mut dev in devices {
            if self.is_local_self_endpoint(&dev.endpoint_id) {
                stale_self_ids.push(dev.id);
                continue;
            }
            if is_ghost_local_device(&dev, &effective_host_id, local_os, &local_name, &local_ips) {
                ghost_ids.push(dev.id);
                continue;
            }
            let cleaned = ghostdesk_application::clean_peer_display_name_for_os(&dev.name, dev.os);
            if dev.name != cleaned {
                dev.name = cleaned;
                sanitized_legacy.push(dev.clone());
            }
            kept.push(dev);
        }

        if !stale_self_ids.is_empty() || !ghost_ids.is_empty() || !sanitized_legacy.is_empty() {
            let repo = Arc::clone(&self.device_repo);
            self.runtime_handle.spawn(async move {
                for id in stale_self_ids {
                    let _ = repo.delete_device(id).await;
                }
                for id in ghost_ids {
                    let _ = repo.delete_device(id).await;
                }
                for dev in sanitized_legacy {
                    if let Err(err) = repo.save_device_details(&dev).await {
                        tracing::warn!("Failed to save the device name: {err}");
                    }
                }
            });
        }
        kept
    }

    pub fn heal_peer_device_name(
        self: &Arc<Self>,
        peer_endpoint: EndpointIdentity,
        peer_os: Option<DeviceOs>,
        real_host_name: String,
    ) {
        let trimmed = real_host_name.trim();
        if is_placeholder_device_name(trimmed) {
            return;
        }
        let clean: String = trimmed.chars().take(64).collect();

        let matching_sessions: Vec<Arc<LiveViewerSession>> = self
            .viewer_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|s| {
                let snap = s.snapshot();
                !snap.phase.is_terminal() && snap.target_endpoint == peer_endpoint
            })
            .cloned()
            .collect();
        for session in matching_sessions {
            let cur = session.device_name();
            if (is_placeholder_device_name(&cur) || cur == peer_endpoint.short_label())
                && session.update_device_name(clean.clone())
            {
                session.notify_all_session_windows();
            }
        }

        let rt = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            if let Ok(Some(mut dev)) = rt.device_repo.find_by_endpoint(&peer_endpoint).await
                && is_placeholder_device_name(&dev.name)
                && dev.rename(clean.clone(), chrono::Utc::now()).is_ok()
            {
                if let Some(os) = peer_os {
                    dev.os = os;
                }
                if rt.device_repo.save_device_details(&dev).await.is_ok() {
                    if let Ok(fresh) = rt.directory.list_merged_devices().await {
                        rt.set_cached_devices(fresh);
                    }
                    let _ = rt
                        .window_cmd_tx
                        .send(WindowCommand::RefreshConsoleSnapshots);
                    rt.account_sync.sync_device_patch_best_effort(
                        peer_endpoint.as_str().to_owned(),
                        Some(clean),
                        None,
                    );
                }
            }
        });
    }

    pub fn set_cached_devices(&self, devices: Vec<Device>) {
        let filtered = self.filter_out_self_devices(devices);
        *self
            .cached_devices
            .write()
            .unwrap_or_else(|p| p.into_inner()) = filtered;
        *self
            .devices_refreshed_at
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Instant::now();
    }

    pub fn trigger_background_devices_refresh(self: &Arc<Self>) {
        let should_refresh = self
            .devices_refreshed_at
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elapsed()
            >= Duration::from_millis(450);
        if !should_refresh {
            return;
        }
        *self
            .devices_refreshed_at
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Instant::now();
        let rt = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            let _guard = rt.app_edit_lock.lock().await;
            if let Ok(raw_fresh) = rt.directory.list_merged_devices().await {
                let fresh = rt.filter_out_self_devices(raw_fresh);
                let changed = {
                    let prev = rt.cached_devices.read().unwrap_or_else(|p| p.into_inner());
                    *prev != fresh
                };
                *rt.cached_devices.write().unwrap_or_else(|p| p.into_inner()) = fresh;
                if changed {
                    let _ = rt
                        .window_cmd_tx
                        .send(WindowCommand::RefreshConsoleSnapshots);
                }
            }
        });
    }

    pub fn resolve_device_record(&self, device_id: DeviceId) -> Option<Device> {
        if let Some(dev) = self
            .cached_devices()
            .into_iter()
            .find(|dev| dev.id == device_id)
        {
            return Some(dev);
        }
        if let Some(session) = self.find_viewer_session_for_effective_device(device_id) {
            let snap = session.snapshot();
            if let Ok(temp_dev) = Device::new(
                session.device_name(),
                snap.target_endpoint,
                snap.remote_os.unwrap_or_else(current_device_os),
                chrono::Utc::now(),
            ) {
                return Some(Device {
                    id: device_id,
                    ..temp_dev
                });
            }
        }
        None
    }

    pub fn resolve_device_display_name(&self, device_id: DeviceId) -> String {
        if let Some(session) = self.find_viewer_session_for_effective_device(device_id) {
            return session.device_name();
        }
        self.resolve_device_record(device_id)
            .map(|dev| dev.name)
            .unwrap_or_else(|| "Remote device".to_owned())
    }

    pub fn mark_terminal_window_open(&self, device_id: DeviceId) {
        self.active_terminal_devices
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(device_id);
    }

    pub fn mark_terminal_window_closed(&self, device_id: DeviceId) {
        self.active_terminal_devices
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&device_id);
        self.reclaim_idle_file_transport(device_id);
    }

    pub fn mark_transfer_window_open(&self, device_id: DeviceId) {
        self.active_transfer_devices
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(device_id);
    }

    pub fn mark_transfer_window_closed(&self, device_id: DeviceId) {
        self.active_transfer_devices
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&device_id);
        self.reclaim_idle_file_transport(device_id);
    }

    pub fn cached_file_transport_count(&self) -> usize {
        self.file_transports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }
}
