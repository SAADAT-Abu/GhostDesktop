//! @author kongweiguang

#[path = "actions_hw_codec.rs"]
mod hw_codec;
#[path = "actions_sync_error.rs"]
mod sync_error;

use std::sync::Arc;

use ghostdesk_application::ports::{storage::AppSettings, transport::RelayPolicy};
use ghostdesk_domain::{DeviceId, TransferId};
use gpui_kit::{Context, Focusable as _, Window};

use crate::{
    bridge::UiExtraPreferences,
    console::{
        MainConsoleView, NoticeKind, SettingsSyncOperation, modals::ConsoleModal,
        settings_host_service::HostServiceActionKind,
    },
    theme::apply_theme_preference,
};

impl MainConsoleView {
    pub(crate) fn commit_settings_change(
        &mut self,
        mutator: impl FnOnce(&mut AppSettings),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut next = self.settings_draft.clone();
        mutator(&mut next);
        self.settings_draft = next.clone();
        let ok = match self
            .bridge
            .save_settings(next, self.settings_committed_revision)
        {
            Ok(saved) => {
                self.settings_committed_revision = saved.revision;
                self.settings_draft = saved;
                apply_theme_preference(
                    self.settings_draft.theme,
                    self.settings_draft.reduce_motion,
                    window.appearance(),
                    cx,
                );
                self.node_status = self.bridge.local_node_status();
                self.share_ticket = self.bridge.local_share_ticket();
                self.settings_save_error = None;
                self.settings_status_note = Some(format!(
                    "Saved automatically (revision #{})",
                    self.settings_committed_revision
                ));
                true
            }
            Err(err) => {
                if is_delegated_service_sync_error(&err) {
                    self.set_settings_sync_error_for_config(err);
                } else {
                    self.settings_save_error = Some(err);
                }
                self.settings_status_note = None;
                false
            }
        };
        cx.notify();
        ok
    }

    pub(crate) fn commit_ui_prefs_change(
        &mut self,
        mutator: impl FnOnce(&mut UiExtraPreferences),
        cx: &mut Context<Self>,
    ) -> bool {
        let mut next = self.bridge.ui_preferences();
        mutator(&mut next);
        let ok = match self.bridge.save_ui_preferences(next) {
            Ok(()) => {
                self.ui_prefs = self.bridge.ui_preferences();
                self.settings_save_error = None;
                self.settings_status_note = Some("Preferences saved automatically".to_owned());
                true
            }
            Err(err) => {
                self.ui_prefs = self.bridge.ui_preferences();
                self.settings_status_note = None;
                if is_delegated_service_sync_error(&err) {
                    self.set_settings_sync_error_for_config(err);
                } else {
                    self.settings_save_error = Some(err);
                }
                false
            }
        };
        cx.notify();
        ok
    }

    pub(crate) fn sync_settings_ui_with_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        apply_theme_preference(
            self.settings_draft.theme,
            self.settings_draft.reduce_motion,
            window.appearance(),
            cx,
        );
        match &self.settings_draft.relay_policy {
            RelayPolicy::Custom(urls) => {
                self.editing_custom_relay = true;
                let joined = urls.join(", ");
                self.custom_relay_input.update(cx, |state, cx| {
                    state.set_value(joined, window, cx);
                });
            }
            _ => {
                self.editing_custom_relay = false;
                self.custom_relay_input.update(cx, |state, cx| {
                    state.set_value(String::new(), window, cx);
                });
            }
        }
    }

    pub(crate) fn sync_settings_from_saved(
        &mut self,
        saved: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_committed_revision = saved.revision;
        match &saved.relay_policy {
            RelayPolicy::Custom(urls) => {
                self.editing_custom_relay = true;
                let joined = urls.join(", ");
                self.custom_relay_input.update(cx, |state, cx| {
                    state.set_value(joined, window, cx);
                });
            }
            _ => {
                self.editing_custom_relay = false;
            }
        }
        self.settings_draft = saved;
        self.node_status = self.bridge.local_node_status();
        self.share_ticket = self.bridge.local_share_ticket();
        self.settings_save_error = None;
        cx.notify();
    }

    pub(crate) fn apply_custom_relay_async(
        &mut self,
        relay_url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = relay_url.trim().to_owned();
        if trimmed.is_empty() || self.relay_switch_busy {
            return;
        }
        self.relay_switch_busy = true;
        cx.notify();

        let bridge = Arc::clone(&self.bridge);
        let target_for_bg = trimmed.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { bridge.apply_custom_relay(&target_for_bg) })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.relay_switch_busy = false;
                match result {
                    Ok(saved) => {
                        view.sync_settings_from_saved(saved, window, cx);
                        view.settings_status_note = Some(format!(
                            "Switched to the self-hosted relay (revision #{})",
                            view.settings_committed_revision
                        ));
                        view.show_notice(
                            NoticeKind::Success,
                            format!("Switched to and enabled the self-hosted relay: {trimmed}"),
                            cx,
                        );
                    }
                    Err(err) => {
                        view.settings_status_note = None;
                        if is_delegated_service_sync_error(&err) {
                            view.set_settings_sync_error_for_config(err.clone());
                        } else {
                            view.settings_save_error = Some(err.clone());
                        }
                        view.show_notice(NoticeKind::Error, err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn enable_host_service_async(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_host_service_async(
            HostServiceActionKind::Enable,
            SettingsSyncOperation::EnableHostService,
            window,
            cx,
        );
    }

    pub(crate) fn disable_host_service_async(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_host_service_async(
            HostServiceActionKind::Disable,
            SettingsSyncOperation::DisableHostService,
            window,
            cx,
        );
    }

    fn toggle_host_service_async(
        &mut self,
        action_kind: HostServiceActionKind,
        sync_operation: SettingsSyncOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_service_busy.is_some() {
            return;
        }
        self.host_service_busy = Some(action_kind);
        cx.notify();

        let bridge = Arc::clone(&self.bridge);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match action_kind {
                        HostServiceActionKind::Enable => bridge.enable_host_service(),
                        HostServiceActionKind::Disable => bridge.disable_host_service(),
                        HostServiceActionKind::RetryConnect => {
                            Err("Invalid system service toggle action".to_owned())
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let restarting = matches!(
                    &result,
                    Ok(msg) if msg.contains("restarting the app")
                );
                if !restarting {
                    view.host_service_busy = None;
                }
                view.host_service_status = view.bridge.host_service_status();
                view.hardware_codec_status = view.bridge.hardware_codec_status();
                match result {
                    Ok(msg) => {
                        view.settings_save_error = None;
                        view.complete_settings_sync_operation(sync_operation);
                        view.settings_status_note = Some(msg.clone());
                        view.show_notice(NoticeKind::Success, msg, cx);
                    }
                    Err(err) if err.to_ascii_lowercase().contains("cancel") => {
                        view.show_notice(NoticeKind::Info, err, cx);
                    }
                    Err(err) => {
                        view.settings_status_note = None;
                        view.set_settings_sync_error_for_operation(err.clone(), sync_operation);
                        view.show_notice(NoticeKind::Error, err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn retry_host_service_connection_async(&mut self, cx: &mut Context<Self>) {
        if self.host_service_busy.is_some() {
            return;
        }
        self.host_service_busy = Some(HostServiceActionKind::RetryConnect);
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { bridge.retry_host_service_connection() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.host_service_busy = None;
                view.host_service_status = view.bridge.host_service_status();
                view.hardware_codec_status = view.bridge.hardware_codec_status();
                match result {
                    Ok(_) if view.host_service_status.ipc_online => {
                        view.settings_save_error = None;
                        view.complete_settings_sync_operation(
                            SettingsSyncOperation::RetryHostService,
                        );
                        view.settings_status_note = Some("Reconnected to the background system service".to_owned());
                        view.show_notice(NoticeKind::Success, "Reconnected to the background system service", cx);
                    }
                    Ok(_) => {
                        view.settings_status_note = None;
                        view.set_settings_sync_error_for_operation(
                            "The background system service is not connected yet".to_owned(),
                            SettingsSyncOperation::RetryHostService,
                        );
                        view.show_notice(NoticeKind::Info, "The background system service is not connected yet. Please retry later", cx);
                    }
                    Err(err) => {
                        view.settings_status_note = None;
                        view.set_settings_sync_error_for_operation(
                            err.clone(),
                            SettingsSyncOperation::RetryHostService,
                        );
                        view.show_notice(NoticeKind::Error, err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_rename_local_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self.settings_draft.device_name.clone();
        self.rename_device_input.update(cx, |state, cx| {
            state.set_value(initial, window, cx);
            state.select_all(window, cx);
        });
        self.rename_error = None;
        self.active_modal = Some(ConsoleModal::RenameLocalDevice);
        let input_focus = self.rename_device_input.read(cx).focus_handle(cx);
        self.begin_modal_focus(&input_focus, window, cx);
        cx.notify();
    }

    pub(crate) fn submit_rename_local_device(&mut self, cx: &mut Context<Self>) {
        let next_name = self.rename_device_input.read(cx).value().trim().to_owned();
        if next_name.is_empty() {
            self.rename_error = Some("The computer name cannot be empty".to_owned());
            cx.notify();
            return;
        }
        match self.bridge.rename_local_device(next_name) {
            Ok(updated) => {
                self.settings_committed_revision = updated.revision;
                self.settings_draft = updated.clone();
                self.close_modal(cx);
                self.refresh_snapshots(cx);
                self.show_notice(
                    NoticeKind::Success,
                    format!("Computer name changed to “{}”", updated.device_name),
                    cx,
                );
            }
            Err(err) => {
                self.rename_error = Some(err);
                cx.notify();
            }
        }
    }

    pub fn open_port_forward_drawer_for(
        &mut self,
        device_id: Option<DeviceId>,
        cx: &mut Context<Self>,
    ) {
        self.open_port_forward_modal_for(device_id, cx);
    }

    pub fn open_port_forward_modal_for(
        &mut self,
        device_id: Option<DeviceId>,
        cx: &mut Context<Self>,
    ) {
        let resolved = device_id
            .or_else(|| self.selected_device().map(|device| device.id))
            .or_else(|| self.devices.first().map(|device| device.id));
        self.file_drawer_open = false;
        self.device_menu_open = false;
        self.more_actions_open = false;
        self.port_forward_drawer_device_id = resolved;
        self.active_modal = Some(ConsoleModal::PortForward {
            device_id: resolved,
        });
        self.defer_port_forward_modal_focus();
        self.port_forward_error = None;
        self.refresh_port_forward_rules_for(resolved);
        cx.notify();
    }

    pub(crate) fn cancel_transfer(&mut self, transfer_id: TransferId, cx: &mut Context<Self>) {
        self.confirming_cancel_transfer = None;
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    bridge
                        .cancel_transfer(transfer_id)
                        .map(|()| bridge.transfers())
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(transfers) => {
                    view.transfers = transfers;
                    view.show_notice(NoticeKind::Info, "File transfer task cancelled", cx);
                }
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn retry_transfer(&mut self, transfer_id: TransferId, cx: &mut Context<Self>) {
        self.show_notice(NoticeKind::Info, "Retrying transfer…", cx);
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    bridge
                        .retry_transfer(transfer_id)
                        .map(|_| bridge.transfers())
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(transfers) => {
                    view.transfers = transfers;
                    view.show_notice(NoticeKind::Success, "Added back to the transfer queue", cx);
                }
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }
}

fn is_delegated_service_sync_error(err: &str) -> bool {
    err.to_ascii_lowercase().contains("system service") || err.starts_with("Sync “")
}

pub fn relay_policy_matches_url(policy: &RelayPolicy, relay_url: &str) -> bool {
    let target = relay_url.trim().trim_end_matches('/');
    if target.is_empty() {
        return false;
    }
    match policy {
        RelayPolicy::Custom(urls) => urls.iter().any(|item| {
            item.trim()
                .trim_end_matches('/')
                .eq_ignore_ascii_case(target)
        }),
        RelayPolicy::DefaultN0 | RelayPolicy::Disabled => false,
    }
}
