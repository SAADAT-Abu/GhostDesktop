//! @author kongweiguang

use std::{net::TcpListener as StdTcpListener, sync::Arc, time::Duration};

use ghostdesk_application::{AppError, ports::transport::PeerTransport};
use ghostdesk_domain::{DeviceId, PortForwardDirection, PortMappingRule, PortProtocol};
use ghostdesk_ui::PortForwardRuleView;
use uuid::Uuid;

use super::{DesktopUiBridge, await_off_gui};
use crate::{
    port_forward_runtime::ForwardOwnerContext, runtime::WindowCommand,
    session_bridge::is_real_gui_thread,
};

pub fn build_service_config_patch_for_ui_preferences(
    previous: &ghostdesk_ui::UiExtraPreferences,
    applied: &ghostdesk_ui::UiExtraPreferences,
) -> ghostdesk_infrastructure::HostServiceConfigPatch {
    let keep_vdd_changed =
        previous.keep_virtual_displays_on_disconnect != applied.keep_virtual_displays_on_disconnect;
    ghostdesk_infrastructure::HostServiceConfigPatch {
        assist_auth_mode: Some(crate::service_host_client::map_ui_auth_mode_to_dto(
            applied.assist_auth_mode,
        )),
        allow_file_transfer: Some(applied.allow_assist_file_transfer),
        allow_same_account: Some(applied.allow_same_account_control),
        preferred_virtual_display: ghostdesk_infrastructure::PatchValue::from_clearable(
            applied.preferred_virtual_display_driver.clone(),
        ),
        preferred_virtual_audio: ghostdesk_infrastructure::PatchValue::from_clearable(
            applied.preferred_virtual_audio_driver.clone(),
        ),
        keep_virtual_displays_on_disconnect: keep_vdd_changed
            .then_some(applied.keep_virtual_displays_on_disconnect),
        ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
    }
}

impl DesktopUiBridge {
    fn notify_port_forward_changed(&self) {
        self.runtime.notify_all_session_windows();
        let _ = self
            .runtime
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
    }
    pub(super) fn build_forward_owner_context(&self, device_id: DeviceId) -> ForwardOwnerContext {
        let session_id = self
            .runtime
            .find_viewer_session_for_effective_device(device_id)
            .map(|s| s.session_id())
            .unwrap_or(ghostdesk_domain::SessionId(device_id.0));
        let rt = Arc::clone(&self.runtime);
        ForwardOwnerContext {
            device_id: Some(device_id),
            session_id: Some(session_id),
            refresher: Some(Arc::new(move || {
                let rt_inner = Arc::clone(&rt);
                Box::pin(async move {
                    rt_inner
                        .get_or_connect_file_transport(device_id)
                        .await
                        .map(|(_, t, _)| t)
                        .map_err(AppError::Transport)
                })
            })),
        }
    }

    pub(super) fn port_forward_rules_impl(&self) -> Vec<PortForwardRuleView> {
        let bound_addrs = self
            .runtime
            .port_forward_runtime
            .snapshot_bound_addrs_sync();
        self.runtime
            .port_forward
            .list_rules()
            .into_iter()
            .map(|rule| PortForwardRuleView {
                active_local_addr: bound_addrs.get(&rule.id).map(ToString::to_string),
                rule,
            })
            .collect()
    }

    pub(super) fn port_forward_rules_for_impl(
        &self,
        device_id: DeviceId,
    ) -> Vec<PortForwardRuleView> {
        let bound_addrs = self
            .runtime
            .port_forward_runtime
            .snapshot_bound_addrs_sync();
        self.runtime
            .port_forward
            .list_rules()
            .into_iter()
            .filter(|rule| self.runtime.port_forward_rule_owner(rule.id) == Some(device_id))
            .map(|rule| PortForwardRuleView {
                active_local_addr: bound_addrs.get(&rule.id).map(ToString::to_string),
                rule,
            })
            .collect()
    }

    pub(super) fn is_local_port_available_impl(&self, local_port: u16) -> bool {
        if local_port < 1024 {
            return false;
        }
        if self
            .runtime
            .port_forward
            .list_rules()
            .iter()
            .any(|r| r.bind_port == local_port && r.enabled)
        {
            return false;
        }
        StdTcpListener::bind(("127.0.0.1", local_port)).is_ok()
    }

    pub(super) fn add_port_forward_rule_impl(
        &self,
        device_id: DeviceId,
        local_port: u16,
        remote_host: String,
        remote_port: u16,
    ) -> Result<PortForwardRuleView, String> {
        self.add_port_forward_rule_named_impl(device_id, None, local_port, remote_host, remote_port)
    }

    pub(super) fn add_port_forward_rule_named_impl(
        &self,
        device_id: DeviceId,
        name: Option<String>,
        local_port: u16,
        remote_host: String,
        remote_port: u16,
    ) -> Result<PortForwardRuleView, String> {
        let target_host = {
            let trimmed = remote_host.trim();
            if trimmed.is_empty() {
                "127.0.0.1".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let rule_name = name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
            .unwrap_or_else(|| format!("TCP {local_port}->{remote_port}"));
        let active_transport = self.try_resolve_port_forward_transport(device_id, true);
        let rule = PortMappingRule {
            id: Uuid::new_v4(),
            name: rule_name,
            protocol: PortProtocol::Tcp,
            direction: PortForwardDirection::LocalToRemote,
            bind_host: "127.0.0.1".to_owned(),
            bind_port: local_port,
            target_host,
            target_port: remote_port,
            enabled: active_transport.is_some(),
        };
        self.runtime
            .port_forward
            .upsert_rule(rule.clone())
            .map_err(|err| err.to_string())?;
        self.runtime.set_port_forward_rule_owner(rule.id, device_id);

        if let Some(transport) = active_transport {
            let owner_ctx = self.build_forward_owner_context(device_id);
            match self
                .runtime
                .port_forward_runtime
                .start_tcp_forward_with_owner(
                    &self.runtime.runtime_handle,
                    rule.clone(),
                    transport,
                    owner_ctx,
                ) {
                Ok(addr) => {
                    self.runtime
                        .prefs
                        .upsert_port_forward_rule(Some(device_id), rule.clone())?;
                    self.notify_port_forward_changed();
                    Ok(PortForwardRuleView {
                        rule,
                        active_local_addr: Some(addr.to_string()),
                    })
                }
                Err(err) => {
                    self.runtime.port_forward.remove_rule(rule.id);
                    self.runtime.remove_port_forward_rule_owner(rule.id);
                    Err(err.to_string())
                }
            }
        } else {
            self.runtime
                .prefs
                .upsert_port_forward_rule(Some(device_id), rule.clone())?;
            self.notify_port_forward_changed();
            Ok(PortForwardRuleView {
                rule,
                active_local_addr: None,
            })
        }
    }

    pub(super) fn toggle_port_forward_rule_impl(
        &self,
        device_id: DeviceId,
        rule_id: Uuid,
        enabled: bool,
    ) -> Result<PortForwardRuleView, String> {
        let existing = self
            .runtime
            .port_forward
            .list_rules()
            .into_iter()
            .find(|r| r.id == rule_id)
            .ok_or_else(|| "The given port forwarding rule was not found".to_owned())?;

        if enabled {
            let transport = self
                .try_resolve_port_forward_transport(device_id, true)
                .ok_or_else(|| {
                    "Cannot connect to the target device to set up the port forwarding channel (the device is offline or not trusted yet). Please connect to the device first and retry"
                        .to_owned()
                })?;
            let next_rule = PortMappingRule {
                enabled: true,
                ..existing.clone()
            };
            self.runtime
                .port_forward
                .upsert_rule(next_rule.clone())
                .map_err(|err| err.to_string())?;
            self.runtime.set_port_forward_rule_owner(rule_id, device_id);
            let owner_ctx = self.build_forward_owner_context(device_id);
            match self
                .runtime
                .port_forward_runtime
                .start_tcp_forward_with_owner(
                    &self.runtime.runtime_handle,
                    next_rule.clone(),
                    transport,
                    owner_ctx,
                ) {
                Ok(addr) => {
                    self.runtime
                        .prefs
                        .upsert_port_forward_rule(Some(device_id), next_rule.clone())?;
                    self.notify_port_forward_changed();
                    Ok(PortForwardRuleView {
                        rule: next_rule,
                        active_local_addr: Some(addr.to_string()),
                    })
                }
                Err(err) => {
                    let _ = self.runtime.port_forward.upsert_rule(existing);
                    Err(err.to_string())
                }
            }
        } else {
            let _ = self
                .runtime
                .port_forward_runtime
                .stop_tcp_forward_sync(rule_id);
            let next_rule = PortMappingRule {
                enabled: false,
                ..existing
            };
            self.runtime
                .port_forward
                .upsert_rule(next_rule.clone())
                .map_err(|err| err.to_string())?;
            self.runtime
                .prefs
                .upsert_port_forward_rule(Some(device_id), next_rule.clone())?;
            self.runtime.reclaim_idle_file_transport(device_id);
            self.notify_port_forward_changed();
            Ok(PortForwardRuleView {
                rule: next_rule,
                active_local_addr: None,
            })
        }
    }

    pub(super) fn remove_port_forward_rule_impl(&self, rule_id: Uuid) -> Result<(), String> {
        let owner_device = self.runtime.port_forward_rule_owner(rule_id);
        let _ = self
            .runtime
            .port_forward_runtime
            .stop_tcp_forward_sync(rule_id);
        self.runtime.remove_port_forward_rule_owner(rule_id);
        if self.runtime.port_forward.remove_rule(rule_id) {
            self.runtime.prefs.remove_port_forward_rule(rule_id)?;
            if let Some(dev_id) = owner_device {
                self.runtime.reclaim_idle_file_transport(dev_id);
            }
            self.notify_port_forward_changed();
            Ok(())
        } else {
            Err("The given port forwarding rule was not found".to_owned())
        }
    }

    pub(super) fn open_terminal_impl(&self, device_id: DeviceId) -> Result<(), String> {
        if !is_real_gui_thread() {
            let rt = Arc::clone(&self.runtime);
            await_off_gui(
                &self.runtime.runtime_handle,
                Duration::from_secs(12),
                async move {
                    rt.get_or_connect_file_transport(device_id)
                        .await
                        .map(|_| ())
                },
            )?;
        }
        self.runtime
            .window_command_sender()
            .send(crate::runtime::WindowCommand::OpenTerminalWindow { device_id })
            .map_err(|err| {
                format!("Failed to send the command to open the remote terminal window: {err}")
            })
    }

    pub(super) fn save_ui_preferences_impl(
        &self,
        prefs: ghostdesk_ui::UiExtraPreferences,
    ) -> Result<(), String> {
        let prev_prefs = self.runtime.prefs.ui_preferences();
        let keep_vdd_changed = prev_prefs.keep_virtual_displays_on_disconnect
            != prefs.keep_virtual_displays_on_disconnect;
        let applied = self
            .runtime
            .prefs
            .update_ui_preferences_preserving_hardware_codec(prefs)?;
        self.runtime
            .host_orchestrator
            .set_assist_auth_mode(super::map_ui_assist_auth_mode(applied.assist_auth_mode));
        self.runtime
            .host_orchestrator
            .set_keep_virtual_displays_on_disconnect(applied.keep_virtual_displays_on_disconnect);
        if keep_vdd_changed && !applied.keep_virtual_displays_on_disconnect {
            let _enter = self.runtime.runtime_handle.enter();
            let _ = self
                .runtime
                .host_service
                .reclaim_deferred_headless_display_if_idle();
        }
        self.runtime
            .set_allow_file_transfer(applied.allow_assist_file_transfer);
        self.runtime.apply_preferred_drivers_with_service_sync(
            applied.preferred_virtual_display_driver.clone(),
            applied.preferred_virtual_audio_driver.clone(),
            false,
        );
        self.runtime
            .account_sync
            .set_allow_same_account_control_with_service_sync(
                applied.allow_same_account_control,
                false,
            )?;
        if let Some(ref svc) = self.runtime.service_host {
            let patch = build_service_config_patch_for_ui_preferences(&prev_prefs, &applied);
            if is_real_gui_thread() || !keep_vdd_changed {
                svc.push_config_async(patch);
            } else {
                await_off_gui(&self.runtime.runtime_handle, Duration::from_secs(5), {
                    let svc = Arc::clone(svc);
                    async move { svc.update_config(patch).await }
                })
                .map_err(|err| format!("Failed to sync “Keep virtual displays after remote control disconnects” to the system service: {err}"))?;
            }
        }
        Ok(())
    }

    fn try_resolve_port_forward_transport(
        &self,
        device_id: DeviceId,
        dial_if_needed: bool,
    ) -> Option<Arc<dyn PeerTransport>> {
        if let Some(session) = self
            .runtime
            .find_viewer_session_for_effective_device(device_id)
            && let Some(t) = session.active_transport()
        {
            return Some(t);
        }
        if is_real_gui_thread() {
            return None;
        }
        if !dial_if_needed {
            let has_addr = self
                .runtime
                .resolve_device_record(device_id)
                .is_some_and(|dev| {
                    !dev.lan_addresses.is_empty()
                        || self
                            .runtime
                            .account_sync
                            .peer_address_hint(dev.endpoint_id.as_str())
                            .is_some()
                });
            if !has_addr {
                return None;
            }
        }
        let rt = Arc::clone(&self.runtime);
        await_off_gui(
            &self.runtime.runtime_handle,
            Duration::from_secs(6),
            async move {
                rt.get_or_connect_file_transport(device_id)
                    .await
                    .map(|(_, t, _)| t)
            },
        )
        .ok()
    }
}
