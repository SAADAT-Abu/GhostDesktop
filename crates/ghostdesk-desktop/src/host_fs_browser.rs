//! @author kongweiguang

use std::{
    cmp::Ordering as CmpOrdering,
    collections::HashSet,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use ghostdesk_application::ports::transport::BulkStream;
use ghostdesk_domain::AccessMode;
use ghostdesk_infrastructure::{
    AuthorizedRootDirectory, FileAccessOperation, HostFileAccessGuard, InfraError,
    canonical_compare_key, collect_restricted_root_directories, dir_modified_unix_secs,
    normalize_display_path, resolve_authorized_root_directory,
};
use ghostdesk_protocol::{BulkFrame, FileBrowserFrame, RemoteFsEntry, RemoteFsEntryKind};
use tokio_util::sync::CancellationToken;

use crate::host_bulk::sanitize_safe_file_name;

pub async fn handle_file_browser_stream(
    stream: Box<dyn BulkStream>,
    granted_mode: AccessMode,
    allow_file_transfer: bool,
    cancel: CancellationToken,
) {
    handle_file_browser_stream_with_guard(stream, granted_mode, allow_file_transfer, None, cancel)
        .await;
}

pub async fn handle_file_browser_stream_with_guard(
    stream: Box<dyn BulkStream>,
    granted_mode: AccessMode,
    allow_file_transfer: bool,
    file_guard: Option<Arc<HostFileAccessGuard>>,
    cancel: CancellationToken,
) {
    if granted_mode != AccessMode::FullControl {
        reject_file_browser_request(
            &*stream,
            "View-only sessions cannot browse the host file system".to_owned(),
        )
        .await;
        let _ = stream.close().await;
        return;
    }
    if file_guard.is_none() && !allow_file_transfer {
        reject_file_browser_request(
            &*stream,
            "The host security settings have disabled file transfer and file browsing".to_owned(),
        )
        .await;
        let _ = stream.close().await;
        return;
    }

    loop {
        let frame = tokio::select! {
            _ = cancel.cancelled() => break,
            res = stream.recv_frame() => match res {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(_) => break,
            }
        };

        let response = match frame {
            BulkFrame::FileBrowser(FileBrowserFrame::ListRoots) => {
                let guard = file_guard.clone();
                match tokio::task::spawn_blocking(move || {
                    list_roots_with_guard_blocking(guard.as_deref())
                })
                .await
                {
                    Ok(resp) => resp,
                    Err(err) => FileBrowserFrame::DirListing {
                        path: String::new(),
                        parent: None,
                        entries: Vec::new(),
                        error: Some(format!(
                            "The task enumerating host root directories failed: {err}"
                        )),
                    },
                }
            }
            BulkFrame::FileBrowser(FileBrowserFrame::ListDir { path }) => {
                let target = path.clone();
                let guard = file_guard.clone();
                match tokio::task::spawn_blocking(move || {
                    list_directory_with_guard_blocking(&target, guard.as_deref())
                })
                .await
                {
                    Ok(resp) => resp,
                    Err(err) => FileBrowserFrame::DirListing {
                        path,
                        parent: None,
                        entries: Vec::new(),
                        error: Some(format!("The task reading the host directory failed: {err}")),
                    },
                }
            }
            BulkFrame::FileBrowser(FileBrowserFrame::CreateDir { parent_path, name }) => {
                let fallback = parent_path.clone();
                let guard = file_guard.clone();
                match tokio::task::spawn_blocking(move || {
                    create_directory_with_guard_blocking(&parent_path, &name, guard.as_deref())
                })
                .await
                {
                    Ok(resp) => resp,
                    Err(err) => FileBrowserFrame::OpResult {
                        ok: false,
                        path: fallback,
                        error: Some(format!(
                            "The task creating the host directory failed: {err}"
                        )),
                    },
                }
            }
            _ => break,
        };

        if stream
            .send_frame(&BulkFrame::FileBrowser(response))
            .await
            .is_err()
        {
            break;
        }
    }

    let _ = stream.close().await;
}

pub(crate) async fn reject_file_browser_request(stream: &dyn BulkStream, reason: String) {
    let Ok(Some(BulkFrame::FileBrowser(req))) = stream.recv_frame().await else {
        return;
    };
    let reply = match req {
        FileBrowserFrame::ListRoots => FileBrowserFrame::DirListing {
            path: String::new(),
            parent: None,
            entries: Vec::new(),
            error: Some(reason),
        },
        FileBrowserFrame::ListDir { path } => FileBrowserFrame::DirListing {
            path,
            parent: None,
            entries: Vec::new(),
            error: Some(reason),
        },
        FileBrowserFrame::CreateDir { parent_path, .. } => FileBrowserFrame::OpResult {
            ok: false,
            path: parent_path,
            error: Some(reason),
        },
        _ => return,
    };
    let _ = stream.send_frame(&BulkFrame::FileBrowser(reply)).await;
}

pub fn list_roots_blocking() -> FileBrowserFrame {
    list_roots_with_guard_blocking(None)
}

fn restricted_root_listing_result(
    result: Result<Vec<AuthorizedRootDirectory>, InfraError>,
) -> FileBrowserFrame {
    match result {
        Ok(directories) => {
            let entries: Vec<_> = directories
                .into_iter()
                .map(|directory| RemoteFsEntry {
                    name: directory.label,
                    path: directory.display_path,
                    kind: RemoteFsEntryKind::Directory,
                    size_bytes: 0,
                    modified_unix_secs: directory.modified_unix_secs,
                })
                .collect();
            if entries.is_empty() {
                FileBrowserFrame::DirListing {
                    path: String::new(),
                    parent: None,
                    entries,
                    error: Some(
                        "No usable authorized root directory found. Please make sure a user is signed in on the host, or refresh/reconnect and retry"
                            .to_owned(),
                    ),
                }
            } else {
                FileBrowserFrame::DirListing {
                    path: String::new(),
                    parent: None,
                    entries,
                    error: None,
                }
            }
        }
        Err(err) => FileBrowserFrame::DirListing {
            path: String::new(),
            parent: None,
            entries: Vec::new(),
            error: Some(HostFileAccessGuard::format_error_for_user(&err)),
        },
    }
}

pub fn list_roots_with_guard_blocking(guard: Option<&HostFileAccessGuard>) -> FileBrowserFrame {
    if let Some(guard) = guard
        && guard.allowed_roots().is_some()
    {
        return restricted_root_listing_result(collect_restricted_root_directories(guard));
    }
    if let Some(guard) = guard
        && let Err(err) = guard.check_list_roots_permitted()
    {
        return FileBrowserFrame::DirListing {
            path: String::new(),
            parent: None,
            entries: Vec::new(),
            error: Some(HostFileAccessGuard::format_error_for_user(&err)),
        };
    }
    match collect_root_entries(guard) {
        Ok(entries) if entries.is_empty() && guard.is_some() => FileBrowserFrame::DirListing {
            path: String::new(),
            parent: None,
            entries,
            error: Some(
                "No usable authorized root directory found. Please make sure a user is signed in on the host, or refresh/reconnect and retry"
                    .to_owned(),
            ),
        },
        Ok(entries) => FileBrowserFrame::DirListing {
            path: String::new(),
            parent: None,
            entries,
            error: None,
        },
        Err(err) => FileBrowserFrame::DirListing {
            path: String::new(),
            parent: None,
            entries: Vec::new(),
            error: Some(HostFileAccessGuard::format_error_for_user(&err)),
        },
    }
}

pub fn list_directory_blocking(raw_path: &str) -> FileBrowserFrame {
    list_directory_with_guard_blocking(raw_path, None)
}

pub fn list_directory_with_guard_blocking(
    raw_path: &str,
    file_guard: Option<&HostFileAccessGuard>,
) -> FileBrowserFrame {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return list_roots_with_guard_blocking(file_guard);
    }

    let target = Path::new(trimmed);
    if target
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
        || trimmed.split(['/', '\\']).any(|seg| seg == "..")
    {
        return FileBrowserFrame::DirListing {
            path: trimmed.to_owned(),
            parent: None,
            entries: Vec::new(),
            error: Some(
                "Directory paths must not contain the relative parent component `..`".to_owned(),
            ),
        };
    }
    if let Some(guard) = file_guard
        && let Err(err) = guard.authorize(target, FileAccessOperation::ListDir)
    {
        return FileBrowserFrame::DirListing {
            path: trimmed.to_owned(),
            parent: None,
            entries: Vec::new(),
            error: Some(HostFileAccessGuard::format_error_for_user(&err)),
        };
    }

    let parent = compute_parent_path(target);
    let read_dir = match std::fs::read_dir(target) {
        Ok(iter) => iter,
        Err(err) => {
            return FileBrowserFrame::DirListing {
                path: trimmed.to_owned(),
                parent,
                entries: Vec::new(),
                error: Some(format!("Cannot read directory {trimmed}: {err}")),
            };
        }
    };

    let mut entries = Vec::new();
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            continue;
        };
        let entry_path = entry.path();
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(_) => match std::fs::symlink_metadata(&entry_path) {
                Ok(meta) => meta,
                Err(_) => continue,
            },
        };
        let is_dir = meta.is_dir();
        if let Some(guard) = file_guard {
            let check_op = if is_dir {
                FileAccessOperation::ListDir
            } else {
                FileAccessOperation::ReadDownload
            };
            if let Err(err) = guard.authorize(&entry_path, check_op) {
                if HostFileAccessGuard::is_identity_mismatch_error(&err) {
                    return FileBrowserFrame::DirListing {
                        path: trimmed.to_owned(),
                        parent: parent.clone(),
                        entries: Vec::new(),
                        error: Some(HostFileAccessGuard::format_error_for_user(&err)),
                    };
                }
                continue;
            }
        }
        let kind = if is_dir {
            RemoteFsEntryKind::Directory
        } else {
            RemoteFsEntryKind::File
        };
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified_unix_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|dur| dur.as_secs().min(i64::MAX as u64) as i64)
            .unwrap_or(0);

        entries.push(RemoteFsEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry_path.to_string_lossy().into_owned(),
            kind,
            size_bytes,
            modified_unix_secs,
        });
    }

    entries.sort_by(compare_fs_entries);

    FileBrowserFrame::DirListing {
        path: trimmed.to_owned(),
        parent,
        entries,
        error: None,
    }
}

pub fn create_directory_blocking(parent_path: &str, name: &str) -> FileBrowserFrame {
    create_directory_with_guard_blocking(parent_path, name, None)
}

pub fn create_directory_with_guard_blocking(
    parent_path: &str,
    name: &str,
    file_guard: Option<&HostFileAccessGuard>,
) -> FileBrowserFrame {
    let trimmed_parent = parent_path.trim();
    if trimmed_parent.is_empty() {
        return FileBrowserFrame::OpResult {
            ok: false,
            path: String::new(),
            error: Some("The parent directory path cannot be empty".to_owned()),
        };
    }

    let safe_name = match sanitize_safe_file_name(name) {
        Ok(valid) => valid,
        Err(err) => {
            return FileBrowserFrame::OpResult {
                ok: false,
                path: trimmed_parent.to_owned(),
                error: Some(err.to_string()),
            };
        }
    };

    let parent = Path::new(trimmed_parent);
    if parent
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return FileBrowserFrame::OpResult {
            ok: false,
            path: trimmed_parent.to_owned(),
            error: Some(
                "The parent directory path must not contain the relative parent component `..`"
                    .to_owned(),
            ),
        };
    }
    let target = parent.join(&safe_name);
    if target.parent() != Some(parent) {
        return FileBrowserFrame::OpResult {
            ok: false,
            path: trimmed_parent.to_owned(),
            error: Some(format!(
                "The new directory path escapes the parent directory: {safe_name}"
            )),
        };
    }
    if let Some(guard) = file_guard
        && let Err(err) = guard.authorize(&target, FileAccessOperation::WriteUpload)
    {
        return FileBrowserFrame::OpResult {
            ok: false,
            path: trimmed_parent.to_owned(),
            error: Some(HostFileAccessGuard::format_error_for_user(&err)),
        };
    }
    if !parent.is_dir() {
        return FileBrowserFrame::OpResult {
            ok: false,
            path: trimmed_parent.to_owned(),
            error: Some(format!(
                "The target parent directory does not exist or is not a directory: {trimmed_parent}"
            )),
        };
    }

    match std::fs::create_dir(&target) {
        Ok(()) => FileBrowserFrame::OpResult {
            ok: true,
            path: target.to_string_lossy().into_owned(),
            error: None,
        },
        Err(err) => FileBrowserFrame::OpResult {
            ok: false,
            path: target.to_string_lossy().into_owned(),
            error: Some(format!("Failed to create the folder: {err}")),
        },
    }
}

fn compute_parent_path(path: &Path) -> Option<String> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            Some(parent.to_string_lossy().into_owned())
        }
        _ => Some(String::new()),
    }
}

fn compare_fs_entries(a: &RemoteFsEntry, b: &RemoteFsEntry) -> CmpOrdering {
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

fn quick_dir_candidates(home: &Path) -> Vec<(&'static str, PathBuf)> {
    let candidates: [(&str, Option<PathBuf>, &str); 6] = [
        ("Desktop", dirs::desktop_dir(), "Desktop"),
        ("Documents", dirs::document_dir(), "Documents"),
        ("Downloads", dirs::download_dir(), "Downloads"),
        ("Pictures", dirs::picture_dir(), "Pictures"),
        ("Videos", dirs::video_dir(), "Videos"),
        ("Music", dirs::audio_dir(), "Music"),
    ];
    candidates
        .into_iter()
        .map(|(label, resolved, fallback)| (label, resolved.unwrap_or_else(|| home.join(fallback))))
        .collect()
}

fn collect_root_entries(
    guard: Option<&HostFileAccessGuard>,
) -> Result<Vec<RemoteFsEntry>, InfraError> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    #[cfg(windows)]
    {
        if let Some(home) = dirs::home_dir() {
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
        if let Some(home) = dirs::home_dir() {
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
