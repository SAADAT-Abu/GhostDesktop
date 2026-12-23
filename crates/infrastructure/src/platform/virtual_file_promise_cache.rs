//! @author kongweiguang

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};

use uuid::Uuid;

use crate::platform::virtual_file_source::{
    DEFAULT_VIRTUAL_FILE_CHUNK_BYTES, SequentialVirtualFileStream, VirtualFileChunkSource,
    VirtualFileDescriptor, VirtualFileError, WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT,
    record_virtual_clipboard_sequence, sanitize_virtual_relative_descriptor_path,
};

pub const MAC_PASTEBOARD_FILE_URL_UTI: &str = "public.file-url";
pub const MAC_PASTEBOARD_TRANSIENT_UTI: &str = "org.nspasteboard.TransientType";
pub const MAC_PASTEBOARD_ORIGIN_UTI: &str = WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteboardPromiseTreeEntry {
    pub relative_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_unix_secs: Option<u64>,
    pub source_file_index: Option<usize>,
}

struct CachedOfferState {
    offer_id: u64,
    top_names: Vec<String>,
    entries: Vec<PasteboardPromiseTreeEntry>,
    source: Arc<dyn VirtualFileChunkSource>,
    staged_top_paths: Option<Vec<PathBuf>>,
    offer_dir: PathBuf,
}

pub struct PasteboardPromiseStageCache {
    stage_root: PathBuf,
    own_change_count: AtomicI64,
    cancelled: Arc<AtomicBool>,
    active: Mutex<Option<CachedOfferState>>,
}

impl PasteboardPromiseStageCache {
    pub fn new(stage_root: PathBuf) -> Self {
        Self {
            stage_root,
            own_change_count: AtomicI64::new(-1),
            cancelled: Arc::new(AtomicBool::new(false)),
            active: Mutex::new(None),
        }
    }

    pub fn declared_pasteboard_types() -> [&'static str; 3] {
        [
            MAC_PASTEBOARD_FILE_URL_UTI,
            MAC_PASTEBOARD_TRANSIENT_UTI,
            MAC_PASTEBOARD_ORIGIN_UTI,
        ]
    }

    pub fn record_own_change_count(&self, change_count: i64) {
        self.own_change_count.store(change_count, Ordering::Release);
        if change_count > 0 {
            record_virtual_clipboard_sequence(change_count as u64);
        }
    }

    pub fn own_change_count(&self) -> i64 {
        self.own_change_count.load(Ordering::Acquire)
    }

    pub fn should_suppress_change_count(&self, observed_change_count: i64) -> bool {
        let own = self.own_change_count.load(Ordering::Acquire);
        own >= 0 && own == observed_change_count
    }

    pub fn install_offer(
        &self,
        offer_id: u64,
        top_names: Vec<String>,
        entries: Vec<PasteboardPromiseTreeEntry>,
        source: Arc<dyn VirtualFileChunkSource>,
    ) -> Result<usize, VirtualFileError> {
        let mut clean_tops = Vec::with_capacity(top_names.len());
        for name in top_names {
            let safe = sanitize_virtual_relative_descriptor_path(&name, '/')?;
            if safe.contains('/') {
                return Err(VirtualFileError::InvalidFileName {
                    raw: name,
                    reason: "Top-level promise entry names cannot contain path separators"
                        .to_owned(),
                });
            }
            clean_tops.push(safe);
        }

        let mut clean_entries = Vec::with_capacity(entries.len());
        for mut item in entries {
            item.relative_path =
                sanitize_virtual_relative_descriptor_path(&item.relative_path, '/')?;
            clean_entries.push(item);
        }

        self.cancelled.store(false, Ordering::Release);
        let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(prev) = guard.take()
            && prev.offer_id != offer_id
        {
            let _ = fs::remove_dir_all(&prev.offer_dir);
        }
        let offer_dir = self.stage_root.join(format!("offer-{offer_id}"));
        let count = clean_tops.len();
        *guard = Some(CachedOfferState {
            offer_id,
            top_names: clean_tops,
            entries: clean_entries,
            source,
            staged_top_paths: None,
            offer_dir,
        });
        Ok(count)
    }

    pub fn fulfill_offer(&self, offer_id: u64) -> Result<Vec<PathBuf>, VirtualFileError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(VirtualFileError::Cancelled { file_index: 0 });
        }

        let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        let state = guard
            .as_mut()
            .ok_or_else(|| VirtualFileError::Disconnected {
                file_index: 0,
                reason: "There is no active remote clipboard file promise".to_owned(),
            })?;
        if state.offer_id != offer_id {
            return Err(VirtualFileError::Disconnected {
                file_index: 0,
                reason: format!(
                    "The remote clipboard offer was updated (requested {offer_id}, current {})",
                    state.offer_id
                ),
            });
        }

        if let Some(ref cached) = state.staged_top_paths
            && !cached.is_empty()
            && cached.iter().all(|p| fs::symlink_metadata(p).is_ok())
        {
            return Ok(cached.clone());
        }

        if state.offer_dir.exists() {
            let _ = fs::remove_dir_all(&state.offer_dir);
        }
        fs::create_dir_all(&state.offer_dir).map_err(|err| VirtualFileError::LocalIo {
            context: "create_mac_promise_stage_dir",
            reason: err.to_string(),
        })?;

        for entry in &state.entries {
            if self.cancelled.load(Ordering::Acquire) {
                let _ = fs::remove_dir_all(&state.offer_dir);
                return Err(VirtualFileError::Cancelled {
                    file_index: entry.source_file_index.unwrap_or(0),
                });
            }
            let target_path = join_relative_under(&state.offer_dir, &entry.relative_path)?;
            if entry.is_dir {
                fs::create_dir_all(&target_path).map_err(|err| VirtualFileError::LocalIo {
                    context: "create_mac_promise_subdir",
                    reason: err.to_string(),
                })?;
                continue;
            }
            let file_index = entry
                .source_file_index
                .ok_or(VirtualFileError::InvalidFileIndex {
                    file_index: 0,
                    total_files: state.entries.len(),
                })?;
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent).map_err(|err| VirtualFileError::LocalIo {
                    context: "create_mac_promise_parent",
                    reason: err.to_string(),
                })?;
            }
            if let Err(err) = stream_entry_to_target(
                &target_path,
                file_index,
                entry.size_bytes,
                entry.modified_unix_secs,
                Arc::clone(&state.source),
                &self.cancelled,
            ) {
                let _ = fs::remove_dir_all(&state.offer_dir);
                return Err(err);
            }
        }

        let top_paths: Vec<PathBuf> = state
            .top_names
            .iter()
            .map(|name| state.offer_dir.join(name))
            .collect();
        state.staged_top_paths = Some(top_paths.clone());
        Ok(top_paths)
    }

    pub fn withdraw_current(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.own_change_count.store(-1, Ordering::Release);
        let prev = self.active.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(st) = prev {
            for entry in &st.entries {
                if let Some(idx) = entry.source_file_index {
                    st.source.cancel(idx);
                }
            }
            let _ = fs::remove_dir_all(&st.offer_dir);
        }
    }

    pub fn cleanup_session_all(&self) {
        self.withdraw_current();
        let _ = fs::remove_dir_all(&self.stage_root);
    }
}

impl Drop for PasteboardPromiseStageCache {
    fn drop(&mut self) {
        self.cleanup_session_all();
    }
}

fn join_relative_under(base: &Path, clean_rel: &str) -> Result<PathBuf, VirtualFileError> {
    let mut out = base.to_path_buf();
    for seg in clean_rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(VirtualFileError::InvalidFileName {
                raw: clean_rel.to_owned(),
                reason: "Staging refused an illegal relative segment".to_owned(),
            });
        }
        out.push(seg);
    }
    if !out.starts_with(base) {
        return Err(VirtualFileError::InvalidFileName {
            raw: clean_rel.to_owned(),
            reason: "The staging path escapes the root directory".to_owned(),
        });
    }
    Ok(out)
}

fn stream_entry_to_target(
    final_path: &Path,
    file_index: usize,
    size_bytes: u64,
    modified_unix_secs: Option<u64>,
    source: Arc<dyn VirtualFileChunkSource>,
    cancel_flag: &AtomicBool,
) -> Result<(), VirtualFileError> {
    let parent = final_path.parent().ok_or(VirtualFileError::LocalIo {
        context: "mac_promise_target_parent",
        reason: "Missing parent directory".to_owned(),
    })?;
    let leaf = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.bin");
    let mut desc = VirtualFileDescriptor::new(leaf, size_bytes)?;
    if let Some(ts) = modified_unix_secs {
        desc = desc.with_modified_unix_secs(ts);
    }
    let mut stream = SequentialVirtualFileStream::new(file_index, desc, source);
    let part_path = parent.join(format!(".ghostdesk-pb-{}.part", Uuid::new_v4().simple()));
    let mut part_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .map_err(|err| VirtualFileError::LocalIo {
            context: "open_mac_promise_part",
            reason: err.to_string(),
        })?;

    let mut buf = vec![0u8; DEFAULT_VIRTUAL_FILE_CHUNK_BYTES];
    let write_res = (|| -> Result<(), VirtualFileError> {
        loop {
            if cancel_flag.load(Ordering::Acquire) {
                stream.cancel();
                return Err(VirtualFileError::Cancelled { file_index });
            }
            let n = stream.read_into(&mut buf)?;
            if n == 0 {
                break;
            }
            part_file
                .write_all(&buf[..n])
                .map_err(|err| VirtualFileError::LocalIo {
                    context: "write_mac_promise_part",
                    reason: err.to_string(),
                })?;
        }
        part_file.flush().map_err(|err| VirtualFileError::LocalIo {
            context: "flush_mac_promise_part",
            reason: err.to_string(),
        })?;
        Ok(())
    })();

    drop(part_file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&part_path, final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(VirtualFileError::LocalIo {
            context: "rename_mac_promise_part",
            reason: err.to_string(),
        });
    }
    Ok(())
}
