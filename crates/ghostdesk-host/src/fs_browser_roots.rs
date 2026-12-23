//! @author kongweiguang

use std::{
    cmp::Ordering as CmpOrdering,
    collections::HashSet,
    path::{Path, PathBuf},
};

use ghostdesk_infrastructure::{
    HostFileAccessGuard, InfraError, canonical_compare_key, dir_modified_unix_secs,
    normalize_display_path, resolve_authorized_root_directory,
};
use ghostdesk_protocol::{RemoteFsEntry, RemoteFsEntryKind};

pub(super) fn compute_parent_path(path: &Path) -> Option<String> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            Some(parent.to_string_lossy().into_owned())
        }
        _ => Some(String::new()),
    }
}

pub(super) fn compare_fs_entries(a: &RemoteFsEntry, b: &RemoteFsEntry) -> CmpOrdering {
    let rank = |kind: RemoteFsEntryKind| match kind {
        RemoteFsEntryKind::Drive => 0u8,
        RemoteFsEntryKind::Directory => 1u8,
        RemoteFsEntryKind::File => 2u8,
    };
    rank(a.kind)
        .cmp(&rank(b.kind))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
}

pub(super) fn resolve_user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return Some(PathBuf::from(profile));
        }
        let drive = std::env::var("HOMEDRIVE").ok()?;
        let path = std::env::var("HOMEPATH").ok()?;
        let combined = format!("{drive}{path}");
        (!combined.trim().is_empty()).then(|| PathBuf::from(combined))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    }
}

#[cfg(windows)]
pub(super) fn known_user_quick_dirs(
    user_dirs: &ghostdesk_infrastructure::ActiveConsoleUserDirs,
) -> Vec<(&'static str, &Path)> {
    [
        ("Desktop", user_dirs.desktop.as_deref()),
        ("Documents", user_dirs.documents.as_deref()),
        ("Downloads", user_dirs.downloads.as_deref()),
        ("Pictures", user_dirs.pictures.as_deref()),
        ("Videos", user_dirs.videos.as_deref()),
        ("Music", user_dirs.music.as_deref()),
    ]
    .into_iter()
    .filter_map(|(label, path)| path.map(|path| (label, path)))
    .collect()
}

pub(super) fn quick_dir_candidates(home: &Path) -> Vec<(&'static str, PathBuf)> {
    const QUICK_DIRS: &[(&str, &str)] = &[
        ("Desktop", "Desktop"),
        ("Documents", "Documents"),
        ("Downloads", "Downloads"),
        ("Pictures", "Pictures"),
        ("Videos", "Videos"),
        ("Music", "Music"),
    ];
    QUICK_DIRS
        .iter()
        .map(|(label, subdir)| (*label, home.join(subdir)))
        .collect()
}

pub(super) fn collect_root_entries(
    guard: Option<&HostFileAccessGuard>,
) -> Result<Vec<RemoteFsEntry>, InfraError> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    #[cfg(windows)]
    {
        if let Some(user_dirs) = ghostdesk_infrastructure::resolve_active_console_user_known_dirs()
        {
            for (label, path) in known_user_quick_dirs(&user_dirs) {
                append_root_candidate(
                    guard,
                    false,
                    path,
                    label,
                    RemoteFsEntryKind::Directory,
                    &mut entries,
                    &mut seen,
                )?;
            }
        } else if let Some(home) = resolve_user_home_dir() {
            for (label, path) in quick_dir_candidates(&home) {
                append_root_candidate(
                    guard,
                    false,
                    &path,
                    label,
                    RemoteFsEntryKind::Directory,
                    &mut entries,
                    &mut seen,
                )?;
            }
        }
        for letter in b'A'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", letter as char));
            let label = root.to_string_lossy().into_owned();
            append_root_candidate(
                guard,
                false,
                &root,
                &label,
                RemoteFsEntryKind::Drive,
                &mut entries,
                &mut seen,
            )?;
        }
    }

    #[cfg(not(windows))]
    {
        append_root_candidate(
            guard,
            false,
            Path::new("/"),
            "/",
            RemoteFsEntryKind::Drive,
            &mut entries,
            &mut seen,
        )?;
        if let Some(home) = resolve_user_home_dir() {
            append_root_candidate(
                guard,
                false,
                &home,
                "Home",
                RemoteFsEntryKind::Directory,
                &mut entries,
                &mut seen,
            )?;
            for (label, path) in quick_dir_candidates(&home) {
                append_root_candidate(
                    guard,
                    false,
                    &path,
                    label,
                    RemoteFsEntryKind::Directory,
                    &mut entries,
                    &mut seen,
                )?;
            }
        }
    }
    Ok(entries)
}

fn append_root_candidate(
    guard: Option<&HostFileAccessGuard>,
    restricted: bool,
    candidate: &Path,
    label: &str,
    kind: RemoteFsEntryKind,
    entries: &mut Vec<RemoteFsEntry>,
    seen: &mut HashSet<String>,
) -> Result<(), InfraError> {
    let Some(canonical) = resolve_authorized_root_directory(guard, candidate, restricted)? else {
        return Ok(());
    };
    if !seen.insert(canonical_compare_key(&canonical)) {
        return Ok(());
    }
    entries.push(RemoteFsEntry {
        name: label.to_owned(),
        path: normalize_display_path(&canonical),
        kind,
        size_bytes: 0,
        modified_unix_secs: if kind == RemoteFsEntryKind::Drive {
            0
        } else {
            dir_modified_unix_secs(&canonical)
        },
    });
    Ok(())
}
