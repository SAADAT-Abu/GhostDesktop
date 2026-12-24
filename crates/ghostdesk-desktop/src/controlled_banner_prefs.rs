//! Separate persistent preferences of the floating "being controlled" capsule (`controlled_banner_prefs.json`):
//! - fully decoupled from `ui_preferences.json` / `UiExtraPreferences`, so saving settings and syncing permissions cannot overwrite each other;
//! - uses `0..=10000` fixed-point `u16` ratio anchors, which keeps `Eq` and rules out NaN/Inf;
//! - reads field by field with fallbacks, and `save_collapsed` / `save_anchor` write atomically without overwriting each other.
//!
//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::desktop_prefs::write_raw_atomic;

/// File name of the capsule preferences (in the same config root as `desktop_prefs.rs`).
pub const CONTROLLED_BANNER_PREFS_FILE: &str = "controlled_banner_prefs.json";
/// Upper limit of the fixed-point anchor ratio (stands for 100.00%).
pub const BANNER_ANCHOR_SCALE: u16 = 10_000;

/// Fixed-point screen anchor: where the capsule's top-left corner sits within its possible travel in the work area (`0..=10000`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ControlledBannerAnchor {
    pub x_ratio: u16,
    pub y_ratio: u16,
}

impl ControlledBannerAnchor {
    /// Checks that both axis ratios are in range.
    pub fn is_valid(self) -> bool {
        self.x_ratio <= BANNER_ANCHOR_SCALE && self.y_ratio <= BANNER_ANCHOR_SCALE
    }
}

/// Snapshot of the persisted capsule preferences.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ControlledBannerPrefs {
    pub collapsed: bool,
    pub anchor: Option<ControlledBannerAnchor>,
}

/// Internal state with a revision per field, so an old value never overwrites a newer one when async writes arrive out of order.
#[derive(Debug, Default)]
struct StoreState {
    prefs: ControlledBannerPrefs,
    collapsed_seq: u64,
    anchor_seq: u64,
}

/// Thread-safe capsule preference store. Never call the synchronous write methods from a Win32 subclass callback.
pub struct ControlledBannerPrefsStore {
    path: PathBuf,
    state: Mutex<StoreState>,
    next_collapsed_seq: AtomicU64,
    next_anchor_seq: AtomicU64,
}

impl ControlledBannerPrefsStore {
    /// Loads `controlled_banner_prefs.json` from the given config root; a missing file means defaults, a damaged one also logs a warning.
    pub fn load(root_dir: &Path) -> Self {
        let path = root_dir.join(CONTROLLED_BANNER_PREFS_FILE);
        let prefs = load_prefs_from_file(&path);
        Self {
            path,
            state: Mutex::new(StoreState {
                prefs,
                collapsed_seq: 0,
                anchor_seq: 0,
            }),
            next_collapsed_seq: AtomicU64::new(0),
            next_anchor_seq: AtomicU64::new(0),
        }
    }

    /// Returns the current in-memory preferences.
    pub fn snapshot(&self) -> ControlledBannerPrefs {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).prefs
    }

    /// Returns the path of the JSON file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically saves only the collapsed state and never touches an existing anchor.
    pub fn save_collapsed(&self, collapsed: bool) -> Result<(), String> {
        let seq = self.next_collapsed_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.save_collapsed_with_seq(collapsed, seq)
    }

    /// Atomically saves only the anchor and never touches `collapsed`; an anchor out of range is refused.
    pub fn save_anchor(&self, anchor: ControlledBannerAnchor) -> Result<(), String> {
        let seq = self.next_anchor_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.save_anchor_with_seq(anchor, seq)
    }

    /// Reserves a write number for `collapsed`, so the background queue can drop outdated writes.
    pub fn alloc_collapsed_seq(&self) -> u64 {
        self.next_collapsed_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Reserves a write number for `anchor`, so the background queue can drop outdated writes.
    pub fn alloc_anchor_seq(&self) -> u64 {
        self.next_anchor_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Updates and writes `collapsed` only if `seq` is not older than the committed revision, so concurrent tasks cannot roll it back.
    pub fn save_collapsed_with_seq(&self, collapsed: bool, seq: u64) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if seq < guard.collapsed_seq {
            return Ok(());
        }
        let mut next = guard.prefs;
        next.collapsed = collapsed;
        persist_prefs_atomic(&self.path, &next)?;
        guard.prefs = next;
        guard.collapsed_seq = seq;
        Ok(())
    }

    /// Updates and writes `anchor` only if it is valid and `seq` is not older than the committed revision.
    pub fn save_anchor_with_seq(
        &self,
        anchor: ControlledBannerAnchor,
        seq: u64,
    ) -> Result<(), String> {
        if !anchor.is_valid() {
            return Err(format!(
                "Capsule anchor ratio out of range: x_ratio={}, y_ratio={} (allowed: 0..={BANNER_ANCHOR_SCALE})",
                anchor.x_ratio, anchor.y_ratio
            ));
        }
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if seq < guard.anchor_seq {
            return Ok(());
        }
        let mut next = guard.prefs;
        next.anchor = Some(anchor);
        persist_prefs_atomic(&self.path, &next)?;
        guard.prefs = next;
        guard.anchor_seq = seq;
        Ok(())
    }
}

/// Reads the capsule preferences leniently: a bad field falls back on its own and leaves the others intact.
fn load_prefs_from_file(path: &Path) -> ControlledBannerPrefs {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ControlledBannerPrefs::default();
        }
        Err(err) => {
            warn!("Could not read the capsule preferences, using defaults: {err}");
            return ControlledBannerPrefs::default();
        }
    };
    parse_controlled_banner_prefs_bytes(&bytes)
}

/// Parses the JSON bytes leniently, field by field:
/// - if `anchor` is missing, has the wrong type or an axis above `10000`, only `anchor` becomes `None` and `collapsed` is kept;
/// - if `collapsed` has the wrong type, only `collapsed` becomes `false` and a valid `anchor` is kept;
/// - if the JSON is broken or its root is not an object, defaults are used and a warning is logged.
pub fn parse_controlled_banner_prefs_bytes(bytes: &[u8]) -> ControlledBannerPrefs {
    let value: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(err) => {
            warn!("Could not parse the capsule preferences, using defaults: {err}");
            return ControlledBannerPrefs::default();
        }
    };
    let Some(obj) = value.as_object() else {
        warn!("The root of the capsule preferences is not a JSON object, using defaults");
        return ControlledBannerPrefs::default();
    };
    let collapsed = match obj.get("collapsed") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            warn!("The capsule preference `collapsed` has the wrong type, using false for it");
            false
        }
    };
    let anchor = match obj.get("anchor") {
        None | Some(Value::Null) => None,
        Some(raw_anchor) => parse_anchor_value(raw_anchor),
    };
    ControlledBannerPrefs { collapsed, anchor }
}

/// Parses and checks the `anchor` field; a missing, non-integer or out-of-range value becomes `None`.
fn parse_anchor_value(value: &Value) -> Option<ControlledBannerAnchor> {
    let Some(obj) = value.as_object() else {
        warn!("The capsule preference `anchor` has the wrong type, using the default position");
        return None;
    };
    let x = obj.get("x_ratio").and_then(Value::as_u64);
    let y = obj.get("y_ratio").and_then(Value::as_u64);
    let (Some(x), Some(y)) = (x, y) else {
        warn!(
            "The capsule preference `anchor` has no valid integer coordinates, using the default position"
        );
        return None;
    };
    let max = u64::from(BANNER_ANCHOR_SCALE);
    if x > max || y > max {
        warn!(
            "The capsule preference `anchor` is outside 0..={BANNER_ANCHOR_SCALE}, using the default position"
        );
        return None;
    }
    Some(ControlledBannerAnchor {
        x_ratio: x as u16,
        y_ratio: y as u16,
    })
}

/// Writes the capsule preferences as readable JSON through the shared same-directory atomic replace.
fn persist_prefs_atomic(path: &Path, prefs: &ControlledBannerPrefs) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(prefs)
        .map_err(|err| format!("Could not serialize the capsule preferences: {err}"))?;
    write_raw_atomic(path, &bytes)
}
