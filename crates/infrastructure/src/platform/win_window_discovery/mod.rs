//! @author kongweiguang

pub mod classify;
#[cfg(windows)]
mod enumerate;
#[cfg(windows)]
mod events;

use ghostdesk_application::{
    DiscoveredWindow, WindowCaptureError as Error, WindowDiscoveryPort, WindowInstanceToken,
    WindowLifecycleSubscription,
};

#[derive(Default)]
pub struct WinWindowDiscoveryAdapter {
    #[cfg(windows)]
    state: std::sync::Mutex<Snapshot>,
}

#[cfg(windows)]
#[derive(Default)]
struct Snapshot {
    root: Option<(String, u32, u64, String)>,
    index: classify::WindowIndex,
    windows: Vec<DiscoveredWindow>,
}

#[cfg(windows)]
impl WindowDiscoveryPort for WinWindowDiscoveryAdapter {
    fn enumerate(&self, app_id: &str, root_pid: u32) -> Result<Vec<DiscoveredWindow>, Error> {
        if root_pid == 0 || app_id.is_empty() {
            return Err(Error::InvalidTarget);
        }
        let mut state = self.state.lock().map_err(platform_error)?;
        let Some((created, image)) = enumerate::process_identity(root_pid) else {
            state.windows.clear();
            return Err(Error::InvalidTarget);
        };
        let root = (app_id.to_owned(), root_pid, created, image);
        if state.root.as_ref().is_some_and(|bound| *bound != root) {
            state.windows.clear();
            return Err(Error::InvalidTarget);
        }
        let mut candidates = enumerate::scan(app_id, root_pid)?;
        candidates.retain(|(window, _)| window.token.process_create_time_100ns >= created);
        state.root = Some(root);
        state.windows = state.index.reconcile(candidates, root_pid);
        Ok(state.windows.clone())
    }

    fn validate(&self, token: &WindowInstanceToken) -> bool {
        enumerate::identity(token.handle).is_some_and(|live| token.matches(&live))
    }

    fn is_minimized(&self, token: &WindowInstanceToken) -> Option<bool> {
        enumerate::is_minimized(token.handle).filter(|_| self.validate(token))
    }

    fn validate_owned(&self, parent: &WindowInstanceToken, child: &WindowInstanceToken) -> bool {
        enumerate::validate_owned(parent, child)
    }

    fn owned_popups(&self, parent: &WindowInstanceToken) -> Result<Vec<DiscoveredWindow>, Error> {
        let state = self.state.lock().map_err(platform_error)?;
        let Some(target) = state
            .windows
            .iter()
            .find(|window| parent.matches(&window.token))
        else {
            return Ok(Vec::new());
        };
        Ok(state
            .windows
            .iter()
            .filter(|window| {
                matches!(
                    window.kind,
                    ghostdesk_application::DiscoveredWindowKind::TransientPopup
                        | ghostdesk_application::DiscoveredWindowKind::WeaklyAssociatedOverlay
                ) && window.parent_window_id == Some(target.window_id)
                    && window.app_id == target.app_id
                    && window.token.pid == parent.pid
                    && !window.minimized
            })
            .cloned()
            .collect())
    }

    fn subscribe(&self) -> Result<Box<dyn WindowLifecycleSubscription>, Error> {
        events::subscribe()
    }
}

#[cfg(windows)]
fn platform_error(error: impl std::fmt::Display) -> Error {
    Error::Platform(error.to_string())
}

#[cfg(not(windows))]
impl WindowDiscoveryPort for WinWindowDiscoveryAdapter {
    fn enumerate(&self, _: &str, _: u32) -> Result<Vec<DiscoveredWindow>, Error> {
        Err(Error::Unsupported)
    }
    fn validate(&self, _: &WindowInstanceToken) -> bool {
        false
    }
    fn owned_popups(&self, _: &WindowInstanceToken) -> Result<Vec<DiscoveredWindow>, Error> {
        Err(Error::Unsupported)
    }
    fn subscribe(&self) -> Result<Box<dyn WindowLifecycleSubscription>, Error> {
        Err(Error::Unsupported)
    }
}
