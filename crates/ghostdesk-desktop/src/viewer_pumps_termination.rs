//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{AppError, ViewerSessionSnapshot};
use ghostdesk_domain::SessionGeneration;
use ghostdesk_media::ViewerMediaRunner;
use ghostdesk_transport::VideoRecvEvent;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::{
    control::{spawn_service_takeover_auto_reconnect, teardown_viewer_pipelines},
    video_stream_termination_reason,
};
use crate::viewer_session::LiveViewerSession;

const VIDEO_TERMINATION_GRACE: Duration = Duration::from_millis(120);

pub(super) struct ViewerTerminationCoordinator {
    session: Arc<LiveViewerSession>,
    generation: SessionGeneration,
    runner_arc: Arc<Mutex<Option<ViewerMediaRunner>>>,
    secondary_decoders: Arc<Mutex<HashMap<u16, ViewerMediaRunner>>>,
    cancel: CancellationToken,
    auto_reconnect_on_service_takeover: AtomicBool,
    control_reason: Mutex<Option<String>>,
    control_reason_notify: Notify,
    handled: AtomicBool,
    teardown_started: AtomicBool,
}

impl ViewerTerminationCoordinator {
    pub(super) fn new(
        session: Arc<LiveViewerSession>,
        generation: SessionGeneration,
        runner_arc: Arc<Mutex<Option<ViewerMediaRunner>>>,
        secondary_decoders: Arc<Mutex<HashMap<u16, ViewerMediaRunner>>>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            session,
            generation,
            runner_arc,
            secondary_decoders,
            cancel,
            auto_reconnect_on_service_takeover: AtomicBool::new(false),
            control_reason: Mutex::new(None),
            control_reason_notify: Notify::new(),
            handled: AtomicBool::new(false),
            teardown_started: AtomicBool::new(false),
        }
    }

    pub(super) fn mark_service_takeover_auto_reconnect(&self) {
        self.auto_reconnect_on_service_takeover
            .store(true, Ordering::Release);
    }

    fn note_control_closing(&self, reason: String) {
        let mut slot = self
            .control_reason
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(reason);
        }
        drop(slot);
        self.control_reason_notify.notify_waiters();
    }

    fn control_reason(&self) -> Option<String> {
        self.control_reason
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn is_user_aborted(&self) -> bool {
        self.session.closed_by_user.load(Ordering::Acquire)
            || (!self.teardown_started.load(Ordering::Acquire) && self.cancel.is_cancelled())
    }

    pub(super) async fn finish_remote_termination(
        &self,
        reason: String,
    ) -> Option<ViewerSessionSnapshot> {
        if self.is_user_aborted() || self.handled.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.teardown_started.store(true, Ordering::Release);
        let closed = teardown_viewer_pipelines(
            &self.session,
            self.generation,
            &reason,
            &self.runner_arc,
            &self.secondary_decoders,
            &self.cancel,
        )
        .await?;
        if self.is_user_aborted() {
            return None;
        }
        if self
            .auto_reconnect_on_service_takeover
            .load(Ordering::Acquire)
        {
            self.session
                .service_takeover_reconnecting
                .store(true, Ordering::Release);
            self.session.notify_all_session_windows();
            spawn_service_takeover_auto_reconnect(Arc::clone(&self.session), closed.generation);
        } else if self
            .session
            .record_remote_failure_once(closed.generation, reason)
        {
            self.session.notify_all_session_windows();
        }
        Some(closed)
    }

    pub(super) async fn handle_control_termination(
        &self,
        reason: String,
    ) -> Option<ViewerSessionSnapshot> {
        self.note_control_closing(reason.clone());
        if self.is_user_aborted() {
            return None;
        }
        self.finish_remote_termination(reason).await
    }

    pub(super) async fn handle_video_stream_end(
        self: &Arc<Self>,
        result: Result<Option<VideoRecvEvent>, AppError>,
    ) -> Option<ViewerSessionSnapshot> {
        let video_reason = video_stream_termination_reason(&result)?;
        if self.is_user_aborted() {
            return None;
        }
        if self.control_reason().is_none() && !self.cancel.is_cancelled() {
            let notified = self.control_reason_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let grace = tokio::time::sleep(VIDEO_TERMINATION_GRACE);
            tokio::pin!(grace);
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return None,
                _ = &mut notified => {}
                _ = &mut grace => {}
            }
        }
        if self.is_user_aborted() {
            return None;
        }
        let reason = self.control_reason().unwrap_or(video_reason);
        warn!(%reason, "The controller video receive channel ended early; moving to unified termination and service recovery decisions");
        self.finish_remote_termination(reason).await
    }
}
