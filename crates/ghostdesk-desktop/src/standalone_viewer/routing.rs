//! @author kongweiguang

use ghostdesk_domain::SessionId;
use ghostdesk_protocol::RemoteAppWindowDescriptor;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Binding {
    pub connection_generation: u64,
    pub window_id: u64,
    pub stream_slot: u16,
    pub generation: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Shell {
    pub id: SessionId,
    pub app_id: String,
    pub remote_id: Option<u64>,
    pub binding: Option<Binding>,
}

#[derive(Default)]
pub(crate) struct Router {
    connection_generation: u64,
    shells: BTreeMap<SessionId, Shell>,
    windows: BTreeMap<u64, SessionId>,
    slots: BTreeMap<u16, Binding>,
    used_slots: BTreeSet<u16>,
    expected: BTreeMap<u64, (Option<u16>, u64)>,
}

impl Router {
    pub fn create_shell(&mut self, app_id: String) -> SessionId {
        let id = SessionId::new();
        self.shells.insert(
            id,
            Shell {
                id,
                app_id,
                remote_id: None,
                binding: None,
            },
        );
        id
    }

    pub fn find_app(&self, app_id: &str) -> Option<SessionId> {
        self.shells
            .values()
            .find(|shell| shell.app_id == app_id)
            .map(|shell| shell.id)
    }

    pub fn begin_connection(&mut self, generation: u64) -> bool {
        if generation <= self.connection_generation {
            return false;
        }
        self.connection_generation = generation;
        self.windows.clear();
        self.slots.clear();
        self.used_slots.clear();
        self.expected.clear();
        for shell in self.shells.values_mut() {
            shell.remote_id = None;
            shell.binding = None;
        }
        true
    }

    pub fn attach(&mut self, shell_id: SessionId, window_id: u64) -> bool {
        if self.windows.contains_key(&window_id) {
            return false;
        }
        let Some(shell) = self.shells.get_mut(&shell_id) else {
            return false;
        };
        if shell.remote_id.is_some() {
            return false;
        }
        shell.remote_id = Some(window_id);
        self.windows.insert(window_id, shell_id);
        true
    }

    pub fn reconcile(
        &mut self,
        windows: &[RemoteAppWindowDescriptor],
    ) -> (Vec<SessionId>, Vec<SessionId>) {
        let incoming: BTreeSet<_> = windows.iter().map(|window| window.window_id).collect();
        self.expected = windows
            .iter()
            .map(|window| (window.window_id, (window.stream_slot, window.generation)))
            .collect();
        let stale: Vec<_> = self
            .shells
            .values()
            .filter_map(|shell| shell.binding)
            .filter(|binding| {
                self.expected.get(&binding.window_id)
                    != Some(&(Some(binding.stream_slot), binding.generation))
            })
            .map(|binding| binding.window_id)
            .collect();
        for id in stale {
            self.unbind(id);
        }
        let removed: Vec<_> = self
            .windows
            .iter()
            .filter(|(id, _)| !incoming.contains(id))
            .map(|(_, shell)| *shell)
            .collect();
        for shell in &removed {
            self.remove(*shell);
        }
        let mut created = Vec::new();
        for window in windows {
            if self.windows.contains_key(&window.window_id) {
                continue;
            }
            let shell = self.create_shell(window.app_id.clone());
            created.push(shell);
            self.attach(shell, window.window_id);
        }
        let mut removed = removed;
        let stale: Vec<_> = self
            .shells
            .values()
            .filter(|shell| {
                shell.remote_id.is_none()
                    && self.windows.values().any(|id| {
                        self.shells
                            .get(id)
                            .is_some_and(|attached| attached.app_id == shell.app_id)
                    })
            })
            .map(|shell| shell.id)
            .collect();
        for shell in stale {
            self.remove(shell);
            removed.push(shell);
        }
        (created, removed)
    }

    pub fn bind(&mut self, binding: Binding) -> Option<SessionId> {
        if binding.connection_generation != self.connection_generation || binding.generation == 0 {
            return None;
        }
        if self.expected.get(&binding.window_id)
            != Some(&(Some(binding.stream_slot), binding.generation))
        {
            return None;
        }
        let shell_id = *self.windows.get(&binding.window_id)?;
        if self.used_slots.contains(&binding.stream_slot)
            && self.slots.get(&binding.stream_slot) != Some(&binding)
        {
            return None;
        }
        let shell = self.shells.get_mut(&shell_id)?;
        if let Some(old) = shell.binding {
            if old.generation > binding.generation {
                return None;
            }
            self.slots.remove(&old.stream_slot);
        }
        shell.binding = Some(binding);
        self.slots.insert(binding.stream_slot, binding);
        self.used_slots.insert(binding.stream_slot);
        Some(shell_id)
    }

    pub fn unbind(&mut self, window_id: u64) -> Option<SessionId> {
        let shell_id = *self.windows.get(&window_id)?;
        let shell = self.shells.get_mut(&shell_id)?;
        if let Some(binding) = shell.binding.take() {
            self.slots.remove(&binding.stream_slot);
        }
        Some(shell_id)
    }

    pub fn frame_binding(
        &self,
        connection_generation: u64,
        slot: u16,
    ) -> Option<(SessionId, Binding)> {
        let binding = *self.slots.get(&slot)?;
        if binding.connection_generation != connection_generation {
            return None;
        }
        Some((*self.windows.get(&binding.window_id)?, binding))
    }

    pub fn detach(&mut self, shell_id: SessionId) -> Option<u64> {
        let shell = self.shells.get_mut(&shell_id)?;
        let remote_id = shell.remote_id.take()?;
        self.windows.remove(&remote_id);
        if let Some(binding) = shell.binding.take() {
            self.slots.remove(&binding.stream_slot);
        }
        self.expected.remove(&remote_id);
        Some(remote_id)
    }

    pub fn unattached_siblings(&self, shell_id: SessionId) -> Vec<SessionId> {
        let Some(root) = self.shells.get(&shell_id) else {
            return Vec::new();
        };
        self.shells
            .values()
            .filter(|shell| {
                shell.id != shell_id && shell.app_id == root.app_id && shell.remote_id.is_none()
            })
            .map(|shell| shell.id)
            .collect()
    }
    pub fn remove(&mut self, shell_id: SessionId) -> Option<Shell> {
        let shell = self.shells.remove(&shell_id)?;
        if let Some(remote_id) = shell.remote_id {
            self.windows.remove(&remote_id);
        }
        if let Some(binding) = shell.binding {
            self.slots.remove(&binding.stream_slot);
        }
        Some(shell)
    }

    pub fn is_empty(&self) -> bool {
        self.shells.is_empty()
    }

    pub fn shell_for_window(&self, window_id: u64) -> Option<SessionId> {
        self.windows.get(&window_id).copied()
    }

    pub fn shell(&self, shell_id: SessionId) -> Option<&Shell> {
        self.shells.get(&shell_id)
    }
}
