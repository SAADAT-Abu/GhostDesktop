//! @author kongweiguang

use std::collections::HashSet;

use chrono::{DateTime, Local};

use crate::bridge::{FsDirectoryListing, RemoteFsEntry, RemoteFsEntryKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum FilePaneSide {
    Local,
    Remote,
}

impl FilePaneSide {
    pub const fn id_prefix(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FilePaneState {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub history: Vec<String>,
    pub entries: Vec<RemoteFsEntry>,
    pub selected_paths: HashSet<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub creating_folder: bool,
    pub creating_folder_busy: bool,
    pub nav_generation: u64,
}

impl FilePaneState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_at_root(&self) -> bool {
        self.current_path.is_empty()
    }

    pub fn can_go_back(&self) -> bool {
        !self.history.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        !self.is_at_root()
    }

    pub fn begin_navigation(&mut self) -> u64 {
        self.nav_generation = self.nav_generation.saturating_add(1);
        self.loading = true;
        self.error = None;
        self.nav_generation
    }

    pub fn apply_listing_for_generation(
        &mut self,
        req_gen: u64,
        listing: FsDirectoryListing,
        push_history: bool,
    ) -> bool {
        if req_gen != self.nav_generation {
            return false;
        }
        self.apply_listing(listing, push_history);
        true
    }

    pub fn apply_error_for_generation(&mut self, req_gen: u64, err: String) -> bool {
        if req_gen != self.nav_generation {
            return false;
        }
        self.loading = false;
        self.error = Some(err);
        true
    }

    pub fn apply_listing(&mut self, listing: FsDirectoryListing, push_history: bool) {
        let path_changed = listing.path != self.current_path;
        if push_history && path_changed {
            self.history.push(self.current_path.clone());
            if self.history.len() > 64 {
                let excess = self.history.len() - 64;
                self.history.drain(..excess);
            }
        }
        self.current_path = listing.path;
        self.parent_path = listing.parent;
        self.entries = listing.entries;
        self.loading = false;
        self.error = None;
        if path_changed {
            self.selected_paths.clear();
            self.creating_folder = false;
            self.creating_folder_busy = false;
        } else {
            let valid: HashSet<&str> = self.entries.iter().map(|e| e.path.as_str()).collect();
            self.selected_paths
                .retain(|path| valid.contains(path.as_str()));
        }
    }

    pub fn pop_back_target(&mut self) -> Option<String> {
        self.history.pop()
    }

    pub fn up_target(&self) -> Option<String> {
        if self.is_at_root() {
            return None;
        }
        Some(self.parent_path.clone().unwrap_or_default())
    }

    pub fn toggle_select(&mut self, path: &str) {
        if !self.selected_paths.remove(path) {
            self.selected_paths.insert(path.to_owned());
        }
    }

    pub fn select_only(&mut self, path: &str) {
        self.selected_paths.clear();
        self.selected_paths.insert(path.to_owned());
    }

    pub fn all_selected(&self) -> bool {
        let selectable = self.selectable_count();
        selectable > 0 && self.selected_paths.len() == selectable
    }

    pub fn toggle_select_all(&mut self) {
        if self.all_selected() {
            self.selected_paths.clear();
        } else {
            self.selected_paths = self
                .entries
                .iter()
                .filter(|entry| entry.kind != RemoteFsEntryKind::Drive)
                .map(|entry| entry.path.clone())
                .collect();
        }
    }

    pub fn selectable_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.kind != RemoteFsEntryKind::Drive)
            .count()
    }

    pub fn selected_list(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| self.selected_paths.contains(&entry.path))
            .map(|entry| entry.path.clone())
            .collect()
    }

    pub fn can_send_to(&self, target_pane: &FilePaneState) -> bool {
        !self.selected_paths.is_empty() && !target_pane.is_at_root()
    }
}

pub fn format_entry_size(entry: &RemoteFsEntry) -> String {
    match entry.kind {
        RemoteFsEntryKind::Drive | RemoteFsEntryKind::Directory => "--".to_owned(),
        RemoteFsEntryKind::File => format_bytes(entry.size_bytes),
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    let val = bytes as f64;
    if val >= GIB {
        format!("{:.2} GB", val / GIB)
    } else if val >= MIB {
        format!("{:.1} MB", val / MIB)
    } else if val >= KIB {
        format!("{:.0} KB", val / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_throughput(bytes_per_sec: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    let bps = bytes_per_sec as f64;
    if bps >= MIB {
        format!("{:.1} MB/s", bps / MIB)
    } else if bps >= KIB {
        format!("{:.0} KB/s", bps / KIB)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

pub fn format_modified_time(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "--".to_owned();
    }
    DateTime::from_timestamp(unix_secs, 0)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "--".to_owned())
}

pub fn format_entry_kind(entry: &RemoteFsEntry) -> String {
    match entry.kind {
        RemoteFsEntryKind::Drive => "Local disk".to_owned(),
        RemoteFsEntryKind::Directory => "Folder".to_owned(),
        RemoteFsEntryKind::File => entry
            .name
            .rsplit_once('.')
            .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty() && ext.len() <= 8)
            .map(|(_, ext)| format!("{} file", ext.to_ascii_uppercase()))
            .unwrap_or_else(|| "File".to_owned()),
    }
}

pub fn display_path_label(current_path: &str) -> String {
    if current_path.is_empty() {
        "This PC".to_owned()
    } else {
        current_path.to_owned()
    }
}

pub fn format_transfer_eta(remaining_bytes: u64, throughput_bytes_per_sec: u64) -> Option<String> {
    if remaining_bytes == 0 || throughput_bytes_per_sec == 0 {
        return None;
    }
    let secs = remaining_bytes.div_ceil(throughput_bytes_per_sec);
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        Some(format!("{h}h {m:02}m left"))
    } else if secs >= 60 {
        let m = secs / 60;
        let s = secs % 60;
        Some(format!("{m}m {s:02}s left"))
    } else {
        Some(format!("{secs}s left"))
    }
}
