//! @author kongweiguang

use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

use super::{FileAccessOperation, HostFileAccessGuard};
use crate::error::InfraError;

pub fn is_path_within_root(candidate: &Path, root: &Path) -> bool {
    let cand_key = canonical_compare_key(candidate);
    let root_key = canonical_compare_key(root);
    is_key_within_root(&cand_key, &root_key)
}

pub(super) fn validate_raw_path_syntax(path: &Path) -> Result<(), InfraError> {
    let raw = path.to_string_lossy();
    if raw.contains('\0') {
        return Err(InfraError::PermissionDenied {
            action: "file_access",
            reason: "The path contains an illegal null byte; access refused".to_owned(),
        });
    }
    if path
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(InfraError::PermissionDenied {
            action: "file_access",
            reason: "The path contains a parent directory traversal segment (..); access refused"
                .to_owned(),
        });
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let mut comps = path.components();
        if let Some(Component::Prefix(prefix)) = comps.next() {
            match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {
                    if !matches!(comps.next(), Some(Component::RootDir)) {
                        return Err(InfraError::PermissionDenied {
                            action: "file_access",
                            reason: "Drive-relative paths without a root directory are not allowed"
                                .to_owned(),
                        });
                    }
                }
                Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                    return Err(InfraError::PermissionDenied {
                        action: "file_access",
                        reason: "Access to UNC network share paths is not allowed (prevents SMB/NTLM credential leaks)".to_owned(),
                    });
                }
                Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                    return Err(InfraError::PermissionDenied {
                        action: "file_access",
                        reason: "Access to the Windows device namespace or non-disk Verbatim paths is not allowed".to_owned(),
                    });
                }
            }
        } else if raw.starts_with(r"\\") || raw.starts_with("//") {
            return Err(InfraError::PermissionDenied {
                action: "file_access",
                reason: "Access to UNC network share or device namespace paths is not allowed"
                    .to_owned(),
            });
        }
        for comp in path.components() {
            if let Component::Normal(seg) = comp
                && seg.to_string_lossy().contains(':')
            {
                return Err(InfraError::PermissionDenied {
                    action: "file_access",
                    reason:
                        "Access to paths containing NTFS alternate data streams (:) is not allowed"
                            .to_owned(),
                });
            }
        }
    }
    Ok(())
}

pub(super) fn resolve_canonical_target(
    raw_path: &Path,
    operation: FileAccessOperation,
) -> Result<PathBuf, InfraError> {
    match operation {
        FileAccessOperation::ListDir | FileAccessOperation::ReadDownload => {
            fs::canonicalize(raw_path).map_err(|err| InfraError::PermissionDenied {
                action: "file_access",
                reason: format!("Cannot resolve the target path (it does not exist or there is no access permission): {err}"),
            })
        }
        FileAccessOperation::WriteUpload => {
            if raw_path.symlink_metadata().is_ok() {
                return fs::canonicalize(raw_path).map_err(|err| InfraError::PermissionDenied {
                    action: "file_access",
                    reason: format!("Cannot resolve the existing write target (it may be a dangling symbolic link): {err}"),
                });
            }
            let mut tail = Vec::new();
            let mut cursor = raw_path;
            while !cursor.exists() {
                let name = cursor
                    .file_name()
                    .ok_or_else(|| InfraError::PermissionDenied {
                        action: "file_access",
                        reason: "The write target has no valid existing parent directory".to_owned(),
                    })?;
                tail.push(name.to_os_string());
                cursor = cursor
                    .parent()
                    .ok_or_else(|| InfraError::PermissionDenied {
                        action: "file_access",
                        reason: "The write target path has no valid ancestor directory".to_owned(),
                    })?;
            }
            let mut resolved =
                fs::canonicalize(cursor).map_err(|err| InfraError::PermissionDenied {
                    action: "file_access",
                    reason: format!("Cannot normalize the write parent directory: {err}"),
                })?;
            for segment in tail.into_iter().rev() {
                resolved.push(segment);
            }
            Ok(resolved)
        }
    }
}

pub(super) fn normalize_root_list(roots: &[PathBuf]) -> Vec<String> {
    let mut keys = Vec::new();
    for root in roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let raw_key = canonical_compare_key(root);
        if !raw_key.is_empty() && !keys.contains(&raw_key) {
            keys.push(raw_key);
        }
        if let Ok(canon) = fs::canonicalize(root) {
            let canon_key = canonical_compare_key(&canon);
            if !canon_key.is_empty() && !keys.contains(&canon_key) {
                keys.push(canon_key);
            }
        }
    }
    keys
}

pub fn canonical_compare_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!("//{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| raw.into_owned());
    let unified = stripped.replace('\\', "/");
    let trimmed = if unified.len() > 1 {
        unified.trim_end_matches('/').to_owned()
    } else {
        unified
    };
    #[cfg(any(windows, target_os = "macos"))]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        trimmed
    }
}

pub fn is_filesystem_root(path: &Path) -> bool {
    use std::path::Prefix;

    let mut components = path.components();
    match components.next() {
        Some(Component::RootDir) => {}
        Some(Component::Prefix(prefix)) => {
            if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                return false;
            }
            if !matches!(components.next(), Some(Component::RootDir)) {
                return false;
            }
        }
        _ => return false,
    }
    components.next().is_none()
}

pub fn normalize_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned()
    }
}

pub fn resolve_authorized_root_directory(
    guard: Option<&HostFileAccessGuard>,
    candidate: &Path,
    restricted: bool,
) -> Result<Option<PathBuf>, InfraError> {
    let canonical = if let Some(guard) = guard {
        match guard.authorize(candidate, FileAccessOperation::ListDir) {
            Ok(path) => path,
            Err(err) if HostFileAccessGuard::is_identity_mismatch_error(&err) => {
                return Err(err);
            }
            Err(_) => return Ok(None),
        }
    } else {
        match fs::canonicalize(candidate) {
            Ok(path) => path,
            Err(_) => return Ok(None),
        }
    };
    if !canonical.is_dir() || (restricted && is_filesystem_root(&canonical)) {
        return Ok(None);
    }
    Ok(Some(canonical))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthorizedRootDirectory {
    pub label: String,
    pub display_path: String,
    pub modified_unix_secs: i64,
}

pub fn collect_restricted_root_directories(
    guard: &HostFileAccessGuard,
) -> Result<Vec<AuthorizedRootDirectory>, InfraError> {
    guard.check_list_roots_permitted()?;
    if guard.allowed_roots().is_none() {
        return Err(InfraError::PermissionDenied {
            action: "file_access",
            reason: "No restricted root directory is configured for this session; root enumeration refused".to_owned(),
        });
    }
    let mut directories = Vec::new();
    let mut seen = HashSet::new();

    #[cfg(feature = "desktop")]
    let profile_key = match guard
        .system_user_dirs()
        .and_then(|dirs| dirs.profile.as_deref())
    {
        Some(profile) => resolve_authorized_root_directory(Some(guard), profile, true)?
            .map(|canonical| canonical_compare_key(&canonical)),
        None => None,
    };
    #[cfg(not(feature = "desktop"))]
    let profile_key: Option<String> = None;

    #[cfg(feature = "desktop")]
    if let Some(user_dirs) = guard.system_user_dirs() {
        let candidates = [
            ("Desktop", user_dirs.desktop.as_deref()),
            ("Documents", user_dirs.documents.as_deref()),
            ("Downloads", user_dirs.downloads.as_deref()),
            ("Pictures", user_dirs.pictures.as_deref()),
            ("Videos", user_dirs.videos.as_deref()),
            ("Music", user_dirs.music.as_deref()),
        ];
        for (label, candidate) in candidates
            .into_iter()
            .filter_map(|(label, candidate)| candidate.map(|path| (label, path)))
        {
            push_restricted_root_directory(
                guard,
                candidate,
                Some(label),
                None,
                &mut directories,
                &mut seen,
            )?;
        }
    }

    for root in guard.allowed_roots().unwrap_or(&[]) {
        push_restricted_root_directory(
            guard,
            root,
            None,
            profile_key.as_deref(),
            &mut directories,
            &mut seen,
        )?;
    }
    Ok(directories)
}

fn push_restricted_root_directory(
    guard: &HostFileAccessGuard,
    candidate: &Path,
    fixed_label: Option<&str>,
    profile_key: Option<&str>,
    directories: &mut Vec<AuthorizedRootDirectory>,
    seen: &mut HashSet<String>,
) -> Result<(), InfraError> {
    let Some(canonical) = resolve_authorized_root_directory(Some(guard), candidate, true)? else {
        return Ok(());
    };
    if !seen.insert(canonical_compare_key(&canonical)) {
        return Ok(());
    }
    let label = fixed_label
        .map(str::to_owned)
        .unwrap_or_else(|| restricted_root_label(&canonical, profile_key));
    let display_path = normalize_display_path(&canonical);
    let modified_unix_secs = dir_modified_unix_secs(&canonical);
    directories.push(AuthorizedRootDirectory {
        label,
        display_path,
        modified_unix_secs,
    });
    Ok(())
}

fn restricted_root_label(root: &Path, profile_key: Option<&str>) -> String {
    if profile_key.is_some_and(|profile_key| canonical_compare_key(root) == profile_key) {
        return "Home".to_owned();
    }
    if root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("public"))
    {
        return "Public".to_owned();
    }
    root.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Authorized folder")
        .to_owned()
}

pub fn dir_modified_unix_secs(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

pub(super) fn is_key_within_root(candidate_key: &str, root_key: &str) -> bool {
    if root_key.is_empty() {
        return false;
    }
    if candidate_key == root_key {
        return true;
    }
    if root_key == "/" {
        return candidate_key.starts_with('/');
    }
    candidate_key
        .strip_prefix(root_key)
        .is_some_and(|rest| rest.starts_with('/'))
}
