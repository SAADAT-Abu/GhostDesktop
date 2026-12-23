//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::ports::{
    storage::{AppSettings, SettingsStore},
    transport::RelayPolicy,
};
use ghostdesk_transport::validate_relay_policy;
use tracing::warn;

use super::{DesktopUiBridge, await_off_gui};
use crate::{
    runtime::{PendingSettingsSave, sync_lan_advertising},
    session_bridge::is_real_gui_thread,
    shared_peer::resolve_effective_device_name,
};

impl DesktopUiBridge {
    pub(super) fn save_settings_impl(
        &self,
        mut draft: AppSettings,
        expected_revision: u64,
    ) -> Result<AppSettings, String> {
        draft.device_name = resolve_effective_device_name(&draft.device_name);
        validate_relay_policy(&draft.relay_policy).map_err(|err| err.to_string())?;
        draft
            .access_policy
            .validate()
            .map_err(|err| err.to_string())?;
        draft
            .default_profile
            .validate()
            .map_err(|err| err.to_string())?;

        if is_real_gui_thread() {
            let optimistic = {
                let mut queue = self
                    .runtime
                    .settings_save_queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let prev_cached = {
                    let cached = self
                        .runtime
                        .cached_settings
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if cached.revision != expected_revision {
                        return Err(format!(
                            "Settings revision conflict: expected #{expected_revision}, current #{}",
                            cached.revision
                        ));
                    }
                    cached.clone()
                };
                self.runtime.run_gui_optimistic_transaction_hook_for_test();
                self.runtime.ensure_confirmed_settings_baseline();
                if let Err(err) = self
                    .runtime
                    .account_sync
                    .update_base_policy_and_name_with_service_sync(
                        draft.access_policy.clone(),
                        draft.device_name.clone(),
                        false,
                    )
                {
                    let confirmed = self.runtime.last_confirmed_settings();
                    if let Err(rollback_err) = self
                        .runtime
                        .account_sync
                        .update_base_policy_and_name_with_service_sync(
                            confirmed.access_policy.clone(),
                            confirmed.device_name.clone(),
                            false,
                        )
                    {
                        warn!(
                            "Failed to restore the confirmation policy after a GUI optimistic save failed: {rollback_err}"
                        );
                    }
                    self.runtime
                        .host_orchestrator
                        .update_host_name(&confirmed.device_name);
                    return Err(err);
                }
                let mut optimistic = draft.clone();
                optimistic.revision = expected_revision.saturating_add(1);
                let mut cached = self
                    .runtime
                    .cached_settings
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                *cached = optimistic.clone();
                queue.push_back(PendingSettingsSave {
                    draft,
                    expected_revision,
                    prev_launch_on_startup: prev_cached.launch_on_startup,
                });
                optimistic
            };
            self.runtime
                .notify_theme_changed(optimistic.theme, optimistic.reduce_motion);

            let rt = Arc::clone(&self.runtime);
            self.runtime.runtime_handle.spawn(async move {
                rt.wait_for_settings_saves_idle().await;
            });
            return Ok(optimistic);
        }

        let rt = Arc::clone(&self.runtime);
        await_off_gui(
            &self.runtime.runtime_handle,
            Duration::from_secs(10),
            async move {
                let _save_guard = rt.settings_save_lock.lock().await;
                rt.drain_settings_save_queue_locked().await;
                let prev_auto_start = rt.cached_settings().launch_on_startup;
                let auto_start_changed = prev_auto_start != draft.launch_on_startup;
                if auto_start_changed {
                    let prefs = Arc::clone(&rt.prefs);
                    let next_auto = draft.launch_on_startup;
                    tokio::task::spawn_blocking(move || prefs.apply_auto_start(next_auto))
                        .await
                        .map_err(|err| {
                            format!("The background start-at-login sync task failed: {err}")
                        })??;
                }
                let saved = match rt
                    .settings_store
                    .save_if_revision_matches(&draft, expected_revision)
                    .await
                {
                    Ok(saved) => saved,
                    Err(err) => {
                        if auto_start_changed {
                            let prefs = Arc::clone(&rt.prefs);
                            if let Err(rollback_err) = tokio::task::spawn_blocking(move || {
                                prefs.apply_auto_start(prev_auto_start)
                            })
                            .await
                            .map_err(|e| {
                                format!("The task rolling back the start-at-login sync failed: {e}")
                            })
                            .and_then(|r| r)
                            {
                                warn!(
                                    "Failed to roll back the start-at-login state after the settings write failed: {rollback_err}"
                                );
                            }
                        }
                        return Err(err.to_string());
                    }
                };
                rt.update_cached_settings_if_not_stale(&saved);
                rt.host_orchestrator.update_host_name(&saved.device_name);
                let relay_hint = rt.account_sync.nat_discovery_hint_for(&saved.relay_policy);
                rt.endpoint
                    .apply_relay_policy_with_hint(saved.relay_policy.clone(), relay_hint)
                    .await
                    .map_err(|err| err.to_string())?;
                rt.account_sync
                    .update_base_policy_and_name_with_service_sync(
                        saved.access_policy.clone(),
                        saved.device_name.clone(),
                        false,
                    )?;
                if let Some(ref svc) = rt.service_host {
                    svc.update_config(ghostdesk_infrastructure::HostServiceConfigPatch {
                        device_name: Some(saved.device_name.clone()),
                        relay_policy: Some(saved.relay_policy.clone()),
                        access_policy: Some(saved.access_policy.clone()),
                        enable_lan_discovery: Some(saved.enable_lan_discovery),
                        ..ghostdesk_infrastructure::HostServiceConfigPatch::default()
                    })
                    .await?;
                } else if let Some(mdns) = &rt.lan_discovery
                    && let Err(err) = sync_lan_advertising(
                        mdns.as_ref(),
                        &saved.device_name,
                        saved.enable_lan_discovery,
                        saved.access_policy.allow_incoming,
                        false,
                    )
                    .await
                {
                    warn!("Failed to update the LAN mDNS broadcast state: {err}");
                }
                rt.notify_theme_changed(saved.theme, saved.reduce_motion);
                Ok(saved)
            },
        )
    }

    pub(super) fn apply_custom_relay_impl(&self, relay_url: &str) -> Result<AppSettings, String> {
        let trimmed = relay_url.trim().trim_end_matches('/').to_owned();
        let policy = RelayPolicy::Custom(vec![trimmed]);
        validate_relay_policy(&policy).map_err(|err| err.to_string())?;
        let current = self.runtime.cached_settings();
        let expected_rev = current.revision;
        let mut next = current;
        next.relay_policy = policy;
        self.save_settings_impl(next, expected_rev)
    }
}
