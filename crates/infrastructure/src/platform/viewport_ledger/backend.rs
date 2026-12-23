//! @author kongweiguang

use std::sync::Arc;

use super::model::{WindowRect, WindowState};
use crate::error::InfraError;

pub trait WindowFitBackend: Send + Sync {
    fn foreground_window(&self) -> Result<Option<u64>, InfraError>;

    fn window_state(&self, window_id: u64) -> Result<Option<WindowState>, InfraError>;

    fn set_rect(&self, window_id: u64, rect: WindowRect) -> Result<(), InfraError>;

    fn restore_normal(&self, window_id: u64) -> Result<(), InfraError>;

    fn set_maximized(&self, window_id: u64) -> Result<(), InfraError>;

    fn set_minimized(&self, window_id: u64) -> Result<(), InfraError>;

    fn send_zoom_steps(&self, window_id: u64, steps: i32) -> Result<(), InfraError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedWindowFitBackend;

impl UnsupportedWindowFitBackend {
    fn unsupported() -> InfraError {
        InfraError::Unsupported {
            feature: "window_fit",
            reason: "This platform does not support in-place active window fitting".to_owned(),
        }
    }
}

impl WindowFitBackend for UnsupportedWindowFitBackend {
    fn foreground_window(&self) -> Result<Option<u64>, InfraError> {
        Ok(None)
    }

    fn window_state(&self, _window_id: u64) -> Result<Option<WindowState>, InfraError> {
        Ok(None)
    }

    fn set_rect(&self, _window_id: u64, _rect: WindowRect) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn restore_normal(&self, _window_id: u64) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn set_maximized(&self, _window_id: u64) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn set_minimized(&self, _window_id: u64) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }

    fn send_zoom_steps(&self, _window_id: u64, _steps: i32) -> Result<(), InfraError> {
        Err(Self::unsupported())
    }
}

pub fn create_window_fit_backend() -> Arc<dyn WindowFitBackend> {
    #[cfg(windows)]
    {
        Arc::new(crate::platform::win_window_fit::WindowsWindowFitBackend::new())
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::platform::mac_window_fit::MacWindowFitBackend::new())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Arc::new(UnsupportedWindowFitBackend)
    }
}
