//! @author kongweiguang

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use ghostdesk_application::{UpdatePhase, UpdateStatusSnapshot};
use ghostdesk_infrastructure::updater::{
    ALLOWED_DOWNLOAD_URL_PREFIX, CurrentInstallKind, DEFAULT_MANIFEST_URL, VerifiedUpdateRelease,
    build_updater_http_client, fetch_signed_manifest, verifying_key_from_base64,
};
use tokio_util::sync::CancellationToken;

pub(super) const MISSING_KEY_UNAVAILABLE_REASON: &str = "This development build has no update signing public key. Please get an official release from GitHub Releases";
pub(super) const UNSUPPORTED_PLATFORM_REASON: &str = "This operating system or processor architecture is not in the in-app update support matrix. Please download manually from GitHub Releases";

pub struct DownloadCancelHandle {
    pub(super) flag: Arc<AtomicBool>,
    token: CancellationToken,
}

impl DownloadCancelHandle {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            flag: Arc::new(AtomicBool::new(false)),
            token: CancellationToken::new(),
        })
    }

    pub fn trigger(&self) {
        self.flag.store(true, Ordering::Release);
        self.token.cancel();
    }

    pub async fn cancelled(&self) {
        self.token.cancelled().await;
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire) || self.token.is_cancelled()
    }
}

#[derive(Clone, Debug)]
pub(super) struct UpdateTrustConfig {
    pub(super) public_key_base64: String,
    pub(super) platform_key: &'static str,
}

pub(super) fn build_initial_state(
    current_version: &str,
    raw_public_key: Option<&str>,
    platform_key: Option<&'static str>,
    install_kind: &CurrentInstallKind,
) -> (UpdateStatusSnapshot, Option<UpdateTrustConfig>) {
    let Some(trimmed_key) = raw_public_key.map(str::trim).filter(|val| !val.is_empty()) else {
        return (
            UpdateStatusSnapshot::unavailable(current_version, MISSING_KEY_UNAVAILABLE_REASON),
            None,
        );
    };

    if let Err(err) = verifying_key_from_base64(trimmed_key) {
        return (
            UpdateStatusSnapshot::unavailable(
                current_version,
                format!(
                    "The update signing public key config is invalid ({err}). Please get an official release from GitHub Releases"
                ),
            ),
            None,
        );
    }

    let Some(platform_key) = platform_key else {
        return (
            UpdateStatusSnapshot::unavailable(current_version, UNSUPPORTED_PLATFORM_REASON),
            None,
        );
    };

    let snapshot = match install_kind.manual_update_reason() {
        Some(reason) => UpdateStatusSnapshot::configured_manual_only(current_version, reason),
        None => UpdateStatusSnapshot::configured_idle(current_version),
    };

    (
        snapshot,
        Some(UpdateTrustConfig {
            public_key_base64: trimmed_key.to_owned(),
            platform_key,
        }),
    )
}

pub(super) fn phase_available(release: &VerifiedUpdateRelease) -> UpdatePhase {
    UpdatePhase::Available {
        version: release.version.clone(),
        release_tag: release.release_tag.clone(),
        notes: release.notes.clone(),
        published_at: release.published_at.clone(),
        size_bytes: release.size_bytes,
    }
}

pub fn is_silent_check_eligible(phase: &UpdatePhase) -> bool {
    matches!(
        phase,
        UpdatePhase::Idle
            | UpdatePhase::UpToDate { .. }
            | UpdatePhase::Available { .. }
            | UpdatePhase::Error { .. }
    )
}

pub fn apply_silent_check_release(
    phase: &mut UpdatePhase,
    slot: &mut Option<VerifiedUpdateRelease>,
    release: VerifiedUpdateRelease,
) -> bool {
    if !is_silent_check_eligible(phase) {
        return false;
    }
    if let UpdatePhase::Available { version, .. } = phase
        && version == &release.version
    {
        *slot = Some(release);
        return false;
    }
    *phase = phase_available(&release);
    *slot = Some(release);
    true
}

pub(super) async fn fetch_latest_release(
    trust: &UpdateTrustConfig,
    current_version: &str,
) -> Result<Option<VerifiedUpdateRelease>, String> {
    let verifying_key =
        verifying_key_from_base64(&trust.public_key_base64).map_err(|err| err.to_string())?;
    let client = build_updater_http_client(false).map_err(|err| err.to_string())?;
    fetch_signed_manifest(
        &client,
        DEFAULT_MANIFEST_URL,
        &verifying_key,
        current_version,
        trust.platform_key,
        ALLOWED_DOWNLOAD_URL_PREFIX,
    )
    .await
    .map_err(|err| err.to_string())
}
