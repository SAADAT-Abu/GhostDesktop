//! @author kongweiguang

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec},
};
use ghostdesk_domain::VirtualDisplayMode;

use crate::{
    error::InfraError,
    platform::{
        state_watchdog::{
            recover_lingering_global_state_on_startup,
            recover_lingering_global_state_with_custom_healer,
        },
        virtual_display::{
            DisplayTopologySnapshot, VirtualDisplayDriverBackend, VirtualDisplayOwnerKind,
            VirtualDisplayProbeReport, probe_from_adapters,
        },
        virtual_display_state::*,
        virtual_display_topology::validate_virtual_display_spec,
        win_idd_driver::*,
        win_privacy_curtain::{acquire_privacy_takeover_on_port, release_privacy_takeover_on_port},
    },
};

pub const HEADLESS_RECLAIM_GRACE: Duration = Duration::from_secs(15);

fn valid_device_number(number: &str) -> bool {
    !number.starts_with(['+', '0']) && number.parse::<u32>().is_ok()
}

fn cg_virtual_device(name: &str) -> Option<&str> {
    let suffix = name.strip_prefix("cgdisplay:")?;
    let number = suffix.strip_prefix("virtual:").unwrap_or(suffix);
    valid_device_number(number).then_some(number)
}

fn same_device_name(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
        || cg_virtual_device(left).is_some_and(|id| cg_virtual_device(right) == Some(id))
}

fn merge_rebinding_pair(list: &mut Vec<(String, String)>, old: &str, new: &str) {
    if old.eq_ignore_ascii_case(new) {
        return;
    }
    for (_, target) in list.iter_mut() {
        if target.eq_ignore_ascii_case(old) {
            *target = new.to_owned();
        }
    }
    if let Some((_, target)) = list
        .iter_mut()
        .find(|(source, _)| source.eq_ignore_ascii_case(old))
    {
        *target = new.to_owned();
    } else {
        list.push((old.to_owned(), new.to_owned()));
    }
    list.retain(|(source, target)| !source.eq_ignore_ascii_case(target));
}

fn queue_device_rebindings(queue: &Mutex<Vec<(String, String)>>, rebindings: &[(String, String)]) {
    if rebindings.is_empty() {
        return;
    }
    let mut guard = queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (old, new) in rebindings {
        merge_rebinding_pair(&mut guard, old, new);
    }
}

fn apply_handle_device_rebindings(
    state: &mut VirtualDisplayRuntimeState,
    rebindings: &[(String, String)],
) {
    if rebindings.is_empty() {
        return;
    }
    for (old, new) in rebindings {
        if old.eq_ignore_ascii_case(new) {
            continue;
        }
        for handle in &mut state.active_handles {
            if let Some(device) = device_name_from_token(&handle.token)
                && device.eq_ignore_ascii_case(old)
            {
                handle.token = match slot_from_token(&handle.token) {
                    Some(slot) => format!("slot={slot};device={new}"),
                    None => new.clone(),
                };
            }
        }
        for record in &mut state.active_idd_slots {
            if record.device_name.eq_ignore_ascii_case(old) {
                record.device_name = new.clone();
            }
        }
        for device in &mut state.privacy_reused_devices {
            if device.eq_ignore_ascii_case(old) {
                *device = new.clone();
            }
        }
    }
}

enum RestorePhysicalError {
    WouldBlackout(String),
    App(AppError),
}

impl RestorePhysicalError {
    fn into_app_error(self) -> AppError {
        match self {
            Self::WouldBlackout(reason) => AppError::Conflict(reason),
            Self::App(err) => err,
        }
    }
}

impl From<AppError> for RestorePhysicalError {
    fn from(err: AppError) -> Self {
        Self::App(err)
    }
}

impl From<InfraError> for RestorePhysicalError {
    fn from(err: InfraError) -> Self {
        match err {
            InfraError::WouldBlackout { reason } => Self::WouldBlackout(reason),
            other => Self::App(other.into()),
        }
    }
}

fn normalize_preferred_driver(preferred: Option<String>) -> Option<String> {
    preferred
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("auto"))
}

#[derive(Clone)]
pub struct SystemVirtualDisplayPort {
    backend: Arc<dyn VirtualDisplayDriverBackend>,
    preferred_driver: Arc<Mutex<Option<String>>>,
    state: Arc<Mutex<VirtualDisplayRuntimeState>>,
    mount_lock: Arc<Mutex<()>>,
    pending_device_rebindings: Arc<Mutex<Vec<(String, String)>>>,
    state_path: Option<PathBuf>,
    uses_os_backend: bool,
}

impl Default for SystemVirtualDisplayPort {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemVirtualDisplayPort {
    pub fn new() -> Self {
        Self {
            backend: Self::default_platform_backend(),
            preferred_driver: Arc::new(Mutex::new(None)),
            state: Arc::new(Mutex::new(VirtualDisplayRuntimeState::default())),
            mount_lock: Arc::default(),
            pending_device_rebindings: Arc::default(),
            state_path: None,
            uses_os_backend: true,
        }
    }

    pub fn with_state_file(state_path: PathBuf) -> Self {
        Self {
            state_path: Some(state_path),
            ..Self::new()
        }
    }

    fn default_platform_backend() -> Arc<dyn VirtualDisplayDriverBackend> {
        #[cfg(target_os = "macos")]
        return Arc::new(crate::platform::mac_virtual_display::MacVirtualDisplayBackend::new());
        #[cfg(not(target_os = "macos"))]
        Arc::new(crate::platform::virtual_display::WindowsDisplayBackend::new())
    }

    pub fn with_backend(backend: Arc<dyn VirtualDisplayDriverBackend>) -> Self {
        let existing = backend.preferred_driver();
        let preferred_driver = normalize_preferred_driver(existing.clone());
        if existing != preferred_driver {
            backend.set_preferred_driver(preferred_driver.clone());
        }
        Self {
            backend,
            preferred_driver: Arc::new(Mutex::new(preferred_driver)),
            state: Arc::new(Mutex::new(VirtualDisplayRuntimeState::default())),
            mount_lock: Arc::default(),
            pending_device_rebindings: Arc::default(),
            state_path: None,
            uses_os_backend: false,
        }
    }

    pub fn with_backend_and_state_file(
        backend: Arc<dyn VirtualDisplayDriverBackend>,
        state_path: PathBuf,
    ) -> Self {
        Self {
            state_path: Some(state_path),
            ..Self::with_backend(backend)
        }
    }

    pub(crate) fn backend(&self) -> &dyn VirtualDisplayDriverBackend {
        self.backend.as_ref()
    }
    pub fn set_preferred_driver(&self, preferred: Option<String>) {
        let normalized = normalize_preferred_driver(preferred);
        let mut stored = self
            .preferred_driver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.backend.set_preferred_driver(normalized.clone());
        *stored = normalized;
    }
    pub fn preferred_driver(&self) -> Option<String> {
        self.preferred_driver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    pub fn probe(&self) -> Result<VirtualDisplayProbeReport, AppError> {
        Ok(probe_from_adapters(&self.backend.enumerate_adapters()?))
    }
    pub fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, AppError> {
        Ok(self.backend.capture_topology_snapshot()?)
    }
    pub fn active_handles(&self) -> Result<Vec<VirtualDisplayHandle>, AppError> {
        Ok(self.lock_state()?.active_handles.clone())
    }
    pub fn saved_baseline_snapshot(&self) -> Result<Option<DisplayTopologySnapshot>, AppError> {
        Ok(self.lock_state()?.baseline_snapshot.clone())
    }
    pub fn slot_owner(&self, slot: u8) -> Result<Option<VirtualDisplayOwnerKind>, AppError> {
        Ok(self.lock_state()?.slot_owners.get(&slot).copied())
    }
    pub fn headless_session_ref_count(&self) -> Result<usize, AppError> {
        Ok(self.lock_state()?.headless_session_refs)
    }
    pub fn privacy_takeover_ref_count(&self) -> Result<usize, AppError> {
        Ok(self.lock_state()?.privacy_takeover_refs)
    }

    pub fn privacy_takeover_residue(&self) -> Result<bool, AppError> {
        let state = self.lock_state()?;
        Ok(state.privacy_takeover_refs > 0
            || state.privacy_reused_slot.is_some()
            || !state.privacy_reused_devices.is_empty()
            || state.privacy_recovery_pending
            || state
                .find_handle_by_owner(VirtualDisplayOwnerKind::PrivacyTakeover)
                .is_some())
    }

    pub fn startup_self_heal(&self) -> Result<(), AppError> {
        let has_live = {
            let state = self.lock_state()?;
            !state.active_handles.is_empty() || !state.active_idd_slots.is_empty()
        };
        if !has_live && self.backend.mtt_reclamation_busy()? {
            return Err(AppError::from(InfraError::Conflict {
                reason: "MttVDD is in use by another process; the fast startup restore was skipped and the existing displays and restore records were kept"
                    .to_owned(),
            }));
        }
        if !has_live {
            let _ = self.backend.recover_pending_mtt_transaction()?;
        }
        let Some(root) = self.state_path.as_deref().and_then(std::path::Path::parent) else {
            return self.restore_all();
        };
        if self.uses_os_backend {
            let _ = recover_lingering_global_state_on_startup(root);
        } else {
            let mut hook = || {
                let _ = self.restore_all();
            };
            let _ = recover_lingering_global_state_with_custom_healer(root, Some(&mut hook));
        }
        let vdd_res = self.restore_all();
        let (dpi, _) =
            crate::platform::viewport_ledger::recover_host_display_and_viewport_on_startup(
                root,
                crate::platform::viewport_ledger::OwnerKind::UserWorker,
            )?;
        vdd_res?;
        if !dpi.is_clean() {
            return Err(AppError::from(InfraError::SystemControl {
                action: "recover_physical_display_dpi",
                reason: dpi.failures.join("; "),
            }));
        }
        Ok(())
    }

    pub fn service_worker_startup_self_heal(&self) -> Result<(), AppError> {
        let has_live = {
            let state = self.lock_state()?;
            !state.active_handles.is_empty() || !state.active_idd_slots.is_empty()
        };
        if !has_live && self.backend.mtt_reclamation_busy()? {
            return Err(AppError::from(InfraError::Conflict {
                reason: "MttVDD is in use by another process; the fast startup reclaim was skipped and the existing displays and restore records were kept"
                    .to_owned(),
            }));
        }
        if has_live {
            return Ok(());
        }
        let persisted = self
            .state_path
            .as_deref()
            .map(load_persisted_state)
            .transpose();
        self.startup_self_heal()?;
        let tracked_mtt = persisted?.flatten().is_some_and(|disk| {
            disk.active_idd_slots
                .iter()
                .any(|slot| slot.protocol == IddDriverProtocol::MttVdd)
        });
        if !tracked_mtt {
            self.backend.reset_idle_managed_mtt()?;
        }
        Ok(())
    }

    pub fn ensure_headless_primary_display(
        &self,
        w: u32,
        h: u32,
        hz: u16,
    ) -> Result<Option<VirtualDisplayHandle>, AppError> {
        if self
            .backend
            .capture_topology_snapshot()?
            .active_physical_count()
            > 0
            || !self.active_handles()?.is_empty()
        {
            return Ok(None);
        }
        let spec = VirtualDisplaySpec::super_screen(w, h, hz);
        self.attach_slot_with_owner(
            0,
            spec,
            VirtualDisplayMountMode::HeadlessPrimary,
            VirtualDisplayOwnerKind::HeadlessPrimary,
        )
        .map(Some)
    }

    pub fn acquire_headless_session(
        &self,
        w: u32,
        h: u32,
        hz: u16,
    ) -> Result<Option<VirtualDisplayHandle>, AppError> {
        self.merge_persisted()?;
        {
            let mut g = self.lock_state()?;
            g.headless_generation = g.headless_generation.wrapping_add(1);
            if let Some(hd) = g.find_handle_by_owner(VirtualDisplayOwnerKind::HeadlessPrimary) {
                g.headless_session_refs = g.headless_session_refs.saturating_add(1);
                return Ok(Some(hd));
            }
        }
        let Some(handle) = self.ensure_headless_primary_display(w, h, hz)? else {
            return Ok(None);
        };
        let mut g = self.lock_state()?;
        g.headless_session_refs = g.headless_session_refs.saturating_add(1);
        g.headless_generation = g.headless_generation.wrapping_add(1);
        Ok(Some(handle))
    }

    pub fn release_headless_session(&self) -> Result<Option<u64>, AppError> {
        let mut g = self.lock_state()?;
        if g.headless_session_refs == 0 {
            return Ok(None);
        }
        g.headless_session_refs -= 1;
        let idle = g.headless_session_refs == 0
            && g.find_handle_by_owner(VirtualDisplayOwnerKind::HeadlessPrimary)
                .is_some();
        Ok(idle.then(|| {
            g.headless_generation = g.headless_generation.wrapping_add(1);
            g.headless_generation
        }))
    }

    pub fn reclaim_headless_if_idle(
        &self,
        epoch: u64,
        active_sessions: usize,
    ) -> Result<bool, AppError> {
        let target = {
            let g = self.lock_state()?;
            (active_sessions == 0 && g.headless_session_refs == 0 && g.headless_generation == epoch)
                .then(|| g.find_handle_by_owner(VirtualDisplayOwnerKind::HeadlessPrimary))
                .flatten()
        };
        target.map_or(Ok(false), |h| match restore_physical_topology_impl(self, &h) {
            Ok(()) => Ok(true),
            Err(RestorePhysicalError::WouldBlackout(reason)) => {
                tracing::debug!(epoch, %reason, "The headless main virtual display is the only active display; idle cleanup keeps it to avoid a black screen");
                Ok(false)
            }
            Err(RestorePhysicalError::App(err)) => Err(err),
        })
    }

    pub fn acquire_privacy_takeover(
        &self,
        w: u32,
        h: u32,
        hz: u16,
    ) -> Result<VirtualDisplayHandle, AppError> {
        acquire_privacy_takeover_on_port(self, w, h, hz)
    }

    pub fn release_privacy_takeover(&self) -> Result<(), AppError> {
        release_privacy_takeover_on_port(self)
    }

    pub fn attach_slot(
        &self,
        slot: u8,
        spec: VirtualDisplaySpec,
        mode: VirtualDisplayMountMode,
    ) -> Result<VirtualDisplayHandle, AppError> {
        let owner = if mode == VirtualDisplayMountMode::HeadlessPrimary {
            VirtualDisplayOwnerKind::HeadlessPrimary
        } else {
            VirtualDisplayOwnerKind::UserManual
        };
        self.attach_slot_with_owner(slot, spec, mode, owner)
    }

    pub(super) fn lock_mount(&self) -> Result<MutexGuard<'_, ()>, InfraError> {
        self.mount_lock
            .lock()
            .map_err(|_| InfraError::VirtualDisplay {
                reason: "The virtual display mount lock is poisoned".to_owned(),
            })
    }

    pub fn attach_slot_with_owner(
        &self,
        slot: u8,
        spec: VirtualDisplaySpec,
        mode: VirtualDisplayMountMode,
        owner: VirtualDisplayOwnerKind,
    ) -> Result<VirtualDisplayHandle, AppError> {
        let mount = self.lock_mount()?;
        self.attach_slot_with_owner_locked(&mount, slot, spec, mode, owner)
    }

    pub(super) fn attach_slot_with_owner_locked(
        &self,
        _mount: &std::sync::MutexGuard<'_, ()>,
        slot: u8,
        spec: VirtualDisplaySpec,
        mode: VirtualDisplayMountMode,
        owner: VirtualDisplayOwnerKind,
    ) -> Result<VirtualDisplayHandle, AppError> {
        validate_virtual_display_spec(spec)?;
        self.merge_persisted()?;
        let live_snapshot = self.backend.capture_topology_snapshot()?;
        let (virt_count, claimed, need_base, records) = {
            let g = self.lock_state()?;
            if g.is_slot_occupied(slot) {
                return Err(AppError::Conflict(format!(
                    "Virtual display slot {slot} is already in use. Choose another slot"
                )));
            }
            (
                g.active_slot_count(&live_snapshot),
                g.claimed_devices(None),
                g.baseline_snapshot.is_none(),
                g.active_idd_slots.clone(),
            )
        };
        let live_ccd = need_base
            .then(|| self.backend.capture_ccd_topology_snapshot())
            .transpose()?
            .flatten();
        let qmode = if owner == VirtualDisplayOwnerKind::PrivacyTakeover {
            VirtualDisplayMountMode::SuperScreenExclusive
        } else {
            mode
        };
        validate_virtual_slot_quota(
            slot,
            virt_count,
            live_snapshot.active_physical_count(),
            qmode,
        )
        .map_err(VirtualDisplayDiagnostic::into_infra_error)?;

        self.backend.observe_idd_slots(&records, &live_snapshot)?;
        let (mut handle, maybe_idd) = self
            .backend
            .create_virtual_display_in_slot(slot, spec, mode, &claimed)?;
        let rebindings = self.backend.take_device_rebindings()?;
        queue_device_rebindings(&self.pending_device_rebindings, &rebindings);
        handle.slot = slot;
        handle.mode = if qmode == VirtualDisplayMountMode::SuperScreenExclusive {
            VirtualDisplayMode::SuperScreenExclusive
        } else {
            VirtualDisplayMode::Extend
        };
        {
            let mut g = self.lock_state()?;
            apply_handle_device_rebindings(&mut g, &rebindings);
            if need_base && g.baseline_snapshot.is_none() {
                (g.baseline_snapshot, g.baseline_ccd_snapshot) = (Some(live_snapshot), live_ccd);
            }
            g.slot_owners.insert(slot, owner);
            if !g.active_handles.contains(&handle) {
                g.active_handles.push(handle.clone());
            }
            if !g.in_process_slots.contains(&slot) {
                g.in_process_slots.push(slot);
            }
            if let Some(idd) = maybe_idd
                && !g.active_idd_slots.iter().any(|s| s.slot == idd.slot)
            {
                g.active_idd_slots.push(idd);
            }
        }
        self.sync_persisted()?;
        Ok(handle)
    }

    pub fn detach_slot(&self, slot: u8) -> Result<(), AppError> {
        self.merge_persisted()?;
        let target = self
            .lock_state()?
            .active_handles
            .iter()
            .find(|h| VirtualDisplayRuntimeState::effective_slot(h) == slot)
            .cloned()
            .ok_or_else(|| AppError::NotFound(format!("Slot slot={slot} not found")))?;
        self.restore_physical_topology(&target)
    }

    fn require_online_virtual_device(&self, device: &str) -> Result<(), AppError> {
        let adapters = self.backend.enumerate_adapters().map_err(|err| {
            AppError::InvalidState(format!("Cannot verify virtual display {device}: {err}"))
        })?;
        let mut matches = adapters
            .iter()
            .filter(|item| same_device_name(&item.device_name, device));
        let offline = match (matches.next(), matches.next()) {
            (Some(adapter), None) if adapter.detected_virtual_driver.is_some() => {
                if adapter.active {
                    return Ok(());
                }
                true
            }
            (Some(_), _) => false,
            (None, _) => {
                device
                    .to_ascii_uppercase()
                    .strip_prefix(r"\\.\DISPLAY")
                    .is_some_and(valid_device_number)
                    || cg_virtual_device(device).is_some()
            }
        };
        if offline {
            return Err(AppError::NotFound(format!(
                "Virtual display device {device} is confirmed offline"
            )));
        }
        Err(AppError::InvalidState(format!(
            "Cannot confirm the device identity of virtual display {device}. Refresh the display list and try again"
        )))
    }

    pub(super) fn privacy_topology_is_authoritative(&self) -> bool {
        self.uses_os_backend || self.backend.topology_reports_virtual_displays()
    }

    pub(crate) fn lock_state(
        &self,
    ) -> Result<MutexGuard<'_, VirtualDisplayRuntimeState>, InfraError> {
        self.state.lock().map_err(|_| InfraError::VirtualDisplay {
            reason: "The virtual display state lock is poisoned".to_owned(),
        })
    }

    pub(crate) fn merge_persisted(&self) -> Result<(), InfraError> {
        let Some(ref path) = self.state_path else {
            return Ok(());
        };
        let disk = load_persisted_state(path)?;
        let mut state = self.lock_state()?;
        match disk {
            Some(disk) if disk.active_handles.is_empty() && disk.active_idd_slots.is_empty() => {
                state.drop_recovered_entries();
                drop(state);
                let _ = remove_persisted_state(path);
            }
            Some(disk) => {
                state.drop_recovered_entries();
                state.merge_disk(disk);
            }
            None => {
                state.drop_recovered_entries();
            }
        }
        Ok(())
    }

    pub(crate) fn sync_persisted(&self) -> Result<(), InfraError> {
        let Some(ref path) = self.state_path else {
            return Ok(());
        };
        save_persisted_state(path, &*self.lock_state()?)
    }
}

impl VirtualDisplayPort for SystemVirtualDisplayPort {
    fn create_or_activate(
        &self,
        mut spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, AppError> {
        validate_virtual_display_spec(spec)?;
        let mount = self.lock_mount()?;
        self.merge_persisted()?;
        let slot = {
            let g = self.lock_state()?;
            let free = usize::from(spec.slot) < MAX_EXTENDED_VIRTUAL_DISPLAYS
                && !g.is_slot_occupied(spec.slot);
            if free { spec.slot } else { g.next_free_slot()? }
        };
        let mode = if spec.make_primary || spec.mode == VirtualDisplayMode::SuperScreenExclusive {
            VirtualDisplayMountMode::SuperScreenExclusive
        } else {
            VirtualDisplayMountMode::Extended
        };
        spec.slot = slot;
        self.attach_slot_with_owner_locked(
            &mount,
            slot,
            spec,
            mode,
            VirtualDisplayOwnerKind::UserManual,
        )
    }

    fn restore_physical_topology(&self, handle: &VirtualDisplayHandle) -> Result<(), AppError> {
        restore_physical_topology_impl(self, handle).map_err(RestorePhysicalError::into_app_error)
    }

    fn take_device_rebindings(&self) -> Vec<(String, String)> {
        self.pending_device_rebindings
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    fn detach_untracked_virtual_display(
        &self,
        display_id: u16,
        device_name: &str,
    ) -> Result<(), AppError> {
        self.merge_persisted()?;
        let trimmed_dev = device_name.trim();
        if trimmed_dev.is_empty() {
            return Err(AppError::InvalidState(format!(
                "Cannot confirm the device identity of virtual display #{display_id} (empty device name); the current state was kept"
            )));
        }
        let matched = {
            let g = self.lock_state()?;
            let mut matches = g.active_handles.iter().filter(|item| {
                item.device_name()
                    .is_some_and(|dev| same_device_name(dev, trimmed_dev))
            });
            let matched = matches.next();
            if let Some(handle) = matched {
                let slot = VirtualDisplayRuntimeState::effective_slot(handle);
                if matches.next().is_some() {
                    return Err(AppError::InvalidState(format!(
                        "Several slots map to device {trimmed_dev}. Refresh the display list and try again"
                    )));
                }
                if g.slot_owners.get(&slot) == Some(&VirtualDisplayOwnerKind::PrivacyTakeover) {
                    return Err(AppError::InvalidState(
                        "The dedicated privacy display will be released automatically by privacy mode".to_owned(),
                    ));
                }
            }
            matched.cloned()
        };
        if let Some(found) = matched {
            return self.restore_physical_topology(&found);
        }
        self.require_online_virtual_device(trimmed_dev)?;
        if cg_virtual_device(&trimmed_dev.to_ascii_lowercase()).is_some() {
            return Err(AppError::InvalidState(
                "The managed handle of this macOS virtual display was not found. Refresh the display list and try again".to_owned(),
            ));
        }
        let fallback = VirtualDisplayHandle::new(display_id, format!("device={trimmed_dev}"));
        self.backend.destroy_virtual_display(&fallback)?;
        Ok(())
    }

    fn restore_all(&self) -> Result<(), AppError> {
        let _mount = self.lock_mount()?;
        drain_all_virtual_displays_on_port(self)
    }
}

fn restore_physical_topology_impl(
    port: &SystemVirtualDisplayPort,
    handle: &VirtualDisplayHandle,
) -> Result<(), RestorePhysicalError> {
    let _mount = port.lock_mount()?;
    port.merge_persisted()?;
    let (matched, restore, records, conflict, recovered) = {
        let g = port.lock_state()?;
        let found = g
            .active_handles
            .iter()
            .find(|item| !handle.token.trim().is_empty() && item.token == handle.token)
            .cloned();
        if let Some(target) = &found {
            let slot = VirtualDisplayRuntimeState::effective_slot(target);
            let owner = g.slot_owners.get(&slot);
            if owner == Some(&VirtualDisplayOwnerKind::HeadlessPrimary)
                && g.headless_session_refs > 0
            {
                return Err(AppError::InvalidState(
                    "A headless session is using this display; it will be reclaimed automatically after the last session disconnects".to_owned(),
                )
                .into());
            }
            if g.privacy_reused_slot == Some(slot)
                || (owner == Some(&VirtualDisplayOwnerKind::PrivacyTakeover)
                    && g.privacy_takeover_refs > 0)
            {
                return Err(AppError::InvalidState(
                    "Privacy mode is using this display. Exit privacy mode first".to_owned(),
                )
                .into());
            }
        }
        let restore = match (&found, &g.baseline_snapshot) {
            (Some(target), Some(base)) if g.active_handles.len() == 1 => Some((
                base.clone(),
                g.baseline_ccd_snapshot.clone(),
                g.claimed_devices(Some(VirtualDisplayRuntimeState::effective_slot(target))),
            )),
            _ => None,
        };
        let recovered = found
            .as_ref()
            .and_then(|target| g.recovered_idd_record(target));
        (
            found,
            restore,
            g.active_idd_slots.clone(),
            g.conflicting_slot_device(),
            recovered,
        )
    };
    let Some(target) = matched else {
        let device = handle.device_name().ok_or_else(|| {
            AppError::InvalidState("The virtual display token has no device identity. Refresh the display list and try again".to_owned())
        })?;
        port.require_online_virtual_device(device)?;
        return Err(AppError::InvalidState(format!(
            "Device {device} is still online but its handle is no longer valid. Refresh the display list and try again"
        ))
        .into());
    };
    if let Some(slot) = conflict {
        return Err(AppError::InvalidState(format!(
            "The device record of virtual display slot {slot} conflicts; the operation was stopped and the restore record kept. Refresh the display list and try again"
        ))
        .into());
    }
    if let Some(record) = &recovered
        && recovered_index_unconfirmed(record)
    {
        return Err(unconfirmed_recovered_index_error(&record.device_name).into());
    }
    verify_idd_recovery_without_relight(port, &records)?;
    if let Some((base, ccd, preserved)) = restore {
        port.backend
            .restore_topology_preserving_virtuals(&base, ccd.as_ref(), &preserved)?;
    }
    let slot = VirtualDisplayRuntimeState::effective_slot(&target);
    port.backend.destroy_virtual_display(&target)?;
    let rebindings = port.backend.take_device_rebindings()?;
    queue_device_rebindings(&port.pending_device_rebindings, &rebindings);
    if let Some(record) = recovered {
        port.backend.release_protected_idd_slot(&record)?;
    }
    let rebindings_after_protected = port.backend.take_device_rebindings()?;
    queue_device_rebindings(&port.pending_device_rebindings, &rebindings_after_protected);
    {
        let mut gate = port.lock_state()?;
        gate.remove_slot_records(&target, slot);
        apply_handle_device_rebindings(&mut gate, &rebindings);
        apply_handle_device_rebindings(&mut gate, &rebindings_after_protected);
    }
    port.sync_persisted()?;
    Ok(())
}
