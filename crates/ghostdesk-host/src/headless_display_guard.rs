//! @author kongweiguang

use std::{
    collections::HashSet,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use ghostdesk_application::{
    AppError, ControlMessage, HostSessionOrchestrator,
    ports::{media::DisplayInfo, transport::PeerTransport},
};
use ghostdesk_domain::SessionId;
use ghostdesk_infrastructure::{HEADLESS_RECLAIM_GRACE, SystemVirtualDisplayPort};
use ghostdesk_media::CaptureFactory;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::shared_peer::display_infos_to_descriptors;

const HEADLESS_DISPLAY_POLL_STEP: Duration = Duration::from_millis(100);
const HEADLESS_DISPLAY_POLL_ATTEMPTS: usize = 30;

pub fn map_headless_mount_failure(err: &AppError) -> AppError {
    let raw = err.to_string();
    let detail = ghostdesk_application::strip_redundant_media_error_prefix(&raw);
    AppError::Media(format!(
        "The headless host failed to mount the virtual primary display automatically: {detail}"
    ))
}

pub struct HeadlessDisplayGuard {
    port: Option<Arc<SystemVirtualDisplayPort>>,
    held_sessions: Arc<StdMutex<HashSet<SessionId>>>,
    deferred_reclaim_epoch: Arc<StdMutex<Option<u64>>>,
    reclaim_grace: Duration,
}

impl HeadlessDisplayGuard {
    pub fn new(port: Option<Arc<SystemVirtualDisplayPort>>) -> Self {
        Self {
            port,
            held_sessions: Arc::new(StdMutex::new(HashSet::new())),
            deferred_reclaim_epoch: Arc::new(StdMutex::new(None)),
            reclaim_grace: HEADLESS_RECLAIM_GRACE,
        }
    }

    pub fn with_reclaim_grace(
        port: Option<Arc<SystemVirtualDisplayPort>>,
        reclaim_grace: Duration,
    ) -> Self {
        Self {
            port,
            held_sessions: Arc::new(StdMutex::new(HashSet::new())),
            deferred_reclaim_epoch: Arc::new(StdMutex::new(None)),
            reclaim_grace,
        }
    }

    pub fn held_session_count(&self) -> usize {
        self.held_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    pub async fn ensure_display_after_auth(
        &self,
        session_id: SessionId,
        width: u32,
        height: u32,
        refresh_hz: u16,
        has_active_displays: bool,
    ) -> Result<bool, AppError> {
        if has_active_displays {
            return Ok(false);
        }
        let Some(port) = self.port.clone() else {
            return Ok(false);
        };
        let w = width.clamp(640, 3840);
        let h = height.clamp(480, 2160);
        let hz = refresh_hz.clamp(30, 120);
        let acquired = tokio::task::spawn_blocking(move || port.acquire_headless_session(w, h, hz))
            .await
            .map_err(|err| {
                AppError::Internal(format!(
                    "The task requesting the headless virtual primary display failed: {err}"
                ))
            })??;
        if acquired.is_some() {
            *self
                .deferred_reclaim_epoch
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = None;
            self.held_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(session_id);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn release_session_and_schedule_reclaim<F>(
        &self,
        session_id: SessionId,
        cancel: CancellationToken,
        active_sessions_count: F,
    ) where
        F: Fn() -> usize + Send + Sync + 'static,
    {
        self.release_session_with_policy(session_id, false, cancel, active_sessions_count);
    }

    pub fn release_session_with_policy<F>(
        &self,
        session_id: SessionId,
        keep_on_disconnect: bool,
        cancel: CancellationToken,
        active_sessions_count: F,
    ) where
        F: Fn() -> usize + Send + Sync + 'static,
    {
        self.release_session_with_keep_probe(
            session_id,
            move || keep_on_disconnect,
            cancel,
            active_sessions_count,
        );
    }

    pub fn release_session_with_keep_probe<F, K>(
        &self,
        session_id: SessionId,
        should_keep: K,
        cancel: CancellationToken,
        active_sessions_count: F,
    ) where
        F: Fn() -> usize + Send + Sync + 'static,
        K: Fn() -> bool + Send + Sync + 'static,
    {
        let removed = self
            .held_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&session_id);
        if !removed {
            return;
        }
        let Some(port) = self.port.clone() else {
            return;
        };
        let epoch = match port.release_headless_session() {
            Ok(Some(epoch)) => epoch,
            Ok(None) => return,
            Err(err) => {
                warn!(%session_id, "The headless host failed to release the virtual primary display reference: {err}");
                return;
            }
        };
        if Self::defer_reclaim_if_kept(&self.deferred_reclaim_epoch, epoch, &should_keep) {
            info!(
                %session_id,
                epoch,
                "Released the headless session reference; because “Keep virtual displays after remote control disconnects” is on, reclaiming the idle headless primary virtual display is deferred"
            );
            return;
        }
        self.spawn_reclaim_task(port, epoch, cancel, active_sessions_count, should_keep);
    }

    pub fn schedule_deferred_reclaim_if_idle<F, K>(
        &self,
        cancel: CancellationToken,
        active_sessions_count: F,
        should_keep: K,
    ) -> bool
    where
        F: Fn() -> usize + Send + Sync + 'static,
        K: Fn() -> bool + Send + Sync + 'static,
    {
        if !self
            .held_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
        {
            return false;
        }
        let epoch = {
            let mut deferred = self
                .deferred_reclaim_epoch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if should_keep() {
                return false;
            }
            deferred.take()
        };
        let Some(epoch) = epoch else {
            return false;
        };
        let Some(port) = self.port.clone() else {
            return false;
        };
        self.spawn_reclaim_task(port, epoch, cancel, active_sessions_count, should_keep);
        true
    }

    fn defer_reclaim_if_kept(
        slot: &StdMutex<Option<u64>>,
        epoch: u64,
        should_keep: &impl Fn() -> bool,
    ) -> bool {
        let mut deferred = slot.lock().unwrap_or_else(|p| p.into_inner());
        let keep = should_keep();
        if deferred.is_none_or(|pending| epoch.wrapping_sub(pending).cast_signed() >= 0) {
            *deferred = keep.then_some(epoch);
        }
        keep
    }

    fn spawn_reclaim_task<F, K>(
        &self,
        port: Arc<SystemVirtualDisplayPort>,
        epoch: u64,
        cancel: CancellationToken,
        active_sessions_count: F,
        should_keep: K,
    ) where
        F: Fn() -> usize + Send + Sync + 'static,
        K: Fn() -> bool + Send + Sync + 'static,
    {
        let grace = self.reclaim_grace;
        let held_sessions = Arc::clone(&self.held_sessions);
        let deferred_reclaim_epoch = Arc::clone(&self.deferred_reclaim_epoch);
        debug!(
            epoch,
            grace_secs = grace.as_secs(),
            "Scheduled the delayed reclaim of the headless host virtual primary display"
        );
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(grace) => {}
            }
            if !held_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty()
            {
                return;
            }
            if Self::defer_reclaim_if_kept(&deferred_reclaim_epoch, epoch, &should_keep) {
                debug!(
                    epoch,
                    "The user turned on “Keep the virtual display after remote control disconnects” during the grace period; cancelling the headless host virtual primary display reclaim"
                );
                return;
            }
            let active_now = active_sessions_count();
            let res = tokio::task::spawn_blocking(move || {
                port.reclaim_headless_if_idle(epoch, active_now)
            })
            .await;
            match res {
                Ok(Ok(true)) => info!(
                    epoch,
                    "The headless host automatic virtual primary display was idle when the grace period ended and was reclaimed automatically"
                ),
                Ok(Ok(false)) => {
                    debug!(
                        epoch,
                        active_now,
                        "The headless host delayed reclaim was cancelled by a reconnect/active session, or kept by the only-display anti-black-screen protection"
                    )
                }
                Ok(Err(err)) => warn!(
                    epoch,
                    "The headless host failed to reclaim the virtual primary display after the delay: {err}"
                ),
                Err(err) => warn!(
                    epoch,
                    "The headless host delayed reclaim blocking task failed: {err}"
                ),
            }
        });
    }

    pub fn clear_all(&self) {
        self.held_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        *self
            .deferred_reclaim_epoch
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }
}

fn headless_display_wait_failure() -> AppError {
    AppError::Media(
        "The virtual display was started, but the system did not detect a usable screen in the expected time. Please check the virtual display driver status and retry"
            .to_owned(),
    )
}

async fn poll_headless_displays_until<F>(
    attempts: usize,
    step: Duration,
    enumerate: F,
) -> Result<Vec<DisplayInfo>, AppError>
where
    F: Fn() -> Result<Vec<DisplayInfo>, AppError> + Send + Sync + 'static,
{
    let enumerate = Arc::new(enumerate);
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(step).await;
        }
        let probe = Arc::clone(&enumerate);
        if let Ok(found) = tokio::task::spawn_blocking(move || probe()).await
            && let Ok(list) = found
            && !list.is_empty()
        {
            return Ok(list);
        }
    }
    Err(headless_display_wait_failure())
}

pub(crate) async fn wait_and_publish_headless_displays(
    orchestrator: &HostSessionOrchestrator,
    peer: &dyn PeerTransport,
) -> Result<Vec<DisplayInfo>, AppError> {
    let latest = poll_headless_displays_until(
        HEADLESS_DISPLAY_POLL_ATTEMPTS,
        HEADLESS_DISPLAY_POLL_STEP,
        CaptureFactory::enumerate_displays,
    )
    .await?;
    let descriptors = display_infos_to_descriptors(&latest);
    orchestrator.update_displays(descriptors.clone());
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        peer.send_control(&ControlMessage::DisplayTopology(descriptors)),
    )
    .await;
    Ok(latest)
}

#[cfg(test)]
#[path = "../tests/suites/headless_display_guard_unit.rs"]
mod unit_tests;
