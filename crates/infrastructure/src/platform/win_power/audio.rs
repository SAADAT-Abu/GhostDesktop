//! @author kongweiguang

use std::sync::{Arc, Mutex, MutexGuard};

use crate::{
    error::InfraError,
    platform::win_power_backend::{HostAudioMuteBaseline, SystemControlBackend},
};

#[derive(Default)]
struct HostAudioState {
    baseline: Option<HostAudioMuteBaseline>,
    active: bool,
    recovery_pending: bool,
}

#[derive(Clone, Default)]
pub(super) struct WinHostAudioMute {
    state: Arc<Mutex<HostAudioState>>,
    operation: Arc<Mutex<()>>,
}

impl WinHostAudioMute {
    pub(super) fn restore(&self, backend: &dyn SystemControlBackend) -> Result<(), InfraError> {
        let _operation = self.lock_operation()?;
        let (baseline, recovery_pending) = {
            let state = self.lock()?;
            (state.baseline.clone(), state.recovery_pending)
        };
        let Some(baseline) = baseline else {
            if recovery_pending {
                return Err(InfraError::SystemControl {
                    action: "host_audio_mute",
                    reason: "The Windows audio restore baseline is missing, so the suspend restore cannot finish".to_owned(),
                });
            }
            return Ok(());
        };
        let result = backend.restore_host_audio_baseline(&baseline);
        let mut state = self.lock()?;
        match result {
            Ok(()) => {
                state.baseline = None;
                state.active = false;
                state.recovery_pending = false;
                Ok(())
            }
            Err(err) => {
                state.recovery_pending = true;
                Err(err)
            }
        }
    }

    pub(super) fn discard(&self) -> Result<(), InfraError> {
        let _operation = self.lock_operation()?;
        let mut state = self.lock()?;
        state.baseline = None;
        state.active = false;
        state.recovery_pending = false;
        Ok(())
    }

    fn apply_existing_baseline(
        &self,
        backend: &dyn SystemControlBackend,
        baseline: &HostAudioMuteBaseline,
        muted: bool,
        previous_active: bool,
    ) -> Result<bool, InfraError> {
        let result = backend.apply_host_audio_baseline_target(baseline, muted);
        let mut state = self.lock()?;
        match result {
            Ok(previous) => {
                state.active = muted;
                state.recovery_pending = false;
                if !muted
                    && state
                        .baseline
                        .as_ref()
                        .is_some_and(HostAudioMuteBaseline::is_unmuted_baseline)
                {
                    state.baseline = None;
                }
                Ok(previous)
            }
            Err(err) => {
                state.active = muted || previous_active;
                state.recovery_pending = true;
                Err(err)
            }
        }
    }

    pub(super) fn set_muted(
        &self,
        backend: &dyn SystemControlBackend,
        muted: bool,
    ) -> Result<bool, InfraError> {
        let _operation = self.lock_operation()?;
        let (existing_baseline, active, recovery_pending) = {
            let state = self.lock()?;
            (state.baseline.clone(), state.active, state.recovery_pending)
        };
        if muted && active && !recovery_pending {
            return Ok(true);
        }
        if !muted && !active && !recovery_pending {
            return Ok(false);
        }
        if let Some(baseline) = existing_baseline {
            return self.apply_existing_baseline(backend, &baseline, muted, active);
        }

        if muted {
            if let Some(baseline) = backend.capture_host_audio_mute_baseline_read_only()? {
                self.lock()?.baseline = Some(baseline.clone());
                return self.apply_existing_baseline(backend, &baseline, true, active);
            }
            let result = backend.capture_host_audio_mute_baseline(true);
            let mut state = self.lock()?;
            match result {
                Ok(baseline) => {
                    let previous = baseline.primary_muted().unwrap_or(false);
                    state.baseline = Some(baseline);
                    state.active = true;
                    state.recovery_pending = false;
                    Ok(previous)
                }
                Err(err) => {
                    state.recovery_pending = true;
                    Err(err)
                }
            }
        } else {
            let result = backend.set_host_audio_muted(false);
            let mut state = self.lock()?;
            match result {
                Ok(previous) => {
                    state.active = false;
                    state.recovery_pending = false;
                    Ok(previous)
                }
                Err(err) => {
                    state.recovery_pending = true;
                    Err(err)
                }
            }
        }
    }

    pub(super) fn is_muted(&self) -> bool {
        self.state.lock().map(|state| state.active).unwrap_or(false)
    }

    pub(super) fn original_muted(&self) -> Option<bool> {
        self.state.lock().ok().and_then(|state| {
            state
                .baseline
                .as_ref()
                .and_then(HostAudioMuteBaseline::primary_muted)
        })
    }

    pub(super) fn has_baseline(&self) -> Result<bool, InfraError> {
        let state = self.lock()?;
        Ok(state.baseline.is_some() || state.recovery_pending)
    }

    fn lock(&self) -> Result<MutexGuard<'_, HostAudioState>, InfraError> {
        self.state.lock().map_err(|_| InfraError::SystemControl {
            action: "state_lock",
            reason: "The system control audio state lock is poisoned".to_owned(),
        })
    }

    fn lock_operation(&self) -> Result<MutexGuard<'_, ()>, InfraError> {
        self.operation
            .lock()
            .map_err(|_| InfraError::SystemControl {
                action: "state_lock",
                reason: "The system control audio operation lock is poisoned".to_owned(),
            })
    }
}
