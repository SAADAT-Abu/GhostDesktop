//! @author kongweiguang

use std::sync::{Arc, Mutex};

use ghostdesk_application::{
    RemotePowerAction,
    ports::{storage::AppSettings, transport::DiscoveredLanPeer},
};
use ghostdesk_domain::{Device, DeviceId, QuickLaunchPreset, TransferId};
use ghostdesk_ui::{
    InMemoryUiBridge, LocalNodeStatus, SessionLaunchRequest, TransferProgressItem, UiAppBridge,
};

pub(crate) const INJECTED_OPEN_SESSION_ERROR: &str = "Injected LAN session launch failure";

pub(crate) struct OpenSessionFaultBridge {
    inner: Arc<InMemoryUiBridge>,
    pub(crate) attempts: Arc<Mutex<Vec<SessionLaunchRequest>>>,
}

impl OpenSessionFaultBridge {
    pub(crate) fn new(inner: Arc<InMemoryUiBridge>) -> Self {
        Self {
            inner,
            attempts: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl UiAppBridge for OpenSessionFaultBridge {
    fn local_node_status(&self) -> LocalNodeStatus {
        self.inner.local_node_status()
    }

    fn local_share_ticket(&self) -> String {
        self.inner.local_share_ticket()
    }

    fn local_temporary_pin(&self) -> String {
        self.inner.local_temporary_pin()
    }

    fn refresh_temporary_pin(&self) -> Result<String, String> {
        self.inner.refresh_temporary_pin()
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), String> {
        self.inner.copy_to_clipboard(text)
    }

    fn devices(&self) -> Vec<Device> {
        self.inner.devices()
    }

    fn discovered_lan_peers(&self) -> Vec<DiscoveredLanPeer> {
        self.inner.discovered_lan_peers()
    }

    fn transfers(&self) -> Vec<TransferProgressItem> {
        self.inner.transfers()
    }

    fn settings(&self) -> AppSettings {
        self.inner.settings()
    }

    fn save_settings(
        &self,
        draft: AppSettings,
        expected_revision: u64,
    ) -> Result<AppSettings, String> {
        self.inner.save_settings(draft, expected_revision)
    }

    fn open_session(&self, request: SessionLaunchRequest) -> Result<(), String> {
        self.attempts
            .lock()
            .expect("open-session attempts mutex poisoned")
            .push(request);
        Err(INJECTED_OPEN_SESSION_ERROR.to_owned())
    }

    fn wake_device(&self, device_id: DeviceId) -> Result<(), String> {
        self.inner.wake_device(device_id)
    }

    fn rename_device(&self, device_id: DeviceId, new_name: String) -> Result<Device, String> {
        self.inner.rename_device(device_id, new_name)
    }

    fn toggle_favorite(&self, device_id: DeviceId) -> Result<Device, String> {
        self.inner.toggle_favorite(device_id)
    }

    fn remove_device(&self, device_id: DeviceId) -> Result<(), String> {
        self.inner.remove_device(device_id)
    }

    fn upsert_preset(
        &self,
        device_id: DeviceId,
        preset: QuickLaunchPreset,
    ) -> Result<Device, String> {
        self.inner.upsert_preset(device_id, preset)
    }

    fn send_power_action(
        &self,
        device_id: DeviceId,
        action: RemotePowerAction,
    ) -> Result<(), String> {
        self.inner.send_power_action(device_id, action)
    }

    fn open_terminal(&self, device_id: DeviceId) -> Result<(), String> {
        self.inner.open_terminal(device_id)
    }

    fn open_port_forward(&self, device_id: DeviceId) -> Result<(), String> {
        self.inner.open_port_forward(device_id)
    }

    fn start_file_upload(
        &self,
        device_id: DeviceId,
        local_paths: Vec<String>,
    ) -> Result<Vec<TransferProgressItem>, String> {
        self.inner.start_file_upload(device_id, local_paths)
    }

    fn cancel_transfer(&self, transfer_id: TransferId) -> Result<(), String> {
        self.inner.cancel_transfer(transfer_id)
    }

    fn retry_transfer(&self, transfer_id: TransferId) -> Result<TransferProgressItem, String> {
        self.inner.retry_transfer(transfer_id)
    }
}
