//! @author kongweiguang

use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use uuid::Uuid;

use crate::error::InfraError;

#[cfg(windows)]
const WINDOWS_RENAME_MAX_RETRIES: u32 = 8;

pub fn atomic_write_file(target: &Path, content: &[u8]) -> Result<(), InfraError> {
    atomic_write_inner(target, content, false)
}

pub fn atomic_write_secret_file(target: &Path, content: &[u8]) -> Result<(), InfraError> {
    atomic_write_inner(target, content, true)
}

pub fn ensure_regular_or_missing(path: &Path) -> Result<(), InfraError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(InfraError::invalid_input(
                    "path",
                    "The target path is not a regular file (refusing to write to a directory or symbolic link)",
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(InfraError::storage_io(
            "Checking the target file metadata",
            error,
        )),
    }
}

fn atomic_write_inner(
    target: &Path,
    content: &[u8],
    restrict_owner_only: bool,
) -> Result<(), InfraError> {
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| {
            InfraError::invalid_input("target", "The target file path has no parent directory")
        })?;

    fs::create_dir_all(parent)
        .map_err(|err| InfraError::storage_io("Creating the target parent directory", err))?;
    ensure_regular_or_missing(target)?;

    let staging_path = build_staging_path(parent, target);
    let write_result = write_and_sync_staging(&staging_path, content, restrict_owner_only);
    if let Err(err) = write_result {
        cleanup_staging(&staging_path);
        return Err(err);
    }

    if let Err(err) = rename_with_platform_retry(&staging_path, target) {
        cleanup_staging(&staging_path);
        return Err(InfraError::storage_io(
            "Atomically replacing the target file",
            err,
        ));
    }

    sync_parent_dir(parent);
    Ok(())
}

fn build_staging_path(parent: &Path, target: &Path) -> PathBuf {
    let stem = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ghostdesk");
    parent.join(format!(".{stem}.{}.tmp", Uuid::new_v4()))
}

fn write_and_sync_staging(
    staging_path: &Path,
    content: &[u8],
    restrict_owner_only: bool,
) -> Result<(), InfraError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if restrict_owner_only {
            options.mode(0o600);
        }
    }
    #[cfg(not(unix))]
    let _ = restrict_owner_only;

    let mut file = options
        .open(staging_path)
        .map_err(|err| InfraError::storage_io("Creating the temporary staging file", err))?;
    file.write_all(content)
        .map_err(|err| InfraError::storage_io("Writing the temporary staging file", err))?;
    file.sync_all()
        .map_err(|err| InfraError::storage_io("Syncing the temporary staging file to disk", err))?;
    Ok(())
}

fn rename_with_platform_retry(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let mut attempt = 0u32;
        loop {
            match fs::rename(source, destination) {
                Ok(()) => return Ok(()),
                Err(error)
                    if attempt < WINDOWS_RENAME_MAX_RETRIES
                        && (error.kind() == ErrorKind::PermissionDenied
                            || matches!(error.raw_os_error(), Some(5 | 32))) =>
                {
                    attempt += 1;
                    thread::sleep(Duration::from_millis(10 * u64::from(attempt)));
                }
                Err(error) => return Err(error),
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (thread::sleep, Duration::from_millis);
        fs::rename(source, destination)
    }
}

fn sync_parent_dir(parent: &Path) {
    #[cfg(unix)]
    {
        if let Ok(dir) = fs::File::open(parent)
            && let Err(err) = dir.sync_all()
        {
            tracing::warn!(error = %err, "Failed to sync the config folder metadata");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
    }
}

fn cleanup_staging(staging_path: &Path) {
    if let Err(err) = fs::remove_file(staging_path)
        && err.kind() != ErrorKind::NotFound
    {
        tracing::warn!(error = %err, "Failed to clean up a temporary file");
    }
}
