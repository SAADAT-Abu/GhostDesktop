//! Pure policy for moving the Windows "being controlled" capsule out of the way during a session:
//! - handles the cooldown (`1200ms`), the leave gate against bouncing, and duplicate pending requests;
//! - signals `request_avoidance` only when an injected remote move hits the capsule and there is no local interaction; never writes to disk.
//!
//! @author kongweiguang

use super::controlled_banner_geometry::{BannerScreenRect, point_in_rect, rects_overlap};

/// Shortest time between two automatic moves (milliseconds).
pub(crate) const AVOIDANCE_COOLDOWN_MS: u64 = 1_200;

/// Temporary avoidance state of one capsule window (in memory only, cleared on disconnect or destroy).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AvoidanceTracker {
    /// Monotonic time when the last move finished or was given up (milliseconds).
    last_triggered_at_ms: Option<u64>,
    /// Whether to wait until the pointer leaves the old spot after a move, so it does not bounce once the cooldown ends.
    awaiting_pointer_exit: bool,
    /// The window's physical rectangle when the move started, to tell whether it has left that spot.
    avoided_from_rect: Option<BannerScreenRect>,
    /// Whether a delayed move has been posted to the window thread but has not run yet.
    pending_request: bool,
}

impl AvoidanceTracker {
    /// Clears all temporary state (called when the last controlling session ends or the window is rebuilt).
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// After a local drag the window is where the user wants it: release the old spot's lock but keep the cooldown, so it does not jump at once.
    pub(crate) fn note_local_drag_committed(&mut self) {
        self.awaiting_pointer_exit = false;
        self.avoided_from_rect = None;
        self.pending_request = false;
    }

    /// Whether a delayed move is waiting to run.
    pub(crate) fn has_pending_request(&self) -> bool {
        self.pending_request
    }

    /// Cancels a pending move that has not run (such as when a local press or drag takes over, or a check fails).
    pub(crate) fn cancel_pending(&mut self) {
        self.pending_request = false;
    }

    /// Marks a delayed move as done, whether it moved or had no room: starts the cooldown and locks the spot.
    pub(crate) fn finish_attempt(&mut self, now_ms: u64, from_rect: BannerScreenRect) {
        self.pending_request = false;
        self.last_triggered_at_ms = Some(now_ms);
        self.awaiting_pointer_exit = true;
        self.avoided_from_rect = Some(from_rect);
    }

    /// Decides from a tagged move event's physical pointer and the window rectangle whether to request a new move.
    /// The caller must have checked that there is no local press, drag, permission, capture protection or active capture.
    pub(crate) fn evaluate_tagged_move(
        &mut self,
        cursor_screen: (i32, i32),
        window_rect: Option<BannerScreenRect>,
        now_ms: u64,
    ) -> bool {
        let Some(rect) = window_rect else {
            return false;
        };
        if !point_in_rect(cursor_screen, rect) {
            self.awaiting_pointer_exit = false;
            return false;
        }
        if self.awaiting_pointer_exit {
            // If the window has left its old spot (no overlap), the pointer has caught up with the new one: release the lock and leave it to the cooldown.
            // Inside the same area it stays locked, so it does not bounce even after 1200ms.
            let moved_away = self
                .avoided_from_rect
                .is_some_and(|old| !rects_overlap(old, rect));
            if !moved_away {
                return false;
            }
            self.awaiting_pointer_exit = false;
        }
        if self.pending_request {
            return false;
        }
        let cooldown_ready = match self.last_triggered_at_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= AVOIDANCE_COOLDOWN_MS,
        };
        if !cooldown_ready {
            return false;
        }
        self.pending_request = true;
        true
    }
}
