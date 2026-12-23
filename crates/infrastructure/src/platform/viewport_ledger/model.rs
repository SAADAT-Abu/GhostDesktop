//! @author kongweiguang

use serde::{Deserialize, Serialize};

pub const LEDGER_SCHEMA_VERSION: u32 = 1;
pub const WINDOWS_DRIFT_THRESHOLD: i32 = 36;
pub const MACOS_DRIFT_THRESHOLD: i32 = 28;
pub const SWITCH_RESTORE_DEBOUNCE_MS: u64 = 1_500;
pub const DEFAULT_DISCONNECT_GRACE_MS: u64 = 15_000;
pub const MAX_DISCONNECT_GRACE_MS: u64 = 120_000;
pub const IMMEDIATE_RESTORE_GRACE_MS: u64 = 50;
pub const DEFAULT_HANDOFF_TTL_MS: u64 = 10_000;
pub const ZOOM_STEP_MIN: i32 = -4;
pub const ZOOM_STEP_MAX: i32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl WindowRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowState {
    pub pid: u32,
    pub rect: WindowRect,
    pub maximized: bool,
    pub minimized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnerKind {
    UserWorker,
    HostService,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerOwner {
    pub kind: OwnerKind,
    pub instance: String,
}

impl LedgerOwner {
    pub fn new(kind: OwnerKind, instance: impl Into<String>) -> Self {
        Self {
            kind,
            instance: instance.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffMark {
    pub from: LedgerOwner,
    pub to: OwnerKind,
    pub deadline_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedWindowRecord {
    #[serde(default)]
    pub app_identity: Option<(u64, String)>,
    pub window_id: u64,
    pub pid: u32,
    pub original_rect: WindowRect,
    pub was_maximized: bool,
    pub was_minimized: bool,
    pub applied_zoom_steps: i32,
    pub placed_width: i32,
    pub placed_height: i32,
    #[serde(default)]
    pub placed_x: i32,
    #[serde(default)]
    pub placed_y: i32,
    #[serde(default)]
    pub has_placed_position: bool,
    pub has_placed_geometry: bool,
    pub user_overridden: bool,
    pub recorded_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerFile {
    pub schema_version: u32,
    pub owner: LedgerOwner,
    pub epoch: u64,
    pub handoff: Option<HandoffMark>,
    pub updated_at_ms: u64,
    pub records: Vec<PlacedWindowRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerConfig {
    pub drift_threshold: i32,
    pub switch_debounce_ms: u64,
    pub default_grace_ms: u64,
}

impl LedgerConfig {
    pub const fn for_windows() -> Self {
        Self {
            drift_threshold: WINDOWS_DRIFT_THRESHOLD,
            switch_debounce_ms: SWITCH_RESTORE_DEBOUNCE_MS,
            default_grace_ms: DEFAULT_DISCONNECT_GRACE_MS,
        }
    }

    pub const fn for_macos() -> Self {
        Self {
            drift_threshold: MACOS_DRIFT_THRESHOLD,
            switch_debounce_ms: SWITCH_RESTORE_DEBOUNCE_MS,
            default_grace_ms: DEFAULT_DISCONNECT_GRACE_MS,
        }
    }

    pub const fn for_current_platform() -> Self {
        if cfg!(target_os = "macos") {
            Self::for_macos()
        } else {
            Self::for_windows()
        }
    }
}

pub fn exceeds_drift(record: &PlacedWindowRecord, live: WindowRect, threshold: i32) -> bool {
    let limit = threshold.max(0) as u32;
    record.has_placed_geometry
        && (live.width.abs_diff(record.placed_width) > limit
            || live.height.abs_diff(record.placed_height) > limit
            || (record.has_placed_position
                && (live.x.abs_diff(record.placed_x) > limit
                    || live.y.abs_diff(record.placed_y) > limit)))
}
