//! @author kongweiguang

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::{ControlMessage, SystemControlKind};
use ghostdesk_infrastructure::{
    DriverSetupAction, GHOSTDESK_SERVICE_NAME, HOST_CONTROL_PIPE_NAME, HostServiceAdoptPayload,
    HostServiceConfigPatch, HostServiceRequest, HostServiceResponse, HostServiceRuntimeState,
    InfraError, PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE, encode_host_secret_b64,
    endpoint_id_from_ed25519_seed, launch_elevated_host_driver_setup, query_windows_service_status,
    send_host_control_request,
};
use tracing::{info, warn};

use super::{
    run_blocking_bounded,
    topology::{enumerate_displays_blocking, switch_runner_and_broadcast_topology},
};
use crate::{
    host_control::{ControlRxContext, restore_power_guard_bounded, send_system_control_ack},
    ui_bridge::{is_isolated_runtime, schedule_self_relaunch_and_quit},
};

const ELEVATION_CONTROL_OP_TIMEOUT: Duration = Duration::from_secs(90);

pub const AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL: &str = "The host's elevated system service is ready; switching to service hosting and reconnecting automatically…";

pub const AUTO_SWITCH_QUIC_FLUSH_DELAY: Duration = Duration::from_millis(300);

const PRE_TAKEOVER_ADOPT_PIPE_BUDGET: Duration = Duration::from_secs(6);
const PRE_TAKEOVER_RESPAWN_BUDGET: Duration = Duration::from_secs(6);
const PRE_TAKEOVER_IPC_TIMEOUT: Duration = Duration::from_secs(2);

pub const PHYSICAL_DISPLAY_FALLBACK_USER_HINT: &str = "The host physical display does not support this resolution. Enable the virtual display driver in “Settings → Drivers” on the host to use ultra high resolutions or window adaptation";

pub fn is_physical_display_mode_mismatch(error_message: &str) -> bool {
    error_message.contains(PHYSICAL_MODE_FALLBACK_VIRTUAL_FEATURE)
}

pub fn execute_input_elevation_with<Q, L>(
    is_windows: bool,
    mut query_status: Q,
    launch_setup: L,
) -> Result<String, String>
where
    Q: FnMut() -> Result<HostServiceRuntimeState, InfraError>,
    L: FnOnce() -> Result<(), InfraError>,
{
    if !is_windows {
        return Err(
            "The host is not on Windows, so the Windows elevated system service cannot be enabled"
                .to_owned(),
        );
    }

    if matches!(
        query_status(),
        Ok(HostServiceRuntimeState::Running | HostServiceRuntimeState::StartPending)
    ) {
        return Ok(
            "The host background system service is already running; reconnect the session or restart GhostDesk on the host to control elevated windows"
                .to_owned(),
        );
    }

    launch_setup().map_err(|err| {
        format!("Enabling the host elevated system service did not finish: {err}")
    })?;

    match query_status() {
        Ok(HostServiceRuntimeState::Running | HostServiceRuntimeState::StartPending) => Ok(
            "The host background system service was installed and started; reconnect the session or restart GhostDesk on the host to control elevated windows"
                .to_owned(),
        ),
        Ok(other) => Err(format!(
            "The host system service installation ran, but the service state is still {other:?}. Please check permissions or service logs on the host"
        )),
        Err(err) => Err(format!("Failed to read back the state after installing the host system service: {err}")),
    }
}

pub async fn finalize_elevation_success_with<S, F, R>(
    can_auto_relaunch: bool,
    fallback_detail: String,
    flush_delay: Duration,
    mut send_ack: S,
    relaunch_fn: R,
) -> bool
where
    S: FnMut(SystemControlKind, String) -> F,
    F: Future<Output = ()>,
    R: FnOnce() -> bool,
{
    if can_auto_relaunch {
        send_ack(
            SystemControlKind::HostServiceTakeover,
            AUTO_SWITCH_HOST_SERVICE_ACK_DETAIL.to_owned(),
        )
        .await;
        if !flush_delay.is_zero() {
            tokio::time::sleep(flush_delay).await;
        }
        if relaunch_fn() {
            return true;
        }
        send_ack(SystemControlKind::EnableHostService, fallback_detail).await;
        false
    } else {
        send_ack(SystemControlKind::EnableHostService, fallback_detail).await;
        false
    }
}

struct ElevationInProgressGuard(Arc<AtomicBool>);

impl Drop for ElevationInProgressGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

async fn build_pre_takeover_service_config_patch(ctx: &ControlRxContext) -> HostServiceConfigPatch {
    if let Some(builder) = &ctx.service_adopt_patch_builder {
        builder().await
    } else {
        HostServiceConfigPatch {
            device_name: Some(ctx.deps.orchestrator.host_name()),
            relay_policy: Some(ctx.deps.endpoint.relay_policy()),
            access_policy: Some(
                crate::account_sync::strip_dynamic_same_account_trusted_peers(
                    ctx.deps.orchestrator.access_policy(),
                ),
            ),
            allow_file_transfer: Some(ctx.deps.allow_file_transfer.load(Ordering::Relaxed)),
            ..HostServiceConfigPatch::default()
        }
    }
}

async fn adopt_host_seed_into_service_before_takeover(ctx: &ControlRxContext) {
    let host_seed = ctx.deps.endpoint.secret_key_bytes();
    let Ok(expected_ep) = endpoint_id_from_ed25519_seed(&host_seed) else {
        return;
    };
    let pipe_name = HOST_CONTROL_PIPE_NAME;
    let pipe_deadline = Instant::now() + PRE_TAKEOVER_ADOPT_PIPE_BUDGET;
    let mut initial_snap = None;
    while Instant::now() < pipe_deadline {
        if let Ok(HostServiceResponse::Snapshot(snap)) = send_host_control_request(
            pipe_name,
            &HostServiceRequest::GetSnapshot,
            PRE_TAKEOVER_IPC_TIMEOUT,
        )
        .await
        {
            initial_snap = Some(snap);
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let Some(snap) = initial_snap else {
        warn!(
            "Timed out waiting for the GhostDeskHostService control pipe before switching to service hosting; the restarted desktop will finish the identity handover"
        );
        return;
    };
    let config = build_pre_takeover_service_config_patch(ctx).await;
    let wire_config = if snap.config_revision.is_none() {
        config.into_legacy_clear_compatible()
    } else {
        config
    };
    if snap.identity_adopted {
        if snap.endpoint_id == expected_ep {
            let _ = send_host_control_request(
                pipe_name,
                &HostServiceRequest::UpdateConfig(wire_config),
                PRE_TAKEOVER_IPC_TIMEOUT,
            )
            .await;
        } else {
            warn!(
                service_endpoint = %snap.endpoint_id.short_label(),
                expected_endpoint = %expected_ep.short_label(),
                "GhostDeskHostService has adopted another node identity; refusing to overwrite AdoptAndSync before switching hosting"
            );
        }
        return;
    }

    let adopt_payload = HostServiceAdoptPayload {
        node_seed_b64: encode_host_secret_b64(&host_seed),
        config: wire_config,
    };
    match send_host_control_request(
        pipe_name,
        &HostServiceRequest::AdoptAndSync(adopt_payload),
        Duration::from_secs(3),
    )
    .await
    {
        Ok(HostServiceResponse::AdoptedRestarting) => {
            let respawn_deadline = Instant::now() + PRE_TAKEOVER_RESPAWN_BUDGET;
            while Instant::now() < respawn_deadline {
                tokio::time::sleep(Duration::from_millis(150)).await;
                if let Ok(HostServiceResponse::Snapshot(next_snap)) = send_host_control_request(
                    pipe_name,
                    &HostServiceRequest::GetSnapshot,
                    PRE_TAKEOVER_IPC_TIMEOUT,
                )
                .await
                    && next_snap.endpoint_id == expected_ep
                {
                    info!(
                        endpoint_id = %expected_ep.short_label(),
                        "Before remote elevation, host_seed was handed over to GhostDeskHostService and a restart with the same EndpointId was confirmed ready"
                    );
                    return;
                }
            }
            warn!(
                "Timed out waiting for the system service to restart with the same EndpointId after the remote elevation identity handover; continuing to switch hosting"
            );
        }
        Ok(HostServiceResponse::Snapshot(next_snap)) if next_snap.endpoint_id == expected_ep => {
            info!(
                endpoint_id = %expected_ep.short_label(),
                "GhostDeskHostService already holds the current host_seed in sync; preparing to hand over hosting"
            );
        }
        Ok(other) => {
            warn!(
                "The remote elevation pre-handover AdoptAndSync returned an unexpected response: {other:?}"
            );
        }
        Err(err) => {
            warn!(
                "Failed to pre-hand over host_seed to the system service for remote elevation (the restarted desktop will finish it): {err}"
            );
        }
    }
}

pub(crate) fn spawn_request_input_elevation_op(ctx: Arc<ControlRxContext>) {
    if ctx.elevation_in_progress.swap(true, Ordering::AcqRel) {
        tokio::spawn(async move {
            send_system_control_ack(
                &ctx.peer_ctrl,
                &ctx.webrtc_slot,
                SystemControlKind::EnableHostService,
                false,
                Some(
                    "The host is waiting for administrator confirmation (UAC) to enable the elevated system service. Please confirm on the host first"
                        .to_owned(),
                ),
            )
            .await;
        });
        return;
    }

    let flag_guard = ElevationInProgressGuard(Arc::clone(&ctx.elevation_in_progress));
    tokio::spawn(async move {
        let blocking = tokio::task::spawn_blocking(move || {
            let _hold = flag_guard;
            execute_input_elevation_with(
                cfg!(windows),
                || query_windows_service_status(GHOSTDESK_SERVICE_NAME),
                || launch_elevated_host_driver_setup(DriverSetupAction::InstallHostService),
            )
        });

        let outcome = tokio::select! {
            _ = ctx.cancel_ctrl.cancelled() => return,
            timed = tokio::time::timeout(ELEVATION_CONTROL_OP_TIMEOUT, blocking) => match timed {
                Ok(Ok(res)) => res,
                Ok(Err(join_err)) => Err(format!("The task enabling the host elevated system service failed: {join_err}")),
                Err(_) => Err(
                    "Timed out waiting for administrator confirmation (UAC) on the host to enable the elevated system service (90s)".to_owned(),
                ),
            }
        };

        match outcome {
            Ok(fallback_detail) => {
                let relaunch_tx = (!is_isolated_runtime())
                    .then(|| ctx.window_cmd_tx.clone())
                    .flatten();
                let will_relaunch = relaunch_tx.is_some();
                if will_relaunch {
                    ctx.power_guard.begin_service_handoff();
                    adopt_host_seed_into_service_before_takeover(&ctx).await;
                }
                let peer_ctrl = Arc::clone(&ctx.peer_ctrl);
                let webrtc_slot = ctx.webrtc_slot.clone();
                let scheduled = finalize_elevation_success_with(
                    will_relaunch,
                    fallback_detail,
                    AUTO_SWITCH_QUIC_FLUSH_DELAY,
                    move |kind, detail| {
                        let peer_ctrl = Arc::clone(&peer_ctrl);
                        let webrtc_slot = webrtc_slot.clone();
                        async move {
                            send_system_control_ack(
                                &peer_ctrl,
                                &webrtc_slot,
                                kind,
                                true,
                                Some(detail),
                            )
                            .await;
                        }
                    },
                    move || {
                        relaunch_tx
                            .as_ref()
                            .is_some_and(schedule_self_relaunch_and_quit)
                    },
                )
                .await;
                if will_relaunch && !scheduled {
                    ctx.power_guard.cancel_service_handoff();
                }
            }
            Err(reason) => {
                warn!(session_id = %ctx.session_id, "The remote request to enable the elevated system service did not succeed: {reason}");
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::EnableHostService,
                    false,
                    Some(reason),
                )
                .await;
            }
        }
    });
}

pub(crate) fn spawn_list_display_modes_op(ctx: Arc<ControlRxContext>, display_id: u16) {
    tokio::spawn(async move {
        let sys = Arc::clone(&ctx.system_control);
        let modes = match run_blocking_bounded("Enumerate display resolution presets", move || {
            sys.list_display_modes(display_id)
        })
        .await
        {
            Ok(list) => list,
            Err(reason) => {
                warn!(session_id = %ctx.session_id, display_id, "{reason}");
                Vec::new()
            }
        };
        let _ = ctx
            .webrtc_slot
            .send_control_prefer_p2p(
                &ctx.peer_ctrl,
                &ControlMessage::DisplayModesList { display_id, modes },
            )
            .await;
    });
}

pub(crate) fn spawn_set_display_scale_op(
    ctx: Arc<ControlRxContext>,
    display_id: u16,
    scale_percent: u16,
) {
    tokio::spawn(async move {
        let _display_guard = ctx.display_op_lock.lock().await;
        let sys = Arc::clone(&ctx.system_control);
        match run_blocking_bounded("Adjust system DPI scaling", move || {
            sys.set_display_scale(display_id, scale_percent)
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
                tokio::time::sleep(Duration::from_millis(120)).await;
                let refreshed = enumerate_displays_blocking(&ctx.orchestrator).await;
                switch_runner_and_broadcast_topology(
                    &ctx,
                    base_gen,
                    refreshed,
                    SystemControlKind::DisplayScale,
                )
                .await;
            }
            Err(reason) => {
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::DisplayScale,
                    false,
                    Some(reason),
                )
                .await;
            }
        }
    });
}

pub(crate) fn spawn_list_installed_apps_op(ctx: Arc<ControlRxContext>) {
    tokio::spawn(async move {
        let sys = Arc::clone(&ctx.system_control);
        let apps = match run_blocking_bounded("Enumerate installed apps", move || {
            sys.list_installed_apps()
        })
        .await
        {
            Ok(list) => list,
            Err(reason) => {
                warn!(session_id = %ctx.session_id, "{reason}");
                Vec::new()
            }
        };
        let _ = ctx
            .webrtc_slot
            .send_control_prefer_p2p(&ctx.peer_ctrl, &ControlMessage::InstalledAppsList { apps })
            .await;
    });
}
