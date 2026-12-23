//! @author kongweiguang

#[path = "session_control_display_ops.rs"]
mod display_ops;
#[path = "session_control_topology.rs"]
mod topology;

pub(crate) use display_ops::{
    spawn_list_display_modes_op, spawn_list_installed_apps_op, spawn_set_display_mode_op,
    spawn_set_display_scale_op,
};

use std::{
    collections::HashSet,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use ghostdesk_application::{
    AppError, ControlMessage, SECURITY_RESOURCE_INPUT_LOCK, SECURITY_RESOURCE_PRIVACY_SCREEN,
    SecurityCommandOutcome, compensate_privacy_mode_to_prior_mode,
    host::host_orchestrator::PendingDisplayAttach, register_security_command,
    run_security_command_with_cancel,
};
use ghostdesk_domain::{PrivacyScreenMode, VirtualDisplayMode};
use ghostdesk_protocol::SystemControlKind;
use tokio::sync::Mutex as AsyncMutex;
use tracing::warn;

use topology::{
    apply_runner_and_broadcast_topology, enumerate_displays_or_override, poll_dxgi_virtual_display,
    switch_runner_and_broadcast_topology, synthesize_virtual_display_list,
};

use crate::session_control::{
    ControlContext, SessionControlState, TrackedSystemAckRequest, restore_system_control_bounded,
    send_system_control_ack,
};

pub(crate) const OS_CONTROL_OP_TIMEOUT: Duration = Duration::from_secs(6);

pub(super) const PHYSICAL_DISPLAY_FALLBACK_USER_HINT: &str = "The host physical display does not support this resolution. Enable the virtual display driver in “Settings → Drivers” on the host to use ultra high resolutions or window adaptation";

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
    ctx: Arc<ControlContext>,
    kind: SystemControlKind,
    op_label: &'static str,
    on_success: M,
    op: F,
) where
    F: FnOnce() -> Result<(), AppError> + Send + 'static,
    M: FnOnce(&SessionControlState) + Send + 'static,
{
    spawn_system_ack_op_inner(ctx, kind, None, op_label, on_success, op);
}

struct SecurityControlOpMeta {
    kind: SystemControlKind,
    request_seq: Option<u64>,
    op_label: &'static str,
    owner: String,
}

fn spawn_security_control_op<F, M, C>(
    ctx: Arc<ControlContext>,
    meta: SecurityControlOpMeta,
    on_success: M,
    op: F,
    compensate: C,
) where
    F: FnOnce(&ghostdesk_application::SecurityCommandTicket) -> Result<(), AppError>
        + Send
        + 'static,
    M: FnOnce(&SessionControlState) + Send + 'static,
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
    let cancel_token = ctx.cancel.clone();
    tokio::spawn(async move {
        let outcome = run_security_command_with_cancel(
            credential,
            OS_CONTROL_OP_TIMEOUT,
            op,
            compensate,
            move || cancel_token.is_cancelled(),
        )
        .await;
        let (accepted, detail) = match outcome {
            SecurityCommandOutcome::Applied => {
                on_success(&ctx.control_state);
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
                if ctx.cancel.is_cancelled() {
                    restore_system_control_bounded(
                        Arc::clone(&ctx.system_control),
                        Arc::clone(&ctx.control_state),
                        true,
                    )
                    .await;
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
                crate::session_control::send_system_control_ack_tracked(
                    &ctx.peer,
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
                send_system_control_ack(&ctx.peer, &ctx.webrtc_slot, kind, accepted, detail).await;
            }
        }
    });
}

fn spawn_system_ack_op_inner<F, M>(
    ctx: Arc<ControlContext>,
    kind: SystemControlKind,
    request_seq: Option<u64>,
    op_label: &'static str,
    on_success: M,
    op: F,
) where
    F: FnOnce() -> Result<(), AppError> + Send + 'static,
    M: FnOnce(&SessionControlState) + Send + 'static,
{
    tokio::spawn(async move {
        match run_blocking_bounded(op_label, op).await {
            Ok(()) => {
                on_success(&ctx.control_state);
                if ctx.cancel.is_cancelled() {
                    crate::session_control::restore_system_control_bounded(
                        Arc::clone(&ctx.system_control),
                        Arc::clone(&ctx.control_state),
                        true,
                    )
                    .await;
                    return;
                }
                match request_seq {
                    Some(seq) => {
                        crate::session_control::send_system_control_ack_tracked(
                            &ctx.peer,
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
                        send_system_control_ack(&ctx.peer, &ctx.webrtc_slot, kind, true, None)
                            .await;
                    }
                }
            }
            Err(reason) => {
                warn!(session_id = %ctx.session_id, action = ?kind, "{op_label} failed: {reason}");
                match request_seq {
                    Some(seq) => {
                        crate::session_control::send_system_control_ack_tracked(
                            &ctx.peer,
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
                            &ctx.peer,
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

pub(crate) fn spawn_privacy_screen_op(ctx: Arc<ControlContext>, enabled: bool) {
    let control = Arc::clone(&ctx.system_control);
    let compensate_control = Arc::clone(&ctx.system_control);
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
        move |state| state.privacy_screen_active.store(enabled, Ordering::SeqCst),
        move |ticket| control.set_privacy_screen_with_ticket(enabled, ticket),
        move |ticket| {
            compensate_privacy_mode_to_prior_mode(compensate_control.as_ref(), prior_mode, ticket)
        },
    );
}

pub(crate) fn spawn_privacy_mode_op(ctx: Arc<ControlContext>, mode: PrivacyScreenMode) {
    let target_active = mode != PrivacyScreenMode::Off;
    let control = Arc::clone(&ctx.system_control);
    let compensate_control = Arc::clone(&ctx.system_control);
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
        move |state| {
            state
                .privacy_screen_active
                .store(target_active, Ordering::SeqCst);
        },
        move |ticket| control.set_privacy_mode_with_ticket(mode, ticket),
        move |ticket| {
            compensate_privacy_mode_to_prior_mode(compensate_control.as_ref(), prior_mode, ticket)
        },
    );
}

pub(crate) fn spawn_tracked_privacy_mode_op(
    ctx: Arc<ControlContext>,
    mode: PrivacyScreenMode,
    request_seq: u64,
) {
    let target_active = mode != PrivacyScreenMode::Off;
    let control = Arc::clone(&ctx.system_control);
    let compensate_control = Arc::clone(&ctx.system_control);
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
        move |state| {
            state
                .privacy_screen_active
                .store(target_active, Ordering::SeqCst);
        },
        move |ticket| control.set_privacy_mode_with_ticket(mode, ticket),
        move |ticket| {
            compensate_privacy_mode_to_prior_mode(compensate_control.as_ref(), prior_mode, ticket)
        },
    );
}

pub(crate) fn spawn_lock_remote_input_op(ctx: Arc<ControlContext>, locked: bool) {
    let control = Arc::clone(&ctx.system_control);
    let owner = format!("host-session:{}", ctx.session_id.0);
    let owner_for_op = owner.clone();
    let owner_for_comp = owner.clone();
    let comp_control = Arc::clone(&ctx.system_control);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::LockRemoteInput,
            request_seq: None,
            op_label: "Switch the remote physical keyboard & mouse lock",
            owner,
        },
        move |state| state.input_locked_active.store(locked, Ordering::SeqCst),
        move |ticket| control.set_input_locked_for_owner_with_ticket(locked, &owner_for_op, ticket),
        move |ticket| {
            comp_control.set_input_locked_for_owner_with_ticket(false, &owner_for_comp, ticket)
        },
    );
}

pub(crate) fn spawn_tracked_lock_remote_input_op(
    ctx: Arc<ControlContext>,
    locked: bool,
    request_seq: u64,
) {
    let control = Arc::clone(&ctx.system_control);
    let owner = format!("host-session:{}", ctx.session_id.0);
    let owner_for_op = owner.clone();
    let owner_for_comp = owner.clone();
    let comp_control = Arc::clone(&ctx.system_control);
    spawn_security_control_op(
        ctx,
        SecurityControlOpMeta {
            kind: SystemControlKind::LockRemoteInput,
            request_seq: Some(request_seq),
            op_label: "Switch the remote physical keyboard & mouse lock",
            owner,
        },
        move |state| state.input_locked_active.store(locked, Ordering::SeqCst),
        move |ticket| control.set_input_locked_for_owner_with_ticket(locked, &owner_for_op, ticket),
        move |ticket| {
            comp_control.set_input_locked_for_owner_with_ticket(false, &owner_for_comp, ticket)
        },
    );
}

pub(crate) fn spawn_virtual_display_op(
    ctx: Arc<ControlContext>,
    width: u32,
    height: u32,
    refresh_hz: u16,
    make_primary: bool,
) {
    run_attach_virtual_display_task(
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
    ctx: Arc<ControlContext>,
    slot: u8,
    width: u32,
    height: u32,
    refresh_hz: u32,
    mode: VirtualDisplayMode,
) {
    run_attach_virtual_display_task(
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

async fn handle_control_blocking(
    ctx: &ControlContext,
    op_label: &'static str,
    msg: ControlMessage,
) -> Result<(), String> {
    let orch = Arc::clone(&ctx.orchestrator);
    let inj = Arc::clone(&ctx.injector);
    let sid = ctx.session_id;
    run_blocking_bounded(op_label, move || {
        let mut inj_guard = inj.lock().unwrap_or_else(|p| p.into_inner());
        orch.handle_control_message(sid, &msg, &mut **inj_guard)
    })
    .await
}

pub(super) async fn attach_virtual_display_locked(
    ctx: &Arc<ControlContext>,
    req_msg: ControlMessage,
    ack_kind: SystemControlKind,
) -> Result<(), String> {
    let (width, height, refresh_hz, make_primary) = match &req_msg {
        ControlMessage::RequestVirtualDisplay {
            width,
            height,
            refresh_hz,
            make_primary,
        } => (*width, *height, *refresh_hz, *make_primary),
        ControlMessage::AttachVirtualDisplay {
            width,
            height,
            refresh_hz,
            mode,
            ..
        } => (
            *width,
            *height,
            u16::try_from((*refresh_hz).clamp(1, u32::from(u16::MAX))).unwrap_or(60),
            *mode == VirtualDisplayMode::SuperScreenExclusive,
        ),
        _ => (1920, 1080, 60, false),
    };
    let prev_names: HashSet<String> = ctx
        .orchestrator
        .displays()
        .into_iter()
        .map(|d| d.name)
        .collect();
    let mut attempt = PendingDisplayAttach::begin(&ctx.orchestrator, ctx.session_id);

    handle_control_blocking(ctx, "Activate the virtual display", req_msg).await?;
    if ctx.cancel.is_cancelled() {
        return Ok(());
    }

    let sid = ctx.session_id;
    let Some((mut base_gen, mut handle)) = ctx.orchestrator.active_display_attachment(sid) else {
        rollback_attach_attempt(ctx, &attempt).await;
        return Err("No virtual display found for the current session".into());
    };
    for _ in 0..2 {
        let handle_display_id = handle.display_id;
        let expected_device_name = handle.device_name();
        let observed = match &ctx.deps.displays_override {
            Some(base_displays) => {
                let mut list = synthesize_virtual_display_list(
                    base_displays,
                    handle_display_id,
                    width,
                    height,
                    refresh_hz,
                    make_primary,
                );
                if let Some(name) = expected_device_name
                    && let Some(display) = list.last_mut()
                {
                    display.name = name.to_owned();
                }
                Some((handle_display_id, list))
            }
            None => {
                tokio::select! {
                    _ = ctx.cancel.cancelled() => return Ok(()),
                    observed = poll_dxgi_virtual_display(&prev_names, expected_device_name) => observed,
                }
            }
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
                send_system_control_ack(&ctx.peer, &ctx.webrtc_slot, ack_kind, true, None).await;
                return Ok(());
            }
        }
        if ctx.cancel.is_cancelled() || !ctx.orchestrator.is_session_active(sid) {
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

async fn rollback_attach_attempt(ctx: &Arc<ControlContext>, attempt: &PendingDisplayAttach) {
    let attempt = attempt.clone();
    let orchestrator = Arc::clone(&ctx.orchestrator);
    let sid = ctx.session_id;
    let result = run_blocking_bounded("Reclaim unconfirmed virtual displays", move || {
        attempt.rollback(&orchestrator, sid)
    })
    .await;
    if let Err(error) = result {
        warn!(
            session_id = %sid,
            "Targeted reclaim of an unconfirmed virtual display failed; keeping the handle for a restore retry: {error}"
        );
    }
}

fn run_attach_virtual_display_task(ctx: Arc<ControlContext>, req_msg: ControlMessage) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        if let Err(reason) =
            attach_virtual_display_locked(&ctx, req_msg, SystemControlKind::VirtualDisplay).await
        {
            warn!(session_id = %ctx.session_id, "Failed to activate the virtual display: {reason}");
            send_system_control_ack(
                &ctx.peer,
                &ctx.webrtc_slot,
                SystemControlKind::VirtualDisplay,
                false,
                Some(reason),
            )
            .await;
        }
    });
}

pub(crate) fn spawn_detach_virtual_display_op(ctx: Arc<ControlContext>, display_id: u16) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        ctx.subordinate_runners
            .unsubscribe_display(display_id)
            .await;
        if let Err(reason) = handle_control_blocking(
            &ctx,
            "Unmount the virtual display",
            ControlMessage::DetachVirtualDisplay { display_id },
        )
        .await
        {
            let kind = SystemControlKind::DetachVirtualDisplay;
            send_system_control_ack(&ctx.peer, &ctx.webrtc_slot, kind, false, Some(reason)).await;
            return;
        }

        let base_gen = ctx.orchestrator.displays_with_generation().0;
        let refreshed = enumerate_displays_or_override(&ctx).await;
        switch_runner_and_broadcast_topology(
            &ctx,
            base_gen,
            refreshed,
            SystemControlKind::DetachVirtualDisplay,
        )
        .await;
    });
}

pub(crate) fn spawn_restore_displays_op(ctx: Arc<ControlContext>) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        ctx.subordinate_runners
            .shutdown_all(ghostdesk_application::ShutdownDeadline::from_timeout(
                Duration::from_secs(2),
            ))
            .await;
        let virtual_res = handle_control_blocking(
            &ctx,
            "Restore the virtual display",
            ControlMessage::RestoreDisplays,
        )
        .await;

        let control = Arc::clone(&ctx.system_control);
        let mode_res = run_blocking_bounded(
            "Restore the physical resolution and scaling settings",
            move || control.restore_display_settings(),
        )
        .await;

        let mut errors = Vec::new();
        if let Err(reason) = virtual_res {
            errors.push(reason);
        }
        if let Err(reason) = mode_res {
            errors.push(reason);
        } else {
            ctx.control_state
                .display_mode_modified
                .store(false, Ordering::SeqCst);
        }

        let base_gen = ctx.orchestrator.displays_with_generation().0;
        let refreshed = enumerate_displays_or_override(&ctx).await;
        if errors.is_empty() {
            switch_runner_and_broadcast_topology(
                &ctx,
                base_gen,
                refreshed,
                SystemControlKind::RestoreDisplays,
            )
            .await;
            return;
        }
        if errors.len() < 2 {
            apply_runner_and_broadcast_topology(
                &ctx,
                base_gen,
                SystemControlKind::RestoreDisplays,
                refreshed,
                None,
            )
            .await;
        }
        send_system_control_ack(
            &ctx.peer,
            &ctx.webrtc_slot,
            SystemControlKind::RestoreDisplays,
            false,
            Some(errors.join("; ")),
        )
        .await;
    });
}

pub(crate) fn new_async_op_lock() -> AsyncMutex<()> {
    AsyncMutex::new(())
}
