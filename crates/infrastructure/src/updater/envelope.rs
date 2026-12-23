//! @author kongweiguang

use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::error::InfraError;

pub const MAX_ENVELOPE_BYTES: usize = 256 * 1024;
pub const MAX_PAYLOAD_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEnvelopeV1 {
    pub schema_version: u8,
    pub algorithm: String,
    pub payload: String,
    pub signature: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedEnvelope {
    pub raw_envelope: Arc<[u8]>,
    pub raw_payload: Arc<[u8]>,
}

pub fn verifying_key_from_base64(encoded: &str) -> Result<VerifyingKey, InfraError> {
    let trimmed = encoded.trim();
    let bytes = STANDARD
        .decode(trimmed)
        .map_err(|error| InfraError::Update {
            reason: format!("Invalid update public key Base64 encoding: {error}"),
        })?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|raw: Vec<u8>| InfraError::Update {
            reason: format!(
                "The Ed25519 update public key must be 32 bytes, actual {} bytes",
                raw.len()
            ),
        })?;
    VerifyingKey::from_bytes(&bytes).map_err(|error| InfraError::Update {
        reason: format!("Invalid Ed25519 update public key format: {error}"),
    })
}

pub fn parse_and_verify_envelope(
    envelope_bytes: &[u8],
    key: &VerifyingKey,
) -> Result<VerifiedEnvelope, InfraError> {
    if envelope_bytes.is_empty() {
        return Err(InfraError::Update {
            reason: "The update signature envelope is empty".to_owned(),
        });
    }
    if envelope_bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(InfraError::Update {
            reason: format!(
                "The update signature envelope exceeds the safety limit ({MAX_ENVELOPE_BYTES} bytes)"
            ),
        });
    }

    let envelope: SignedEnvelopeV1 =
        serde_json::from_slice(envelope_bytes).map_err(|error| InfraError::Update {
            reason: format!("Failed to parse the update signature envelope JSON: {error}"),
        })?;
    if envelope.schema_version != 1 {
        return Err(InfraError::Update {
            reason: format!(
                "Unsupported update signature envelope version: v{}",
                envelope.schema_version
            ),
        });
    }
    if envelope.algorithm != "Ed25519" {
        return Err(InfraError::Update {
            reason: format!(
                "Unsupported update signature algorithm: {}",
                envelope.algorithm
            ),
        });
    }

    let payload = STANDARD
        .decode(envelope.payload)
        .map_err(|error| InfraError::Update {
            reason: format!("Failed to decode the update manifest payload Base64: {error}"),
        })?;
    if payload.is_empty() || payload.len() > MAX_PAYLOAD_BYTES {
        return Err(InfraError::Update {
            reason: format!(
                "Abnormal update manifest payload length (allowed 1..={MAX_PAYLOAD_BYTES} bytes)"
            ),
        });
    }

    let sig_bytes = STANDARD
        .decode(envelope.signature)
        .map_err(|error| InfraError::Update {
            reason: format!("Failed to decode the update manifest signature Base64: {error}"),
        })?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|error| InfraError::Update {
        reason: format!("Invalid Ed25519 signature bytes: {error}"),
    })?;

    key.verify_strict(&payload, &signature)
        .map_err(|_| InfraError::Update {
            reason: "The update manifest Ed25519 signature verification failed; untrusted release metadata was rejected".to_owned(),
        })?;

    Ok(VerifiedEnvelope {
        raw_envelope: Arc::from(envelope_bytes.to_vec()),
        raw_payload: Arc::from(payload),
    })
}
