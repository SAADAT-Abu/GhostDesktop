//! @author kongweiguang

use std::sync::{Arc, atomic::Ordering};

use ghostdesk_application::{
    CursorPresentationUpdate, CursorShapeUpdate, CursorStreamScope, DisplayModeDescriptor,
    InstalledAppDescriptor, ViewerCursorCoordinator,
    ports::media::{DecodedFrame, PixelFormat},
};
use ghostdesk_media::AtomicLatestFrameSlot;
pub use ghostdesk_ui::bridge::ViewerCursorSnapshot;
use ghostdesk_ui::{AckOutcome, SystemControlAck, TrackedSystemControlAck};
use tokio::sync::{Notify, oneshot};

use super::{LiveViewerSession, MAX_PENDING_CONTROL_ACKS};

impl LiveViewerSession {
    pub(crate) fn reset_cursor_coordinator_for_connection(
        &self,
        generation: ghostdesk_domain::SessionGeneration,
    ) {
        self.cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reset_for_connection(generation.0);
        *self
            .latest_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        *self
            .pending_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.per_display_cursor_revisions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        *self
            .cursor_mode_reconciliation
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = super::CursorModeReconciliationState::default();
    }

    pub fn cursor_snapshot_for_display(&self, display_id: u16) -> ViewerCursorSnapshot {
        let coordinator = self
            .cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ViewerCursorSnapshot {
            capture_mode: coordinator.effective_capture_mode(display_id),
            confirmed_presentation: coordinator.confirmed_presentation(display_id),
            remote_visible: coordinator.remote_visibility(display_id),
            remote_position_norm: coordinator.remote_position_norm(display_id),
            active_shape: coordinator.current_shape(display_id),
            fallback_reason: coordinator.fallback_reason(display_id),
            generation: coordinator.connection_generation(),
        }
    }

    pub(crate) fn cursor_coordinator(&self) -> std::sync::MutexGuard<'_, ViewerCursorCoordinator> {
        self.cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub fn clear_cursor_display(&self, display_id: u16) {
        self.cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear_display(display_id);
    }

    pub fn commit_cursor_presentation_update(
        &self,
        update: CursorPresentationUpdate,
    ) -> Option<ghostdesk_application::CommittedCursorPresentation> {
        let display_id = match &update.stream {
            CursorStreamScope::Display { display_id, .. } => *display_id,
            CursorStreamScope::AppWindow { stream_slot, .. } => *stream_slot,
        };
        let (accepted, committed) = self
            .cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .on_presentation_changed_committed(update, None);
        if !accepted {
            return None;
        }
        self.bump_cursor_revision(display_id);
        self.notify_display_window(display_id);
        committed
    }

    pub fn apply_cursor_presentation_update(&self, update: CursorPresentationUpdate) -> bool {
        let Some(committed) = self.commit_cursor_presentation_update(update) else {
            return false;
        };
        if self.reconcile_committed_cursor_presentation(&committed) {
            self.notify_all_session_windows();
            return true;
        }
        false
    }

    pub fn record_frame_presented_for_display(
        &self,
        display_id: u16,
        presented_frame_seq: u64,
    ) -> bool {
        let committed = self
            .cursor_coordinator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .on_frame_presented_committed(display_id, presented_frame_seq);
        let Some(committed) = committed else {
            return false;
        };
        self.bump_cursor_revision(display_id);
        self.notify_display_window(display_id);
        if self.reconcile_committed_cursor_presentation(&committed) {
            self.notify_all_session_windows();
        }
        true
    }

    pub fn bump_cursor_revision(&self, display_id: u16) -> u64 {
        let mut guard = self
            .per_display_cursor_revisions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let next = guard.get(&display_id).copied().unwrap_or(0).wrapping_add(1);
        guard.insert(display_id, next);
        next
    }

    pub fn cursor_revision_for_display(&self, display_id: u16) -> u64 {
        self.per_display_cursor_revisions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn notify_display_window(&self, display_id: u16) {
        let active_display_id = self.orchestrator.snapshot().active_display_id;
        if active_display_id == Some(display_id) {
            self.ui_wakeup.notify_one();
        }
        if let Some(wakeup) = self
            .per_display_wakeups
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .cloned()
        {
            wakeup.notify_one();
        }
    }

    pub(crate) fn bind_latest_slot(&self, slot: Arc<AtomicLatestFrameSlot<DecodedFrame>>) {
        let wakeup = Arc::clone(&self.ui_wakeup);
        slot.set_wakeup_callback(Some(Arc::new(move || {
            wakeup.notify_one();
        })));
        *self.latest_slot.lock().unwrap_or_else(|p| p.into_inner()) = slot;
        self.ui_wakeup.notify_one();
    }

    pub fn ensure_display_slot(
        &self,
        display_id: u16,
    ) -> (Arc<AtomicLatestFrameSlot<DecodedFrame>>, Arc<Notify>) {
        let wakeup = {
            let mut wakeups = self
                .per_display_wakeups
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            Arc::clone(
                wakeups
                    .entry(display_id)
                    .or_insert_with(|| Arc::new(Notify::new())),
            )
        };
        let slot = {
            let mut slots = self
                .per_display_slots
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            Arc::clone(slots.entry(display_id).or_insert_with(|| {
                let s = Arc::new(AtomicLatestFrameSlot::new());
                let w = Arc::clone(&wakeup);
                s.set_wakeup_callback(Some(Arc::new(move || {
                    w.notify_one();
                })));
                s
            }))
        };
        (slot, wakeup)
    }

    pub(crate) fn bind_display_slot(
        &self,
        display_id: u16,
        slot: Arc<AtomicLatestFrameSlot<DecodedFrame>>,
    ) {
        let wakeup = {
            let mut wakeups = self
                .per_display_wakeups
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            Arc::clone(
                wakeups
                    .entry(display_id)
                    .or_insert_with(|| Arc::new(Notify::new())),
            )
        };
        let wakeup_cb = Arc::clone(&wakeup);
        slot.set_wakeup_callback(Some(Arc::new(move || {
            wakeup_cb.notify_one();
        })));
        self.per_display_slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(display_id, slot);
        wakeup.notify_one();
    }

    pub fn ui_wakeup(&self) -> Arc<Notify> {
        Arc::clone(&self.ui_wakeup)
    }

    pub fn display_ui_wakeup(&self, display_id: u16) -> Arc<Notify> {
        self.ensure_display_slot(display_id).1
    }

    pub fn detached_display_ids(&self) -> Vec<u16> {
        self.detached_displays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .copied()
            .collect()
    }

    pub fn is_display_detached(&self, display_id: u16) -> bool {
        self.detached_displays
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&display_id)
    }

    pub fn take_latest_decoded_frame_for_render(&self) -> Option<DecodedFrame> {
        let slot = self
            .latest_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let frame = slot.take_latest()?;
        if frame.width > 0 && frame.height > 0 {
            self.actual_width.store(frame.width, Ordering::Relaxed);
            self.actual_height.store(frame.height, Ordering::Relaxed);
        }
        Some(frame)
    }

    pub fn take_latest_decoded_frame_for_display(&self, display_id: u16) -> Option<DecodedFrame> {
        let slot = self
            .per_display_slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .cloned()?;
        slot.take_latest()
    }

    pub fn record_rendered_image(&self, image: Arc<gpui_pre::RenderImage>) {
        *self
            .last_rendered_image
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(image);
    }

    pub fn record_rendered_image_for_display(
        &self,
        display_id: u16,
        image: Arc<gpui_pre::RenderImage>,
    ) {
        self.per_display_rendered_images
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(display_id, image);
    }

    pub fn take_latest_decoded_frame(&self) -> Option<DecodedFrame> {
        let frame = self.take_latest_decoded_frame_for_render()?;
        *self
            .last_rendered_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(frame.clone());
        Some(frame)
    }

    pub fn last_frame_snapshot_for(
        &self,
        secondary_display_id: Option<u16>,
    ) -> Option<DecodedFrame> {
        if let Some(display_id) = secondary_display_id {
            let image_opt = self
                .per_display_rendered_images
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&display_id)
                .cloned();
            if let Some(frame) = image_opt.and_then(|img| decode_render_image_to_frame(&img)) {
                return Some(frame);
            }
        }
        self.last_frame_snapshot()
    }

    pub fn last_frame_snapshot(&self) -> Option<DecodedFrame> {
        let rendered_image = self
            .last_rendered_image
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(frame) = rendered_image.and_then(|img| decode_render_image_to_frame(&img)) {
            return Some(frame);
        }
        self.last_rendered_frame
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn latest_cursor_shape(&self) -> Option<CursorShapeUpdate> {
        self.latest_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn record_cursor_shape(&self, shape: CursorShapeUpdate) {
        *self
            .latest_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(shape.clone());
        *self
            .pending_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(shape);
        self.cursor_shape_seq.fetch_add(1, Ordering::AcqRel);
        self.notify_all_session_windows();
    }

    pub fn take_pending_cursor_shape(&self) -> Option<CursorShapeUpdate> {
        self.pending_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    pub fn cursor_shape_since(&self, last_seen_seq: u64) -> Option<(u64, CursorShapeUpdate)> {
        let cur = self.cursor_shape_seq.load(Ordering::Acquire);
        if cur <= last_seen_seq {
            return None;
        }
        let shape = self
            .latest_cursor_shape
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()?;
        Some((cur, shape))
    }

    pub fn take_force_ui_refresh(&self) -> bool {
        self.force_ui_refresh.swap(false, Ordering::AcqRel)
    }

    pub fn notify_all_session_windows(&self) {
        self.force_ui_refresh.store(true, Ordering::Release);
        self.ui_wakeup.notify_one();
        let wakeups: Vec<Arc<Notify>> = self
            .per_display_wakeups
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        for w in wakeups {
            w.notify_one();
        }
    }

    const fn is_security_control_action(action: ghostdesk_application::SystemControlKind) -> bool {
        matches!(
            action,
            ghostdesk_application::SystemControlKind::PrivacyScreen
                | ghostdesk_application::SystemControlKind::LockRemoteInput
        )
    }

    fn publish_security_feedback(&self, outcome: AckOutcome) {
        if outcome.message.is_empty() {
            return;
        }
        let mut guard = self
            .security_feedback
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let seq = self.security_feedback_seq.load(Ordering::Relaxed) + 1;
        if guard.len() >= MAX_PENDING_CONTROL_ACKS {
            guard.pop_front();
        }
        guard.push_back((seq, outcome));
        self.security_feedback_seq.store(seq, Ordering::Release);
    }

    pub fn push_system_control_ack(&self, ack: SystemControlAck) {
        if Self::is_security_control_action(ack.action) {
            let outcome = self
                .control_ack_tracker
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .apply_ack(&ack);
            self.publish_security_feedback(outcome);
            self.notify_all_session_windows();
            return;
        }
        self.push_system_control_ack_entry(ack);
    }

    pub fn push_tracked_system_control_ack(&self, ack: TrackedSystemControlAck) {
        let outcome = self
            .control_ack_tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .apply_tracked_ack(&ack);
        self.publish_security_feedback(outcome);
        self.notify_all_session_windows();
    }

    pub fn push_local_tracked_send_failure(
        &self,
        action: ghostdesk_application::SystemControlKind,
        request_seq: u64,
        detail: &str,
    ) {
        let outcome = self
            .control_ack_tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .apply_local_tracked_send_failure(action, request_seq, detail);
        self.publish_security_feedback(outcome);
        self.notify_all_session_windows();
    }

    pub fn reset_security_control_session(&self) {
        self.control_ack_tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reset_for_new_session();
        self.security_feedback
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.system_control_acks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.notify_all_session_windows();
    }

    pub fn security_feedback_since(&self, after_seq: u64) -> (u64, Vec<AckOutcome>) {
        let guard = self
            .security_feedback
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut newest = after_seq;
        let mut out = Vec::new();
        for (seq, outcome) in guard.iter() {
            if *seq > after_seq {
                newest = newest.max(*seq);
                out.push(outcome.clone());
            }
        }
        (newest, out)
    }

    pub fn latest_security_feedback_seq(&self) -> u64 {
        self.security_feedback_seq.load(Ordering::Acquire)
    }

    fn push_system_control_ack_entry(&self, ack: SystemControlAck) {
        let mut guard = self
            .system_control_acks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let seq = self.ack_next_seq.load(Ordering::Relaxed) + 1;
        if guard.len() >= MAX_PENDING_CONTROL_ACKS {
            guard.pop_front();
        }
        guard.push_back((seq, ack));
        self.ack_next_seq.store(seq, Ordering::Release);
        drop(guard);
        self.notify_all_session_windows();
    }

    pub fn latest_system_control_ack_seq(&self) -> u64 {
        self.ack_next_seq.load(Ordering::Acquire)
    }

    pub fn system_control_acks_since(&self, after_seq: u64) -> (u64, Vec<SystemControlAck>) {
        let guard = self
            .system_control_acks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut newest = after_seq;
        let mut out = Vec::new();
        for (seq, ack) in guard.iter() {
            if *seq > after_seq {
                newest = newest.max(*seq);
                out.push(ack.clone());
            }
        }
        (newest, out)
    }

    pub fn tracked_system_control_acks_since(
        &self,
        after_seq: u64,
    ) -> (u64, Vec<TrackedSystemControlAck>) {
        (after_seq, Vec::new())
    }

    pub fn drain_system_control_acks(&self) -> Vec<SystemControlAck> {
        self.system_control_acks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .map(|(_, ack)| ack)
            .collect()
    }

    pub fn drain_tracked_system_control_acks(&self) -> Vec<TrackedSystemControlAck> {
        Vec::new()
    }

    pub fn has_pending_system_control_acks(&self) -> bool {
        !self
            .system_control_acks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
            || !self
                .security_feedback
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty()
    }

    pub fn update_display_modes(&self, display_id: u16, modes: Vec<DisplayModeDescriptor>) {
        self.display_modes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(display_id, modes);
    }

    pub fn available_display_modes(&self, display_id: u16) -> Vec<DisplayModeDescriptor> {
        self.display_modes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&display_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn update_installed_apps(&self, apps: Vec<InstalledAppDescriptor>) {
        self.catalog.publish(apps);
        self.notify_app_waiters();
    }

    pub fn update_apps_catalog_v2(&self, apps: Vec<ghostdesk_application::AppCatalogEntryV2>) {
        self.catalog.publish(apps);
        self.notify_app_waiters();
    }

    pub fn cached_apps_catalog_v2(
        &self,
    ) -> Vec<ghostdesk_application::ports::system::RemoteAppCatalogEntry> {
        self.catalog.cached()
    }

    fn notify_app_waiters(&self) {
        let waiters: Vec<_> = self
            .installed_apps_waiters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        for tx in waiters {
            let _ = tx.send(self.cached_installed_apps());
        }
    }

    pub fn cached_installed_apps(&self) -> Vec<InstalledAppDescriptor> {
        self.catalog.cached().into_iter().map(Into::into).collect()
    }

    pub fn register_installed_apps_waiter(&self) -> oneshot::Receiver<Vec<InstalledAppDescriptor>> {
        let (tx, rx) = oneshot::channel();
        self.installed_apps_waiters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(tx);
        rx
    }

    pub(crate) fn begin_host_mute_request(&self, muted: bool) {
        let mut tracker = self
            .host_mute_tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        tracker.pending.push_back(muted);
        self.host_muted.store(muted, Ordering::Relaxed);
    }

    pub fn apply_host_mute_ack(&self, accepted: bool) -> bool {
        let mut tracker = self
            .host_mute_tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let requested = tracker.pending.pop_front();
        if accepted {
            tracker.confirmed =
                requested.unwrap_or_else(|| self.host_muted.load(Ordering::Relaxed));
        }
        let effective = tracker.pending.back().copied().unwrap_or(tracker.confirmed);
        self.host_muted.store(effective, Ordering::Relaxed);
        effective
    }

    pub(crate) fn reset_host_mute_state(&self) {
        let mut tracker = self
            .host_mute_tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        tracker.confirmed = false;
        tracker.pending.clear();
        self.host_muted.store(false, Ordering::Relaxed);
    }

    pub fn device_name(&self) -> String {
        self.device_name
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn update_device_name(&self, next: String) -> bool {
        let cleaned: String = next.trim().chars().take(64).collect();
        if cleaned.is_empty() {
            return false;
        }
        let mut guard = self.device_name.write().unwrap_or_else(|p| p.into_inner());
        if *guard == cleaned {
            return false;
        }
        *guard = cleaned;
        true
    }

    pub fn set_on_remote_host_name(&self, hook: super::RemoteHostNameHook) {
        *self
            .on_remote_host_name
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    pub(crate) fn notify_remote_host_name(
        &self,
        remote_os: Option<ghostdesk_domain::DeviceOs>,
        raw_host_name: &str,
    ) {
        let trimmed = raw_host_name.trim();
        if ghostdesk_application::is_placeholder_device_name(trimmed) {
            return;
        }
        let clean_name: String = trimmed.chars().take(64).collect();
        let target_endpoint = self.orchestrator.snapshot().target_endpoint;
        let cur = self.device_name();
        if (ghostdesk_application::is_placeholder_device_name(&cur)
            || cur == target_endpoint.short_label())
            && self.update_device_name(clean_name.clone())
        {
            self.notify_all_session_windows();
        }
        let hook = self
            .on_remote_host_name
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(cb) = hook {
            cb(target_endpoint, remote_os, clean_name);
        }
    }
}

fn decode_render_image_to_frame(image: &gpui_pre::RenderImage) -> Option<DecodedFrame> {
    let bytes = image.as_bytes(0)?;
    let sz = image.size(0);
    let width = u32::try_from(sz.width.0).unwrap_or(0);
    let height = u32::try_from(sz.height.0).unwrap_or(0);
    if width == 0 || height == 0 {
        return None;
    }
    Some(DecodedFrame {
        frame_seq: 0,
        capture_timestamp_us: 0,
        decode_time_us: 0,
        width,
        height,
        stride: width.saturating_mul(4),
        pixel_format: PixelFormat::Bgra8,
        data: bytes.to_vec(),
    })
}
