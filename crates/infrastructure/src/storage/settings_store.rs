//! @author kongweiguang

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use ghostdesk_application::{
    AppError,
    ports::storage::{AppSettings, SettingsStore},
};
use tokio::task;

use crate::{
    error::InfraError,
    paths::DataDirLayout,
    storage::{
        atomic::{atomic_write_file, ensure_regular_or_missing},
        settings_dto::{
            CURRENT_SETTINGS_SCHEMA_VERSION, encode_settings_toml, parse_settings_toml,
            validate_app_settings,
        },
    },
};

const MAX_SETTINGS_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsRecoveryState {
    NotInitialized,
    Healthy {
        revision: u64,
    },
    Corrupt {
        path: PathBuf,
        reason: String,
        original_preserved: bool,
    },
    UnsupportedFutureVersion {
        path: PathBuf,
        found_version: u32,
        supported_version: u32,
        original_preserved: bool,
    },
}

#[derive(Clone)]
pub struct TomlSettingsStore {
    settings_path: PathBuf,
    write_lock: Arc<Mutex<()>>,
}

impl TomlSettingsStore {
    pub fn from_env() -> Result<Self, InfraError> {
        let layout = DataDirLayout::resolve_default()?;
        Ok(Self::from_layout(&layout))
    }

    pub fn in_root(root: impl Into<PathBuf>) -> Result<Self, InfraError> {
        let layout = DataDirLayout::from_root(root)?;
        Ok(Self::from_layout(&layout))
    }

    pub fn from_layout(layout: &DataDirLayout) -> Self {
        Self {
            settings_path: layout.settings_path(),
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn settings_path(&self) -> &Path {
        &self.settings_path
    }

    pub async fn inspect_recovery_state(&self) -> Result<SettingsRecoveryState, AppError> {
        let store = self.clone();
        task::spawn_blocking(move || store.inspect_recovery_state_sync())
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Checking the config restore state: {err}"),
            })?
            .map_err(AppError::from)
    }

    fn inspect_recovery_state_sync(&self) -> Result<SettingsRecoveryState, InfraError> {
        let _guard = self.lock_write_gate()?;
        match self.read_existing_settings_sync() {
            Ok(None) => Ok(SettingsRecoveryState::NotInitialized),
            Ok(Some(settings)) => Ok(SettingsRecoveryState::Healthy {
                revision: settings.revision,
            }),
            Err(InfraError::CorruptConfiguration { reason, .. }) => {
                Ok(SettingsRecoveryState::Corrupt {
                    path: self.settings_path.clone(),
                    reason,
                    original_preserved: true,
                })
            }
            Err(InfraError::UnsupportedSchemaVersion {
                found, supported, ..
            }) => Ok(SettingsRecoveryState::UnsupportedFutureVersion {
                path: self.settings_path.clone(),
                found_version: found,
                supported_version: supported,
                original_preserved: true,
            }),
            Err(other) => Err(other),
        }
    }

    fn load_sync(&self) -> Result<AppSettings, InfraError> {
        let _guard = self.lock_write_gate()?;
        Ok(self.read_existing_settings_sync()?.unwrap_or_default())
    }

    fn save_if_revision_matches_sync(
        &self,
        settings: &AppSettings,
        expected_revision: u64,
    ) -> Result<AppSettings, InfraError> {
        validate_app_settings(settings)?;
        let _guard = self.lock_write_gate()?;

        let current_revision = match self.read_existing_settings_sync()? {
            Some(existing) => existing.revision,
            None => 0,
        };
        if current_revision != expected_revision {
            return Err(InfraError::Conflict {
                reason: format!(
                    "Settings version conflict: expected revision={expected_revision}, current disk revision={current_revision}. Reload before saving"
                ),
            });
        }

        let next_revision = expected_revision.checked_add(1).ok_or_else(|| {
            InfraError::invalid_input(
                "revision",
                "The settings version number reached the u64 limit and cannot be incremented",
            )
        })?;
        let rendered = encode_settings_toml(settings, next_revision)?;
        atomic_write_file(&self.settings_path, rendered.as_bytes())?;

        let mut saved = settings.clone();
        saved.device_name = saved.device_name.trim().to_owned();
        saved.revision = next_revision;
        Ok(saved)
    }

    fn read_existing_settings_sync(&self) -> Result<Option<AppSettings>, InfraError> {
        ensure_regular_or_missing(&self.settings_path)?;
        match fs::symlink_metadata(&self.settings_path) {
            Ok(meta) if meta.len() > MAX_SETTINGS_FILE_BYTES => {
                return Err(InfraError::CorruptConfiguration {
                    path: self.settings_path.display().to_string(),
                    reason: format!(
                        "The config file size ({} bytes) exceeds the safety limit ({MAX_SETTINGS_FILE_BYTES} bytes)",
                        meta.len()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Checking the settings.toml size",
                    err,
                ));
            }
        }
        let raw = match fs::read_to_string(&self.settings_path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) if err.kind() == ErrorKind::InvalidData => {
                return Err(InfraError::CorruptConfiguration {
                    path: self.settings_path.display().to_string(),
                    reason: "The config file contains non-UTF-8 bytes".to_owned(),
                });
            }
            Err(err) => return Err(InfraError::storage_io("Reading settings.toml", err)),
        };

        let path_label = self.settings_path.display().to_string();
        let parsed = parse_settings_toml(&raw, &path_label)?;
        Ok(Some(parsed))
    }

    fn lock_write_gate(&self) -> Result<std::sync::MutexGuard<'_, ()>, InfraError> {
        self.write_lock
            .lock()
            .map_err(|_| InfraError::InvalidInput {
                field: "write_lock",
                reason: "The config storage mutex is poisoned".to_owned(),
            })
    }
}

pub fn supported_settings_schema_version() -> u32 {
    CURRENT_SETTINGS_SCHEMA_VERSION
}

#[async_trait::async_trait]
impl SettingsStore for TomlSettingsStore {
    async fn load(&self) -> Result<AppSettings, AppError> {
        let store = self.clone();
        task::spawn_blocking(move || store.load_sync())
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Loading app settings: {err}"),
            })?
            .map_err(AppError::from)
    }

    async fn save_if_revision_matches(
        &self,
        settings: &AppSettings,
        expected_revision: u64,
    ) -> Result<AppSettings, AppError> {
        let store = self.clone();
        let settings = settings.clone();
        task::spawn_blocking(move || {
            store.save_if_revision_matches_sync(&settings, expected_revision)
        })
        .await
        .map_err(|err| InfraError::TaskJoin {
            reason: format!("Saving app settings: {err}"),
        })?
        .map_err(AppError::from)
    }
}
