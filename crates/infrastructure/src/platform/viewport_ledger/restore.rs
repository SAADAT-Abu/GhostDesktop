//! @author kongweiguang

use super::{
    backend::WindowFitBackend,
    model::{PlacedWindowRecord, exceeds_drift},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored,
    SkippedUserOverridden,
    WindowGone,
    Failed(String),
}

impl RestoreOutcome {
    pub fn is_settled(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }
}

pub(super) fn restore_record(
    backend: &dyn WindowFitBackend,
    record: &mut PlacedWindowRecord,
    drift_threshold: i32,
) -> RestoreOutcome {
    #[cfg(windows)]
    if let Some((created, class)) = &record.app_identity {
        let snapshot = crate::platform::query_host_session_snapshot();
        if snapshot.session_locked
            || snapshot.desktop != crate::platform::DesktopKind::InteractiveDefault
        {
            return RestoreOutcome::Failed(
                "The interactive desktop is temporarily unavailable".to_owned(),
            );
        }
        use ghostdesk_application::{NativeWindowHandle, WindowDiscoveryPort, WindowInstanceToken};
        let discovery = crate::platform::win_window_discovery::WinWindowDiscoveryAdapter::default();
        if !discovery.validate(&WindowInstanceToken {
            handle: NativeWindowHandle(record.window_id),
            pid: record.pid,
            process_create_time_100ns: *created,
            class_name: class.clone(),
        }) {
            return RestoreOutcome::WindowGone;
        }
    }
    let state = match backend.window_state(record.window_id) {
        Ok(Some(state)) if record.pid == 0 || state.pid == record.pid => state,
        Ok(_) => return RestoreOutcome::WindowGone,
        Err(error) => return RestoreOutcome::Failed(error.to_string()),
    };

    if record.applied_zoom_steps != 0 {
        if let Err(error) = backend.send_zoom_steps(record.window_id, -record.applied_zoom_steps) {
            return RestoreOutcome::Failed(error.to_string());
        }
        record.applied_zoom_steps = 0;
    }

    let overridden = record.user_overridden
        || (!state.minimized
            && (state.maximized || exceeds_drift(record, state.rect, drift_threshold)));
    if overridden {
        return RestoreOutcome::SkippedUserOverridden;
    }

    match restore_geometry(backend, record, state.minimized || state.maximized) {
        Ok(()) => RestoreOutcome::Restored,
        Err(error) => RestoreOutcome::Failed(error),
    }
}

fn restore_geometry(
    backend: &dyn WindowFitBackend,
    record: &PlacedWindowRecord,
    needs_normalize: bool,
) -> Result<(), String> {
    let stringify = |error: crate::error::InfraError| error.to_string();
    if needs_normalize {
        backend
            .restore_normal(record.window_id)
            .map_err(stringify)?;
    }
    if record.has_placed_geometry {
        let mut rect = record.original_rect;
        rect.width = rect.width.max(1);
        rect.height = rect.height.max(1);
        backend
            .set_rect(record.window_id, rect)
            .map_err(stringify)?;
    }
    if record.was_maximized {
        backend.set_maximized(record.window_id).map_err(stringify)?;
    } else if record.was_minimized {
        backend.set_minimized(record.window_id).map_err(stringify)?;
    }
    Ok(())
}
