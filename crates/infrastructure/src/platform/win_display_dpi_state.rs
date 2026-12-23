//! @author kongweiguang

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::InfraError,
    paths::DataDirLayout,
    platform::win_display_mode::WINDOWS_DPI_SCALE_TABLE,
    storage::atomic::{atomic_write_file, ensure_regular_or_missing},
};

pub const PHYSICAL_DPI_STATE_FILENAME: &str = "physical_display_dpi_state.json";

pub const PHYSICAL_DPI_STATE_SCHEMA_VERSION: u32 = 1;

const MAX_PHYSICAL_DPI_STATE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PersistedPhysicalDpiEntry {
    pub device_name: String,
    pub original_scale_percent: u16,
    pub applied_scale_percent: u16,
    pub updated_at_unix_secs: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PersistedPhysicalDpiState {
    pub schema_version: u32,
    #[serde(default)]
    pub entries: BTreeMap<String, PersistedPhysicalDpiEntry>,
}

impl Default for PersistedPhysicalDpiState {
    fn default() -> Self {
        Self::new()
    }
}

impl PersistedPhysicalDpiState {
    pub fn new() -> Self {
        Self {
            schema_version: PHYSICAL_DPI_STATE_SCHEMA_VERSION,
            entries: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, device_name: &str) -> Option<&PersistedPhysicalDpiEntry> {
        self.entries.get(&normalize_device_key(device_name))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhysicalDpiRestoreReport {
    pub restored_devices: Vec<String>,
    pub pruned_inactive_devices: Vec<String>,
    pub failures: Vec<String>,
}

impl PhysicalDpiRestoreReport {
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty()
    }
}

pub fn physical_display_dpi_state_path(config_root: &Path) -> PathBuf {
    config_root.join(PHYSICAL_DPI_STATE_FILENAME)
}

pub fn resolve_default_physical_dpi_state_path() -> Result<PathBuf, InfraError> {
    let layout = DataDirLayout::resolve_default()
        .or_else(|_| DataDirLayout::resolve_windows_service_default())?;
    Ok(layout.physical_display_dpi_state_path())
}

#[derive(Clone, Debug)]
pub struct PhysicalDpiRecoveryStore {
    state_path: PathBuf,
}

impl PhysicalDpiRecoveryStore {
    pub fn new(state_path: PathBuf) -> Self {
        Self { state_path }
    }

    pub fn in_config_root(config_root: &Path) -> Self {
        Self::new(physical_display_dpi_state_path(config_root))
    }

    pub fn path(&self) -> &Path {
        &self.state_path
    }

    pub fn load(&self) -> Result<PersistedPhysicalDpiState, InfraError> {
        ensure_regular_or_missing(&self.state_path)?;
        let metadata = match fs::metadata(&self.state_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(PersistedPhysicalDpiState::new());
            }
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Reading the physical display DPI restore state metadata",
                    err,
                ));
            }
        };
        if metadata.len() > MAX_PHYSICAL_DPI_STATE_BYTES {
            return Err(InfraError::CorruptConfiguration {
                path: self.state_path.display().to_string(),
                reason: format!(
                    "The physical display DPI restore state file is too large ({} bytes, limit {} bytes)",
                    metadata.len(),
                    MAX_PHYSICAL_DPI_STATE_BYTES
                ),
            });
        }
        let raw = match fs::read_to_string(&self.state_path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(PersistedPhysicalDpiState::new());
            }
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Reading the physical display DPI restore state file",
                    err,
                ));
            }
        };
        let parsed: PersistedPhysicalDpiState =
            serde_json::from_str(&raw).map_err(|err| InfraError::CorruptConfiguration {
                path: self.state_path.display().to_string(),
                reason: format!(
                    "Failed to parse the physical display DPI restore state file: {err}"
                ),
            })?;
        if parsed.schema_version != PHYSICAL_DPI_STATE_SCHEMA_VERSION {
            return Err(InfraError::CorruptConfiguration {
                path: self.state_path.display().to_string(),
                reason: format!(
                    "Unsupported physical display DPI restore state version {} (supported version {})",
                    parsed.schema_version, PHYSICAL_DPI_STATE_SCHEMA_VERSION
                ),
            });
        }
        Ok(parsed)
    }

    pub fn save(&self, state: &PersistedPhysicalDpiState) -> Result<(), InfraError> {
        if state.entries.is_empty() {
            return self.remove_file();
        }
        let mut normalized = state.clone();
        normalized.schema_version = PHYSICAL_DPI_STATE_SCHEMA_VERSION;
        let bytes =
            serde_json::to_vec_pretty(&normalized).map_err(|err| InfraError::SystemControl {
                action: "save_physical_dpi_state",
                reason: format!(
                    "Failed to serialize the physical display DPI restore state: {err}"
                ),
            })?;
        atomic_write_file(&self.state_path, &bytes)
    }

    pub fn remove_file(&self) -> Result<(), InfraError> {
        ensure_regular_or_missing(&self.state_path)?;
        match fs::remove_file(&self.state_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(InfraError::storage_io(
                "Cleaning up the physical display DPI restore state file",
                err,
            )),
        }
    }

    pub fn apply_dpi_scale_with_recovery<F>(
        &self,
        device_name: &str,
        original_scale_percent: u16,
        target_scale_percent: u16,
        apply: F,
    ) -> Result<u16, InfraError>
    where
        F: FnOnce() -> Result<u16, InfraError>,
    {
        validate_device_and_scale(
            device_name,
            original_scale_percent,
            "original_scale_percent",
        )?;
        validate_device_and_scale(device_name, target_scale_percent, "target_scale_percent")?;

        let key = normalize_device_key(device_name);
        let mut state = self.load()?;
        let was_absent = !state.entries.contains_key(&key);
        let now_secs = current_unix_secs();

        let previous_entry = state.entries.get(&key).cloned();
        match state.entries.get_mut(&key) {
            Some(existing) => {
                existing.applied_scale_percent = target_scale_percent;
                existing.updated_at_unix_secs = now_secs;
            }
            None => {
                state.entries.insert(
                    key.clone(),
                    PersistedPhysicalDpiEntry {
                        device_name: device_name.trim().to_owned(),
                        original_scale_percent,
                        applied_scale_percent: target_scale_percent,
                        updated_at_unix_secs: now_secs,
                    },
                );
            }
        }
        self.save(&state)?;

        match apply() {
            Ok(effective_pct) => {
                let effective = if WINDOWS_DPI_SCALE_TABLE.contains(&effective_pct) {
                    effective_pct
                } else {
                    target_scale_percent
                };
                if let Some(entry) = state.entries.get_mut(&key) {
                    if effective == entry.original_scale_percent {
                        state.entries.remove(&key);
                    } else {
                        entry.applied_scale_percent = effective;
                        entry.updated_at_unix_secs = current_unix_secs();
                    }
                }
                let _ = self.save(&state);
                Ok(effective)
            }
            Err(err) => {
                if was_absent {
                    state.entries.remove(&key);
                } else if let Some(prev) = previous_entry {
                    state.entries.insert(key, prev);
                }
                let _ = self.save(&state);
                Err(err)
            }
        }
    }

    pub fn record_baseline_if_absent(
        &self,
        device_name: &str,
        original_scale_percent: u16,
    ) -> Result<(), InfraError> {
        validate_device_and_scale(
            device_name,
            original_scale_percent,
            "original_scale_percent",
        )?;
        let key = normalize_device_key(device_name);
        let mut state = self.load()?;
        if state.entries.contains_key(&key) {
            return Ok(());
        }
        state.entries.insert(
            key,
            PersistedPhysicalDpiEntry {
                device_name: device_name.trim().to_owned(),
                original_scale_percent,
                applied_scale_percent: original_scale_percent,
                updated_at_unix_secs: current_unix_secs(),
            },
        );
        self.save(&state)
    }

    pub fn remove_devices(&self, device_names: &[String]) -> Result<(), InfraError> {
        if device_names.is_empty() {
            return Ok(());
        }
        let mut state = self.load()?;
        if state.is_empty() {
            return Ok(());
        }
        for name in device_names {
            state.entries.remove(&normalize_device_key(name));
        }
        self.save(&state)
    }

    pub fn restore_persisted_with<P, F>(
        &self,
        mut is_device_active: P,
        mut restore_dpi: F,
    ) -> Result<PhysicalDpiRestoreReport, InfraError>
    where
        P: FnMut(&str) -> bool,
        F: FnMut(&str, u16) -> Result<(), InfraError>,
    {
        let mut state = self.load()?;
        let mut report = PhysicalDpiRestoreReport::default();
        if state.is_empty() {
            return Ok(report);
        }

        let snapshot: Vec<(String, PersistedPhysicalDpiEntry)> = state
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        for (key, entry) in snapshot {
            if !is_device_active(&entry.device_name) {
                state.entries.remove(&key);
                report.pruned_inactive_devices.push(entry.device_name);
                continue;
            }
            match restore_dpi(&entry.device_name, entry.original_scale_percent) {
                Ok(()) => {
                    state.entries.remove(&key);
                    report.restored_devices.push(entry.device_name);
                }
                Err(err) => {
                    report.failures.push(format!(
                        "Restoring the original DPI ({}%) of physical display {} failed: {err}",
                        entry.device_name, entry.original_scale_percent
                    ));
                }
            }
        }

        self.save(&state)?;
        Ok(report)
    }
}

fn validate_device_and_scale(
    device_name: &str,
    scale_percent: u16,
    field: &'static str,
) -> Result<(), InfraError> {
    if device_name.trim().is_empty() {
        return Err(InfraError::invalid_input(
            "device_name",
            "The display device name cannot be empty",
        ));
    }
    if !WINDOWS_DPI_SCALE_TABLE.contains(&scale_percent) {
        return Err(InfraError::invalid_input(
            field,
            format!("Unsupported system DPI scaling {scale_percent}%"),
        ));
    }
    Ok(())
}

fn normalize_device_key(device_name: &str) -> String {
    device_name.trim().to_ascii_lowercase()
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
