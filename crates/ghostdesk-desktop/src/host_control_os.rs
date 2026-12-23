//! @author kongweiguang

#[path = "host_control_elevation.rs"]
mod elevation;
#[path = "host_control_topology.rs"]
mod topology;

pub use elevation::{
    AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL, AUTO_SWITCH_QUIC_FLUSH_DELAY,
    PHYSICAL_DISPLAY_FALLBACK_USER_HINT, execute_input_elevation_with,
    finalize_elevation_success_with, is_physical_display_mode_mismatch,
};
pub(crate) use elevation::{
    spawn_list_display_modes_op, spawn_list_installed_apps_op, spawn_request_input_elevation_op,
    spawn_set_display_scale_op,
};

use std::{collections::HashSet, sync::Arc, time::Duration};

use ghostdesk_application::{
    AppError, ControlMessage, SECURITY_RESOURCE_INPUT_LOCK, SECURITY_RESOURCE_PRIVACY_SCREEN,
    SecurityCommandOutcome, SystemControlKind, compensate_privacy_mode_to_prior_mode,
    host::host_orchestrator::PendingDisplayAttach, register_security_command,
    run_security_command_with_cancel,
};
use ghostdesk_domain::{PrivacyScreenMode, VirtualDisplayMode};
use tracing::warn;

use topology::{
    apply_runner_and_broadcast_topology, enumerate_displays_blocking, poll_dxgi_virtual_display,
    switch_runner_and_broadcast_topology,
};

use crate::host_control::{
    ControlRxContext, HostPowerSessionGuard, TrackedSystemAckRequest, restore_power_guard_bounded,
    send_system_control_ack, send_system_control_ack_tracked,
};

pub(crate) const OS_CONTROL_OP_TIMEOUT: Duration = Duration::from_secs(6);

pub(crate) async fn run_blocking_bounded<T, F>(op_label: &'static str, op: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
{
    match tokio::time::timeout(OS_CONTROL_OP_TIMEOUT, tokio::task::spawn_blocking(op)).await {
        Ok(Ok(Ok(val))) => Ok(val),
        Ok(Ok(Err(err))) => Err(err.to_string()),
        Ok(Err(err)) => Err(format!("The {op_label} task failed: {err}")),
        Err(_) => Err(format!("{op_label} timed out (6s)")),
    }
}

pub(crate) fn spawn_bounded_system_ack_op<F, M>(
    ctx: Arc<ControlRxContext>,
    kind: SystemControlKind,
    op_label: &'static str,
    op: F,
    on_success: M,
) where
    F: FnOnce() -> Result<(), AppError> + Send + 'static,
    M: FnOnce(&HostPowerSessionGuard) + Send + 'static,
{
    spawn_system_ack_op_inner(ctx, kind, None, op_label, op, on_success);
}

struct SecurityControlOpMeta {
    kind: SystemControlKind,
    request_seq: Option<u64>,
    op_label: &'static str,
    owner: String,
}

fn spawn_security_control_op<F, M, C>(
    ctx: Arc<ControlRxContext>,
    meta: SecurityControlOpMeta,
    op: F,
    on_success: M,
    compensate: C,
) where
    F: FnOnce(&ghostdesk_application::SecurityCommandTicket) -> Result<(), AppError>
        + Send
        + 'static,
    M: FnOnce(&HostPowerSessionGuard) + Send + 'static,
    C: Fn(&ghostdesk_application::SecurityCommandTicket) -> Result<(), AppError>
        + Send
        + Sync
        + 'static,
{
    let SecurityControlOpMeta {
        kind,
        request_seq,
        op_label,
        owner,
    } = meta;
    let canonical_target = match kind {
        SystemControlKind::PrivacyScreen => SECURITY_RESOURCE_PRIVACY_SCREEN,
        SystemControlKind::LockRemoteInput => SECURITY_RESOURCE_INPUT_LOCK,
        _ => op_label,
    };
    let credential = register_security_command(&owner, canonical_target, OS_CONTROL_OP_TIMEOUT);
    let cancel_ctrl = ctx.cancel_ctrl.clone();
    tokio::spawn(async move {
        let outcome = run_security_command_with_cancel(
            credential,
            OS_CONTROL_OP_TIMEOUT,
            op,
            compensate,
            move || cancel_ctrl.is_cancelled(),
        )
        .await;
        let (accepted, detail) = match outcome {
            SecurityCommandOutcome::Applied => {
                on_success(&ctx.power_guard);
                (true, None)
            }
            SecurityCommandOutcome::Failed(reason) => {
                warn!(session_id = %ctx.session_id, action = ?kind, "{op_label} failed: {reason}");
                (false, Some(reason))
            }
            SecurityCommandOutcome::AbortedBeforeEffect => (
                false,
                Some(format!(
                    "{op_label} timed out/was revoked before producing system side effects and did not run"
                )),
            ),
            SecurityCommandOutcome::RevokedAfterEffect {
                op_error,
                compensation_error,
            } => {
                if ctx.cancel_ctrl.is_cancelled() {
                    restore_power_guard_bounded(ctx.power_guard.clone(), true).await;
                }
                warn!(
                    session_id = %ctx.session_id,
                    action = ?kind,
                    op_error = op_error.as_deref().unwrap_or(""),
                    compensation_error = compensation_error.as_deref().unwrap_or(""),
                    "The token was revoked after calling {op_label}; compensating recovery triggered"
                );
                let detail = match (op_error, compensation_error) {
                    (_, Some(comp)) => format!("The security command was revoked and the compensating recovery failed: {comp}"),
                    (Some(op), None) => format!("The security command was revoked and the original operation failed: {op}"),
                    (None, None) => "The security command was revoked; the late side effect was compensated and recovered".to_owned(),
                };
                (false, Some(detail))
            }
            SecurityCommandOutcome::TimedOut => {
                warn!(session_id = %ctx.session_id, action = ?kind, "{op_label} timed out; the command token was revoked");
                (
                    false,
                    Some(format!(
                        "{op_label} timed out (6s); the token was revoked and late effects are blocked"
                    )),
                )
            }
        };
        match request_seq {
            Some(seq) => {
                send_system_control_ack_tracked(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    &ctx.system_control,
                    &ctx.proactive_push_mailbox,
                    &ctx.security_ack_tx_lock,
                    TrackedSystemAckRequest {
                        action: kind,
                        owner: Some(&owner),
                        request_seq: seq,
                        accepted,
                        detail,
                    },
                )
                .await;
            }
            None => {
                send_system_control_ack(&ctx.peer_ctrl, &ctx.webrtc_slot, kind, accepted, detail)
                    .await;
            }
        }
    });
}

fn spawn_system_ack_op_inner<F, M>(
    ctx: Arc<ControlRxContext>,
    kind: SystemControlKind,
    request_seq: Option<u64>,
    op_label: &'static str,
    op: F,
    on_success: M,
) where
    F: FnOnce() -> Result<(), AppError> + Send + 'static,
    M: FnOnce(&HostPowerSessionGuard) + Send + 'static,
{
    tokio::spawn(async move {
        match run_blocking_bounded(op_label, op).await {
            Ok(()) => {
                on_success(&ctx.power_guard);
                if ctx.cancel_ctrl.is_cancelled() {
                    restore_power_guard_bounded(ctx.power_guard.clone(), true).await;
                    return;
                }
                match request_seq {
                    Some(seq) => {
                        send_system_control_ack_tracked(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            &ctx.system_control,
                            &ctx.proactive_push_mailbox,
                            &ctx.security_ack_tx_lock,
                            TrackedSystemAckRequest {
                                action: kind,
                                owner: None,
                                request_seq: seq,
                                accepted: true,
                                detail: None,
                            },
                        )
                        .await;
                    }
                    None => {
                        send_system_control_ack(&ctx.peer_ctrl, &ctx.webrtc_slot, kind, true, None)
                            .await;
                    }
                }
            }
            Err(reason) => {
                warn!(session_id = %ctx.session_id, action = ?kind, "{op_label} failed: {reason}");
                match request_seq {
                    Some(seq) => {
                        send_system_control_ack_tracked(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            &ctx.system_control,
                            &ctx.proactive_push_mailbox,
                            &ctx.security_ack_tx_lock,
                            TrackedSystemAckRequest {
                                action: kind,
                                owner: None,
                                request_seq: seq,
                                accepted: false,
                                detail: Some(reason),
                            },
                        )
                        .await;
                    }
                    None => {
                        send_system_control_ack(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            kind,
                            false,
                            Some(reason),
                        )
                        .await;
                    }
                }
            }
        }
    });
}

pub(crate) fn spawn_privacy_screen_op(ctx: Arc<ControlRxContext>, enabled: bool) {
    let sys = Arc::clone(&ctx.system_control);
    let compensate_sys = Arc::clone(&ctx.system_control);
    let prior_mode = ctx.system_control.effective_privacy_mode();
    let owner = format!("host-session:{}", ctx.session_id.0);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::PrivacyScreen,
            request_seq: None,
            op_label: "Toggle the remote privacy black screen",
            owner,
        },
        move |ticket| sys.set_privacy_screen_with_ticket(enabled, ticket),
        move |guard| guard.mark_privacy_screen(enabled),
        move |ticket| {
            compensate_privacy_mode_to_prior_mode(compensate_sys.as_ref(), prior_mode, ticket)
        },
    );
}

pub(crate) fn spawn_privacy_mode_op(ctx: Arc<ControlRxContext>, mode: PrivacyScreenMode) {
    let active = mode != PrivacyScreenMode::Off;
    let sys = Arc::clone(&ctx.system_control);
    let compensate_sys = Arc::clone(&ctx.system_control);
    let prior_mode = ctx.system_control.effective_privacy_mode();
    let owner = format!("host-session:{}", ctx.session_id.0);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::PrivacyScreen,
            request_seq: None,
            op_label: "Switch the remote privacy mode",
            owner,
        },
        move |ticket| sys.set_privacy_mode_with_ticket(mode, ticket),
        move |guard| guard.mark_privacy_screen(active),
        move |ticket| {
            compensate_privacy_mode_to_prior_mode(compensate_sys.as_ref(), prior_mode, ticket)
        },
    );
}

pub(crate) fn spawn_tracked_privacy_mode_op(
    ctx: Arc<ControlRxContext>,
    mode: PrivacyScreenMode,
    request_seq: u64,
) {
    let active = mode != PrivacyScreenMode::Off;
    let sys = Arc::clone(&ctx.system_control);
    let compensate_sys = Arc::clone(&ctx.system_control);
    let prior_mode = ctx.system_control.effective_privacy_mode();
    let owner = format!("host-session:{}", ctx.session_id.0);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::PrivacyScreen,
            request_seq: Some(request_seq),
            op_label: "Switch the remote privacy mode",
            owner,
        },
        move |ticket| sys.set_privacy_mode_with_ticket(mode, ticket),
        move |guard| guard.mark_privacy_screen(active),
        move |ticket| {
            compensate_privacy_mode_to_prior_mode(compensate_sys.as_ref(), prior_mode, ticket)
        },
    );
}

pub(crate) fn spawn_lock_remote_input_op(ctx: Arc<ControlRxContext>, locked: bool) {
    let sys = Arc::clone(&ctx.system_control);
    let owner = format!("host-session:{}", ctx.session_id.0);
    let owner_for_op = owner.clone();
    let owner_for_comp = owner.clone();
    let comp_sys = Arc::clone(&ctx.system_control);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::LockRemoteInput,
            request_seq: None,
            op_label: "Switch the remote physical keyboard & mouse lock",
            owner,
        },
        move |ticket| sys.set_input_locked_for_owner_with_ticket(locked, &owner_for_op, ticket),
        move |guard| guard.mark_input_locked(locked),
        move |ticket| {
            comp_sys.set_input_locked_for_owner_with_ticket(false, &owner_for_comp, ticket)
        },
    );
}

pub(crate) fn spawn_tracked_lock_remote_input_op(
    ctx: Arc<ControlRxContext>,
    locked: bool,
    request_seq: u64,
) {
    let sys = Arc::clone(&ctx.system_control);
    let owner = format!("host-session:{}", ctx.session_id.0);
    let owner_for_op = owner.clone();
    let owner_for_comp = owner.clone();
    let comp_sys = Arc::clone(&ctx.system_control);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::LockRemoteInput,
            request_seq: Some(request_seq),
            op_label: "Switch the remote physical keyboard & mouse lock",
            owner,
        },
        move |ticket| sys.set_input_locked_for_owner_with_ticket(locked, &owner_for_op, ticket),
        move |guard| guard.mark_input_locked(locked),
        move |ticket| {
            comp_sys.set_input_locked_for_owner_with_ticket(false, &owner_for_comp, ticket)
        },
    );
}

pub(crate) fn spawn_virtual_display_op(
    ctx: Arc<ControlRxContext>,
    width: u32,
    height: u32,
    refresh_hz: u16,
    make_primary: bool,
) {
    run_virtual_display_attach_task(
        ctx,
        ControlMessage::RequestVirtualDisplay {
            width,
            height,
            refresh_hz,
            make_primary,
        },
    );
}

pub(crate) fn spawn_attach_virtual_display_op(
    ctx: Arc<ControlRxContext>,
    slot: u8,
    width: u32,
    height: u32,
    refresh_hz: u32,
    mode: VirtualDisplayMode,
) {
    run_virtual_display_attach_task(
        ctx,
        ControlMessage::AttachVirtualDisplay {
            slot,
            width,
            height,
            refresh_hz,
            mode,
        },
    );
}

async fn attach_virtual_display_locked(
    ctx: &Arc<ControlRxContext>,
    req_msg: ControlMessage,
    ack_kind: SystemControlKind,
) -> Result<(), String> {
    let prev_names: HashSet<String> = ctx
        .orchestrator
        .displays()
        .into_iter()
        .map(|d| d.name)
        .collect();
    let mut attempt = PendingDisplayAttach::begin(&ctx.orchestrator, ctx.session_id);

    let orch = Arc::clone(&ctx.orchestrator);
    let inj = Arc::clone(&ctx.injector_for_ctrl);
    let sid = ctx.session_id;
    run_blocking_bounded("Mount a virtual display", move || {
        let mut inj_guard = inj.lock().unwrap_or_else(|p| p.into_inner());
        orch.handle_control_message(sid, &req_msg, &mut **inj_guard)
    })
    .await?;

    if ctx.cancel_ctrl.is_cancelled() {
        return Ok(());
    }

    let Some((mut base_gen, mut handle)) = ctx.orchestrator.active_display_attachment(sid) else {
        rollback_attach_attempt(ctx, &attempt).await;
        return Err("No virtual display found for the current session".into());
    };
    for _ in 0..2 {
        let observed = tokio::select! {
            _ = ctx.cancel_ctrl.cancelled() => return Ok(()),
            observed = poll_dxgi_virtual_display(&ctx.orchestrator, &prev_names, handle.device_name()) => observed,
        };

        if let Some((real_dxgi_id, refreshed)) = observed {
            let outcome = apply_runner_and_broadcast_topology(
                ctx,
                base_gen,
                ack_kind,
                refreshed,
                Some((&handle, real_dxgi_id)),
            )
            .await;
            attempt.observe_commit(outcome.committed);
            if outcome.delivered {
                send_system_control_ack(&ctx.peer_ctrl, &ctx.webrtc_slot, ack_kind, true, None)
                    .await;
                return Ok(());
            }
        }
        if ctx.cancel_ctrl.is_cancelled() || !ctx.orchestrator.is_session_active(sid) {
            return Ok(());
        }
        let Some((generation, current)) = ctx.orchestrator.active_display_attachment(sid) else {
            break;
        };
        if current.slot != handle.slot
            || current.token != handle.token
            || current.mode != handle.mode
        {
            break;
        }
        base_gen = generation;
        handle = current;
    }
    rollback_attach_attempt(ctx, &attempt).await;
    Err("The virtual display has not finished syncing. Please refresh the display list".into())
}

async fn rollback_attach_attempt(ctx: &Arc<ControlRxContext>, attempt: &PendingDisplayAttach) {
    let attempt = attempt.clone();
    let orch = Arc::clone(&ctx.orchestrator);
    let sid = ctx.session_id;
    let result = run_blocking_bounded("Reclaim unconfirmed virtual displays", move || {
        attempt.rollback(&orch, sid)
    })
    .await;
    if let Err(error) = result {
        warn!(
            session_id = %sid,
            "Targeted reclaim of an unconfirmed virtual display failed; keeping the handle for a restore retry: {error}"
        );
    }
}

fn run_virtual_display_attach_task(ctx: Arc<ControlRxContext>, req_msg: ControlMessage) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        if let Err(reason) =
            attach_virtual_display_locked(&ctx, req_msg, SystemControlKind::VirtualDisplay).await
        {
            warn!(session_id = %ctx.session_id, "Failed to mount the virtual display: {reason}");
            send_system_control_ack(
                &ctx.peer_ctrl,
                &ctx.webrtc_slot,
                SystemControlKind::VirtualDisplay,
                false,
                Some(reason),
            )
            .await;
        }
    });
}

pub(crate) fn spawn_detach_virtual_display_op(ctx: Arc<ControlRxContext>, display_id: u16) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        ctx.subordinate_runners
            .unsubscribe_display(display_id)
            .await;

        let orch = Arc::clone(&ctx.orchestrator);
        let inj = Arc::clone(&ctx.injector_for_ctrl);
        let sid = ctx.session_id;
        if let Err(reason) = run_blocking_bounded("Unmount the given virtual display", move || {
            let mut inj_guard = inj.lock().unwrap_or_else(|p| p.into_inner());
            orch.handle_control_message(
                sid,
                &ControlMessage::DetachVirtualDisplay { display_id },
                &mut **inj_guard,
            )
        })
        .await
        {
            warn!(session_id = %sid, display_id, "Failed to unmount the virtual display: {reason}");
            send_system_control_ack(
                &ctx.peer_ctrl,
                &ctx.webrtc_slot,
                SystemControlKind::DetachVirtualDisplay,
                false,
                Some(reason),
            )
            .await;
            return;
        }

        let base_gen = ctx.orchestrator.displays_with_generation().0;
        let refreshed = enumerate_displays_blocking(&ctx.orchestrator).await;
        switch_runner_and_broadcast_topology(
            &ctx,
            base_gen,
            refreshed,
            SystemControlKind::DetachVirtualDisplay,
        )
        .await;
    });
}

pub(crate) fn spawn_restore_displays_op(ctx: Arc<ControlRxContext>) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        ctx.subordinate_runners
            .shutdown_all(ghostdesk_application::ShutdownDeadline::from_timeout(
                Duration::from_secs(2),
            ))
            .await;
        let orch = Arc::clone(&ctx.orchestrator);
        let inj = Arc::clone(&ctx.injector_for_ctrl);
        let power_guard = ctx.power_guard.clone();
        let sid = ctx.session_id;
        if let Err(reason) = run_blocking_bounded(
            "Restore the remote display topology and resolution scaling",
            move || {
                let vdisp_res = {
                    let mut inj_guard = inj.lock().unwrap_or_else(|p| p.into_inner());
                    orch.handle_control_message(
                        sid,
                        &ControlMessage::RestoreDisplays,
                        &mut **inj_guard,
                    )
                };
                let phys_res = power_guard.restore_display_settings_now();
                vdisp_res.and(phys_res)
            },
        )
        .await
        {
            warn!(session_id = %sid, "Failed to restore remote displays: {reason}");
            send_system_control_ack(
                &ctx.peer_ctrl,
                &ctx.webrtc_slot,
                SystemControlKind::RestoreDisplays,
                false,
                Some(reason),
            )
            .await;
            return;
        }

        let base_gen = ctx.orchestrator.displays_with_generation().0;
        let refreshed = enumerate_displays_blocking(&ctx.orchestrator).await;
        switch_runner_and_broadcast_topology(
            &ctx,
            base_gen,
            refreshed,
            SystemControlKind::RestoreDisplays,
        )
        .await;
    });
}

pub(crate) fn spawn_set_display_mode_op(
    ctx: Arc<ControlRxContext>,
    display_id: u16,
    width: u32,
    height: u32,
    refresh_hz: u16,
) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        let sys = Arc::clone(&ctx.system_control);
        match run_blocking_bounded("Adjust display resolution", move || {
            sys.set_display_mode(display_id, width, height, refresh_hz)
        })
        .await
        {
            Ok(()) => {
                ctx.power_guard.mark_display_mode_modified(true);
                if ctx.cancel_ctrl.is_cancelled() {
                    restore_power_guard_bounded(ctx.power_guard.clone(), true).await;
                    return;
                }
                let base_gen = ctx.orchestrator.displays_with_generation().0;
                let refreshed = enumerate_displays_blocking(&ctx.orchestrator).await;
                switch_runner_and_broadcast_topology(
                    &ctx,
                    base_gen,
                    refreshed,
                    SystemControlKind::DisplayMode,
                )
                .await;
            }
            Err(reason) if is_physical_display_mode_mismatch(&reason) => {
                let target_is_virtual = ctx
                    .orchestrator
                    .displays()
                    .into_iter()
                    .find(|d| d.id == display_id)
                    .is_some_and(|d| d.is_virtual);
                if target_is_virtual {
                    send_system_control_ack(
                        &ctx.peer_ctrl,
                        &ctx.webrtc_slot,
                        SystemControlKind::DisplayMode,
                        false,
                        Some(format!(
                            "The current virtual display does not support {width}×{height}. Please choose from the resolution presets the virtual display supports"
                        )),
                    )
                    .await;
                    return;
                }
                let fallback_msg = ControlMessage::RequestVirtualDisplay {
                    width,
                    height,
                    refresh_hz: if refresh_hz == 0 { 60 } else { refresh_hz },
                    make_primary: true,
                };
                if let Err(fallback_err) = attach_virtual_display_locked(
                    &ctx,
                    fallback_msg,
                    SystemControlKind::DisplayMode,
                )
                .await
                {
                    warn!(
                        session_id = %ctx.session_id,
                        display_id,
                        width,
                        height,
                        refresh_hz,
                        "The physical display does not support the requested resolution and the automatic fallback to a dedicated super display is unavailable: {fallback_err}"
                    );
                    let fallback_lower = fallback_err.to_lowercase();
                    let detail = if fallback_lower.contains("virtual display in use")
                        || fallback_lower.contains("conflict")
                    {
                        fallback_err
                    } else {
                        PHYSICAL_DISPLAY_FALLBACK_USER_HINT.to_owned()
                    };
                    send_system_control_ack(
                        &ctx.peer_ctrl,
                        &ctx.webrtc_slot,
                        SystemControlKind::DisplayMode,
                        false,
                        Some(detail),
                    )
                    .await;
                }
            }
            Err(reason) => {
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::DisplayMode,
                    false,
                    Some(reason),
                )
                .await;
            }
        }
    });
}
