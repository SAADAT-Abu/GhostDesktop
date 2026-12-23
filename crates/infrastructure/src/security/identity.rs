//! @author kongweiguang

use std::sync::Arc;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use ghostdesk_application::{AppError, ports::storage::SecretVault};
use tokio::task;
use zeroize::Zeroizing;

use crate::error::InfraError;

pub const NODE_IDENTITY_SEED_KEY: &str = "node.ed25519.seed";

pub const UNATTENDED_PASSWORD_HASH_KEY: &str = "auth.unattended.argon2id";

pub const ED25519_SEED_BYTES: usize = 32;

const ARGON2_SALT_BYTES: usize = 16;
const ARGON2_OUTPUT_BYTES: usize = 32;
const MAX_PASSWORD_BYTES: usize = 4096;
const MAX_VERIFY_MEMORY_KIB: u32 = 256 * 1024;
const MAX_VERIFY_ITERATIONS: u32 = 32;
const MAX_VERIFY_PARALLELISM: u32 = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Argon2Params {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Argon2Params {
    pub const fn production_default() -> Self {
        Self {
            memory_kib: 19_456,
            iterations: 2,
            parallelism: 1,
        }
    }

    pub fn new(memory_kib: u32, iterations: u32, parallelism: u32) -> Result<Self, InfraError> {
        if memory_kib > MAX_VERIFY_MEMORY_KIB
            || iterations > MAX_VERIFY_ITERATIONS
            || parallelism > MAX_VERIFY_PARALLELISM
        {
            return Err(InfraError::invalid_input(
                "argon2_params",
                "The Argon2id cost parameters exceed the safe runtime limit",
            ));
        }
        Params::new(
            memory_kib,
            iterations,
            parallelism,
            Some(ARGON2_OUTPUT_BYTES),
        )
        .map_err(|err| {
            InfraError::invalid_input(
                "argon2_params",
                format!("Invalid Argon2id parameters: {err}"),
            )
        })?;
        Ok(Self {
            memory_kib,
            iterations,
            parallelism,
        })
    }
}

impl Default for Argon2Params {
    fn default() -> Self {
        Self::production_default()
    }
}

pub fn hash_password_argon2id(
    password: &str,
    params: Argon2Params,
) -> Result<Zeroizing<String>, InfraError> {
    validate_password_input(password)?;
    let validated = Argon2Params::new(params.memory_kib, params.iterations, params.parallelism)?;
    let mut salt = [0u8; ARGON2_SALT_BYTES];
    getrandom::fill(&mut salt).map_err(|err| InfraError::Crypto {
        reason: format!("Failed to generate the password salt: {err}"),
    })?;

    let derived = compute_argon2id(password.as_bytes(), &salt, validated)?;
    let salt_b64 = STANDARD_NO_PAD.encode(salt);
    let hash_b64 = STANDARD_NO_PAD.encode(derived.as_slice());
    let phc = format!(
        "$argon2id$v=19$m={},t={},p={}${salt_b64}${hash_b64}",
        validated.memory_kib, validated.iterations, validated.parallelism
    );
    Ok(Zeroizing::new(phc))
}

pub fn verify_password_argon2id(password: &str, phc_hash: &str) -> Result<bool, InfraError> {
    if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
        return Ok(false);
    }
    let parsed = parse_phc_argon2id(phc_hash)?;
    let computed = compute_argon2id(password.as_bytes(), &parsed.salt, parsed.params)?;
    Ok(constant_time_eq(
        computed.as_slice(),
        parsed.expected_hash.as_slice(),
    ))
}

pub fn seed_fingerprint(seed: &[u8; ED25519_SEED_BYTES]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ghostdesk:ed25519-seed-fingerprint:v1:");
    hasher.update(seed);
    let digest = hasher.finalize();
    let hex = digest.to_hex();
    hex.as_str()[..16].to_owned()
}

#[derive(Clone)]
pub struct NodeIdentityStore {
    vault: Arc<dyn SecretVault>,
}

impl NodeIdentityStore {
    pub fn new(vault: Arc<dyn SecretVault>) -> Self {
        Self { vault }
    }

    pub async fn load_or_create_seed(
        &self,
    ) -> Result<Zeroizing<[u8; ED25519_SEED_BYTES]>, AppError> {
        if let Some(existing) = self.load_seed().await? {
            return Ok(existing);
        }
        let seed = generate_random_seed()?;
        self.vault
            .store_secret(NODE_IDENTITY_SEED_KEY, seed.as_slice())
            .await?;
        Ok(seed)
    }

    pub async fn load_seed(&self) -> Result<Option<Zeroizing<[u8; ED25519_SEED_BYTES]>>, AppError> {
        let Some(raw) = self.vault.load_secret(NODE_IDENTITY_SEED_KEY).await? else {
            return Ok(None);
        };
        let raw = Zeroizing::new(raw);
        let seed: [u8; ED25519_SEED_BYTES] = raw.as_slice().try_into().map_err(|_| {
            AppError::from(InfraError::VaultCorrupt {
                reason: format!(
                    "Invalid node Ed25519 seed length: expected {ED25519_SEED_BYTES} bytes, actual {} bytes",
                    raw.len()
                ),
            })
        })?;
        Ok(Some(Zeroizing::new(seed)))
    }

    pub async fn rotate_seed(&self) -> Result<Zeroizing<[u8; ED25519_SEED_BYTES]>, AppError> {
        let seed = generate_random_seed()?;
        self.vault
            .store_secret(NODE_IDENTITY_SEED_KEY, seed.as_slice())
            .await?;
        Ok(seed)
    }

    pub async fn delete_seed(&self) -> Result<(), AppError> {
        self.vault.delete_secret(NODE_IDENTITY_SEED_KEY).await
    }
}

#[derive(Clone)]
pub struct UnattendedPasswordStore {
    vault: Arc<dyn SecretVault>,
    params: Argon2Params,
}

impl UnattendedPasswordStore {
    pub fn new(vault: Arc<dyn SecretVault>) -> Self {
        Self {
            vault,
            params: Argon2Params::production_default(),
        }
    }

    pub fn with_params(vault: Arc<dyn SecretVault>, params: Argon2Params) -> Self {
        Self { vault, params }
    }

    pub async fn set_password(&self, plaintext_password: &str) -> Result<(), AppError> {
        let password = Zeroizing::new(plaintext_password.to_owned());
        let params = self.params;
        let phc = task::spawn_blocking(move || hash_password_argon2id(&password, params))
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Computing the unattended password Argon2id hash: {err}"),
            })?
            .map_err(AppError::from)?;
        self.vault
            .store_secret(UNATTENDED_PASSWORD_HASH_KEY, phc.as_bytes())
            .await
    }

    pub async fn verify_password(&self, candidate: &str) -> Result<bool, AppError> {
        let Some(raw_hash) = self.vault.load_secret(UNATTENDED_PASSWORD_HASH_KEY).await? else {
            return Ok(false);
        };
        let mut raw_hash = Zeroizing::new(raw_hash);
        let phc = Zeroizing::new(String::from_utf8(std::mem::take(&mut *raw_hash)).map_err(
            |_| {
                AppError::from(InfraError::VaultCorrupt {
                    reason: "The unattended password hash is not valid UTF-8 PHC text".to_owned(),
                })
            },
        )?);
        let candidate = Zeroizing::new(candidate.to_owned());
        task::spawn_blocking(move || verify_password_argon2id(&candidate, &phc))
            .await
            .map_err(|err| InfraError::TaskJoin {
                reason: format!("Verifying the unattended password Argon2id hash: {err}"),
            })?
            .map_err(AppError::from)
    }

    pub async fn is_configured(&self) -> Result<bool, AppError> {
        Ok(self
            .vault
            .load_secret(UNATTENDED_PASSWORD_HASH_KEY)
            .await?
            .is_some())
    }

    pub async fn clear_password(&self) -> Result<(), AppError> {
        self.vault.delete_secret(UNATTENDED_PASSWORD_HASH_KEY).await
    }
}

struct ParsedPhc {
    params: Argon2Params,
    salt: Vec<u8>,
    expected_hash: Zeroizing<Vec<u8>>,
}

fn validate_password_input(password: &str) -> Result<(), InfraError> {
    if password.is_empty() {
        return Err(InfraError::invalid_input(
            "password",
            "The unattended access password cannot be empty",
        ));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(InfraError::invalid_input(
            "password",
            format!(
                "The unattended access password cannot be longer than {MAX_PASSWORD_BYTES} bytes"
            ),
        ));
    }
    Ok(())
}

fn compute_argon2id(
    password: &[u8],
    salt: &[u8],
    params: Argon2Params,
) -> Result<Zeroizing<[u8; ARGON2_OUTPUT_BYTES]>, InfraError> {
    let argon_params = Params::new(
        params.memory_kib,
        params.iterations,
        params.parallelism,
        Some(ARGON2_OUTPUT_BYTES),
    )
    .map_err(|err| InfraError::Crypto {
        reason: format!("Failed to build the Argon2id parameters: {err}"),
    })?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params);
    let mut output = Zeroizing::new([0u8; ARGON2_OUTPUT_BYTES]);
    argon2
        .hash_password_into(password, salt, output.as_mut_slice())
        .map_err(|err| InfraError::Crypto {
            reason: format!("Failed to compute Argon2id: {err}"),
        })?;
    Ok(output)
}

fn parse_phc_argon2id(phc: &str) -> Result<ParsedPhc, InfraError> {
    let parts: Vec<&str> = phc.split('$').collect();
    if parts.len() != 6 || !parts[0].is_empty() || parts[1] != "argon2id" || parts[2] != "v=19" {
        return Err(InfraError::VaultCorrupt {
            reason: "Invalid unattended password hash format (must be an Argon2id v=19 PHC string)"
                .to_owned(),
        });
    }

    let mut memory_kib = None;
    let mut iterations = None;
    let mut parallelism = None;
    for pair in parts[3].split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(InfraError::VaultCorrupt {
                reason: "Invalid Argon2id PHC parameter segment syntax".to_owned(),
            });
        };
        let parsed_value = value.parse::<u32>().map_err(|_| InfraError::VaultCorrupt {
            reason: "The Argon2id PHC parameters contain an invalid integer".to_owned(),
        })?;
        match key {
            "m" => memory_kib = Some(parsed_value),
            "t" => iterations = Some(parsed_value),
            "p" => parallelism = Some(parsed_value),
            _ => {
                return Err(InfraError::VaultCorrupt {
                    reason: format!("The Argon2id PHC contains an unknown parameter: {key}"),
                });
            }
        }
    }

    let params = Argon2Params::new(
        memory_kib.ok_or_else(|| InfraError::VaultCorrupt {
            reason: "The Argon2id PHC is missing the m parameter".to_owned(),
        })?,
        iterations.ok_or_else(|| InfraError::VaultCorrupt {
            reason: "The Argon2id PHC is missing the t parameter".to_owned(),
        })?,
        parallelism.ok_or_else(|| InfraError::VaultCorrupt {
            reason: "The Argon2id PHC is missing the p parameter".to_owned(),
        })?,
    )?;

    let salt = STANDARD_NO_PAD
        .decode(parts[4])
        .map_err(|_| InfraError::VaultCorrupt {
            reason: "Invalid Argon2id PHC salt Base64".to_owned(),
        })?;
    if salt.len() < 8 {
        return Err(InfraError::VaultCorrupt {
            reason: "The Argon2id PHC salt is shorter than 8 bytes".to_owned(),
        });
    }
    let expected_hash =
        Zeroizing::new(
            STANDARD_NO_PAD
                .decode(parts[5])
                .map_err(|_| InfraError::VaultCorrupt {
                    reason: "Invalid Argon2id PHC digest Base64".to_owned(),
                })?,
        );
    if expected_hash.len() != ARGON2_OUTPUT_BYTES {
        return Err(InfraError::VaultCorrupt {
            reason: format!(
                "Invalid Argon2id PHC digest length: expected {ARGON2_OUTPUT_BYTES} bytes, actual {} bytes",
                expected_hash.len()
            ),
        });
    }

    Ok(ParsedPhc {
        params,
        salt,
        expected_hash,
    })
}

fn generate_random_seed() -> Result<Zeroizing<[u8; ED25519_SEED_BYTES]>, InfraError> {
    let mut seed = Zeroizing::new([0u8; ED25519_SEED_BYTES]);
    getrandom::fill(seed.as_mut_slice()).map_err(|err| InfraError::Crypto {
        reason: format!("Failed to generate the Ed25519 random seed: {err}"),
    })?;
    Ok(seed)
}

fn constant_time_eq(lhs: &[u8], rhs: &[u8]) -> bool {
    if lhs.len() != rhs.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in lhs.iter().zip(rhs.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}
