//! @author kongweiguang

use super::super::WindowRect;
use super::*;
use ghostdesk_application::WindowInstanceToken;

impl HostViewportFitController {
    pub fn open_app_windows(&self, owner: (String, u64)) -> Result<(), InfraError> {
        self.open_app_windows_if(owner, || true).map(|_| ())
    }

    pub fn open_app_windows_if(
        &self,
        owner: (String, u64),
        allowed: impl FnOnce() -> bool,
    ) -> Result<bool, InfraError> {
        let mut guard = self.lock_ledger("open_app_windows")?;
        if !allowed() {
            return Ok(false);
        }
        let now = current_unix_ms();
        self.ensure_started_locked(&mut guard, now)?;
        let ledger = guard.as_mut().expect("the ledger is started");
        if !ledger.app_owner.as_ref().is_some_and(|old| {
            old.0 == owner.0
                && old.1 < owner.1
                && ledger
                    .grace_deadline_ms()
                    .is_none_or(|deadline| deadline > now)
        }) {
            ledger.restore_all(self.shared.backend.as_ref(), now)?;
        }
        ledger.app_owner = Some(owner);
        ledger.pending_switch.clear();
        ledger.on_reconnect();
        Ok(true)
    }

    pub fn resize_app_window(
        &self,
        owner: &(String, u64),
        token: &WindowInstanceToken,
        width: u32,
        height: u32,
    ) -> Result<FitOutcome, InfraError> {
        self.resize_app_window_if(owner, token, width, height, || true)
            .map(|outcome| {
                outcome.expect("an unconditional grant must return the window change result")
            })
    }

    pub fn resize_app_window_if(
        &self,
        owner: &(String, u64),
        token: &WindowInstanceToken,
        width: u32,
        height: u32,
        allowed: impl FnOnce() -> bool,
    ) -> Result<Option<FitOutcome>, InfraError> {
        let mut guard = self.lock_ledger("resize_app_window")?;
        if !allowed() {
            return Ok(None);
        }
        let Some(ledger) = guard
            .as_mut()
            .filter(|ledger| ledger.app_owner.as_ref() == Some(owner))
        else {
            return Ok(Some(FitOutcome::WindowGone));
        };
        let window_id = token.handle.0;
        let backend = self.shared.backend.as_ref();
        let Some(state) = backend
            .window_state(window_id)?
            .filter(|state| state.pid == token.pid && !state.minimized)
        else {
            return Ok(Some(FitOutcome::WindowGone));
        };
        let identity = (token.process_create_time_100ns, token.class_name.clone());
        if ledger.record(window_id).is_some_and(|record| {
            record.pid != token.pid || record.app_identity.as_ref() != Some(&identity)
        }) {
            return Ok(Some(FitOutcome::WindowGone));
        }
        let target = visible_rect(WindowRect::new(
            state.rect.x,
            state.rect.y,
            width.clamp(1, 16384) as i32,
            height.clamp(1, 16384) as i32,
        ));
        ledger.pending_identity = Some(identity);
        let result = ledger.fit_window(
            backend,
            &FitRequest {
                window_id,
                target,
                zoom_steps: None,
            },
            current_unix_ms(),
        );
        ledger.pending_identity = None;
        result.map(Some)
    }

    pub fn restore_app_window(
        &self,
        owner: &(String, u64),
        token: &WindowInstanceToken,
    ) -> Result<Option<RestoreOutcome>, InfraError> {
        self.restore_app_window_if(owner, token, || true)
            .map(|outcome| outcome.expect("an unconditional grant must return the restore result"))
    }

    pub fn restore_app_window_if(
        &self,
        owner: &(String, u64),
        token: &WindowInstanceToken,
        allowed: impl FnOnce() -> bool,
    ) -> Result<Option<Option<RestoreOutcome>>, InfraError> {
        let mut guard = self.lock_ledger("restore_app_window")?;
        if !allowed() {
            return Ok(None);
        }
        let Some(ledger) = guard
            .as_mut()
            .filter(|ledger| ledger.app_owner.as_ref() == Some(owner))
        else {
            return Ok(Some(None));
        };
        ledger
            .restore_window(
                self.shared.backend.as_ref(),
                token.handle.0,
                current_unix_ms(),
            )
            .map(Some)
    }

    pub fn close_app_windows(&self, owner: &(String, u64), clean: bool) -> Result<(), InfraError> {
        let mut guard = self.lock_ledger("close_app_windows")?;
        let Some(ledger) = guard
            .as_mut()
            .filter(|ledger| ledger.app_owner.as_ref() == Some(owner))
        else {
            return Ok(());
        };
        if clean {
            ledger.schedule_app_restore(current_unix_ms());
            ledger.app_owner = None;
            drop(guard);
            self.poller.ensure_running(&self.shared);
            return Ok(());
        }
        let result = ledger.on_disconnect(
            self.shared.backend.as_ref(),
            current_unix_ms(),
            Some(DEFAULT_DISCONNECT_GRACE_MS),
        )?;
        drop(guard);
        if matches!(result, DisconnectOutcome::Scheduled { .. }) {
            self.poller.ensure_running(&self.shared);
        }
        Ok(())
    }
}

fn visible_rect(rect: WindowRect) -> WindowRect {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::RECT,
            Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect},
        };
        let area = RECT {
            left: rect.x,
            top: rect.y,
            right: rect.x.saturating_add(rect.width),
            bottom: rect.y.saturating_add(rect.height),
        };
        if unsafe { MonitorFromRect(&area, MONITOR_DEFAULTTONULL) }
            .0
            .is_null()
        {
            return WindowRect { x: 0, y: 0, ..rect };
        }
    }
    rect
}
