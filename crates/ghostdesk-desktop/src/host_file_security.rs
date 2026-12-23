//! @author kongweiguang

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use ghostdesk_application::{AuthMethod, ports::system::HostPowerControlPort};
use ghostdesk_infrastructure::{
    DataDirLayout, FileSessionTrust, HostFileAccessGuard, HostFileAccessPolicy,
    HostViewportFitController, OwnerKind, collect_default_forbidden_roots,
    create_host_power_control, is_path_within_root, resolve_shared_viewport_ledger_path,
};
use tracing::warn;

pub const fn map_auth_to_file_trust(auth_method: AuthMethod) -> FileSessionTrust {
    match auth_method {
        AuthMethod::TrustedPeerKey | AuthMethod::UnattendedPassword => {
            FileSessionTrust::TrustedOwner
        }
        AuthMethod::TemporaryPin => FileSessionTrust::AssistPin,
    }
}

pub fn build_desktop_file_access_guard(
    explicit_config_root: Option<&Path>,
    download_dir: &Path,
    auth_method: AuthMethod,
    allow_assist_file_transfer: bool,
) -> Arc<HostFileAccessGuard> {
    let resolved_root = explicit_config_root
        .map(Path::to_path_buf)
        .or_else(|| {
            DataDirLayout::resolve_default()
                .ok()
                .map(|l| l.root().to_path_buf())
        })
        .unwrap_or_else(|| download_dir.join(".ghostdesk-protected"));
    let session_trust = map_auth_to_file_trust(auth_method);

    if !is_path_within_root(download_dir, &resolved_root) {
        return Arc::new(HostFileAccessGuard::for_current_host(
            &resolved_root,
            false,
            session_trust,
            allow_assist_file_transfer,
        ));
    }

    let forbidden_roots: Vec<PathBuf> = collect_default_forbidden_roots(&resolved_root)
        .into_iter()
        .filter(|root| {
            !is_path_within_root(root, &resolved_root) || !is_path_within_root(&resolved_root, root)
        })
        .collect();
    Arc::new(
        HostFileAccessGuard::with_policy(HostFileAccessPolicy {
            forbidden_roots,
            allowed_roots: None,
            session_trust,
            allow_assist_file_transfer,
        })
        .with_config_download_exception(&resolved_root, download_dir),
    )
}

pub fn create_desktop_power_and_viewport_control(
    config_root: &Path,
    loopback_only: bool,
) -> (
    Arc<dyn HostPowerControlPort>,
    Arc<HostViewportFitController>,
) {
    let ledger_path = resolve_shared_viewport_ledger_path(Some(config_root)).ok();

    #[cfg(windows)]
    let (power, controller): (
        Arc<dyn HostPowerControlPort>,
        Arc<HostViewportFitController>,
    ) = {
        let ctrl = Arc::new(HostViewportFitController::for_owner(
            OwnerKind::UserWorker,
            ledger_path,
        ));
        let adapter = ghostdesk_infrastructure::SystemControlAdapter::system()
            .with_viewport_fit_controller(Arc::clone(&ctrl));
        (Arc::new(adapter), ctrl)
    };

    #[cfg(target_os = "macos")]
    let (power, controller): (
        Arc<dyn HostPowerControlPort>,
        Arc<HostViewportFitController>,
    ) = {
        let ctrl = Arc::new(HostViewportFitController::for_owner(
            OwnerKind::UserWorker,
            ledger_path,
        ));
        let adapter = ghostdesk_infrastructure::MacPowerControl::new()
            .with_viewport_fit_controller(Arc::clone(&ctrl))
            .with_privacy_exclusion_synchronizer(
                Arc::new(|window_ids| {
                    ghostdesk_media::set_global_excluded_windows(window_ids)
                        .map(|_| ())
                        .map_err(|err| ghostdesk_infrastructure::InfraError::InvalidInput {
                            field: "privacy_exclusion",
                            reason: err.to_string(),
                        })
                }),
                true,
            );
        (Arc::new(adapter), ctrl)
    };

    #[cfg(not(any(windows, target_os = "macos")))]
    let (power, controller): (
        Arc<dyn HostPowerControlPort>,
        Arc<HostViewportFitController>,
    ) = {
        let ctrl = Arc::new(HostViewportFitController::for_owner(
            OwnerKind::UserWorker,
            ledger_path,
        ));
        (create_host_power_control(), ctrl)
    };

    if !loopback_only {
        ghostdesk_infrastructure::configure_global_state_watchdog_dir(config_root.to_path_buf());
        if let Err(err) = controller.startup_self_heal() {
            warn!(
                "Startup self-check failed to restore the historical active window viewport adaptation ledger: {err}"
            );
        }
    }
    let _ = create_host_power_control;
    (power, controller)
}
