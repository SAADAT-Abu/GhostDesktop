//! @author kongweiguang

use std::sync::{Arc, Mutex};

use ghostdesk_protocol::VirtualClipboardTreeEntry;

use super::{TransportProviderFn, WindowedVirtualFileChunkSource, submit_virtual_tree_for_owner};

pub struct DesktopVirtualClipboardMount {
    owner_token: u64,
    active_source: Mutex<Option<Arc<WindowedVirtualFileChunkSource>>>,
}

impl Default for DesktopVirtualClipboardMount {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopVirtualClipboardMount {
    pub fn new() -> Self {
        Self {
            owner_token: crate::viewer_virtual_files::alloc_virtual_clipboard_owner_token(),
            active_source: Mutex::new(None),
        }
    }

    pub fn owner_token(&self) -> u64 {
        self.owner_token
    }

    pub fn mount_tree(
        &self,
        runtime: tokio::runtime::Handle,
        transport_provider: TransportProviderFn,
        entries: &[VirtualClipboardTreeEntry],
        system_clipboard: Option<Arc<ghostdesk_infrastructure::SystemClipboardPort>>,
    ) -> bool {
        if entries.is_empty() {
            self.withdraw();
            return false;
        }
        let Some(next) = submit_virtual_tree_for_owner(
            self.owner_token,
            runtime,
            transport_provider,
            entries,
            system_clipboard,
        ) else {
            self.withdraw();
            return false;
        };
        let prev = self
            .active_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(next);
        if let Some(old_src) = prev {
            old_src.cancel_all();
        }
        true
    }

    pub fn attach_source_for_test(&self, source: Arc<WindowedVirtualFileChunkSource>) {
        let prev = self
            .active_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(source);
        if let Some(old_src) = prev {
            old_src.cancel_all();
        }
    }

    pub fn withdraw(&self) {
        let prev = self
            .active_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(old_src) = prev {
            old_src.cancel_all();
        }
        crate::viewer_virtual_files::clear_virtual_clipboard_files_for_owner(self.owner_token);
    }
}

impl Drop for DesktopVirtualClipboardMount {
    fn drop(&mut self) {
        self.withdraw();
    }
}
