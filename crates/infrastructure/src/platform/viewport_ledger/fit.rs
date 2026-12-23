//! @author kongweiguang

use super::{
    ViewportLedger,
    backend::WindowFitBackend,
    model::{
        PlacedWindowRecord, WindowRect, WindowState, ZOOM_STEP_MAX, ZOOM_STEP_MIN, exceeds_drift,
    },
};
use crate::error::InfraError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FitRequest {
    pub window_id: u64,
    pub target: WindowRect,
    pub zoom_steps: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitOutcome {
    Fitted { settled: WindowRect },
    YieldedToUser,
    WindowGone,
}

impl ViewportLedger {
    pub fn fit_window(
        &mut self,
        backend: &dyn WindowFitBackend,
        request: &FitRequest,
        now_ms: u64,
    ) -> Result<FitOutcome, InfraError> {
        self.guard_mutation()?;
        let id = request.window_id;
        self.ensure_current_owner()?;
        let Some(state) = backend.window_state(id)? else {
            return Ok(FitOutcome::WindowGone);
        };

        self.grace_deadline_ms = None;
        self.app_restore = None;
        self.app_restore_exhausted = false;
        self.pending_switch.remove(&id);
        self.active_target = Some(id);

        if self.records.contains_key(&id) {
            self.detect_drift(id, &state, now_ms)?;
        } else {
            self.write_ahead_new_record(backend, id, &state, now_ms)?;
        }
        if self.records.get(&id).is_some_and(|r| r.user_overridden) {
            return Ok(FitOutcome::YieldedToUser);
        }

        let settled = self.place_geometry(backend, id, request.target, now_ms)?;
        if let Some(desired) = request.zoom_steps {
            self.apply_zoom(backend, id, desired, now_ms)?;
        }
        Ok(FitOutcome::Fitted { settled })
    }

    fn detect_drift(
        &mut self,
        id: u64,
        state: &WindowState,
        now_ms: u64,
    ) -> Result<(), InfraError> {
        let threshold = self.config.drift_threshold;
        let Some(record) = self.records.get_mut(&id) else {
            return Ok(());
        };
        if record.user_overridden || state.minimized || record.pid != 0 && record.pid != state.pid {
            return Ok(());
        }
        if exceeds_drift(record, state.rect, threshold) {
            record.user_overridden = true;
            record.updated_at_ms = now_ms;
            self.persist(now_ms)?;
        }
        Ok(())
    }

    fn write_ahead_new_record(
        &mut self,
        backend: &dyn WindowFitBackend,
        id: u64,
        state: &WindowState,
        now_ms: u64,
    ) -> Result<(), InfraError> {
        let record = PlacedWindowRecord {
            app_identity: self.pending_identity.clone(),
            window_id: id,
            pid: state.pid,
            original_rect: state.rect,
            was_maximized: state.maximized,
            was_minimized: state.minimized,
            applied_zoom_steps: 0,
            placed_x: state.rect.x,
            placed_y: state.rect.y,
            has_placed_position: false,
            placed_width: state.rect.width,
            placed_height: state.rect.height,
            has_placed_geometry: false,
            user_overridden: false,
            recorded_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        self.records.insert(id, record);
        if let Err(error) = self.persist(now_ms) {
            self.records.remove(&id);
            return Err(error);
        }
        if state.maximized || state.minimized {
            backend.restore_normal(id)?;
            if let Some(normal) = backend.window_state(id)?
                && !normal.maximized
                && !normal.minimized
                && normal.rect.width > 0
                && normal.rect.height > 0
                && let Some(record) = self.records.get_mut(&id)
            {
                record.original_rect = normal.rect;
                record.placed_x = normal.rect.x;
                record.placed_y = normal.rect.y;
                record.placed_width = normal.rect.width;
                record.placed_height = normal.rect.height;
                record.updated_at_ms = now_ms;
                self.persist(now_ms)?;
            }
        }
        Ok(())
    }

    fn place_geometry(
        &mut self,
        backend: &dyn WindowFitBackend,
        id: u64,
        target: WindowRect,
        now_ms: u64,
    ) -> Result<WindowRect, InfraError> {
        let previous = self.records.get(&id).cloned();
        if let Some(record) = self.records.get_mut(&id) {
            record.placed_x = target.x;
            record.placed_y = target.y;
            record.has_placed_position = true;
            record.placed_width = target.width;
            record.placed_height = target.height;
            record.has_placed_geometry = true;
            record.updated_at_ms = now_ms;
        }
        if let Err(error) = self.persist(now_ms) {
            self.rollback(id, previous, now_ms, false);
            return Err(error);
        }
        if let Err(error) = backend.set_rect(id, target) {
            self.rollback(id, previous, now_ms, true);
            return Err(error);
        }
        let settled = backend.window_state(id)?.map_or(target, |state| state.rect);
        if let Some(record) = self.records.get_mut(&id) {
            record.placed_x = settled.x;
            record.placed_y = settled.y;
            record.placed_width = settled.width;
            record.placed_height = settled.height;
            record.updated_at_ms = now_ms;
        }
        self.persist(now_ms)?;
        Ok(settled)
    }

    fn apply_zoom(
        &mut self,
        backend: &dyn WindowFitBackend,
        id: u64,
        desired: i32,
        now_ms: u64,
    ) -> Result<(), InfraError> {
        let desired = desired.clamp(ZOOM_STEP_MIN, ZOOM_STEP_MAX);
        let previous = self.records.get(&id).cloned();
        let Some(record) = self.records.get_mut(&id) else {
            return Ok(());
        };
        let diff = desired - record.applied_zoom_steps;
        if diff == 0 {
            return Ok(());
        }
        record.applied_zoom_steps = desired;
        record.updated_at_ms = now_ms;
        if let Err(error) = self.persist(now_ms) {
            self.rollback(id, previous, now_ms, false);
            return Err(error);
        }
        if let Err(error) = backend.send_zoom_steps(id, diff) {
            self.rollback(id, previous, now_ms, true);
            return Err(error);
        }
        Ok(())
    }

    fn rollback(
        &mut self,
        id: u64,
        previous: Option<PlacedWindowRecord>,
        now_ms: u64,
        rewrite: bool,
    ) {
        match previous {
            Some(record) => {
                self.records.insert(id, record);
            }
            None => {
                self.records.remove(&id);
            }
        }
        if rewrite && let Err(error) = self.persist(now_ms) {
            tracing::warn!(error = %error, window_id = id, "Failed to write back while rolling back a viewport ledger record");
        }
    }
}
