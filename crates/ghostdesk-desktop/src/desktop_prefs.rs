//! @author kongweiguang

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use ghostdesk_application::{
    ShareTicket,
    ports::system::{AutoStartPort, SleepInhibitPort},
};
use ghostdesk_domain::{DeviceId, EndpointIdentity, PortMappingRule};
use ghostdesk_infrastructure::{CONFIG_ROOT_ENV_VAR, create_auto_start, create_sleep_inhibitor};
use ghostdesk_ui::{AssistAuthMode, MacKeyMapping, MacModifierTarget, UiExtraPreferences};
use serde::{Deserialize, Serialize};
use tracing::warn;

const UI_PREFS_FILE: &str = "ui_preferences.json";
const RECENT_ASSIST_FILE: &str = "recent_assist.json";
const PORT_FORWARD_RULES_FILE: &str = "port_forward_rules.json";
const MAX_RECENT_ASSIST: usize = 6;
const SLEEP_INHIBIT_REASON: &str = "GhostDesk remote assistance sleep protection";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PersistedPortForwardRule {
    pub device_id: Option<DeviceId>,
    pub rule: PortMappingRule,
}

enum FencePhase {
    Active,
    Writing,
    Committed(FenceRollback),
    Finalized,
    Cancelled,
    Failed,
    RollingBack,
    RolledBack,
}

struct FenceRollback {
    previous_prefs: UiExtraPreferences,
    previous_has_explicit_ui_prefs: bool,
    previous_has_explicit_assist_auth_mode: bool,
    previous_file_bytes: Option<Vec<u8>>,
    committed_revision: u64,
}

enum CancelDecision {
    NothingToRollback,
    Rollback(FenceRollback),
}

pub struct PreferencesFence {
    phase: Mutex<FencePhase>,
    finished: Condvar,
}

struct FenceWriteGuard<'a> {
    fence: &'a PreferencesFence,
    armed: bool,
}

impl<'a> FenceWriteGuard<'a> {
    fn new(fence: &'a PreferencesFence) -> Self {
        Self { fence, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FenceWriteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.fence.complete_failed();
        }
    }
}

impl PreferencesFence {
    fn new() -> Self {
        Self {
            phase: Mutex::new(FencePhase::Active),
            finished: Condvar::new(),
        }
    }

    fn begin_write(&self) -> Result<(), String> {
        let mut phase = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        match *phase {
            FencePhase::Active => {
                *phase = FencePhase::Writing;
                Ok(())
            }
            _ => Err(
                "The preference transaction was cancelled; refusing a deferred write".to_owned(),
            ),
        }
    }

    fn complete_committed(&self, rollback: FenceRollback) {
        let mut phase = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(*phase, FencePhase::Writing) {
            *phase = FencePhase::Committed(rollback);
        }
        self.finished.notify_all();
    }

    fn complete_failed(&self) {
        let mut phase = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(*phase, FencePhase::Writing) {
            *phase = FencePhase::Failed;
        }
        self.finished.notify_all();
    }

    fn finalize(&self) {
        let mut phase = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(*phase, FencePhase::Committed(_)) {
            *phase = FencePhase::Finalized;
        }
        self.finished.notify_all();
    }

    fn request_cancel(&self) -> CancelDecision {
        let mut phase = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            match *phase {
                FencePhase::Active => {
                    *phase = FencePhase::Cancelled;
                    return CancelDecision::NothingToRollback;
                }
                FencePhase::Writing => {
                    phase = self.finished.wait(phase).unwrap_or_else(|p| p.into_inner());
                }
                FencePhase::Committed(_) => {
                    let previous = std::mem::replace(&mut *phase, FencePhase::RollingBack);
                    if let FencePhase::Committed(rollback) = previous {
                        return CancelDecision::Rollback(rollback);
                    }
                    unreachable!("The phase must still be Committed after the match branch");
                }
                FencePhase::Finalized
                | FencePhase::Cancelled
                | FencePhase::Failed
                | FencePhase::RollingBack
                | FencePhase::RolledBack => return CancelDecision::NothingToRollback,
            }
        }
    }

    fn finish_rollback(&self) {
        let mut phase = self.phase.lock().unwrap_or_else(|p| p.into_inner());
        *phase = FencePhase::RolledBack;
        self.finished.notify_all();
    }
}

fn default_true() -> bool {
    true
}

fn default_mac_win() -> String {
    "command".to_owned()
}

fn default_mac_alt() -> String {
    "option".to_owned()
}

fn default_mac_ctrl() -> String {
    "control".to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedUiPrefs {
    #[serde(default)]
    prevent_sleep: bool,
    #[serde(default = "default_true")]
    clipboard_assist_auto_detect: bool,
    #[serde(default = "default_true")]
    allow_same_account_control: bool,
    #[serde(default)]
    assist_auth_mode: Option<String>,
    #[serde(default = "default_true")]
    allow_assist_file_transfer: bool,
    #[serde(default = "default_mac_win")]
    mac_win: String,
    #[serde(default = "default_mac_alt")]
    mac_alt: String,
    #[serde(default = "default_mac_ctrl")]
    mac_ctrl: String,
    #[serde(default)]
    server_url: String,
    #[serde(default)]
    preferred_virtual_display_driver: Option<String>,
    #[serde(default)]
    preferred_virtual_audio_driver: Option<String>,
    #[serde(default = "default_true")]
    hardware_codec_enabled: bool,
    #[serde(default)]
    keep_virtual_displays_on_disconnect: bool,
}

impl From<&UiExtraPreferences> for PersistedUiPrefs {
    fn from(prefs: &UiExtraPreferences) -> Self {
        Self {
            prevent_sleep: prefs.prevent_sleep,
            clipboard_assist_auto_detect: prefs.clipboard_assist_auto_detect,
            allow_same_account_control: prefs.allow_same_account_control,
            assist_auth_mode: Some(
                match prefs.assist_auth_mode {
                    AssistAuthMode::PinOnly => "pin_only",
                    AssistAuthMode::UnattendedOnly => "unattended_only",
                    AssistAuthMode::Both => "both",
                }
                .to_owned(),
            ),
            allow_assist_file_transfer: prefs.allow_assist_file_transfer,
            mac_win: mac_target_to_str(prefs.mac_key_mapping.win_key).to_owned(),
            mac_alt: mac_target_to_str(prefs.mac_key_mapping.alt_key).to_owned(),
            mac_ctrl: mac_target_to_str(prefs.mac_key_mapping.ctrl_key).to_owned(),
            server_url: prefs.server_url.clone(),
            preferred_virtual_display_driver: normalize_driver_pref(
                prefs.preferred_virtual_display_driver.as_deref(),
            ),
            preferred_virtual_audio_driver: normalize_driver_pref(
                prefs.preferred_virtual_audio_driver.as_deref(),
            ),
            hardware_codec_enabled: prefs.hardware_codec_enabled,
            keep_virtual_displays_on_disconnect: prefs.keep_virtual_displays_on_disconnect,
        }
    }
}

impl From<PersistedUiPrefs> for UiExtraPreferences {
    fn from(raw: PersistedUiPrefs) -> Self {
        Self {
            prevent_sleep: raw.prevent_sleep,
            clipboard_assist_auto_detect: raw.clipboard_assist_auto_detect,
            allow_same_account_control: raw.allow_same_account_control,
            assist_auth_mode: match raw.assist_auth_mode.as_deref().map(str::trim) {
                Some("unattended_only") => AssistAuthMode::UnattendedOnly,
                Some("both") => AssistAuthMode::Both,
                _ => AssistAuthMode::PinOnly,
            },
            allow_assist_file_transfer: raw.allow_assist_file_transfer,
            mac_key_mapping: MacKeyMapping {
                win_key: str_to_mac_target(&raw.mac_win, MacModifierTarget::Command),
                alt_key: str_to_mac_target(&raw.mac_alt, MacModifierTarget::Option),
                ctrl_key: str_to_mac_target(&raw.mac_ctrl, MacModifierTarget::Control),
            },
            server_url: raw.server_url,
            preferred_virtual_display_driver: normalize_driver_pref(
                raw.preferred_virtual_display_driver.as_deref(),
            ),
            preferred_virtual_audio_driver: normalize_driver_pref(
                raw.preferred_virtual_audio_driver.as_deref(),
            ),
            hardware_codec_enabled: raw.hardware_codec_enabled,
            keep_virtual_displays_on_disconnect: raw.keep_virtual_displays_on_disconnect,
        }
    }
}

fn normalize_driver_pref(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("auto"))
        .map(str::to_owned)
}

pub struct DesktopPrefsManager {
    root_dir: PathBuf,
    skip_os_side_effects: bool,
    auto_start: Mutex<Arc<dyn AutoStartPort>>,
    allow_auto_start_in_test: AtomicBool,
    sleep_inhibitor: Arc<dyn SleepInhibitPort>,
    has_explicit_ui_prefs: AtomicBool,
    has_explicit_assist_auth_mode: AtomicBool,
    prefs_mutation: Mutex<()>,
    prefs_revision: AtomicU64,
    prefs: Mutex<UiExtraPreferences>,
    recent_targets: Mutex<Vec<String>>,
    port_forward_rules: Mutex<Vec<PersistedPortForwardRule>>,
    sleep_prevented: Mutex<bool>,
}

impl DesktopPrefsManager {
    pub fn load(root_dir: &Path) -> Self {
        Self::load_with_isolation(root_dir, false)
    }

    pub fn load_with_isolation(root_dir: &Path, isolated: bool) -> Self {
        Self::load_with_ports(
            root_dir,
            isolated,
            create_auto_start(),
            create_sleep_inhibitor(),
        )
    }

    pub fn load_with_ports(
        root_dir: &Path,
        isolated: bool,
        auto_start: Arc<dyn AutoStartPort>,
        sleep_inhibitor: Arc<dyn SleepInhibitPort>,
    ) -> Self {
        let loaded_ui_prefs = read_json::<PersistedUiPrefs>(&root_dir.join(UI_PREFS_FILE));
        let has_explicit_ui_prefs = loaded_ui_prefs.is_some();
        let has_explicit_assist_auth_mode = loaded_ui_prefs
            .as_ref()
            .and_then(|raw| raw.assist_auth_mode.as_deref())
            .is_some_and(|raw| !raw.trim().is_empty());
        let prefs = loaded_ui_prefs
            .map(UiExtraPreferences::from)
            .unwrap_or_default();
        let recent = deduplicate_recent_assist_targets(
            read_json::<Vec<String>>(&root_dir.join(RECENT_ASSIST_FILE)).unwrap_or_default(),
        );
        let persisted_rules =
            read_json::<Vec<PersistedPortForwardRule>>(&root_dir.join(PORT_FORWARD_RULES_FILE))
                .unwrap_or_default();
        let mgr = Self {
            root_dir: root_dir.to_path_buf(),
            skip_os_side_effects: isolated || is_isolated_config_root(),
            auto_start: Mutex::new(auto_start),
            allow_auto_start_in_test: AtomicBool::new(false),
            sleep_inhibitor,
            has_explicit_ui_prefs: AtomicBool::new(has_explicit_ui_prefs),
            has_explicit_assist_auth_mode: AtomicBool::new(has_explicit_assist_auth_mode),
            prefs_mutation: Mutex::new(()),
            prefs_revision: AtomicU64::new(0),
            prefs: Mutex::new(prefs.clone()),
            recent_targets: Mutex::new(recent),
            port_forward_rules: Mutex::new(persisted_rules),
            sleep_prevented: Mutex::new(false),
        };
        if prefs.prevent_sleep
            && let Err(err) = mgr.apply_prevent_sleep(true)
        {
            warn!("Failed to apply the sleep inhibition state at startup: {err}");
        }
        mgr
    }

    pub fn ui_preferences(&self) -> UiExtraPreferences {
        self.prefs.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn has_explicit_ui_preferences(&self) -> bool {
        self.has_explicit_ui_prefs.load(Ordering::Acquire)
    }

    pub fn has_explicit_assist_auth_mode(&self) -> bool {
        self.has_explicit_assist_auth_mode.load(Ordering::Acquire)
    }

    pub fn set_startup_derived_auth_mode(&self, mode: AssistAuthMode) {
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        self.prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .assist_auth_mode = mode;
    }

    fn persist_ui_preferences_locked(
        &self,
        next: &UiExtraPreferences,
        mark_explicit_auth_mode: bool,
    ) -> Result<(), String> {
        let path = self.root_dir.join(UI_PREFS_FILE);
        let previous_file_bytes = fs::read(&path).ok();
        let mut persisted = PersistedUiPrefs::from(next);
        if !mark_explicit_auth_mode && !self.has_explicit_assist_auth_mode.load(Ordering::Acquire) {
            persisted.assist_auth_mode = None;
        }
        write_json_atomic(&path, &persisted)?;
        if let Err(err) = self.apply_prevent_sleep(next.prevent_sleep) {
            let restore = restore_raw_preference_file(&path, previous_file_bytes.as_deref());
            return Err(match restore {
                Ok(()) => err,
                Err(restore_err) => {
                    format!("{err}; failed to restore the old preference file: {restore_err}")
                }
            });
        }
        self.has_explicit_ui_prefs.store(true, Ordering::Release);
        if mark_explicit_auth_mode {
            self.has_explicit_assist_auth_mode
                .store(true, Ordering::Release);
        }
        *self.prefs.lock().unwrap_or_else(|p| p.into_inner()) = next.clone();
        self.prefs_revision.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    pub fn begin_preferences_fence(&self) -> Arc<PreferencesFence> {
        Arc::new(PreferencesFence::new())
    }

    pub fn update_ui_preferences_with_fence(
        &self,
        fence: &PreferencesFence,
        mutator: impl FnOnce(&mut UiExtraPreferences),
    ) -> Result<UiExtraPreferences, String> {
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        fence.begin_write()?;
        let mut write_guard = FenceWriteGuard::new(fence);
        match self.update_ui_preferences_with_fence_locked(mutator) {
            Ok((next, rollback)) => {
                fence.complete_committed(rollback);
                write_guard.disarm();
                Ok(next)
            }
            Err(err) => {
                fence.complete_failed();
                write_guard.disarm();
                Err(err)
            }
        }
    }

    fn update_ui_preferences_with_fence_locked(
        &self,
        mutator: impl FnOnce(&mut UiExtraPreferences),
    ) -> Result<(UiExtraPreferences, FenceRollback), String> {
        let previous_prefs = self.prefs.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let previous_has_explicit_ui_prefs = self.has_explicit_ui_prefs.load(Ordering::Acquire);
        let previous_has_explicit_assist_auth_mode =
            self.has_explicit_assist_auth_mode.load(Ordering::Acquire);
        let mut next = previous_prefs.clone();
        let authoritative_hardware_codec = next.hardware_codec_enabled;
        mutator(&mut next);
        next.hardware_codec_enabled = authoritative_hardware_codec;
        next.preferred_virtual_display_driver =
            normalize_driver_pref(next.preferred_virtual_display_driver.as_deref());
        next.preferred_virtual_audio_driver =
            normalize_driver_pref(next.preferred_virtual_audio_driver.as_deref());
        let mark_explicit_auth_mode = previous_prefs.assist_auth_mode != next.assist_auth_mode;
        let path = self.root_dir.join(UI_PREFS_FILE);
        let previous_file_bytes = fs::read(&path).ok();
        let mut persisted = PersistedUiPrefs::from(&next);
        if !mark_explicit_auth_mode && !previous_has_explicit_assist_auth_mode {
            persisted.assist_auth_mode = None;
        }
        write_json_atomic(&path, &persisted)?;
        if let Err(err) = self.apply_prevent_sleep(next.prevent_sleep) {
            let restore = restore_raw_preference_file(&path, previous_file_bytes.as_deref());
            return Err(match restore {
                Ok(()) => err,
                Err(restore_err) => {
                    format!("{err}; failed to restore the old preference file: {restore_err}")
                }
            });
        }
        self.has_explicit_ui_prefs.store(true, Ordering::Release);
        if mark_explicit_auth_mode {
            self.has_explicit_assist_auth_mode
                .store(true, Ordering::Release);
        }
        *self.prefs.lock().unwrap_or_else(|p| p.into_inner()) = next.clone();
        let committed_revision = self.prefs_revision.fetch_add(1, Ordering::AcqRel) + 1;
        Ok((
            next,
            FenceRollback {
                previous_prefs,
                previous_has_explicit_ui_prefs,
                previous_has_explicit_assist_auth_mode,
                previous_file_bytes,
                committed_revision,
            },
        ))
    }

    pub fn finish_preferences_fence(&self, fence: &PreferencesFence) {
        fence.finalize();
    }

    pub fn cancel_preferences_fence(&self, fence: &PreferencesFence) -> Result<(), String> {
        let rollback = match fence.request_cancel() {
            CancelDecision::NothingToRollback => return Ok(()),
            CancelDecision::Rollback(rollback) => rollback,
        };
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if self.prefs_revision.load(Ordering::Acquire) != rollback.committed_revision {
            fence.finish_rollback();
            return Err("New preference changes arrived after the preference transaction committed, so the old authentication mode cannot be rolled back automatically".to_owned());
        }
        let path = self.root_dir.join(UI_PREFS_FILE);
        if let Err(err) =
            restore_raw_preference_file(&path, rollback.previous_file_bytes.as_deref())
        {
            fence.finish_rollback();
            return Err(format!("Failed to restore the old preference file: {err}"));
        }
        self.has_explicit_ui_prefs
            .store(rollback.previous_has_explicit_ui_prefs, Ordering::Release);
        self.has_explicit_assist_auth_mode.store(
            rollback.previous_has_explicit_assist_auth_mode,
            Ordering::Release,
        );
        *self.prefs.lock().unwrap_or_else(|p| p.into_inner()) = rollback.previous_prefs;
        self.prefs_revision.fetch_add(1, Ordering::AcqRel);
        fence.finish_rollback();
        Ok(())
    }

    pub fn save_ui_preferences(&self, mut next: UiExtraPreferences) -> Result<(), String> {
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        next.preferred_virtual_display_driver =
            normalize_driver_pref(next.preferred_virtual_display_driver.as_deref());
        next.preferred_virtual_audio_driver =
            normalize_driver_pref(next.preferred_virtual_audio_driver.as_deref());
        self.persist_ui_preferences_locked(&next, true)
    }

    pub fn update_ui_preferences_with(
        &self,
        mutator: impl FnOnce(&mut UiExtraPreferences),
    ) -> Result<UiExtraPreferences, String> {
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev = self.prefs.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut next = prev.clone();
        let authoritative_hardware_codec = next.hardware_codec_enabled;
        mutator(&mut next);
        next.hardware_codec_enabled = authoritative_hardware_codec;
        next.preferred_virtual_display_driver =
            normalize_driver_pref(next.preferred_virtual_display_driver.as_deref());
        next.preferred_virtual_audio_driver =
            normalize_driver_pref(next.preferred_virtual_audio_driver.as_deref());
        let mark_explicit_auth_mode = prev.assist_auth_mode != next.assist_auth_mode;
        self.persist_ui_preferences_locked(&next, mark_explicit_auth_mode)?;
        Ok(next)
    }

    pub fn update_ui_preferences(
        &self,
        mutate: impl FnOnce(&mut UiExtraPreferences),
    ) -> Result<UiExtraPreferences, String> {
        self.update_ui_preferences_with(mutate)
    }

    pub fn update_ui_preferences_preserving_hardware_codec(
        &self,
        next: UiExtraPreferences,
    ) -> Result<UiExtraPreferences, String> {
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev = self.prefs.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut merged = next;
        merged.hardware_codec_enabled = prev.hardware_codec_enabled;
        merged.preferred_virtual_display_driver =
            normalize_driver_pref(merged.preferred_virtual_display_driver.as_deref());
        merged.preferred_virtual_audio_driver =
            normalize_driver_pref(merged.preferred_virtual_audio_driver.as_deref());
        let mark_explicit_auth_mode = prev.assist_auth_mode != merged.assist_auth_mode;
        self.persist_ui_preferences_locked(&merged, mark_explicit_auth_mode)?;
        Ok(merged)
    }

    pub fn set_hardware_codec_enabled(&self, enabled: bool) -> Result<UiExtraPreferences, String> {
        let _guard = self
            .prefs_mutation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut next = self.prefs.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if next.hardware_codec_enabled == enabled {
            return Ok(next);
        }
        next.hardware_codec_enabled = enabled;
        self.persist_ui_preferences_locked(&next, false)?;
        Ok(next)
    }

    pub fn resolve_download_dir(&self) -> PathBuf {
        let fallback = self.root_dir.join("downloads");
        if self.skip_os_side_effects || is_isolated_config_root() {
            return fallback;
        }
        ghostdesk_infrastructure::resolve_system_default_drop_dir(&fallback)
    }

    pub fn recent_assist_targets(&self) -> Vec<String> {
        self.recent_targets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn save_recent_assist_targets(&self, targets: Vec<String>) -> Result<(), String> {
        let cleaned = deduplicate_recent_assist_targets(targets);
        write_json_atomic(&self.root_dir.join(RECENT_ASSIST_FILE), &cleaned)?;
        *self
            .recent_targets
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = cleaned;
        Ok(())
    }

    pub fn persisted_port_forward_rules(&self) -> Vec<PersistedPortForwardRule> {
        self.port_forward_rules
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn upsert_port_forward_rule(
        &self,
        device_id: Option<DeviceId>,
        rule: PortMappingRule,
    ) -> Result<(), String> {
        let mut guard = self
            .port_forward_rules
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        if let Some(existing) = next.iter_mut().find(|item| item.rule.id == rule.id) {
            if device_id.is_some() {
                existing.device_id = device_id;
            }
            existing.rule = rule;
        } else {
            next.push(PersistedPortForwardRule { device_id, rule });
        }
        write_json_atomic(&self.root_dir.join(PORT_FORWARD_RULES_FILE), &next)?;
        *guard = next;
        Ok(())
    }

    pub fn remove_port_forward_rule(&self, rule_id: uuid::Uuid) -> Result<(), String> {
        let mut guard = self
            .port_forward_rules
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        let before = next.len();
        next.retain(|item| item.rule.id != rule_id);
        if next.len() != before {
            write_json_atomic(&self.root_dir.join(PORT_FORWARD_RULES_FILE), &next)?;
            *guard = next;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn set_auto_start_for_test(&self, auto_start: Arc<dyn AutoStartPort>) {
        *self.auto_start.lock().unwrap_or_else(|p| p.into_inner()) = auto_start;
        self.allow_auto_start_in_test.store(true, Ordering::Release);
    }

    pub fn is_auto_start_enabled(&self) -> Result<bool, String> {
        if !self.allow_auto_start_in_test.load(Ordering::Acquire)
            && (self.skip_os_side_effects || is_isolated_config_root())
        {
            return Err(
                "Isolated test environment skips reading the host start-at-login state".to_owned(),
            );
        }
        let auto_start = Arc::clone(&self.auto_start.lock().unwrap_or_else(|p| p.into_inner()));
        auto_start.is_enabled().map_err(|err| err.to_string())
    }

    pub fn apply_auto_start(&self, enabled: bool) -> Result<(), String> {
        if !self.allow_auto_start_in_test.load(Ordering::Acquire)
            && (self.skip_os_side_effects || is_isolated_config_root())
        {
            return Ok(());
        }
        let auto_start = Arc::clone(&self.auto_start.lock().unwrap_or_else(|p| p.into_inner()));
        auto_start
            .set_enabled(enabled)
            .map_err(|err| err.to_string())
    }

    pub fn apply_prevent_sleep(&self, enabled: bool) -> Result<(), String> {
        let mut active = self
            .sleep_prevented
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *active == enabled {
            return Ok(());
        }
        if !(self.skip_os_side_effects || is_isolated_config_root()) {
            self.sleep_inhibitor
                .set_inhibited(enabled, SLEEP_INHIBIT_REASON)
                .map_err(|err| err.to_string())?;
        }
        *active = enabled;
        Ok(())
    }

    pub fn reset_sleep_state(&self) {
        let _ = self.apply_prevent_sleep(false);
    }
}

impl Drop for DesktopPrefsManager {
    fn drop(&mut self) {
        self.reset_sleep_state();
    }
}

fn is_isolated_config_root() -> bool {
    std::env::var_os(CONFIG_ROOT_ENV_VAR)
        .map(|val| !val.is_empty())
        .unwrap_or(false)
}

fn mac_target_to_str(target: MacModifierTarget) -> &'static str {
    match target {
        MacModifierTarget::Command => "command",
        MacModifierTarget::Option => "option",
        MacModifierTarget::Control => "control",
    }
}

fn str_to_mac_target(raw: &str, fallback: MacModifierTarget) -> MacModifierTarget {
    match raw {
        "command" => MacModifierTarget::Command,
        "option" => MacModifierTarget::Option,
        "control" => MacModifierTarget::Control,
        _ => fallback,
    }
}

pub fn deduplicate_recent_assist_targets(targets: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(targets.len().min(MAX_RECENT_ASSIST));
    for raw in targets {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = canonical_assist_target_key(trimmed);
        if seen.insert(key) {
            out.push(trimmed.to_owned());
            if out.len() >= MAX_RECENT_ASSIST {
                break;
            }
        }
    }
    out
}

fn canonical_assist_target_key(trimmed: &str) -> String {
    let token = trimmed.split_whitespace().next().unwrap_or(trimmed);
    if let Ok(ticket) = ShareTicket::decode(token) {
        return ticket.address.endpoint_id.as_str().to_owned();
    }
    if let Ok(endpoint_id) = EndpointIdentity::parse(token) {
        return endpoint_id.as_str().to_owned();
    }
    trimmed.to_owned()
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| format!("Failed to serialize preferences: {err}"))?;
    write_raw_atomic(path, &bytes)
}

pub(crate) fn write_raw_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create the preference storage directory: {err}"))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    fs::write(&tmp, bytes)
        .map_err(|err| format!("Failed to write the temporary preference file: {err}"))?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to replace the preference file: {err}"));
    }
    Ok(())
}

fn restore_raw_preference_file(path: &Path, previous: Option<&[u8]>) -> Result<(), String> {
    match previous {
        Some(bytes) => write_raw_atomic(path, bytes),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("Failed to delete the new preference file: {err}")),
        },
    }
}
