//! @author kongweiguang

use std::sync::{Arc, Mutex};

static PRIVACY_MODE_SERIAL: Mutex<()> = Mutex::new(());

use ghostdesk_application::{
    AppCatalogEntryV2, AppError, MobileViewportFitOutcome, MobileViewportFitParams,
    RemotePowerAction,
    ports::system::{
        DisplayModeDescriptor, HostPlatformCapabilities, HostPowerControlPort,
        InstalledAppDescriptor,
    },
};
use ghostdesk_domain::PrivacyScreenMode;

#[cfg(windows)]
use crate::platform::win_privacy_curtain::register_privacy_emergency_exit_callback;
pub use crate::platform::{
    win_autostart_sleep::{
        WINDOWS_AUTOSTART_VALUE_NAME, WINDOWS_RUN_SUBKEY, WindowsAutoStart,
        WindowsPermissionChecker, WindowsSleepInhibitor, build_windows_autostart_command,
        evaluate_windows_permissions,
    },
    win_power_backend::{
        HostAudioMuteBaseline, SOFTWARE_SAS_ALLOW_ALL, SOFTWARE_SAS_ALLOW_EASE_OF_ACCESS,
        SOFTWARE_SAS_ALLOW_SERVICES, SOFTWARE_SAS_GENERATION_VALUE, SystemControlBackend,
        WINDOWS_POLICIES_SYSTEM_SUBKEY, WindowsSystemControlBackend, apply_host_mute_endpoints,
        dedup_host_audio_endpoints, plan_software_sas_generation_update, windows_host_capabilities,
    },
};
mod audio;

use audio::WinHostAudioMute;

use crate::{
    error::InfraError,
    platform::{
        viewport_ledger::HostViewportFitController,
        win_apps::{
            launch_windows_remote_app, list_windows_installed_apps, list_windows_installed_apps_v2,
        },
        win_display_mode::{
            list_windows_display_modes, restore_windows_display_settings, set_windows_display_mode,
            set_windows_display_scale,
        },
    },
};

#[derive(Default)]
struct SystemControlState {
    input_locked: bool,
    privacy_mode: PrivacyScreenMode,
}

#[derive(Clone)]
pub struct SystemControlAdapter {
    backend: Arc<dyn SystemControlBackend>,
    state: Arc<Mutex<SystemControlState>>,
    host_audio: WinHostAudioMute,
    viewport_fit: Arc<HostViewportFitController>,
    #[cfg(windows)]
    use_physical_input_ledger: bool,
}

impl Default for SystemControlAdapter {
    fn default() -> Self {
        Self::system()
    }
}

fn resolved_input_locked_ledger_state(locked: bool) -> bool {
    #[cfg(windows)]
    {
        locked
            || crate::platform::physical_input_lock::global_physical_input_lock_ledger()
                .has_active_lock()
    }
    #[cfg(not(windows))]
    {
        locked
    }
}

impl SystemControlAdapter {
    pub fn system() -> Self {
        let adapter = Self {
            backend: Arc::new(WindowsSystemControlBackend),
            state: Arc::new(Mutex::new(SystemControlState::default())),
            host_audio: WinHostAudioMute::default(),
            viewport_fit: Arc::new(HostViewportFitController::new()),
            #[cfg(windows)]
            use_physical_input_ledger: true,
        };
        #[cfg(windows)]
        {
            let shared_state = Arc::clone(&adapter.state);
            register_privacy_emergency_exit_callback(Some(Arc::new(move || {
                if let Ok(mut guard) = shared_state.lock() {
                    guard.input_locked = false;
                    guard.privacy_mode = PrivacyScreenMode::Off;
                }
            })));
        }
        adapter
    }

    pub fn with_backend(backend: Arc<dyn SystemControlBackend>) -> Self {
        Self {
            backend,
            state: Arc::new(Mutex::new(SystemControlState::default())),
            host_audio: WinHostAudioMute::default(),
            viewport_fit: Arc::new(HostViewportFitController::new()),
            #[cfg(windows)]
            use_physical_input_ledger: false,
        }
    }

    pub fn with_viewport_fit_controller(
        mut self,
        controller: Arc<HostViewportFitController>,
    ) -> Self {
        self.viewport_fit = controller;
        self
    }

    pub fn viewport_fit_controller(&self) -> &Arc<HostViewportFitController> {
        &self.viewport_fit
    }

    pub fn lock_screen(&self) -> Result<(), InfraError> {
        self.backend.lock_screen()
    }

    pub fn sign_out(&self) -> Result<(), InfraError> {
        self.backend.sign_out()
    }

    pub fn send_ctrl_alt_del(&self) -> Result<(), InfraError> {
        self.backend.send_ctrl_alt_del()
    }

    pub fn restart(&self) -> Result<(), InfraError> {
        self.backend.restart()
    }

    pub fn shutdown(&self) -> Result<(), InfraError> {
        self.backend.shutdown()
    }

    pub fn execute_power_action(&self, action: RemotePowerAction) -> Result<(), InfraError> {
        match action {
            RemotePowerAction::LockScreen => self.lock_screen(),
            RemotePowerAction::SignOut => self.sign_out(),
            RemotePowerAction::Restart => self.restart(),
            RemotePowerAction::Shutdown => self.shutdown(),
            RemotePowerAction::SendCtrlAltDel => self.send_ctrl_alt_del(),
        }
    }

    fn ensure_security_effect_generation(&self) -> Result<(), InfraError> {
        ghostdesk_application::ensure_platform_security_effect_allowed().map_err(|err| {
            InfraError::SystemControl {
                action: "security_command",
                reason: err.to_string(),
            }
        })
    }

    pub fn set_remote_input_locked(&self, locked: bool) -> Result<(), InfraError> {
        self.ensure_security_effect_generation()?;
        self.backend.set_remote_input_locked(locked)?;
        self.lock_state()?.input_locked = locked;
        ghostdesk_application::record_platform_security_effect_outcome(locked);
        Ok(())
    }

    pub fn set_remote_input_locked_for_owner(
        &self,
        locked: bool,
        owner: &str,
    ) -> Result<(), InfraError> {
        self.ensure_security_effect_generation()?;
        self.backend
            .set_remote_input_locked_for_owner(locked, owner)?;
        let mut state = self.lock_state()?;
        state.input_locked = resolved_input_locked_ledger_state(locked);
        drop(state);
        let still_held = self.is_remote_input_locked();
        if locked || !still_held {
            ghostdesk_application::record_platform_security_effect_outcome(still_held);
        }
        Ok(())
    }

    pub fn set_remote_input_locked_for_owner_with_ticket(
        &self,
        locked: bool,
        owner: &str,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(|err| InfraError::SystemControl {
            action: "security_command",
            reason: err.to_string(),
        })?;
        self.backend
            .set_remote_input_locked_for_owner_with_ticket(locked, owner, ticket)?;
        let mut state = self.lock_state()?;
        state.input_locked = resolved_input_locked_ledger_state(locked);
        drop(state);
        let still_held = self.is_remote_input_locked();
        ticket.note_effect_committed();
        if locked || !still_held {
            ticket.record_outcome(still_held);
        }
        Ok(())
    }

    pub fn input_lock_recovery_pending_for_owner(&self, owner: &str) -> bool {
        #[cfg(windows)]
        {
            crate::platform::physical_input_lock::global_physical_input_lock_ledger()
                .recovery_pending_for_owner(owner)
        }
        #[cfg(not(windows))]
        {
            let _ = owner;
            false
        }
    }

    pub fn force_release_remote_input(&self) -> Result<(), InfraError> {
        self.ensure_security_effect_generation()?;
        let result = self.backend.force_release_remote_input_lock();
        if result.is_ok() {
            self.lock_state()?.input_locked = false;
            ghostdesk_application::record_platform_security_effect_outcome(false);
        }
        result
    }

    pub fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), InfraError> {
        let _serial = PRIVACY_MODE_SERIAL
            .lock()
            .map_err(|_| InfraError::SystemControl {
                action: "privacy_screen",
                reason: "The Windows privacy screen platform serial lock is poisoned".to_owned(),
            })?;
        self.ensure_security_effect_generation()?;
        self.backend.set_privacy_mode(mode)?;
        let effective = self.backend.effective_privacy_mode(mode);
        self.lock_state()?.privacy_mode = effective;
        ghostdesk_application::record_platform_security_effect_outcome(
            effective != PrivacyScreenMode::Off,
        );
        Ok(())
    }

    pub fn set_privacy_mode_with_ticket(
        &self,
        mode: PrivacyScreenMode,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        ticket.check().map_err(|err| InfraError::SystemControl {
            action: "security_command",
            reason: err.to_string(),
        })?;
        let _serial = PRIVACY_MODE_SERIAL
            .lock()
            .map_err(|_| InfraError::SystemControl {
                action: "privacy_screen",
                reason: "The Windows privacy screen platform serial lock is poisoned".to_owned(),
            })?;
        ticket.check().map_err(|err| InfraError::SystemControl {
            action: "security_command",
            reason: err.to_string(),
        })?;
        let prior_mode = self.privacy_screen_mode();
        self.backend.set_privacy_mode_with_ticket(mode, ticket)?;
        let effective = self.backend.effective_privacy_mode(mode);
        if ticket.is_compensating() {
            self.lock_state()?.privacy_mode = effective;
            ticket.record_outcome(effective != PrivacyScreenMode::Off);
        } else if !ticket.try_commit_effect(effective != PrivacyScreenMode::Off) {
            self.backend.set_privacy_mode(prior_mode)?;
            let restored = self.backend.effective_privacy_mode(prior_mode);
            self.lock_state()?.privacy_mode = restored;
            return Err(InfraError::InvalidInput {
                field: "security_command_generation",
                reason: "The ticket expired before the security command was committed; the original privacy mode was rolled back locally".to_owned(),
            });
        } else {
            self.lock_state()?.privacy_mode = effective;
        }
        Ok(())
    }

    pub fn set_privacy_screen_with_ticket(
        &self,
        enabled: bool,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        let mode = if enabled {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        };
        self.set_privacy_mode_with_ticket(mode, ticket)
    }

    pub fn set_privacy_screen(&self, enabled: bool) -> Result<(), InfraError> {
        let mode = if enabled {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        };
        self.set_privacy_mode(mode)
    }

    pub fn emergency_exit_privacy_and_lock(&self) -> Result<(), InfraError> {
        let (was_privacy, was_input_locked) = {
            let guard = self.lock_state()?;
            (
                guard.privacy_mode != PrivacyScreenMode::Off,
                guard.input_locked,
            )
        };
        if !was_privacy {
            return Ok(());
        }

        let lock_res = self.backend.lock_screen();
        if was_input_locked {
            let unlock_res = self.force_release_remote_input();
            if unlock_res.is_ok() {
                self.lock_state()?.input_locked = false;
            }
        }
        let curtain_res = self.set_privacy_mode(PrivacyScreenMode::Off);
        lock_res?;
        curtain_res
    }

    pub fn restore_host_audio_state(&self) -> Result<(), InfraError> {
        self.host_audio.restore(self.backend.as_ref())
    }

    pub fn discard_saved_audio_state(&self) -> Result<(), InfraError> {
        self.host_audio.discard()
    }

    pub fn set_host_audio_muted(&self, muted: bool) -> Result<bool, InfraError> {
        self.host_audio.set_muted(self.backend.as_ref(), muted)
    }

    pub fn is_remote_input_locked(&self) -> bool {
        #[cfg(windows)]
        if self.use_physical_input_ledger {
            return crate::platform::physical_input_lock::global_physical_input_lock_ledger()
                .is_held();
        }
        self.state.lock().map(|g| g.input_locked).unwrap_or(false)
    }

    pub fn input_lock_recovery_pending(&self) -> bool {
        #[cfg(windows)]
        {
            crate::platform::physical_input_lock::global_physical_input_lock_ledger()
                .recovery_pending()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn privacy_recovery_pending(&self) -> bool {
        #[cfg(windows)]
        {
            crate::platform::win_privacy_curtain::windows_privacy_recovery_pending()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn is_privacy_screen_enabled(&self) -> bool {
        self.privacy_screen_mode() != PrivacyScreenMode::Off
    }

    pub fn privacy_screen_mode(&self) -> PrivacyScreenMode {
        let state_mode = self
            .state
            .lock()
            .map(|g| g.privacy_mode)
            .unwrap_or(PrivacyScreenMode::Off);
        self.backend.effective_privacy_mode(state_mode)
    }

    pub fn is_host_audio_muted(&self) -> bool {
        self.host_audio.is_muted()
    }

    pub fn original_host_audio_muted(&self) -> Option<bool> {
        self.host_audio.original_muted()
    }

    pub fn acquire_input_lock_guard(&self) -> Result<InputLockGuard, InfraError> {
        self.set_remote_input_locked(true)?;
        Ok(InputLockGuard {
            adapter: self.clone(),
            armed: true,
        })
    }

    pub fn session_guard(&self) -> SessionSystemControlGuard {
        SessionSystemControlGuard {
            adapter: self.clone(),
        }
    }

    pub fn restore_safe_defaults(&self) -> Result<(), InfraError> {
        let (state_unlock, state_wake) = {
            let guard = self.lock_state()?;
            (
                guard.input_locked,
                guard.privacy_mode != PrivacyScreenMode::Off,
            )
        };
        let has_saved_audio = self.host_audio.has_baseline()?;
        let need_unlock =
            state_unlock || self.is_remote_input_locked() || self.input_lock_recovery_pending();
        let need_wake = state_wake || self.privacy_recovery_pending();
        if !need_unlock && !need_wake && !has_saved_audio {
            return Ok(());
        }
        let mut failures = Vec::new();
        if need_unlock && let Err(err) = self.force_release_remote_input() {
            failures.push(format!("Unlocking input failed: {err}"));
        }
        if need_wake && let Err(err) = self.set_privacy_mode(PrivacyScreenMode::Off) {
            failures.push(format!("Closing the privacy black screen failed: {err}"));
        }
        if has_saved_audio && let Err(err) = self.restore_host_audio_state() {
            failures.push(format!(
                "Restoring the host speaker mute state failed: {err}"
            ));
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(InfraError::SystemControl {
                action: "restore_safe_defaults",
                reason: failures.join("; "),
            })
        }
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, SystemControlState>, InfraError> {
        self.state.lock().map_err(|_| InfraError::SystemControl {
            action: "state_lock",
            reason: "The system control state lock is poisoned".to_owned(),
        })
    }
}

pub struct InputLockGuard {
    adapter: SystemControlAdapter,
    armed: bool,
}

impl InputLockGuard {
    pub fn release(mut self) -> Result<(), InfraError> {
        self.armed = false;
        self.adapter.set_remote_input_locked(false)
    }
}

impl Drop for InputLockGuard {
    fn drop(&mut self) {
        if self.armed
            && let Err(err) = self.adapter.set_remote_input_locked(false)
        {
            tracing::warn!(
                "Failed to release the input lock guard; the ledger keeps the restore pending: {err}"
            );
        }
    }
}

pub struct SessionSystemControlGuard {
    adapter: SystemControlAdapter,
}

impl Drop for SessionSystemControlGuard {
    fn drop(&mut self) {
        if let Err(err) = self.adapter.restore_safe_defaults() {
            tracing::warn!(
                "Failed to restore system control when the session guard exited; the ledger keeps the restore pending: {err}"
            );
        }
    }
}

impl HostPowerControlPort for SystemControlAdapter {
    fn capabilities(&self) -> HostPlatformCapabilities {
        #[cfg(windows)]
        {
            let elevated =
                crate::platform::win_power_win32::is_current_process_elevated().unwrap_or(false);
            let has_vdd = crate::platform::win_power_win32::has_virtual_display_driver();
            windows_host_capabilities(elevated, has_vdd)
        }
        #[cfg(not(windows))]
        {
            HostPlatformCapabilities {
                supports_privacy_screen: false,
                supports_lock_input: false,
                supports_host_mute: false,
                supports_virtual_display: false,
                supports_ctrl_alt_del: false,
                supports_system_audio: false,
                supports_clipboard: true,
                supports_mic_passthrough: false,
                supports_voice_intercom: false,
                supports_display_mode_switch: false,
                supports_display_scale_switch: false,
                supports_quick_launch: false,
                supports_remote_terminal: false,
                missing_permissions: Vec::new(),
            }
        }
    }

    fn execute_power_action(&self, action: RemotePowerAction) -> Result<(), AppError> {
        SystemControlAdapter::execute_power_action(self, action).map_err(AppError::from)
    }

    fn set_privacy_screen(&self, enabled: bool) -> Result<(), AppError> {
        SystemControlAdapter::set_privacy_screen(self, enabled).map_err(AppError::from)
    }

    fn set_privacy_screen_with_ticket(
        &self,
        enabled: bool,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), AppError> {
        SystemControlAdapter::set_privacy_screen_with_ticket(self, enabled, ticket)
            .map_err(AppError::from)
    }

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), AppError> {
        SystemControlAdapter::set_privacy_mode(self, mode).map_err(AppError::from)
    }

    fn set_privacy_mode_with_ticket(
        &self,
        mode: PrivacyScreenMode,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), AppError> {
        SystemControlAdapter::set_privacy_mode_with_ticket(self, mode, ticket)
            .map_err(AppError::from)
    }

    fn set_input_locked(&self, locked: bool) -> Result<(), AppError> {
        SystemControlAdapter::set_remote_input_locked(self, locked).map_err(AppError::from)
    }

    fn effective_privacy_mode(&self) -> PrivacyScreenMode {
        self.privacy_screen_mode()
    }

    fn privacy_recovery_pending(&self) -> bool {
        SystemControlAdapter::privacy_recovery_pending(self)
    }

    fn input_lock_recovery_pending(&self) -> bool {
        SystemControlAdapter::input_lock_recovery_pending(self)
    }

    fn input_lock_recovery_pending_for_owner(&self, owner: &str) -> bool {
        SystemControlAdapter::input_lock_recovery_pending_for_owner(self, owner)
    }

    fn input_lock_held(&self) -> bool {
        self.is_remote_input_locked()
    }

    fn input_lock_held_for_owner(&self, owner: &str) -> bool {
        #[cfg(windows)]
        if self.use_physical_input_ledger {
            return crate::platform::physical_input_lock::global_physical_input_lock_ledger()
                .has_active_lock_for_owner(owner);
        }
        let _ = owner;
        self.is_remote_input_locked()
    }

    fn reconcile_security_resources(&self) -> Result<(), AppError> {
        let mut errors = Vec::new();
        #[cfg(windows)]
        {
            if let Err(err) =
                crate::platform::win_privacy_curtain::reconcile_windows_privacy_resources_for_exit()
            {
                errors.push(err.to_string());
            }
            match crate::platform::physical_input_lock::force_unlock_all() {
                Ok(()) => {
                    if let Ok(mut guard) = self.lock_state() {
                        guard.input_locked = false;
                        guard.privacy_mode = PrivacyScreenMode::Off;
                    }
                }
                Err(err) => errors.push(err.to_string()),
            }
        }
        #[cfg(not(windows))]
        {
            let state_privacy = self
                .state
                .lock()
                .map(|g| g.privacy_mode != PrivacyScreenMode::Off)
                .unwrap_or(true);
            if (state_privacy || SystemControlAdapter::privacy_recovery_pending(self))
                && let Err(err) = self
                    .backend
                    .set_privacy_mode(PrivacyScreenMode::Off)
                    .and_then(|()| {
                        self.lock_state()?.privacy_mode = PrivacyScreenMode::Off;
                        Ok(())
                    })
            {
                errors.push(err.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AppError::from(InfraError::SystemControl {
                action: "privacy_screen",
                reason: format!(
                    "The fallback restore of the privacy screen/physical input lock failed: {}",
                    errors.join("; ")
                ),
            }))
        }
    }

    fn set_input_locked_for_owner(&self, locked: bool, owner: &str) -> Result<(), AppError> {
        SystemControlAdapter::set_remote_input_locked_for_owner(self, locked, owner)
            .map_err(AppError::from)
    }

    fn set_input_locked_for_owner_with_ticket(
        &self,
        locked: bool,
        owner: &str,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), AppError> {
        SystemControlAdapter::set_remote_input_locked_for_owner_with_ticket(
            self, locked, owner, ticket,
        )
        .map_err(AppError::from)
    }

    fn force_release_input_lock(&self) -> Result<(), AppError> {
        SystemControlAdapter::force_release_remote_input(self).map_err(AppError::from)
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<(), AppError> {
        SystemControlAdapter::set_host_audio_muted(self, muted)
            .map(|_| ())
            .map_err(AppError::from)
    }

    fn restore_host_audio_state(&self) -> Result<(), AppError> {
        SystemControlAdapter::restore_host_audio_state(self).map_err(AppError::from)
    }

    fn discard_saved_audio_state(&self) -> Result<(), AppError> {
        SystemControlAdapter::discard_saved_audio_state(self).map_err(AppError::from)
    }

    fn list_display_modes(&self, display_id: u16) -> Result<Vec<DisplayModeDescriptor>, AppError> {
        list_windows_display_modes(display_id).map_err(AppError::from)
    }

    fn set_display_mode(
        &self,
        display_id: u16,
        width: u32,
        height: u32,
        refresh_hz: u16,
    ) -> Result<(), AppError> {
        set_windows_display_mode(display_id, width, height, refresh_hz).map_err(AppError::from)
    }

    fn set_display_scale(&self, display_id: u16, scale_percent: u16) -> Result<(), AppError> {
        set_windows_display_scale(display_id, scale_percent).map_err(AppError::from)
    }

    fn restore_display_settings(&self) -> Result<(), AppError> {
        restore_windows_display_settings().map_err(AppError::from)
    }

    fn list_installed_apps(&self) -> Result<Vec<InstalledAppDescriptor>, AppError> {
        list_windows_installed_apps().map_err(AppError::from)
    }

    fn launch_remote_app(
        &self,
        name: &str,
        executable_path: &str,
        args: &[String],
    ) -> Result<(), AppError> {
        launch_windows_remote_app(name, executable_path, args).map_err(AppError::from)
    }

    #[cfg(windows)]
    fn extract_app_icon_png(&self, executable_path: &str) -> Result<Option<Vec<u8>>, AppError> {
        super::win_apps::icons::extract_app_icon_png(executable_path)
    }

    #[cfg(windows)]
    fn list_standalone_apps(&self) -> Result<Vec<AppCatalogEntryV2>, AppError> {
        Ok(self
            .list_apps_catalog_v2()?
            .into_iter()
            .filter(|entry| {
                super::win_apps::standalone_target_path(&entry.executable_path).is_some()
            })
            .collect())
    }

    fn list_apps_catalog_v2(&self) -> Result<Vec<AppCatalogEntryV2>, AppError> {
        let entries = list_windows_installed_apps_v2().map_err(AppError::from)?;
        Ok(entries
            .into_iter()
            .map(|entry| AppCatalogEntryV2 {
                name: entry.name,
                english_name: entry.english_name,
                executable_path: entry.executable_path,
                icon_key: entry.icon_key,
                is_running: entry.is_running,
                window_titles: entry.window_titles,
            })
            .collect())
    }

    fn apply_mobile_viewport_fit(
        &self,
        params: MobileViewportFitParams,
    ) -> Result<MobileViewportFitOutcome, AppError> {
        self.viewport_fit.apply(params)
    }
}
