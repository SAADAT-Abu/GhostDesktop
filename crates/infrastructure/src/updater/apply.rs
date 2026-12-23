//! @author kongweiguang

#[path = "apply_platform.rs"]
pub mod platform;

#[cfg(not(windows))]
use std::process::Command;
use std::{fs, path::Path};

use crate::{
    error::InfraError,
    updater::{
        install::{CurrentInstallKind, is_dir_writable, resolve_macos_app_bundle_path},
        staging::{ExtractedUpdatePayload, PreparedUpdatePayload},
    },
};

#[cfg(windows)]
pub use platform::spawn_windows_installer_helper_for_pid;
pub use platform::{render_windows_installer_script, unix_relaunch_wait_script};

pub fn cleanup_stale_update_files(updates_root: &Path, current_exe: Option<&Path>) {
    if let Some(exe_path) = current_exe {
        cleanup_old_sibling_file(exe_path);
        if let Some(parent) = exe_path.parent() {
            let host_name = if cfg!(windows) {
                "ghostdesk-host.exe"
            } else {
                "ghostdesk-host"
            };
            cleanup_old_sibling_file(&parent.join(host_name));
            cleanup_stale_helper_dir(parent);
        }
        if let Some(bundle_path) = resolve_macos_app_bundle_path(exe_path) {
            cleanup_old_sibling_dir(&bundle_path);
        }
    }

    if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|val| !val.is_empty()) {
        cleanup_old_sibling_file(Path::new(&appimage));
    }

    for sub in ["staging", "apply"] {
        let dir = updates_root.join(sub);
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.file_type().is_symlink() && meta.is_dir() {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

pub fn is_install_dir_writable(exe_path: &Path) -> bool {
    exe_path.parent().is_some_and(is_dir_writable)
}

pub fn apply_prepared_update_and_relaunch(
    payload: &PreparedUpdatePayload,
    current_exe: &Path,
    install_kind: &CurrentInstallKind,
    updates_root: &Path,
) -> Result<(), InfraError> {
    if let CurrentInstallKind::ManualOnly { reason } = install_kind {
        return Err(InfraError::Update {
            reason: reason.clone(),
        });
    }

    match payload {
        PreparedUpdatePayload::WindowsInstaller {
            installer_path,
            staging_dir,
            ..
        } => {
            #[cfg(windows)]
            {
                let target_install_dir = match install_kind {
                    CurrentInstallKind::WindowsInnoMachine { install_dir } => {
                        Some(install_dir.as_path())
                    }
                    CurrentInstallKind::WindowsInnoLegacyUser { .. } => None,
                    _ => {
                        return Err(InfraError::Update {
                            reason: "This runtime form cannot run the Windows installer. Go to the releases page to upgrade manually"
                                .to_owned(),
                        });
                    }
                };
                platform::spawn_windows_installer_helper(
                    installer_path,
                    staging_dir,
                    current_exe,
                    target_install_dir,
                    updates_root,
                )
            }
            #[cfg(not(windows))]
            {
                let _ = (installer_path, staging_dir, current_exe, updates_root);
                Err(InfraError::Update {
                    reason: "The Windows installer cannot run on non-Windows platforms".to_owned(),
                })
            }
        }
        PreparedUpdatePayload::MacosAppBundle {
            app_bundle_path,
            staging_dir,
            ..
        } => {
            #[cfg(target_os = "macos")]
            {
                let CurrentInstallKind::MacosAppBundle { bundle_path } = install_kind else {
                    return Err(InfraError::Update {
                        reason: "This is not a standard GhostDesk.app bundle. Go to the releases page to download the DMG update"
                            .to_owned(),
                    });
                };
                platform::apply_macos_app_bundle_and_relaunch(
                    app_bundle_path,
                    staging_dir,
                    bundle_path,
                )
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (app_bundle_path, staging_dir);
                Err(InfraError::Update {
                    reason: ".app update packages cannot be applied on non-macOS platforms"
                        .to_owned(),
                })
            }
        }
        PreparedUpdatePayload::LinuxAppImage {
            appimage_path,
            staging_dir,
            ..
        } => {
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let CurrentInstallKind::LinuxAppImage {
                    appimage_path: target_appimage,
                } = install_kind
                else {
                    return Err(InfraError::Update {
                        reason: "This is not running as an AppImage. Go to the releases page to download the matching package and upgrade manually"
                            .to_owned(),
                    });
                };
                platform::apply_linux_appimage_and_relaunch(
                    appimage_path,
                    staging_dir,
                    target_appimage,
                )
            }
            #[cfg(not(all(unix, not(target_os = "macos"))))]
            {
                let _ = (appimage_path, staging_dir);
                Err(InfraError::Update {
                    reason: "AppImage update packages cannot be applied on non-Linux platforms"
                        .to_owned(),
                })
            }
        }
        PreparedUpdatePayload::PortableBinaries(extracted) => {
            #[cfg(windows)]
            {
                let _ = extracted;
                Err(InfraError::Update {
                    reason: "Windows now uses the administrator installer only; in-place replacement with the portable archive is not supported. Run the official installer"
                        .to_owned(),
                })
            }
            #[cfg(not(windows))]
            {
                apply_extracted_update_and_relaunch(extracted, current_exe, updates_root)
            }
        }
    }
}

pub fn apply_extracted_update_and_relaunch(
    payload: &ExtractedUpdatePayload,
    current_exe: &Path,
    updates_root: &Path,
) -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        let _ = (payload, current_exe, updates_root);
        Err(InfraError::Update {
            reason:
                "Windows now uses the administrator installer only; in-place replacement with the portable archive is not supported. Run the official installer"
                    .to_owned(),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = updates_root;
        let exe_meta = fs::symlink_metadata(current_exe)
            .map_err(|error| InfraError::storage_io("stat_current_exe", error))?;
        if exe_meta.file_type().is_symlink() || !exe_meta.is_file() {
            return Err(InfraError::Update {
                reason: "The current program path is not a replaceable regular file. Go to the releases page to update manually".to_owned(),
            });
        }
        if !is_install_dir_writable(current_exe) {
            return Err(InfraError::Update {
                reason: "There is no write permission on the program install directory. Run with suitable permissions or go to the releases page to replace it manually"
                    .to_owned(),
            });
        }
        platform::apply_unix_portable_in_place_and_relaunch(payload, current_exe)
    }
}

pub fn open_url_in_browser(url: &str) -> Result<(), InfraError> {
    if !url.starts_with("https://") || url.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(InfraError::Update {
            reason: "Refused to open a link that is not HTTPS or contains control characters"
                .to_owned(),
        });
    }

    #[cfg(windows)]
    {
        use windows::{
            Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
            core::PCWSTR,
        };

        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: Wide strings are NUL-terminated and valid during the call; `ShellExecuteW`
        // returns > 32 on success.
        let hinst = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = hinst.0 as usize;
        if code <= 32 {
            return Err(InfraError::Update {
                reason: format!(
                    "Failed to launch the system browser (ShellExecuteW returned {code})"
                ),
            });
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        let status = Command::new("open").arg(url).status();
        #[cfg(all(unix, not(target_os = "macos")))]
        let status = Command::new("xdg-open").arg(url).status();

        let status = status.map_err(|error| InfraError::Update {
            reason: format!("Failed to launch the system browser: {error}"),
        })?;
        if !status.success() {
            return Err(InfraError::Update {
                reason: format!(
                    "The system browser returned a non-zero exit code: {:?}",
                    status.code()
                ),
            });
        }
        Ok(())
    }
}

fn cleanup_old_sibling_file(binary_path: &Path) {
    let backup = platform::old_backup_path(binary_path);
    let Ok(meta) = fs::symlink_metadata(&backup) else {
        return;
    };
    if !meta.file_type().is_symlink() && meta.is_file() {
        let _ = fs::remove_file(&backup);
    }
}

fn cleanup_old_sibling_dir(dir_path: &Path) {
    let backup = platform::old_backup_path(dir_path);
    let Ok(meta) = fs::symlink_metadata(&backup) else {
        return;
    };
    if !meta.file_type().is_symlink() && meta.is_dir() {
        let _ = fs::remove_dir_all(&backup);
    }
}

fn cleanup_stale_helper_dir(install_dir: &Path) {
    let stale_dir = install_dir.join(".stale");
    let Ok(stale_meta) = fs::symlink_metadata(&stale_dir) else {
        return;
    };
    if stale_meta.file_type().is_symlink() || !stale_meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(&stale_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("old"))
        {
            let _ = fs::remove_file(&path);
        }
    }
    let _ = fs::remove_dir(&stale_dir);
}
