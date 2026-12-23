//! @author kongweiguang

#[cfg(not(windows))]
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(not(windows))]
use uuid::Uuid;

#[cfg(not(windows))]
use super::old_backup_path;
#[cfg(not(windows))]
use crate::{
    error::InfraError,
    updater::{install::is_dir_writable, staging::ExtractedUpdatePayload},
};

#[cfg(not(windows))]
fn require_writable_parent<'a>(
    target: &'a Path,
    missing_parent_msg: &'static str,
    readonly_msg: &'static str,
) -> Result<&'a Path, InfraError> {
    let parent = target.parent().ok_or_else(|| InfraError::Update {
        reason: missing_parent_msg.to_owned(),
    })?;
    if !is_dir_writable(parent) {
        return Err(InfraError::Update {
            reason: readonly_msg.to_owned(),
        });
    }
    Ok(parent)
}

#[cfg(not(windows))]
fn stage_executable_copy(src: &Path, parent: &Path, prefix: &str) -> Result<PathBuf, InfraError> {
    use std::os::unix::fs::PermissionsExt;
    let incoming = parent.join(format!("{prefix}{}", Uuid::new_v4()));
    fs::copy(src, &incoming).map_err(|err| InfraError::storage_io("copy_staged_binary", err))?;
    fs::set_permissions(&incoming, fs::Permissions::from_mode(0o755))
        .map_err(|err| InfraError::storage_io("chmod_incoming_binary", err))?;
    Ok(incoming)
}

#[cfg(not(windows))]
fn swap_target_with_old_backup(
    incoming_path: &Path,
    target_path: &Path,
    op: &'static str,
) -> Result<(), InfraError> {
    let backup = old_backup_path(target_path);
    if let Ok(meta) = fs::symlink_metadata(&backup)
        && !meta.file_type().is_symlink()
    {
        let _ = if meta.is_dir() {
            fs::remove_dir_all(&backup)
        } else {
            fs::remove_file(&backup)
        };
    }
    fs::rename(target_path, &backup).map_err(|error| InfraError::storage_io(op, error))?;
    if let Err(error) = fs::rename(incoming_path, target_path) {
        let _ = fs::rename(&backup, target_path);
        let _ = if incoming_path.is_dir() {
            fs::remove_dir_all(incoming_path)
        } else {
            fs::remove_file(incoming_path)
        };
        return Err(InfraError::storage_io(op, error));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(in crate::updater) fn apply_macos_app_bundle_and_relaunch(
    staged_bundle: &Path,
    staging_dir: &Path,
    target_bundle: &Path,
) -> Result<(), InfraError> {
    let target_meta = fs::symlink_metadata(target_bundle)
        .map_err(|error| InfraError::storage_io("stat_target_app_bundle", error))?;
    if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
        return Err(InfraError::Update {
            reason: "The current GhostDesk.app path is not a replaceable regular app directory. Go to the releases page to download the DMG and update manually"
                .to_owned(),
        });
    }
    let parent = require_writable_parent(
        target_bundle,
        "Cannot resolve the parent directory of GhostDesk.app",
        "There is no write permission on the app's directory. Move GhostDesk.app to “Applications” first, then update",
    )?;
    let incoming = parent.join(format!(".GhostDesk.app.incoming-{}", Uuid::new_v4()));
    if let Err(err) = copy_dir_recursive_no_symlinks(staged_bundle, &incoming) {
        let _ = fs::remove_dir_all(&incoming);
        return Err(err);
    }
    swap_target_with_old_backup(&incoming, target_bundle, "replace_current_app_bundle")?;
    ensure_unix_executable(&target_bundle.join("Contents/MacOS/GhostDesk"));
    ensure_unix_executable(&target_bundle.join("Contents/MacOS/ghostdesk-host"));
    spawn_unix_relaunch_after_exit(target_bundle, true).map_err(|error| InfraError::Update {
        reason: format!("The app was replaced but restarting the new version failed. Reopen GhostDesk manually: {error}"),
    })?;
    let _ = fs::remove_dir_all(staging_dir);
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(in crate::updater) fn apply_linux_appimage_and_relaunch(
    staged_appimage: &Path,
    staging_dir: &Path,
    target_appimage: &Path,
) -> Result<(), InfraError> {
    let target_meta = fs::symlink_metadata(target_appimage)
        .map_err(|error| InfraError::storage_io("stat_target_appimage", error))?;
    if target_meta.file_type().is_symlink() || !target_meta.is_file() {
        return Err(InfraError::Update {
            reason: "The current AppImage path is not a replaceable regular file. Go to the releases page to update manually".to_owned(),
        });
    }
    let parent = require_writable_parent(
        target_appimage,
        "Cannot resolve the parent directory of the AppImage",
        "There is no write permission on the AppImage's directory. Go to the releases page to update manually",
    )?;
    let incoming = stage_executable_copy(staged_appimage, parent, ".ghostdesk-appimage-incoming-")?;
    swap_target_with_old_backup(&incoming, target_appimage, "replace_current_appimage")?;
    spawn_unix_relaunch_after_exit(target_appimage, false).map_err(|error| InfraError::Update {
        reason: format!("The AppImage was replaced but restarting the new version failed. Reopen GhostDesk manually: {error}"),
    })?;
    let _ = fs::remove_dir_all(staging_dir);
    Ok(())
}

#[cfg(target_os = "macos")]
pub(in crate::updater) fn copy_dir_recursive_no_symlinks(
    src: &Path,
    dst: &Path,
) -> Result<(), InfraError> {
    fs::create_dir_all(dst)
        .map_err(|error| InfraError::storage_io("create_incoming_bundle_dir", error))?;
    for entry in
        fs::read_dir(src).map_err(|err| InfraError::storage_io("read_staged_bundle", err))?
    {
        let entry = entry.map_err(|error| InfraError::storage_io("iter_staged_bundle", error))?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let meta = fs::symlink_metadata(&from)
            .map_err(|error| InfraError::storage_io("stat_staged_bundle_entry", error))?;
        if meta.file_type().is_symlink() {
            return Err(InfraError::Update {
                reason: format!(
                    "The app bundle contains a disallowed symbolic link: {}",
                    from.display()
                ),
            });
        }
        if meta.is_dir() {
            copy_dir_recursive_no_symlinks(&from, &to)?;
        } else if meta.is_file() {
            fs::copy(&from, &to)
                .map_err(|error| InfraError::storage_io("copy_staged_bundle_file", error))?;
            let _ = fs::set_permissions(&to, meta.permissions());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub(in crate::updater) fn apply_unix_portable_in_place_and_relaunch(
    payload: &ExtractedUpdatePayload,
    current_exe: &Path,
) -> Result<(), InfraError> {
    let parent = require_writable_parent(
        current_exe,
        "Cannot resolve the current program's parent directory",
        "There is no write permission on the program install directory. Go to the releases page to replace it manually",
    )?;
    let incoming = stage_executable_copy(&payload.desktop_binary, parent, ".ghostdesk-incoming-")?;
    swap_target_with_old_backup(&incoming, current_exe, "replace_current_desktop")?;

    if let Some(host_src) = &payload.host_binary
        && let Ok(host_tmp) = stage_executable_copy(host_src, parent, ".ghostdesk-host-incoming-")
    {
        let host_dst = parent.join("ghostdesk-host");
        if host_dst.exists() {
            let _ = swap_target_with_old_backup(&host_tmp, &host_dst, "replace_current_host");
        } else if fs::rename(&host_tmp, &host_dst).is_err() {
            let _ = fs::remove_file(&host_tmp);
        }
    }

    spawn_unix_relaunch_after_exit(current_exe, false).map_err(|error| InfraError::Update {
        reason: format!("The replacement finished but restarting the new version failed. Reopen GhostDesk manually: {error}"),
    })?;
    let _ = fs::remove_dir_all(&payload.staging_dir);
    Ok(())
}

pub fn unix_relaunch_wait_script(open_macos_bundle: bool) -> &'static str {
    if open_macos_bundle {
        "i=0; while kill -0 \"$1\" 2>/dev/null && [ \"$i\" -lt 150 ]; do sleep 0.1; i=$((i+1)); done; exec open -n \"$2\""
    } else {
        "i=0; while kill -0 \"$1\" 2>/dev/null && [ \"$i\" -lt 150 ]; do sleep 0.1; i=$((i+1)); done; exec \"$2\""
    }
}

#[cfg(not(windows))]
fn spawn_unix_relaunch_after_exit(
    target_path: &Path,
    open_macos_bundle: bool,
) -> std::io::Result<()> {
    let pid = std::process::id().to_string();
    Command::new("/bin/sh")
        .arg("-c")
        .arg(unix_relaunch_wait_script(open_macos_bundle))
        .arg("ghostdesk-relaunch")
        .arg(pid)
        .arg(target_path)
        .env_remove("APPDIR")
        .env_remove("APPIMAGE")
        .env_remove("ARGV0")
        .env_remove("OWD")
        .spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_unix_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.file_type().is_symlink()
        && meta.is_file()
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    }
}
