//! @author kongweiguang

use std::{
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub use crate::security::passphrase_key::PassphraseKeyFileProvider;
use crate::{
    error::InfraError,
    storage::atomic::{atomic_write_secret_file, ensure_regular_or_missing},
};

pub(crate) const MASTER_KEY_BYTES: usize = 32;

pub(crate) const VAULT_KEY_SCHEMA_VERSION: u32 = 1;

const VAULT_ALGORITHM: &str = "xchacha20poly1305";
#[cfg(feature = "desktop")]
const KEYRING_SERVICE_NAME: &str = "com.ghostdesk.secret-vault";
#[cfg(feature = "desktop")]
const KEYRING_ACCOUNT_NAME: &str = "master-key-v1";
const MAX_KEY_FILE_BYTES: u64 = 128 * 1024;

pub trait MasterKeyProvider: Send + Sync {
    fn load_master_key(&self) -> Result<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>, InfraError>;

    fn store_master_key(&self, key: &[u8; MASTER_KEY_BYTES]) -> Result<(), InfraError>;

    fn delete_master_key(&self) -> Result<(), InfraError>;

    fn provider_name(&self) -> &'static str;
}

#[cfg(feature = "desktop")]
#[derive(Clone, Debug)]
pub struct SystemKeyringMasterKeyProvider {
    service: String,
    account: String,
}

#[cfg(feature = "desktop")]
impl SystemKeyringMasterKeyProvider {
    pub fn default_ghostdesk() -> Self {
        Self::new(KEYRING_SERVICE_NAME, KEYRING_ACCOUNT_NAME)
    }

    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, InfraError> {
        keyring::Entry::new(&self.service, &self.account).map_err(|err| InfraError::Keyring {
            reason: err.to_string(),
        })
    }
}

#[cfg(feature = "desktop")]
impl MasterKeyProvider for SystemKeyringMasterKeyProvider {
    fn load_master_key(&self) -> Result<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>, InfraError> {
        let entry = self.entry()?;
        match entry.get_secret() {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                Ok(Some(bytes_to_master_key(&raw)?))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(InfraError::Keyring {
                reason: err.to_string(),
            }),
        }
    }

    fn store_master_key(&self, key: &[u8; MASTER_KEY_BYTES]) -> Result<(), InfraError> {
        let entry = self.entry()?;
        entry.set_secret(key).map_err(|err| InfraError::Keyring {
            reason: err.to_string(),
        })
    }

    fn delete_master_key(&self) -> Result<(), InfraError> {
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(InfraError::Keyring {
                reason: err.to_string(),
            }),
        }
    }

    fn provider_name(&self) -> &'static str {
        "os-keyring"
    }
}

#[derive(Clone, Debug)]
pub struct LocalSealedKeyFileProvider {
    key_path: PathBuf,
}

impl LocalSealedKeyFileProvider {
    pub fn new(key_path: impl Into<PathBuf>) -> Self {
        Self {
            key_path: key_path.into(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalKeyFileDto {
    schema_version: u32,
    algorithm: String,
    created_at: String,
    master_key_b64: String,
}

impl MasterKeyProvider for LocalSealedKeyFileProvider {
    fn load_master_key(&self) -> Result<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>, InfraError> {
        let Some(raw) = read_bounded_key_file(&self.key_path)? else {
            return Ok(None);
        };
        let dto: LocalKeyFileDto = toml::from_str(&raw).map_err(|_| InfraError::VaultCorrupt {
            reason: "Invalid TOML structure in the local master key file".to_owned(),
        })?;
        if dto.schema_version != VAULT_KEY_SCHEMA_VERSION || dto.algorithm != VAULT_ALGORITHM {
            return Err(InfraError::VaultCorrupt {
                reason: format!(
                    "Unsupported local master key file version or algorithm (v{}, {})",
                    dto.schema_version, dto.algorithm
                ),
            });
        }
        let decoded = Zeroizing::new(BASE64.decode(&dto.master_key_b64).map_err(|_| {
            InfraError::VaultCorrupt {
                reason: "The local master key Base64 encoding is corrupted".to_owned(),
            }
        })?);
        Ok(Some(bytes_to_master_key(&decoded)?))
    }

    fn store_master_key(&self, key: &[u8; MASTER_KEY_BYTES]) -> Result<(), InfraError> {
        let dto = LocalKeyFileDto {
            schema_version: VAULT_KEY_SCHEMA_VERSION,
            algorithm: VAULT_ALGORITHM.to_owned(),
            created_at: Utc::now().to_rfc3339(),
            master_key_b64: BASE64.encode(key),
        };
        let encoded =
            Zeroizing::new(
                toml::to_string_pretty(&dto).map_err(|err| InfraError::Crypto {
                    reason: format!("Failed to serialize the local master key file: {err}"),
                })?,
            );
        atomic_write_secret_file(&self.key_path, encoded.as_bytes())
    }

    fn delete_master_key(&self) -> Result<(), InfraError> {
        match fs::remove_file(&self.key_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(InfraError::storage_io(
                "Deleting the local master key file",
                err,
            )),
        }
    }

    fn provider_name(&self) -> &'static str {
        "local-key-file"
    }
}

pub struct HybridMasterKeyProvider {
    primary: Arc<dyn MasterKeyProvider>,
    fallback: Arc<dyn MasterKeyProvider>,
}

impl HybridMasterKeyProvider {
    pub fn new(primary: Arc<dyn MasterKeyProvider>, fallback: Arc<dyn MasterKeyProvider>) -> Self {
        Self { primary, fallback }
    }
}

impl MasterKeyProvider for HybridMasterKeyProvider {
    fn load_master_key(&self) -> Result<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>, InfraError> {
        match self.primary.load_master_key() {
            Ok(Some(key)) => Ok(Some(key)),
            Ok(None) => self.fallback.load_master_key(),
            Err(err) => {
                tracing::warn!(
                    primary = self.primary.provider_name(),
                    fallback = self.fallback.provider_name(),
                    error = %err,
                    "The primary master key store cannot be read; checking the local store instead"
                );
                self.fallback.load_master_key()
            }
        }
    }

    fn store_master_key(&self, key: &[u8; MASTER_KEY_BYTES]) -> Result<(), InfraError> {
        match self.primary.store_master_key(key) {
            Ok(()) => Ok(()),
            Err(err) => {
                tracing::warn!(
                    primary = self.primary.provider_name(),
                    fallback = self.fallback.provider_name(),
                    error = %err,
                    "The primary master key store cannot be written; using the local store instead"
                );
                self.fallback.store_master_key(key)
            }
        }
    }

    fn delete_master_key(&self) -> Result<(), InfraError> {
        let primary_res = self.primary.delete_master_key();
        self.fallback.delete_master_key()?;
        if let Err(primary_err) = primary_res {
            if matches!(self.primary.load_master_key(), Ok(Some(_))) {
                return Err(primary_err);
            }
            tracing::warn!(
                primary = self.primary.provider_name(),
                error = %primary_err,
                "Skipped deleting from the primary master key store (unavailable or nothing left)"
            );
        }
        Ok(())
    }

    fn provider_name(&self) -> &'static str {
        "hybrid-keyring-with-file-fallback"
    }
}

#[derive(Default)]
pub struct MemoryMasterKeyProvider {
    key: Mutex<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>>,
}

impl MemoryMasterKeyProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_key(key: [u8; MASTER_KEY_BYTES]) -> Self {
        Self {
            key: Mutex::new(Some(Zeroizing::new(key))),
        }
    }
}

impl MasterKeyProvider for MemoryMasterKeyProvider {
    fn load_master_key(&self) -> Result<Option<Zeroizing<[u8; MASTER_KEY_BYTES]>>, InfraError> {
        let guard = self.key.lock().map_err(|_| InfraError::Crypto {
            reason: "The in-memory master key lock is poisoned".to_owned(),
        })?;
        Ok(guard.as_ref().map(|item| Zeroizing::new(**item)))
    }

    fn store_master_key(&self, key: &[u8; MASTER_KEY_BYTES]) -> Result<(), InfraError> {
        let mut guard = self.key.lock().map_err(|_| InfraError::Crypto {
            reason: "The in-memory master key lock is poisoned".to_owned(),
        })?;
        *guard = Some(Zeroizing::new(*key));
        Ok(())
    }

    fn delete_master_key(&self) -> Result<(), InfraError> {
        let mut guard = self.key.lock().map_err(|_| InfraError::Crypto {
            reason: "The in-memory master key lock is poisoned".to_owned(),
        })?;
        *guard = None;
        Ok(())
    }

    fn provider_name(&self) -> &'static str {
        "memory"
    }
}

pub(crate) fn read_bounded_key_file(
    path: &std::path::Path,
) -> Result<Option<Zeroizing<String>>, InfraError> {
    ensure_regular_or_missing(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.len() > MAX_KEY_FILE_BYTES => {
            return Err(InfraError::VaultCorrupt {
                reason: format!(
                    "The master key file size ({} bytes) exceeds the safety limit ({MAX_KEY_FILE_BYTES} bytes)",
                    meta.len()
                ),
            });
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(InfraError::storage_io(
                "Checking the master key file size",
                err,
            ));
        }
    }
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(Zeroizing::new(text))),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(InfraError::storage_io("Reading the master key file", err)),
    }
}

pub(crate) fn bytes_to_master_key(
    raw: &[u8],
) -> Result<Zeroizing<[u8; MASTER_KEY_BYTES]>, InfraError> {
    let array: [u8; MASTER_KEY_BYTES] = raw.try_into().map_err(|_| InfraError::VaultCorrupt {
        reason: format!(
            "Invalid master key length: expected {MASTER_KEY_BYTES} bytes, actual {} bytes",
            raw.len()
        ),
    })?;
    Ok(Zeroizing::new(array))
}
