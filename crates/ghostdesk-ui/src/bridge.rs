//! @author kongweiguang

use std::collections::HashMap;

pub use ghostdesk_application::ports::system::RemoteAppCatalogEntry;
pub use ghostdesk_application::{
    CursorShapeUpdate, DisplayModeDescriptor, HostPlatformCapabilities, InstalledAppDescriptor,
    MacKeyMapping, MacModifierTarget, RemoteFsEntry, RemoteFsEntryKind, SystemControlKind,
    UpdatePhase, UpdateStatusSnapshot,
};
use ghostdesk_application::{
    LinkDiagReport, PeerNetEnvSnapshot, RemotePowerAction,
    ports::{
        storage::AppSettings,
        system::{PermissionStatus, PlatformPermissionState},
        transport::DiscoveredLanPeer,
    },
};
use ghostdesk_domain::{
    Device, DeviceId, QuickAppLaunchMode, QuickLaunchApp, QuickLaunchPreset, SessionId, TransferId,
};
pub use ghostdesk_domain::{RegistrationError, RegistrationErrorKind};
use uuid::Uuid;

#[path = "bridge_memory.rs"]
mod memory;
#[path = "bridge_session.rs"]
mod session;
#[path = "bridge_types.rs"]
mod types;

pub use memory::InMemoryUiBridge;
pub use session::{AudioDeviceItem, SessionCommandBridge, ViewerCursorSnapshot};
pub use types::{
    AccountSessionSnapshot, AssistAuthMode, ConsoleLinkDiagOutcome, DriverChoiceOption,
    DriverReadiness, FsDirectoryListing, HardwareCodecMode, HardwareCodecSettingError,
    HardwareCodecSource, HardwareCodecStatusSnapshot, HostServiceStatusSnapshot,
    IncomingControllerSession, LocalNetProbeSnapshot, LocalNodeStatus, LoginScreenAccess,
    OfferedRemoteFilesSummary, PeripheralDriverSnapshot, PortForwardRuleView, RegistrationMode,
    ServerProbeResult, SessionLaunchRequest, SystemControlAck, TransferProgressItem,
    UiExtraPreferences, VirtualAudioDriverSummary, VirtualDisplayDriverSummary,
};

pub trait UiAppBridge: Send + Sync {
    fn list_remote_standalone_apps(
        &self,
        _device_id: DeviceId,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String> {
        Err(
            "The remote version does not support the single app directory. Please upgrade"
                .to_owned(),
        )
    }
    fn list_remote_apps_v2(
        &self,
        device_id: DeviceId,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String> {
        self.list_remote_installed_apps(device_id)
            .map(|apps| apps.into_iter().map(Into::into).collect())
    }

    fn fetch_remote_app_icons(
        &self,
        _device_id: DeviceId,
        _paths: Vec<String>,
    ) -> Result<HashMap<String, Vec<u8>>, String> {
        Ok(HashMap::new())
    }

    fn batch_add_quick_apps(
        &self,
        _device_id: DeviceId,
        _mode: QuickAppLaunchMode,
        _apps: Vec<QuickLaunchApp>,
    ) -> Result<Device, String> {
        Err("Adding apps in bulk is not supported in this environment".into())
    }

    fn reorder_quick_apps(
        &self,
        _device_id: DeviceId,
        _mode: QuickAppLaunchMode,
        _ordered_ids: Vec<Uuid>,
    ) -> Result<Device, String> {
        Err("Reordering apps is not supported in this environment".into())
    }

    fn set_device_last_app_tab(
        &self,
        _device_id: DeviceId,
        _mode: QuickAppLaunchMode,
    ) -> Result<(), String> {
        Err("Saving app tabs is not supported in this environment".into())
    }

    fn launch_standalone_app(
        &self,
        _device_id: DeviceId,
        _app: QuickLaunchApp,
    ) -> Result<(), String> {
        Err("Opening separately is not available yet: the separate window session manager is not connected".into())
    }

    fn local_node_status(&self) -> LocalNodeStatus;
    fn local_share_ticket(&self) -> String;
    fn local_temporary_pin(&self) -> String;
    fn refresh_temporary_pin(&self) -> Result<String, String>;
    fn copy_to_clipboard(&self, text: &str) -> Result<(), String>;
    fn devices(&self) -> Vec<Device>;
    fn discovered_lan_peers(&self) -> Vec<DiscoveredLanPeer>;
    fn incoming_controllers(&self) -> Vec<IncomingControllerSession> {
        Vec::new()
    }
    fn disconnect_incoming_controller(&self, _session_id: SessionId) -> Result<(), String> {
        Err("No matching inbound remote control session to disconnect".to_owned())
    }
    fn disconnect_all_incoming_controllers(&self) -> Result<(), String> {
        Ok(())
    }
    fn transfers(&self) -> Vec<TransferProgressItem>;
    fn settings(&self) -> AppSettings;
    fn save_settings(
        &self,
        draft: AppSettings,
        expected_revision: u64,
    ) -> Result<AppSettings, String>;
    fn rename_local_device(&self, new_name: String) -> Result<AppSettings, String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("The computer name cannot be empty".to_owned());
        }
        let mut draft = self.settings();
        let rev = draft.revision;
        draft.device_name = trimmed.chars().take(64).collect();
        self.save_settings(draft, rev)
    }
    fn open_session(&self, request: SessionLaunchRequest) -> Result<(), String>;
    fn wake_device(&self, device_id: DeviceId) -> Result<(), String>;
    fn rename_device(&self, device_id: DeviceId, new_name: String) -> Result<Device, String>;
    fn toggle_favorite(&self, device_id: DeviceId) -> Result<Device, String>;
    fn toggle_recent_target_favorite(&self, _target_input: &str) -> Result<Option<Device>, String> {
        Ok(None)
    }
    fn remove_device(&self, device_id: DeviceId) -> Result<(), String>;
    fn upsert_preset(
        &self,
        device_id: DeviceId,
        preset: QuickLaunchPreset,
    ) -> Result<Device, String>;
    fn send_power_action(
        &self,
        device_id: DeviceId,
        action: RemotePowerAction,
    ) -> Result<(), String>;
    fn open_terminal(&self, device_id: DeviceId) -> Result<(), String>;
    fn open_port_forward(&self, device_id: DeviceId) -> Result<(), String>;
    fn start_file_upload(
        &self,
        device_id: DeviceId,
        local_paths: Vec<String>,
    ) -> Result<Vec<TransferProgressItem>, String>;
    fn cancel_transfer(&self, transfer_id: TransferId) -> Result<(), String>;
    fn pause_transfer(&self, _transfer_id: TransferId) -> Result<(), String> {
        Err("The current transfer channel does not support pausing midway. Cancel and retry instead".to_owned())
    }
    fn resume_transfer(&self, _transfer_id: TransferId) -> Result<(), String> {
        Err("The current transfer channel does not support resuming paused tasks".to_owned())
    }
    fn retry_transfer(&self, transfer_id: TransferId) -> Result<TransferProgressItem, String>;
    fn active_session_count(&self, _device_id: &DeviceId) -> usize {
        0
    }
    fn focus_device_session(&self, _device_id: &DeviceId) -> Result<(), String> {
        Err("No active remote control window found for this device".to_owned())
    }
    fn disconnect_device_sessions(&self, _device_id: &DeviceId) -> Result<(), String> {
        Err("No active remote control session to disconnect".to_owned())
    }
    fn recent_assist_targets(&self) -> Vec<String> {
        Vec::new()
    }
    fn save_recent_assist_targets(&self, _targets: Vec<String>) -> Result<(), String> {
        Ok(())
    }
    fn account_snapshot(&self) -> AccountSessionSnapshot {
        AccountSessionSnapshot::default()
    }
    fn login_account(
        &self,
        _server_url: &str,
        _username: &str,
        _password: &str,
    ) -> Result<AccountSessionSnapshot, String> {
        Err("No self-hosted server client is connected yet. Configure a server in Settings → Network or use a P2P direct connection".to_owned())
    }
    fn register_account(
        &self,
        _server_url: &str,
        _username: &str,
        _password: &str,
        _invite_code: Option<&str>,
    ) -> Result<AccountSessionSnapshot, RegistrationError> {
        Err(RegistrationError::other(
            "No self-hosted server client is connected yet, so accounts cannot be registered online",
        ))
    }
    fn logout_account(&self) -> Result<(), String> {
        Ok(())
    }
    fn sync_account_devices(&self) -> Result<usize, String> {
        Err("Please sign in to your self-hosted server account before syncing devices".to_owned())
    }
    fn test_server_connection(&self, _server_url: &str) -> Result<ServerProbeResult, String> {
        Err("The server connectivity probe service is not connected".to_owned())
    }
    fn probe_server_registration_policy(
        &self,
        _server_url: &str,
    ) -> Result<ServerProbeResult, String> {
        Err("The server registration policy probe service is not connected".to_owned())
    }
    fn ui_preferences(&self) -> UiExtraPreferences {
        UiExtraPreferences::default()
    }
    fn save_ui_preferences(&self, _prefs: UiExtraPreferences) -> Result<(), String> {
        Ok(())
    }
    fn hardware_codec_status(&self) -> HardwareCodecStatusSnapshot {
        HardwareCodecStatusSnapshot::default()
    }
    fn reprobe_hardware_codecs(&self) -> Result<HardwareCodecStatusSnapshot, String> {
        Ok(self.hardware_codec_status())
    }
    fn set_hardware_codec_enabled(
        &self,
        enabled: bool,
    ) -> Result<HardwareCodecStatusSnapshot, HardwareCodecSettingError> {
        let mut prefs = self.ui_preferences();
        prefs.hardware_codec_enabled = enabled;
        self.save_ui_preferences(prefs)
            .map_err(HardwareCodecSettingError::local)?;
        Ok(self.hardware_codec_status())
    }
    fn unattended_password_configured(&self) -> bool {
        false
    }
    fn set_unattended_password(&self, _password: &str) -> Result<(), String> {
        Err(
            "The encrypted Vault unattended password storage service is not connected yet"
                .to_owned(),
        )
    }
    fn set_unattended_password_with_operation(
        &self,
        _operation_id: u64,
        password: &str,
    ) -> Result<bool, String> {
        self.set_unattended_password(password).map(|_| true)
    }
    fn clear_unattended_password_with_operation(
        &self,
        operation_id: u64,
        _fallback_to_pin_only: bool,
    ) -> Result<bool, String> {
        self.set_unattended_password_with_operation(operation_id, "")
    }
    fn port_forward_rules(&self) -> Vec<PortForwardRuleView> {
        Vec::new()
    }
    fn port_forward_rules_for(&self, _device_id: DeviceId) -> Vec<PortForwardRuleView> {
        self.port_forward_rules()
    }
    fn is_local_port_available(&self, local_port: u16) -> bool {
        local_port >= 1024
            && !self
                .port_forward_rules()
                .iter()
                .any(|item| item.rule.bind_port == local_port)
    }
    fn recommend_available_local_port(&self, preferred: u16) -> u16 {
        types::recommend_nonprivileged_port(preferred, |port| self.is_local_port_available(port))
    }

    fn add_port_forward_rule(
        &self,
        _device_id: DeviceId,
        _local_port: u16,
        _remote_host: String,
        _remote_port: u16,
    ) -> Result<PortForwardRuleView, String> {
        Err("The port forwarding tunnel service is not connected yet".to_owned())
    }

    fn add_port_forward_rule_named(
        &self,
        device_id: DeviceId,
        _name: Option<String>,
        local_port: u16,
        remote_host: String,
        remote_port: u16,
    ) -> Result<PortForwardRuleView, String> {
        self.add_port_forward_rule(device_id, local_port, remote_host, remote_port)
    }

    fn toggle_port_forward_rule(
        &self,
        _device_id: DeviceId,
        _rule_id: Uuid,
        _enabled: bool,
    ) -> Result<PortForwardRuleView, String> {
        Err("The port forwarding tunnel service is not connected yet".to_owned())
    }

    fn remove_port_forward_rule(&self, _rule_id: Uuid) -> Result<(), String> {
        Err("The port forwarding tunnel service is not connected yet".to_owned())
    }

    fn apply_custom_relay(&self, relay_url: &str) -> Result<AppSettings, String> {
        let trimmed = relay_url.trim();
        if trimmed.is_empty() {
            return Err("The self-hosted relay address cannot be empty".to_owned());
        }
        let mut next = self.settings();
        let expected_revision = next.revision;
        next.relay_policy =
            ghostdesk_application::ports::transport::RelayPolicy::Custom(vec![trimmed.to_owned()]);
        self.save_settings(next, expected_revision)
    }

    fn platform_permission_state(&self) -> PlatformPermissionState {
        PlatformPermissionState {
            screen_capture: PermissionStatus::Granted,
            input_injection: PermissionStatus::Granted,
            audio_capture: PermissionStatus::Granted,
            missing_permissions: Vec::new(),
            guidance: None,
        }
    }

    fn open_permission_settings(&self, _permission: &str) -> Result<(), String> {
        Err("This platform cannot open the system permission settings yet. Please grant the permission manually in system settings".to_owned())
    }

    fn upsert_quick_app(
        &self,
        _device_id: DeviceId,
        _app: QuickLaunchApp,
    ) -> Result<Device, String> {
        Err("The quick launch app saving service is not connected yet".to_owned())
    }

    fn remove_quick_app(&self, _device_id: DeviceId, _app_id: Uuid) -> Result<Device, String> {
        Err("The quick launch app removal service is not connected yet".to_owned())
    }

    fn list_remote_installed_apps(
        &self,
        _device_id: DeviceId,
    ) -> Result<Vec<InstalledAppDescriptor>, String> {
        Ok(Vec::new())
    }

    fn launch_quick_app(&self, _device_id: DeviceId, _app: QuickLaunchApp) -> Result<(), String> {
        Err("The remote quick launch app service is not connected yet".to_owned())
    }

    fn open_file_transfer_window(&self, _device_id: DeviceId) -> Result<(), String> {
        Err("The separate file transfer window is not connected yet".to_owned())
    }

    fn local_hostname(&self) -> String {
        "This computer".to_owned()
    }

    fn list_local_roots(&self) -> Result<FsDirectoryListing, String> {
        Ok(FsDirectoryListing::default())
    }

    fn list_local_dir(&self, _path: &str) -> Result<FsDirectoryListing, String> {
        Ok(FsDirectoryListing::default())
    }

    fn create_local_dir(&self, _parent_path: &str, _name: &str) -> Result<String, String> {
        Err("The local directory creation service is not connected yet".to_owned())
    }

    fn list_remote_roots(&self, _device_id: DeviceId) -> Result<FsDirectoryListing, String> {
        Err("The remote file browsing service is not connected yet".to_owned())
    }

    fn list_remote_dir(
        &self,
        _device_id: DeviceId,
        _path: &str,
    ) -> Result<FsDirectoryListing, String> {
        Err("The remote file browsing service is not connected yet".to_owned())
    }

    fn update_status(&self) -> UpdateStatusSnapshot {
        UpdateStatusSnapshot::default()
    }
    fn check_for_updates(&self) -> Result<(), String> {
        Err("This build does not include the in-app update service".to_owned())
    }
    fn download_update(&self) -> Result<(), String> {
        Err("No update version to download".to_owned())
    }
    fn cancel_update_download(&self) -> Result<(), String> {
        Ok(())
    }
    fn install_update_and_restart(&self) -> Result<(), String> {
        Err("No ready update package to install".to_owned())
    }
    fn open_releases_page(&self) -> Result<(), String> {
        Err("This build cannot open the system browser directly".to_owned())
    }
    fn peripheral_driver_snapshot(&self) -> PeripheralDriverSnapshot {
        PeripheralDriverSnapshot::default()
    }
    fn refresh_peripheral_drivers(&self) -> Result<PeripheralDriverSnapshot, String> {
        Ok(self.peripheral_driver_snapshot())
    }
    fn install_virtual_display_driver(&self) -> Result<String, String> {
        Err("This build does not support one-click virtual display driver installation".to_owned())
    }
    fn enable_steam_virtual_audio(&self) -> Result<String, String> {
        Err("This build does not support enabling the Steam virtual sound card".to_owned())
    }
    fn open_external_driver_url(&self, _url: &str) -> Result<(), String> {
        Err("This build cannot open external driver pages directly".to_owned())
    }
    fn create_remote_dir(
        &self,
        _device_id: DeviceId,
        _parent_path: &str,
        _name: &str,
    ) -> Result<String, String> {
        Err("The remote directory creation service is not connected yet".to_owned())
    }
    fn start_file_upload_to_dir(
        &self,
        device_id: DeviceId,
        local_paths: Vec<String>,
        _remote_dir: String,
    ) -> Result<Vec<TransferProgressItem>, String> {
        self.start_file_upload(device_id, local_paths)
    }
    fn start_file_download_to_dir(
        &self,
        _device_id: DeviceId,
        _remote_paths: Vec<String>,
        _local_dir: String,
    ) -> Result<Vec<TransferProgressItem>, String> {
        Err("The remote file download service is not connected yet".to_owned())
    }
    fn pause_all_transfers(&self) -> Result<(), String> {
        Ok(())
    }
    fn resume_all_transfers(&self) -> Result<(), String> {
        Ok(())
    }
    fn cancel_all_transfers(&self) -> Result<(), String> {
        Ok(())
    }
    fn clear_finished_transfers(&self) -> Result<(), String> {
        Ok(())
    }
    fn local_net_env_snapshot(&self) -> PeerNetEnvSnapshot {
        PeerNetEnvSnapshot::default()
    }
    fn local_net_probe_snapshot(&self) -> LocalNetProbeSnapshot {
        LocalNetProbeSnapshot {
            env: self.local_net_env_snapshot(),
            probed: false,
            probe_elapsed_ms: None,
            reflexive_addr: None,
            checked_at_label: None,
        }
    }
    fn run_link_diagnostics(&self) -> Result<(LinkDiagReport, bool), String> {
        Ok((
            LinkDiagReport {
                local_env: self.local_net_env_snapshot(),
                ..LinkDiagReport::default()
            },
            false,
        ))
    }
    fn run_console_link_diagnostics(&self) -> Result<ConsoleLinkDiagOutcome, String> {
        let (report, has_remote) = self.run_link_diagnostics()?;
        if has_remote {
            Ok(ConsoleLinkDiagOutcome::ActiveSession(report))
        } else {
            Ok(ConsoleLinkDiagOutcome::LocalOnly(LocalNetProbeSnapshot {
                env: report.local_env,
                probed: true,
                probe_elapsed_ms: None,
                reflexive_addr: None,
                checked_at_label: None,
            }))
        }
    }
    fn login_screen_access(&self) -> LoginScreenAccess {
        LoginScreenAccess::default()
    }
    /// Turns login screen access on or off and returns a message for the user. Waits for
    /// administrator approval, so never call it on the GUI thread.
    fn set_login_screen_access(&self, _enabled: bool) -> Result<String, String> {
        Err("Login screen access is only available on Linux".to_owned())
    }
    fn host_service_status(&self) -> HostServiceStatusSnapshot {
        HostServiceStatusSnapshot::default()
    }
    fn enable_host_service(&self) -> Result<String, String> {
        Err("This platform does not support the Windows background system service".to_owned())
    }
    fn disable_host_service(&self) -> Result<String, String> {
        Err("This platform does not support the Windows background system service".to_owned())
    }
    fn retry_host_service_connection(&self) -> Result<HostServiceStatusSnapshot, String> {
        Ok(self.host_service_status())
    }
}
