//! @author kongweiguang

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use super::model::{LEDGER_SCHEMA_VERSION, LedgerFile};
use crate::{error::InfraError, storage::atomic::atomic_write_file};

pub(super) struct LoadedLedger {
    pub file: Option<LedgerFile>,
    pub corrupt_moved_to: Option<PathBuf>,
}

pub(super) fn load(path: &Path) -> Result<LoadedLedger, InfraError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(LoadedLedger {
                file: None,
                corrupt_moved_to: None,
            });
        }
        Err(error) => return Err(InfraError::storage_io("Reading the viewport ledger", error)),
    };
    match serde_json::from_slice::<LedgerFile>(&bytes) {
        Ok(file) if file.schema_version > LEDGER_SCHEMA_VERSION => {
            Err(InfraError::UnsupportedSchemaVersion {
                target: "viewport_ledger",
                found: file.schema_version,
                supported: LEDGER_SCHEMA_VERSION,
            })
        }
        Ok(file) => Ok(LoadedLedger {
            file: Some(file),
            corrupt_moved_to: None,
        }),
        Err(error) => {
            let quarantine = corrupt_path(path);
            fs::rename(path, &quarantine).map_err(|err| {
                InfraError::storage_io("Quarantining the corrupted viewport ledger", err)
            })?;
            tracing::warn!(error = %error, path = %quarantine.display(), "The viewport ledger is corrupted; it was renamed and kept");
            Ok(LoadedLedger {
                file: None,
                corrupt_moved_to: Some(quarantine),
            })
        }
    }
}

pub(super) fn save(path: &Path, file: &LedgerFile) -> Result<(), InfraError> {
    if file.records.is_empty() && file.handoff.is_none() {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(InfraError::storage_io(
                "Deleting the empty viewport ledger",
                error,
            )),
        };
    }
    let bytes = serde_json::to_vec_pretty(file).map_err(|error| {
        InfraError::invalid_input(
            "viewport_ledger",
            format!("Ledger serialization failed: {error}"),
        )
    })?;
    atomic_write_file(path, &bytes)
}

pub(super) fn peek(path: &Path) -> Option<LedgerFile> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<LedgerFile>(&bytes).ok()
}

fn corrupt_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".corrupt");
    path.with_file_name(name)
}
