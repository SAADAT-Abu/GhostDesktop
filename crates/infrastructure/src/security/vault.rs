//! @author kongweiguang

use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use chrono::Utc;
use ghostdesk_application::{AppError, ports::storage::SecretVault};
use serde::{Deserialize, Serialize};
use tokio::task;
use zeroize::Zeroizing;

use crate::{
    error::InfraError,
    security::key_provider::{MASTER_KEY_BYTES, MasterKeyProvider},
    storage::atomic::{atomic_write_secret_file, ensure_regular_or_missing},
};
#[cfg(feature = "desktop")]
use crate::{
    paths::DataDirLayout,
    security::key_provider::{
        HybridMasterKeyProvider, LocalSealedKeyFileProvider, SystemKeyringMasterKeyProvider,
    },
};

pub const VAULT_SCHEMA_VERSION: u32 = 1;

const VAULT_ALGORITHM: &str = "xchacha20poly1305";
const XNONCE_BYTES: usize = 24;
const MAX_SECRET_BYTES: usize = 4 * 1024 * 1024;
const MAX_VAULT_FILE_BYTES: u64 = 64 * 1024 * 1024;
const AAD_PREFIX: &str = "ghostdesk:vault:v1:";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultDocumentDto {
    schema_version: u32,
    #[serde(default)]
    entries: Vec<VaultEntryDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultEntryDto {
    key: String,
    algorithm: String,
    nonce_b64: String,
    ciphertext_b64: String,
    created_at: String,
    updated_at: String,
}

#[derive(Clone)]
pub struct EncryptedSecretVault {
    vault_path: PathBuf,
    master_key_provider: Arc<dyn MasterKeyProvider>,
    io_lock: Arc<Mutex<()>>,
}

impl EncryptedSecretVault {
    #[cfg(feature = "desktop")]
    pub fn open_default() -> Result<Self, InfraError> {
        let layout = DataDirLayout::resolve_default()?;
        Ok(Self::with_keyring_and_fallback(&layout))
    }

    #[cfg(feature = "desktop")]
    pub fn with_keyring_and_fallback(layout: &DataDirLayout) -> Self {
        let primary = Arc::new(SystemKeyringMasterKeyProvider::default_ghostdesk());
        let fallback = Arc::new(LocalSealedKeyFileProvider::new(
            layout.local_vault_key_path(),
        ));
        let provider = Arc::new(HybridMasterKeyProvider::new(primary, fallback));
        Self::new(layout.vault_path(), provider)
    }

    pub fn new(
        vault_path: impl Into<PathBuf>,
        master_key_provider: Arc<dyn MasterKeyProvider>,
    ) -> Self {
        Self {
            vault_path: vault_path.into(),
            master_key_provider,
            io_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn vault_path(&self) -> &Path {
        &self.vault_path
    }

    pub async fn list_keys(&self) -> Result<Vec<String>, AppError> {
        let vault = self.clone();
        task::spawn_blocking(move || {
            let _guard = vault.lock_io()?;
            let doc = vault.read_document_sync()?;
            Ok::<Vec<String>, InfraError>(doc.entries.into_iter().map(|e| e.key).collect())
        })
        .await
        .map_err(|err| InfraError::TaskJoin {
            reason: format!("Listing vault key names: {err}"),
        })?
        .map_err(AppError::from)
    }

    fn store_secret_sync(&self, key: &str, secret: &[u8]) -> Result<(), InfraError> {
        validate_secret_key(key)?;
        if secret.len() > MAX_SECRET_BYTES {
            return Err(InfraError::invalid_input(
                "secret",
                format!("A single secret exceeds the length limit ({MAX_SECRET_BYTES} bytes)"),
            ));
        }

        let _guard = self.lock_io()?;
        let mut doc = self.read_document_sync()?;
        let master_key = self.load_or_init_master_key(&doc)?;

        validate_master_key_against_entries(&master_key, &doc)?;

        let mut next_entry = encrypt_entry(&master_key, key, secret)?;
        if let Some(previous) = doc.entries.iter().find(|entry| entry.key == key) {
            next_entry.created_at.clone_from(&previous.created_at);
            doc.entries.retain(|entry| entry.key != key);
        }
        doc.entries.push(next_entry);
        doc.entries.sort_by(|lhs, rhs| lhs.key.cmp(&rhs.key));

        let rendered = encode_vault_document(&doc)?;
        atomic_write_secret_file(&self.vault_path, rendered.as_bytes())
    }

    fn load_secret_sync(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>, InfraError> {
        validate_secret_key(key)?;
        let _guard = self.lock_io()?;
        let doc = self.read_document_sync()?;
        let Some(entry) = doc.entries.iter().find(|item| item.key == key) else {
            return Ok(None);
        };
        let master_key = self.master_key_provider.load_master_key()?.ok_or_else(|| {
            InfraError::VaultKeyMismatch {
                reason:
                    "Encrypted vault entries exist, but the matching master key cannot be found"
                        .to_owned(),
            }
        })?;
        let plaintext = decrypt_entry(&master_key, entry)?;
        Ok(Some(plaintext))
    }

    fn delete_secret_sync(&self, key: &str) -> Result<(), InfraError> {
        validate_secret_key(key)?;
        let _guard = self.lock_io()?;
        let mut doc = self.read_document_sync()?;
        let before = doc.entries.len();
        doc.entries.retain(|entry| entry.key != key);
        if doc.entries.len() == before {
            return Ok(());
        }
        let rendered = encode_vault_document(&doc)?;
        atomic_write_secret_file(&self.vault_path, rendered.as_bytes())
    }

    fn load_or_init_master_key(
        &self,
        doc: &VaultDocumentDto,
    ) -> Result<Zeroizing<[u8; MASTER_KEY_BYTES]>, InfraError> {
        if let Some(existing) = self.master_key_provider.load_master_key()? {
            return Ok(existing);
        }
        if !doc.entries.is_empty() {
            return Err(InfraError::VaultKeyMismatch {
                reason: "Existing encrypted vault entries were detected but the master key is missing; refused to generate a new key automatically to avoid overwriting"
                    .to_owned(),
            });
        }
        let mut fresh = Zeroizing::new([0u8; MASTER_KEY_BYTES]);
        getrandom::fill(fresh.as_mut_slice()).map_err(|err| InfraError::Crypto {
            reason: format!("Failed to generate the 32-byte random master key: {err}"),
        })?;
        self.master_key_provider.store_master_key(&fresh)?;
        Ok(fresh)
    }

    fn read_document_sync(&self) -> Result<VaultDocumentDto, InfraError> {
        ensure_regular_or_missing(&self.vault_path)?;
        match fs::symlink_metadata(&self.vault_path) {
            Ok(meta) if meta.len() > MAX_VAULT_FILE_BYTES => {
                return Err(InfraError::VaultCorrupt {
                    reason: format!(
                        "The vault.toml size ({} bytes) exceeds the safety limit ({MAX_VAULT_FILE_BYTES} bytes)",
                        meta.len()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(VaultDocumentDto {
                    schema_version: VAULT_SCHEMA_VERSION,
                    entries: Vec::new(),
                });
            }
            Err(err) => return Err(InfraError::storage_io("Checking the vault.toml size", err)),
        }
        let raw = match fs::read_to_string(&self.vault_path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(VaultDocumentDto {
                    schema_version: VAULT_SCHEMA_VERSION,
                    entries: Vec::new(),
                });
            }
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Reading the local encrypted vault file",
                    err,
                ));
            }
        };
        parse_vault_document(&raw)
    }

    fn lock_io(&self) -> Result<std::sync::MutexGuard<'_, ()>, InfraError> {
        self.io_lock.lock().map_err(|_| InfraError::VaultCorrupt {
            reason: "The vault mutex is poisoned".to_owned(),
        })
    }
}

#[async_trait::async_trait]
impl SecretVault for EncryptedSecretVault {
    async fn store_secret(&self, key: &str, secret: &[u8]) -> Result<(), AppError> {
        let vault = self.clone();
        let key = key.to_owned();
        let secret = Zeroizing::new(secret.to_vec());
        task::spawn_blocking(move || vault.store_secret_sync(&key, secret.as_slice()))
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Writing the encrypted vault: {err}"),
            })?
            .map_err(AppError::from)
    }

    async fn load_secret(&self, key: &str) -> Result<Option<Vec<u8>>, AppError> {
        let vault = self.clone();
        let key = key.to_owned();
        let loaded = task::spawn_blocking(move || vault.load_secret_sync(&key))
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Reading the encrypted vault: {err}"),
            })?
            .map_err(AppError::from)?;
        Ok(loaded.map(|mut secret| std::mem::take(&mut *secret)))
    }

    async fn delete_secret(&self, key: &str) -> Result<(), AppError> {
        let vault = self.clone();
        let key = key.to_owned();
        task::spawn_blocking(move || vault.delete_secret_sync(&key))
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Deleting an encrypted vault entry: {err}"),
            })?
            .map_err(AppError::from)
    }
}

fn validate_secret_key(key: &str) -> Result<(), InfraError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed != key || key.len() > 128 {
        return Err(InfraError::invalid_input(
            "secret_key",
            "Secret key names must be 1 to 128 bytes with no leading or trailing whitespace",
        ));
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
    {
        return Err(InfraError::invalid_input(
            "secret_key",
            "Secret key names only allow ASCII letters, digits and . - _ : /",
        ));
    }
    Ok(())
}

fn entry_aad(key: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_PREFIX.len() + key.len());
    aad.extend_from_slice(AAD_PREFIX.as_bytes());
    aad.extend_from_slice(key.as_bytes());
    aad
}

fn encrypt_entry(
    master_key: &[u8; MASTER_KEY_BYTES],
    key: &str,
    plaintext: &[u8],
) -> Result<VaultEntryDto, InfraError> {
    let cipher = XChaCha20Poly1305::new_from_slice(master_key).map_err(|_| InfraError::Crypto {
        reason: "Failed to initialize the XChaCha20-Poly1305 cipher".to_owned(),
    })?;
    let mut nonce = [0u8; XNONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(|err| InfraError::Crypto {
        reason: format!("Failed to generate the encryption nonce: {err}"),
    })?;
    let aad = entry_aad(key);
    let ciphertext = cipher
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: aad.as_slice(),
            },
        )
        .map_err(|_| InfraError::Crypto {
            reason: "Failed to encrypt the secret entry".to_owned(),
        })?;
    let now = Utc::now().to_rfc3339();
    Ok(VaultEntryDto {
        key: key.to_owned(),
        algorithm: VAULT_ALGORITHM.to_owned(),
        nonce_b64: BASE64.encode(nonce),
        ciphertext_b64: BASE64.encode(ciphertext),
        created_at: now.clone(),
        updated_at: now,
    })
}

fn decrypt_entry(
    master_key: &[u8; MASTER_KEY_BYTES],
    entry: &VaultEntryDto,
) -> Result<Zeroizing<Vec<u8>>, InfraError> {
    if entry.algorithm != VAULT_ALGORITHM {
        return Err(InfraError::VaultCorrupt {
            reason: format!(
                "The entry uses an unknown encryption algorithm: {}",
                entry.algorithm
            ),
        });
    }
    let nonce_bytes = BASE64
        .decode(&entry.nonce_b64)
        .map_err(|_| InfraError::VaultCorrupt {
            reason: "The entry nonce Base64 is corrupted".to_owned(),
        })?;
    let nonce: [u8; XNONCE_BYTES] =
        nonce_bytes
            .try_into()
            .map_err(|_| InfraError::VaultCorrupt {
                reason: "The entry nonce length is not 24 bytes".to_owned(),
            })?;
    let ciphertext =
        BASE64
            .decode(&entry.ciphertext_b64)
            .map_err(|_| InfraError::VaultCorrupt {
                reason: "The entry ciphertext Base64 is corrupted".to_owned(),
            })?;
    let cipher = XChaCha20Poly1305::new_from_slice(master_key).map_err(|_| InfraError::Crypto {
        reason: "Failed to initialize the decryption cipher".to_owned(),
    })?;
    let aad = entry_aad(&entry.key);
    let plaintext = cipher
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: ciphertext.as_slice(),
                aad: aad.as_slice(),
            },
        )
        .map_err(|_| InfraError::VaultKeyMismatch {
            reason: "Cannot decrypt the vault entry with the current master key (key mismatch or the ciphertext was tampered with)".to_owned(),
        })?;
    Ok(Zeroizing::new(plaintext))
}

fn validate_master_key_against_entries(
    master_key: &[u8; MASTER_KEY_BYTES],
    doc: &VaultDocumentDto,
) -> Result<(), InfraError> {
    for entry in &doc.entries {
        let _verified = decrypt_entry(master_key, entry)?;
    }
    Ok(())
}

fn parse_vault_document(raw: &str) -> Result<VaultDocumentDto, InfraError> {
    let doc: VaultDocumentDto = toml::from_str(raw).map_err(|err| InfraError::VaultCorrupt {
        reason: format!("Failed to parse vault.toml: {err}"),
    })?;
    if doc.schema_version > VAULT_SCHEMA_VERSION {
        return Err(InfraError::UnsupportedSchemaVersion {
            target: "vault.toml encrypted vault",
            found: doc.schema_version,
            supported: VAULT_SCHEMA_VERSION,
        });
    }
    if doc.schema_version == 0 {
        return Err(InfraError::VaultCorrupt {
            reason: "The schema_version of vault.toml cannot be 0".to_owned(),
        });
    }
    let mut seen = HashSet::with_capacity(doc.entries.len());
    for entry in &doc.entries {
        validate_secret_key(&entry.key)?;
        if !seen.insert(entry.key.as_str()) {
            return Err(InfraError::VaultCorrupt {
                reason: "vault.toml contains duplicate secret key names".to_owned(),
            });
        }
    }
    Ok(doc)
}

fn encode_vault_document(doc: &VaultDocumentDto) -> Result<String, InfraError> {
    toml::to_string_pretty(doc).map_err(|err| InfraError::Crypto {
        reason: format!("Failed to serialize vault.toml: {err}"),
    })
}
