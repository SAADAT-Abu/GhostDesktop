//! @author kongweiguang

use std::collections::BTreeMap;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::InfraError;

pub const DEFAULT_MANIFEST_URL: &str = "https://github.com/SAADAT-Abu/GhostDesktop/releases/latest/download/ghostdesk-update-manifest.json";
pub const ALLOWED_DOWNLOAD_URL_PREFIX: &str =
    "https://github.com/SAADAT-Abu/GhostDesktop/releases/download/";
pub const OFFICIAL_RELEASES_PAGE_URL: &str = "https://github.com/SAADAT-Abu/GhostDesktop/releases";
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateArchiveFormat {
    WindowsSetupExe,
    MacosAppTarGz,
    LinuxAppImage,
    TarGz,
}

impl UpdateArchiveFormat {
    fn parse_for_platform(raw: &str, platform_key: &str) -> Result<Self, InfraError> {
        let parsed = match raw {
            "windows-setup-exe" => Self::WindowsSetupExe,
            "macos-app-tar-gz" => Self::MacosAppTarGz,
            "linux-app-image" => Self::LinuxAppImage,
            "tar.gz" => Self::TarGz,
            other => {
                return Err(InfraError::Update {
                    reason: format!("Unsupported update package format: {other}"),
                });
            }
        };
        let allowed = if platform_key.starts_with("windows-") {
            matches!(parsed, Self::WindowsSetupExe)
        } else if platform_key.starts_with("macos-") {
            matches!(parsed, Self::MacosAppTarGz | Self::TarGz)
        } else if platform_key.starts_with("linux-") {
            matches!(parsed, Self::LinuxAppImage | Self::TarGz)
        } else {
            false
        };
        if !allowed {
            return Err(InfraError::Update {
                reason: format!(
                    "The update package format for platform {platform_key} does not match: {raw}"
                ),
            });
        }
        Ok(parsed)
    }

    pub fn file_extension(self) -> &'static str {
        match self {
            Self::WindowsSetupExe => "exe",
            Self::MacosAppTarGz => "app.tar.gz",
            Self::LinuxAppImage => "AppImage",
            Self::TarGz => "tar.gz",
        }
    }

    pub fn staged_filename(self, release_tag: &str, platform_key: &str) -> String {
        match self {
            Self::WindowsSetupExe => format!("GhostDesk-{release_tag}-{platform_key}-setup.exe"),
            Self::MacosAppTarGz => format!("GhostDesk-{release_tag}-{platform_key}.app.tar.gz"),
            Self::LinuxAppImage => format!("GhostDesk-{release_tag}-{platform_key}.AppImage"),
            Self::TarGz => format!("GhostDesk-{release_tag}-{platform_key}.tar.gz"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePlatformAsset {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub archive_format: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifestV1 {
    pub schema_version: u8,
    pub app: String,
    pub version: String,
    pub release_tag: String,
    pub published_at: String,
    pub notes: String,
    #[serde(default)]
    pub paused: bool,
    pub platforms: BTreeMap<String, UpdatePlatformAsset>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedUpdateRelease {
    pub version: String,
    pub release_tag: String,
    pub published_at: String,
    pub notes: String,
    pub platform_key: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub archive_format: UpdateArchiveFormat,
}

pub const fn current_platform_key() -> Option<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("windows-x86_64")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("macos-aarch64")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("macos-x86_64")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("linux-x86_64")
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

pub fn parse_and_validate_manifest(
    payload_bytes: &[u8],
    current_version: &str,
    platform_key: &str,
    allowed_url_prefix: &str,
) -> Result<Option<VerifiedUpdateRelease>, InfraError> {
    let manifest: UpdateManifestV1 =
        serde_json::from_slice(payload_bytes).map_err(|error| InfraError::Update {
            reason: format!("Invalid update manifest JSON structure: {error}"),
        })?;
    if manifest.schema_version != 1 {
        return Err(InfraError::Update {
            reason: format!(
                "Unsupported update manifest version: v{}",
                manifest.schema_version
            ),
        });
    }
    if manifest.app != "ghostdesk" {
        return Err(InfraError::Update {
            reason: format!(
                "The update manifest app identifier does not match: {}",
                manifest.app
            ),
        });
    }

    let current = Version::parse(current_version.trim()).map_err(|error| InfraError::Update {
        reason: format!("Invalid current version number format ({current_version}): {error}"),
    })?;
    let remote = Version::parse(manifest.version.trim()).map_err(|error| InfraError::Update {
        reason: format!(
            "Invalid remote version number format ({}): {error}",
            manifest.version
        ),
    })?;
    let expected_tag = format!("v{}", manifest.version.trim());
    if manifest.release_tag != expected_tag {
        return Err(InfraError::Update {
            reason: format!(
                "The update manifest release_tag ({}) does not match the version number ({})",
                manifest.release_tag, manifest.version
            ),
        });
    }

    if manifest.paused || remote <= current {
        return Ok(None);
    }

    let asset = manifest
        .platforms
        .get(platform_key)
        .ok_or_else(|| InfraError::Update {
            reason: format!("The release manifest has no build artifact for the current platform ({platform_key})"),
        })?;

    let archive_format =
        UpdateArchiveFormat::parse_for_platform(&asset.archive_format, platform_key)?;
    validate_asset_url(&asset.url, &manifest.release_tag, allowed_url_prefix)?;
    validate_sha256_hex(&asset.sha256)?;
    if asset.size == 0 || asset.size > MAX_ARCHIVE_BYTES {
        return Err(InfraError::Update {
            reason: format!(
                "The update package size is out of the allowed range ({} bytes, limit {MAX_ARCHIVE_BYTES} bytes)",
                asset.size
            ),
        });
    }

    Ok(Some(VerifiedUpdateRelease {
        version: manifest.version,
        release_tag: manifest.release_tag,
        published_at: manifest.published_at,
        notes: manifest.notes,
        platform_key: platform_key.to_owned(),
        download_url: asset.url.clone(),
        sha256: asset.sha256.to_ascii_lowercase(),
        size_bytes: asset.size,
        archive_format,
    }))
}

fn validate_asset_url(
    url: &str,
    release_tag: &str,
    allowed_url_prefix: &str,
) -> Result<(), InfraError> {
    let normalized_prefix = format!(
        "{}/{}/",
        allowed_url_prefix.trim_end_matches('/'),
        release_tag
    );
    if !url.starts_with(&normalized_prefix) {
        return Err(InfraError::Update {
            reason: format!(
                "The update package download URL is not under a trusted release path: {url}"
            ),
        });
    }
    let tail = &url[normalized_prefix.len()..];
    if tail.is_empty()
        || tail.contains('/')
        || tail.contains('\\')
        || tail.contains("..")
        || tail.contains('?')
        || tail.contains('#')
    {
        return Err(InfraError::Update {
            reason: format!("The update package file name contains illegal path characters: {url}"),
        });
    }
    Ok(())
}

fn validate_sha256_hex(hex: &str) -> Result<(), InfraError> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(InfraError::Update {
            reason: format!("Invalid update package SHA-256 digest format: {hex}"),
        });
    }
    Ok(())
}
