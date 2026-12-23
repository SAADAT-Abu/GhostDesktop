//! @author kongweiguang

use std::{collections::HashSet, time::Duration};

use ghostdesk_application::{
    AppError, ControlMessage, HostSessionOrchestrator, SessionTopologySyncState, SystemControlKind,
    ports::media::{DisplayInfo, VirtualDisplayHandle},
};
use ghostdesk_media::{CaptureFactory, capture::VirtualDisplaySettleTracker};

use crate::host_control::{ControlRxContext, send_system_control_ack};

const VIRTUAL_DISPLAY_POLL_STEP: Duration = Duration::from_millis(100);
const VIRTUAL_DISPLAY_POLL_MAX_STEPS: usize = 15;
const VIRTUAL_DISPLAY_SETTLE_STREAK: usize = 2;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TopologyApply {
    pub committed: bool,
    pub delivered: bool,
}

impl TopologyApply {
    const fn rejected() -> Self {
        Self {
            committed: false,
            delivered: false,
        }
    }

    const fn committed() -> Self {
        Self {
            committed: true,
            delivered: false,
        }
    }
}

pub(super) async fn poll_dxgi_virtual_display(
    orchestrator: &HostSessionOrchestrator,
    prev_names: &HashSet<String>,
    expected_device_name: Option<&str>,
) -> Option<(u16, Vec<DisplayInfo>)> {
    let mut settle = VirtualDisplaySettleTracker::new(VIRTUAL_DISPLAY_SETTLE_STREAK);
    for step in 0..VIRTUAL_DISPLAY_POLL_MAX_STEPS {
        if step > 0 {
            tokio::time::sleep(VIRTUAL_DISPLAY_POLL_STEP).await;
        }
        let latest = enumerate_displays_blocking(orchestrator).await;
        let found =
            SessionTopologySyncState::attachment_target(&latest, prev_names, expected_device_name);
        if settle.observe(found)
            && let Some(settled) = found
        {
            return Some((settled.id, latest));
        }
    }
    None
}

pub(super) async fn enumerate_displays_blocking(
    orchestrator: &HostSessionOrchestrator,
) -> Vec<DisplayInfo> {
    let injected = orchestrator.display_enumerator();
    tokio::task::spawn_blocking(move || match injected {
        Some(enumerate) => enumerate(),
        None => CaptureFactory::enumerate_displays().unwrap_or_default(),
    })
    .await
    .unwrap_or_default()
}

pub(super) async fn apply_runner_and_broadcast_topology(
    ctx: &ControlRxContext,
    base_gen: u64,
    action: SystemControlKind,
    refreshed: Vec<DisplayInfo>,
    attachment: Option<(&VirtualDisplayHandle, u16)>,
) -> TopologyApply {
    if ctx.cancel_ctrl.is_cancelled() {
        return TopologyApply::rejected();
    }
    let descriptors = SessionTopologySyncState::probe_descriptors(&refreshed);
    let Some(generation) = ctx.orchestrator.try_commit_control_displays(
        ctx.session_id,
        base_gen,
        descriptors.clone(),
        attachment,
    ) else {
        return TopologyApply::rejected();
    };
    let switch_to_display = match action {
        SystemControlKind::DetachVirtualDisplay => {
            let Some(active) = ctx
                .orchestrator
                .control_switch_target(ctx.session_id, generation)
            else {
                return TopologyApply::committed();
            };
            Some(active)
        }
        SystemControlKind::RestoreDisplays => refreshed
            .iter()
            .find(|display| display.is_primary)
            .or_else(|| refreshed.first())
            .map(|display| display.id),
        _ => attachment.map(|(_, target)| target),
    };
    let expected_active =
        switch_to_display.filter(|_| action != SystemControlKind::RestoreDisplays);
    let current = || {
        !ctx.cancel_ctrl.is_cancelled()
            && ctx
                .orchestrator
                .control_target_current(ctx.session_id, generation, expected_active)
    };
    let active_ids: HashSet<u16> = refreshed.iter().map(|d| d.id).collect();
    ctx.subordinate_runners
        .prune_removed_displays(&active_ids)
        .await;
    {
        let mut injector = ctx
            .injector_for_ctrl
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !current() {
            return TopologyApply::committed();
        }
        injector.update_displays(refreshed);
    }
    if let Some(display_id) = switch_to_display {
        if !active_ids.contains(&display_id) {
            return TopologyApply::committed();
        }
        let _runner_guard = ctx.runner_op_lock.lock().await;
        if !current() {
            return TopologyApply::committed();
        }
        if let Err(error) = ctx
            .subordinate_runners
            .confirm_primary_display_switch(display_id, ctx.capture_backend)
            .await
        {
            tracing::debug!(%error, "Failed to confirm the topology display switch; keeping the old binding");
            return TopologyApply::committed();
        }
    }
    let message = ControlMessage::DisplayTopology(descriptors);
    let result = SessionTopologySyncState::publish_control(
        current,
        || {
            let guard = ctx
                .runner_for_ctrl
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !current() {
                return Err(AppError::Cancelled(
                    "The topology changed while waiting for the display switch".into(),
                ));
            }
            if let Some(runner) = guard.as_ref() {
                runner.request_idr();
            }
            Ok(())
        },
        ctx.webrtc_slot
            .send_control_prefer_p2p(&ctx.peer_ctrl, &message),
    )
    .await;
    if let Err(error) = &result {
        tracing::debug!(%error, "The display switch or topology send did not finish");
    }
    TopologyApply {
        committed: true,
        delivered: result.is_ok(),
    }
}

pub(super) async fn switch_runner_and_broadcast_topology(
    ctx: &ControlRxContext,
    base_gen: u64,
    refreshed: Vec<DisplayInfo>,
    ack_kind: SystemControlKind,
) {
    let applied = apply_runner_and_broadcast_topology(ctx, base_gen, ack_kind, refreshed, None)
        .await
        .delivered;
    if !ctx.cancel_ctrl.is_cancelled() && ctx.orchestrator.is_session_active(ctx.session_id) {
        send_system_control_ack(
            &ctx.peer_ctrl,
            &ctx.webrtc_slot,
            ack_kind,
            applied,
            (!applied).then(|| "The display state changed. Please refresh and retry".to_owned()),
        )
        .await;
    }
}
