//! @author kongweiguang

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use ghostdesk_application::{BulkChannelKind, ports::transport::PeerTransport};
use ghostdesk_protocol::{BulkFrame, FileBrowserFrame, RemoteFsEntry, RemoteFsEntryKind};
use ghostdesk_ui::FsDirectoryListing;

pub const REMOTE_FS_RPC_TIMEOUT: Duration = Duration::from_secs(10);

const WINDOWS_RESERVED_DIR_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn local_hostname() -> String {
    crate::shared_peer::detect_os_hostname().unwrap_or_else(|| "This computer".to_owned())
}

pub fn list_local_roots() -> Result<FsDirectoryListing, String> {
    let mut entries = Vec::new();
    let mut seen_paths = HashSet::new();

    #[cfg(windows)]
    {
        for letter in b'A'..=b'Z' {
            let ch = letter as char;
            let root = format!("{ch}:\\");
            if Path::new(&root).exists() {
                let name = if ch == 'C' {
                    format!("System ({ch}:)")
                } else {
                    format!("Local Disk ({ch}:)")
                };
                if seen_paths.insert(root.to_ascii_lowercase()) {
                    entries.push(RemoteFsEntry {
                        name,
                        path: root,
                        kind: RemoteFsEntryKind::Drive,
                        size_bytes: 0,
                        modified_unix_secs: 0,
                    });
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        let root_path = "/".to_owned();
        if seen_paths.insert(root_path.clone()) {
            entries.push(RemoteFsEntry {
                name: "Root (/)".to_owned(),
                path: root_path,
                kind: RemoteFsEntryKind::Drive,
                size_bytes: 0,
                modified_unix_secs: 0,
            });
        }
        if let Some(home) = dirs::home_dir() {
            push_quick_dir(&mut entries, &mut seen_paths, "Home", home);
        }
    }

    let quick_dirs: [(&str, Option<PathBuf>); 6] = [
        ("Desktop", dirs::desktop_dir()),
        ("Documents", dirs::document_dir()),
        ("Downloads", dirs::download_dir()),
        ("Pictures", dirs::picture_dir()),
        ("Videos", dirs::video_dir()),
        ("Music", dirs::audio_dir()),
    ];
    for (label, maybe_dir) in quick_dirs {
        if let Some(dir) = maybe_dir {
            push_quick_dir(&mut entries, &mut seen_paths, label, dir);
        }
    }

    Ok(FsDirectoryListing {
        path: String::new(),
        parent: None,
        entries,
    })
}

pub fn list_local_dir(path: &str) -> Result<FsDirectoryListing, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return list_local_roots();
    }
    let dir_path = Path::new(trimmed);
    let read_dir = std::fs::read_dir(dir_path)
        .map_err(|err| format!("Failed to read local directory “{trimmed}”: {err}"))?;

    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let entry_path = item.path();
        let name = item.file_name().to_string_lossy().into_owned();
        let meta = match item.metadata() {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let kind = if is_dir {
            RemoteFsEntryKind::Directory
        } else {
            RemoteFsEntryKind::File
        };
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified_unix_secs = meta
            .modified()
            .ok()
            .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
            .map(|dur| dur.as_secs() as i64)
            .unwrap_or(0);
        entries.push(RemoteFsEntry {
            name,
            path: entry_path.to_string_lossy().into_owned(),
            kind,
            size_bytes,
            modified_unix_secs,
        });
    }

    entries.sort_by(|lhs, rhs| {
        let lhs_rank = entry_sort_rank(lhs.kind);
        let rhs_rank = entry_sort_rank(rhs.kind);
        lhs_rank
            .cmp(&rhs_rank)
            .then_with(|| lhs.name.to_lowercase().cmp(&rhs.name.to_lowercase()))
    });

    let parent = match dir_path.parent() {
        Some(parent_path) => {
            let text = parent_path.to_string_lossy().into_owned();
            if text.is_empty() {
                Some(String::new())
            } else {
                Some(text)
            }
        }
        None => Some(String::new()),
    };

    Ok(FsDirectoryListing {
        path: trimmed.to_owned(),
        parent,
        entries,
    })
}

pub fn create_local_dir(parent_path: &str, name: &str) -> Result<String, String> {
    let parent_trimmed = parent_path.trim();
    if parent_trimmed.is_empty() {
        return Err("Please open the target disk or directory before creating a folder".to_owned());
    }
    let clean_name = validate_safe_folder_name(name)?;
    let target = Path::new(parent_trimmed).join(&clean_name);
    std::fs::create_dir(&target)
        .map_err(|err| format!("Failed to create local folder “{clean_name}”: {err}"))?;
    Ok(target.to_string_lossy().into_owned())
}

pub fn validate_safe_folder_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.ends_with('.')
        || trimmed.len() > 255
    {
        return Err(
            "Invalid folder name: it cannot be empty, a dot or a parent directory reference"
                .to_owned(),
        );
    }
    if trimmed.chars().any(|ch| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
    }) {
        return Err(
            "The folder name contains an illegal path or system reserved characters".to_owned(),
        );
    }
    let upper = trimmed.to_ascii_uppercase();
    if WINDOWS_RESERVED_DIR_NAMES.contains(&upper.as_str()) {
        return Err(format!(
            "The folder name is a system reserved name: {trimmed}"
        ));
    }
    Ok(trimmed.to_owned())
}

pub async fn remote_list_roots(
    transport: &dyn PeerTransport,
) -> Result<FsDirectoryListing, String> {
    let reply = send_browser_rpc(transport, FileBrowserFrame::ListRoots).await?;
    parse_dir_listing_reply(reply)
}

pub async fn remote_list_dir(
    transport: &dyn PeerTransport,
    path: &str,
) -> Result<FsDirectoryListing, String> {
    let reply = send_browser_rpc(
        transport,
        FileBrowserFrame::ListDir {
            path: path.to_owned(),
        },
    )
    .await?;
    parse_dir_listing_reply(reply)
}

pub async fn remote_create_dir(
    transport: &dyn PeerTransport,
    parent_path: &str,
    name: &str,
) -> Result<String, String> {
    let clean_name = validate_safe_folder_name(name)?;
    let reply = send_browser_rpc(
        transport,
        FileBrowserFrame::CreateDir {
            parent_path: parent_path.to_owned(),
            name: clean_name,
        },
    )
    .await?;
    match reply {
        FileBrowserFrame::OpResult { ok: true, path, .. } => Ok(path),
        FileBrowserFrame::OpResult {
            ok: false, error, ..
        } => Err(error.unwrap_or_else(|| "Failed to create the remote folder".to_owned())),
        other => Err(format!(
            "The remote file browsing service returned an unexpected response: {other:?}"
        )),
    }
}

pub fn join_remote_path(base: &str, child: &str) -> String {
    let base_trimmed = base.trim();
    if base_trimmed.is_empty() {
        return child.to_owned();
    }
    let sep = if base_trimmed.contains('\\')
        || (base_trimmed.len() >= 2 && base_trimmed.as_bytes()[1] == b':')
    {
        '\\'
    } else {
        '/'
    };
    if base_trimmed.ends_with('/') || base_trimmed.ends_with('\\') {
        format!("{base_trimmed}{child}")
    } else {
        format!("{base_trimmed}{sep}{child}")
    }
}

pub fn remote_path_basename(remote_path: &str) -> Option<String> {
    remote_path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
}

async fn send_browser_rpc(
    transport: &dyn PeerTransport,
    request: FileBrowserFrame,
) -> Result<FileBrowserFrame, String> {
    let stream = tokio::time::timeout(
        REMOTE_FS_RPC_TIMEOUT,
        transport.open_bulk_stream(BulkChannelKind::FileBrowser),
    )
    .await
    .map_err(|_| "Timed out opening the remote file browsing channel".to_owned())?
    .map_err(|err| format!("Failed to open the remote file browsing channel: {err}"))?;

    let send_res = tokio::time::timeout(
        REMOTE_FS_RPC_TIMEOUT,
        stream.send_frame(&BulkFrame::FileBrowser(request)),
    )
    .await;
    if send_res.is_err() {
        let _ = stream.close().await;
        return Err("Timed out sending the remote file browsing request".to_owned());
    }
    if let Ok(Err(err)) = send_res {
        let _ = stream.close().await;
        return Err(format!(
            "Failed to send the remote file browsing request: {err}"
        ));
    }

    let recv_res = tokio::time::timeout(REMOTE_FS_RPC_TIMEOUT, stream.recv_frame()).await;
    let _ = stream.close().await;

    match recv_res {
        Ok(Ok(Some(BulkFrame::FileBrowser(reply)))) => Ok(reply),
        Ok(Ok(Some(other))) => Err(format!(
            "The remote file browsing channel returned an unexpected frame: {other:?}"
        )),
        Ok(Ok(None)) => Err("The remote file browsing channel closed early".to_owned()),
        Ok(Err(err)) => Err(format!(
            "Failed to read the remote file browsing response: {err}"
        )),
        Err(_) => Err("Timed out waiting for the remote file browsing response (10s)".to_owned()),
    }
}

fn parse_dir_listing_reply(reply: FileBrowserFrame) -> Result<FsDirectoryListing, String> {
    match reply {
        FileBrowserFrame::DirListing {
            path,
            parent,
            entries,
            error,
        } => {
            if let Some(err) = error {
                return Err(err);
            }
            Ok(FsDirectoryListing {
                path,
                parent,
                entries,
            })
        }
        other => Err(format!(
            "The remote file browsing service returned an unexpected response: {other:?}"
        )),
    }
}

fn push_quick_dir(
    entries: &mut Vec<RemoteFsEntry>,
    seen: &mut HashSet<String>,
    label: &str,
    dir: PathBuf,
) {
    if !dir.exists() {
        return;
    }
    let path_str = dir.to_string_lossy().into_owned();
    let key = if cfg!(windows) {
        path_str.to_ascii_lowercase()
    } else {
        path_str.clone()
    };
    if seen.insert(key) {
        entries.push(RemoteFsEntry {
            name: label.to_owned(),
            path: path_str,
            kind: RemoteFsEntryKind::Directory,
            size_bytes: 0,
            modified_unix_secs: 0,
        });
    }
}

fn entry_sort_rank(kind: RemoteFsEntryKind) -> u8 {
    match kind {
        RemoteFsEntryKind::Drive => 0,
        RemoteFsEntryKind::Directory => 1,
        RemoteFsEntryKind::File => 2,
    }
}
