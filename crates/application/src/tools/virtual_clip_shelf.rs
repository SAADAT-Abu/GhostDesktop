//! Sender-side local virtual file clipboard authorization shelf (`VirtualClipboardShelf`).
//!
//! Design and constraints:
//! - keeps directory tree snapshots from the last `MAX_VIRTUAL_CLIP_SHELF_SLOTS` (4) copies, so a
//!   new copy while pasting a large file does not interrupt the previous stream,
//!   while strictly limiting the peer to pulling only ordinary file paths this machine explicitly
//!   offered;
//! - when the peer issues a `StreamRangeRequest`, `symlink_metadata` reverifies non-symlink and
//!   regular file identity before opening the source file, preventing TOCTOU symlink swaps from
//!   escalating access.
//!
//! @author kongweiguang

use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use crate::{
    error::AppError,
    tools::virtual_clip_tree::{
        VIRTUAL_CLIP_ENUM_BUDGET, VirtualClipboardTreeSnapshot,
        enumerate_virtual_clipboard_tree_with_budget,
    },
};

/// Cap on history batches kept by the local clipboard shelf (the last 4 copies, so copying again
/// while pasting does not interrupt the previous stream).
pub const MAX_VIRTUAL_CLIP_SHELF_SLOTS: usize = 4;

#[derive(Clone, Debug)]
pub struct PreparedVirtualClipboardOffer {
    paths: Vec<PathBuf>,
    snapshot: VirtualClipboardTreeSnapshot,
}

impl PreparedVirtualClipboardOffer {
    pub fn is_empty(&self) -> bool {
        self.snapshot.top_items.is_empty() && self.snapshot.entries.is_empty()
    }
}

struct ShelfEntries {
    committed: VecDeque<(Vec<PathBuf>, VirtualClipboardTreeSnapshot)>,
    pending: Vec<(Vec<PathBuf>, VirtualClipboardTreeSnapshot)>,
}

pub struct PendingOfferGuard<'a> {
    shelf: &'a VirtualClipboardShelf,
    offer_id: u64,
    active: bool,
}

impl PendingOfferGuard<'_> {
    #[must_use = "commit the cursor and last_offered_file_seq only when confirm returns true"]
    pub fn confirm(mut self) -> bool {
        self.active = false;
        self.shelf.confirm_offer(self.offer_id)
    }

    pub fn revoke(mut self) -> bool {
        self.active = false;
        self.shelf.revoke_offer(self.offer_id)
    }

    pub fn disarm(mut self) {
        self.active = false;
    }
}

impl Drop for PendingOfferGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.shelf.revoke_offer(self.offer_id);
        }
    }
}

/// Sender-side local virtual clipboard authorization shelf: records the last 4 copy snapshots, so
/// the peer cannot forge unoffered paths to read local files.
pub struct VirtualClipboardShelf {
    next_offer_id: AtomicU64,
    snapshots: StdMutex<ShelfEntries>,
}

impl Default for VirtualClipboardShelf {
    /// Builds a virtual clipboard authorization shelf with the default monotonically increasing
    /// `offer_id`.
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualClipboardShelf {
    /// Creates a virtual clipboard shelf with a monotonically increasing `offer_id`.
    pub fn new() -> Self {
        Self {
            next_offer_id: AtomicU64::new(1),
            snapshots: StdMutex::new(ShelfEntries {
                committed: VecDeque::with_capacity(MAX_VIRTUAL_CLIP_SHELF_SLOTS),
                pending: Vec::new(),
            }),
        }
    }

    pub fn prepare_offer_paths(&self, paths: &[PathBuf]) -> PreparedVirtualClipboardOffer {
        self.prepare_offer_paths_with_budget(paths, VIRTUAL_CLIP_ENUM_BUDGET)
    }

    pub fn prepare_offer_paths_with_budget(
        &self,
        paths: &[PathBuf],
        budget: Duration,
    ) -> PreparedVirtualClipboardOffer {
        let snapshot = enumerate_virtual_clipboard_tree_with_budget(0, paths, budget);
        PreparedVirtualClipboardOffer {
            paths: paths.to_vec(),
            snapshot,
        }
    }

    pub fn commit_prepared_offer(
        &self,
        mut prepared: PreparedVirtualClipboardOffer,
    ) -> VirtualClipboardTreeSnapshot {
        let mut guard = self.snapshots.lock().unwrap_or_else(|p| p.into_inner());
        let offer_id = self.next_offer_id.fetch_add(1, Ordering::Relaxed);
        prepared.snapshot.offer_id = offer_id;
        guard
            .pending
            .push((prepared.paths, prepared.snapshot.clone()));
        prepared.snapshot
    }

    #[must_use = "check the confirm_offer result: on failure the cursor must not be committed and the candidate is not active"]
    pub fn confirm_offer(&self, offer_id: u64) -> bool {
        let mut guard = self.snapshots.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pos) = guard
            .pending
            .iter()
            .position(|(_, snap)| snap.offer_id == offer_id)
        else {
            return false;
        };
        let entry = guard.pending.remove(pos);
        guard.committed.push_back(entry);
        while guard.committed.len() > MAX_VIRTUAL_CLIP_SHELF_SLOTS {
            guard.committed.pop_front();
        }
        true
    }

    pub fn guard_pending_offer(&self, offer_id: u64) -> PendingOfferGuard<'_> {
        PendingOfferGuard {
            shelf: self,
            offer_id,
            active: true,
        }
    }

    pub fn offer_paths(&self, paths: &[PathBuf]) -> VirtualClipboardTreeSnapshot {
        self.offer_paths_with_budget(paths, VIRTUAL_CLIP_ENUM_BUDGET)
    }

    pub fn offer_paths_with_budget(
        &self,
        paths: &[PathBuf],
        budget: Duration,
    ) -> VirtualClipboardTreeSnapshot {
        let prepared = self.prepare_offer_paths_with_budget(paths, budget);
        let snapshot = self.commit_prepared_offer(prepared);
        let _ = self.confirm_offer(snapshot.offer_id);
        snapshot
    }

    pub fn revoke_offer(&self, offer_id: u64) -> bool {
        let mut guard = self.snapshots.lock().unwrap_or_else(|p| p.into_inner());
        let pending_before = guard.pending.len();
        guard.pending.retain(|(_, snap)| snap.offer_id != offer_id);
        let committed_before = guard.committed.len();
        guard
            .committed
            .retain(|(_, snap)| snap.offer_id != offer_id);
        guard.pending.len() != pending_before || guard.committed.len() != committed_before
    }

    /// Clears the local shelf and returns a new withdrawal `offer_id` (used to send the `withdrawn
    /// = true` control message).
    pub fn clear_and_withdraw(&self) -> u64 {
        let mut guard = self.snapshots.lock().unwrap_or_else(|p| p.into_inner());
        guard.pending.clear();
        guard.committed.clear();
        self.next_offer_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Validates that the `remote_path` the peer asks to stream really is an offered regular file,
    /// and reverifies it is not a symlink right before opening (preventing TOCTOU swaps).
    pub fn authorize_stream_source(
        &self,
        requested_remote_path: &str,
    ) -> Result<PathBuf, AppError> {
        let trimmed = requested_remote_path.trim();
        if trimmed.is_empty() {
            return Err(AppError::PermissionDenied(
                "The virtual clipboard pull request path cannot be empty".to_owned(),
            ));
        }
        let matched = {
            let guard = self.snapshots.lock().unwrap_or_else(|p| p.into_inner());
            let find_in = |snap: &VirtualClipboardTreeSnapshot| {
                snap.entries
                    .iter()
                    .find(|e| !e.is_dir && e.remote_path == trimmed)
                    .map(|e| PathBuf::from(&e.remote_path))
            };
            guard
                .pending
                .iter()
                .rev()
                .find_map(|(_, snap)| find_in(snap))
                .or_else(|| {
                    guard
                        .committed
                        .iter()
                        .rev()
                        .find_map(|(_, snap)| find_in(snap))
                })
        }
        .ok_or_else(|| {
            AppError::PermissionDenied(format!(
                "The requested file is not within the currently offered clipboard scope: {trimmed}"
            ))
        })?;

        let meta = fs::symlink_metadata(&matched).map_err(|err| {
            AppError::NotFound(format!(
                "Cannot access the offered clipboard source file {trimmed}: {err}"
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(AppError::PermissionDenied(format!(
                "Refusing to pull a symlink or non-regular file: {trimmed}"
            )));
        }
        Ok(matched)
    }
}
