//! @author kongweiguang

#[path = "host_control_dispatch.rs"]
mod dispatch;
#[path = "host_control_guard.rs"]
mod guard_ops;
#[path = "host_control_media.rs"]
pub(crate) mod media_ops;
#[path = "host_proactive_push.rs"]
mod proactive_push;

pub(crate) use dispatch::{
    TrackedSystemAckRequest, enqueue_system_control_ack, send_system_control_ack,
    send_system_control_ack_tracked,
};
use dispatch::{dispatch_authorized_side_effects, system_control_kind_for};

pub use guard_ops::HostPowerSessionGuard;
use guard_ops::try_intercept_blocking_display_msg;
pub(crate) use guard_ops::{
    build_clamped_stream_profile, enforce_software_codec_clamp, restore_power_guard_bounded,
};
use media_ops::spawn_primary_encoder_recovery_watcher;
pub use media_ops::{
    cleanup_voice_state_on_disconnect, format_voice_intercom_opened_detail,
    open_paired_virtual_mic_with,
};

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crossbeam_channel::Receiver;
use ghostdesk_application::{
    CodecCapabilities, ControlMessage, HostSessionOrchestrator, ShutdownDeadline,
    SystemControlKind,
    ports::{
        media::{AudioPlayer, EncodedFrame, EncoderConfig, InputInjector},
        system::{ClipboardPort, HostPowerControlPort},
        transport::PeerTransport,
    },
    tools::VirtualClipboardShelf,
};
use ghostdesk_domain::{
    AccessMode, ChromaSubsampling, ColorDepth, PrivacyScreenMode, SessionId, VideoCodecKind,
};
use ghostdesk_media::HostMediaRunner;
use ghostdesk_transport::{AbrController, IrohPeerTransport};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::{
    host_bulk::DropTargetDirResolver,
    host_ext_handlers::WebRtcSessionSlot,
    host_net_diag::{DiagProbeReplyArgs, reply_diag_probe_request},
    host_pumps::subordinate::SubordinateDisplayMap,
    host_service::HostRuntimeDeps,
    shared_peer::now_unix_us,
    viewer_pumps::{LatestClipboardWriter, barrier_clipboard_before_paste},
};

pub(crate) struct ControlRxArgs {
    pub app: Option<crate::host_pumps::app::AppPump>,
    pub deps: HostRuntimeDeps,
    pub peer_ctrl: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub webrtc_ctrl_rx: mpsc::Receiver<ControlMessage>,
    pub drop_target_resolver: Option<DropTargetDirResolver>,
    pub file_guard: Arc<ghostdesk_infrastructure::HostFileAccessGuard>,
    pub local_clip_shelf: Arc<VirtualClipboardShelf>,
    pub vclip_mount: Arc<crate::virtual_clip_bridge::DesktopVirtualClipboardMount>,
    pub ext_replied: AtomicBool,
    pub orchestrator: Arc<HostSessionOrchestrator>,
    pub clipboard: Option<Arc<dyn ClipboardPort>>,
    pub system_clipboard: Option<Arc<ghostdesk_infrastructure::SystemClipboardPort>>,
    pub system_control: Arc<dyn HostPowerControlPort>,
    pub power_guard: HostPowerSessionGuard,
    pub runner_for_ctrl: Arc<Mutex<Option<HostMediaRunner>>>,
    pub subordinate_runners: SubordinateDisplayMap,
    pub encoded_rx_slot: Arc<Mutex<(Receiver<EncodedFrame>, u64)>>,
    pub injector_for_ctrl: Arc<Mutex<Box<dyn InputInjector>>>,
    pub abr_for_ctrl: Arc<Mutex<AbrController>>,
    pub cfg_for_ctrl: Arc<Mutex<EncoderConfig>>,
    pub active_codec: Arc<Mutex<VideoCodecKind>>,
    pub active_hw_encode: Arc<AtomicBool>,
    pub capture_backend: &'static str,
    pub audio_enabled: Arc<AtomicBool>,
    pub selected_output_device: Arc<Mutex<Option<String>>>,
    pub selected_input_device: Arc<Mutex<Option<String>>>,
    pub preferred_virtual_mic: Arc<std::sync::RwLock<Option<String>>>,
    pub audio_rebind_notify: Arc<Notify>,
    pub clipboard_sync: Arc<AtomicBool>,
    pub clipboard_outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    pub(crate) clip_gate: Arc<crate::host_pumps::clip_bulk::ClipGate>,
    pub mic_passthrough_enabled: Arc<AtomicBool>,
    pub voice_intercom_enabled: Arc<AtomicBool>,
    pub mic_player: Arc<Mutex<Option<Box<dyn AudioPlayer>>>>,
    pub peer_capabilities: CodecCapabilities,
    pub session_id: SessionId,
    pub granted_mode: AccessMode,
    pub video_free: bool,
    pub cancel_ctrl: CancellationToken,
    pub reclaim_notify: CancellationToken,
    pub voice_op_lock: Arc<AsyncMutex<()>>,
    pub input_uipi_blocked: Arc<AtomicBool>,
    pub elevation_in_progress: Arc<AtomicBool>,
    pub window_cmd_tx: Option<crossbeam_channel::Sender<crate::runtime::WindowCommand>>,
    pub service_adopt_patch_builder: Option<crate::host_service::ServiceAdoptPatchBuilder>,
    pub primary_recovery_rx: Option<ghostdesk_media::HostEncoderRecoveryReceiver>,
}

pub(crate) struct ControlRxContext {
    pub app: Option<crate::host_pumps::app::AppPump>,
    pub deps: HostRuntimeDeps,
    pub peer_ctrl: Arc<IrohPeerTransport>,
    pub webrtc_slot: WebRtcSessionSlot,
    pub drop_target_resolver: Option<DropTargetDirResolver>,
    pub file_guard: Arc<ghostdesk_infrastructure::HostFileAccessGuard>,
    pub local_clip_shelf: Arc<VirtualClipboardShelf>,
    pub vclip_mount: Arc<crate::virtual_clip_bridge::DesktopVirtualClipboardMount>,
    pub ext_replied: AtomicBool,
    pub orchestrator: Arc<HostSessionOrchestrator>,
    pub clipboard: Option<Arc<dyn ClipboardPort>>,
    pub system_clipboard: Option<Arc<ghostdesk_infrastructure::SystemClipboardPort>>,
    pub system_control: Arc<dyn HostPowerControlPort>,
    pub power_guard: HostPowerSessionGuard,
    pub runner_for_ctrl: Arc<Mutex<Option<HostMediaRunner>>>,
    pub subordinate_runners: SubordinateDisplayMap,
    pub encoded_rx_slot: Arc<Mutex<(Receiver<EncodedFrame>, u64)>>,
    pub injector_for_ctrl: Arc<Mutex<Box<dyn InputInjector>>>,
    pub abr_for_ctrl: Arc<Mutex<AbrController>>,
    pub cfg_for_ctrl: Arc<Mutex<EncoderConfig>>,
    pub active_codec: Arc<Mutex<VideoCodecKind>>,
    pub active_hw_encode: Arc<AtomicBool>,
    pub capture_backend: &'static str,
    pub prefer_hardware_codec: Arc<AtomicBool>,
    pub saved_hw_format: Mutex<Option<(VideoCodecKind, ChromaSubsampling, ColorDepth)>>,
    pub audio_enabled: Arc<AtomicBool>,
    pub selected_output_device: Arc<Mutex<Option<String>>>,
    pub selected_input_device: Arc<Mutex<Option<String>>>,
    pub preferred_virtual_mic: Arc<std::sync::RwLock<Option<String>>>,
    pub audio_rebind_notify: Arc<Notify>,
    pub clipboard_sync: Arc<AtomicBool>,
    pub clipboard_outbound: ghostdesk_infrastructure::ClipboardOutboundGuard,
    pub(crate) clip_gate: Arc<crate::host_pumps::clip_bulk::ClipGate>,
    pub mic_passthrough_enabled: Arc<AtomicBool>,
    pub voice_intercom_enabled: Arc<AtomicBool>,
    pub mic_player: Arc<Mutex<Option<Box<dyn AudioPlayer>>>>,
    pub peer_capabilities: CodecCapabilities,
    pub session_id: SessionId,
    pub granted_mode: AccessMode,
    pub video_free: bool,
    pub cancel_ctrl: CancellationToken,
    pub reclaim_notify: CancellationToken,
    pub display_op_lock: AsyncMutex<()>,
    pub runner_op_lock: AsyncMutex<()>,
    pub(crate) security_ack_tx_lock: Arc<AsyncMutex<()>>,
    pub(crate) proactive_push_mailbox: proactive_push::ProactiveSecurityMailbox,
    pub primary_runner_generation: Arc<std::sync::atomic::AtomicU64>,
    pub primary_recovery_exhausted: Arc<AtomicBool>,
    pub voice_op_lock: Arc<AsyncMutex<()>>,
    pub input_uipi_blocked: Arc<AtomicBool>,
    pub elevation_in_progress: Arc<AtomicBool>,
    pub window_cmd_tx: Option<crossbeam_channel::Sender<crate::runtime::WindowCommand>>,
    pub service_adopt_patch_builder: Option<crate::host_service::ServiceAdoptPatchBuilder>,
}

impl From<ControlRxArgs> for ControlRxContext {
    fn from(args: ControlRxArgs) -> Self {
        let prefer_hw = args.deps.prefer_hardware_encoder;
        let primary_runner_generation = args.subordinate_runners.primary_runner_generation_handle();
        if !prefer_hw {
            let _ = args
                .orchestrator
                .set_session_hardware_codec(args.session_id, false);
        }
        Self {
            deps: args.deps,
            peer_ctrl: args.peer_ctrl,
            webrtc_slot: args.webrtc_slot,
            drop_target_resolver: args.drop_target_resolver,
            file_guard: args.file_guard,
            local_clip_shelf: args.local_clip_shelf,
            vclip_mount: args.vclip_mount,
            ext_replied: args.ext_replied,
            orchestrator: args.orchestrator,
            clipboard: args.clipboard,
            system_clipboard: args.system_clipboard,
            system_control: args.system_control,
            power_guard: args.power_guard,
            runner_for_ctrl: args.runner_for_ctrl,
            subordinate_runners: args.subordinate_runners,
            encoded_rx_slot: args.encoded_rx_slot,
            injector_for_ctrl: args.injector_for_ctrl,
            abr_for_ctrl: args.abr_for_ctrl,
            cfg_for_ctrl: args.cfg_for_ctrl,
            active_codec: args.active_codec,
            active_hw_encode: args.active_hw_encode,
            capture_backend: args.capture_backend,
            prefer_hardware_codec: Arc::new(AtomicBool::new(prefer_hw)),
            saved_hw_format: Mutex::new(None),
            audio_enabled: args.audio_enabled,
            selected_output_device: args.selected_output_device,
            selected_input_device: args.selected_input_device,
            preferred_virtual_mic: args.preferred_virtual_mic,
            audio_rebind_notify: args.audio_rebind_notify,
            clipboard_sync: args.clipboard_sync,
            clipboard_outbound: args.clipboard_outbound,
            clip_gate: args.clip_gate,
            mic_passthrough_enabled: args.mic_passthrough_enabled,
            voice_intercom_enabled: args.voice_intercom_enabled,
            mic_player: args.mic_player,
            peer_capabilities: args.peer_capabilities,
            session_id: args.session_id,
            granted_mode: args.granted_mode,
            video_free: args.video_free,
            app: args.app,
            cancel_ctrl: args.cancel_ctrl,
            reclaim_notify: args.reclaim_notify,
            display_op_lock: AsyncMutex::new(()),
            runner_op_lock: AsyncMutex::new(()),
            security_ack_tx_lock: Arc::new(AsyncMutex::new(())),
            proactive_push_mailbox: proactive_push::ProactiveSecurityMailbox::default(),
            primary_runner_generation,
            primary_recovery_exhausted: Arc::new(AtomicBool::new(false)),
            voice_op_lock: args.voice_op_lock,
            input_uipi_blocked: args.input_uipi_blocked,
            elevation_in_progress: args.elevation_in_progress,
            window_cmd_tx: args.window_cmd_tx,
            service_adopt_patch_builder: args.service_adopt_patch_builder,
        }
    }
}

fn spawn_cursor_privacy_watch(ctx: Arc<ControlRxContext>) -> JoinHandle<()> {
    let cursor = ctx.subordinate_runners.cursor_registry();
    let map = ctx.subordinate_runners.clone();
    let system_control = Arc::clone(&ctx.system_control);
    let cancel = ctx.cancel_ctrl.clone();
    tokio::spawn(
        crate::host_pumps::host_cursor::run_capture_reconciliation_worker(
            cursor,
            move || system_control.effective_privacy_mode() != PrivacyScreenMode::Off,
            move || map.reconcile_all_cursor_captures(),
            cancel,
            Duration::from_millis(100),
        ),
    )
}

const HOST_CLIPBOARD_BEFORE_INPUT_WAIT: Duration = Duration::from_millis(300);

fn is_keyboard_injection_message(msg: &ControlMessage) -> bool {
    matches!(
        msg,
        ControlMessage::InputReliable(
            ghostdesk_protocol::ReliableInputEvent::Key {
                state: ghostdesk_protocol::KeyState::Pressed,
                ..
            } | ghostdesk_protocol::ReliableInputEvent::UnicodeText { .. }
        ) | ControlMessage::AppWindowInput {
            event: ghostdesk_protocol::AppWindowInputEvent::Key {
                state: ghostdesk_protocol::KeyState::Pressed,
                ..
            } | ghostdesk_protocol::AppWindowInputEvent::Text { .. },
            ..
        } | ControlMessage::AppWindowInputEpoch {
            event: ghostdesk_protocol::AppWindowInputEvent::Key {
                state: ghostdesk_protocol::KeyState::Pressed,
                ..
            } | ghostdesk_protocol::AppWindowInputEvent::Text { .. },
            ..
        }
    )
}

pub(crate) fn spawn_control_rx_task(mut args: ControlRxArgs) -> JoinHandle<()> {
    let mut webrtc_ctrl_rx = std::mem::replace(&mut args.webrtc_ctrl_rx, mpsc::channel(1).1);
    let primary_recovery_rx = args.primary_recovery_rx.take();
    let ctx = Arc::new(ControlRxContext::from(args));
    let cursor_privacy_task =
        (!ctx.video_free).then(|| spawn_cursor_privacy_watch(Arc::clone(&ctx)));
    let push_mailbox = ctx.proactive_push_mailbox.clone();
    let push_worker = proactive_push::spawn_proactive_security_push_worker(
        Arc::clone(&ctx),
        push_mailbox.clone(),
    );
    let push_mailbox_cb = push_mailbox.clone();
    let push_guard = ghostdesk_infrastructure::platform::PrivacyStatePushRegistration::new(
        Arc::new(move || push_mailbox_cb.request_sample()),
    );
    let recovery_task = primary_recovery_rx.map(|rx| {
        spawn_primary_encoder_recovery_watcher(
            Arc::clone(&ctx),
            rx,
            ctx.primary_runner_generation
                .load(std::sync::atomic::Ordering::Acquire),
        )
    });
    tokio::spawn(async move {
        let _push_guard = push_guard;
        let _push_worker = push_worker;
        let mut clip_writer = if ctx.app.is_none() {
            ctx.clipboard.clone().map(|clip| {
                let token = ctx.cancel_ctrl.child_token();
                let writer = LatestClipboardWriter::default();
                let handle = writer.spawn_worker(clip, token.clone());
                (writer, handle, token)
            })
        } else {
            None
        };
        let (quic_ctrl_tx, mut quic_ctrl_rx) = mpsc::channel::<ControlMessage>(256);
        let peer_quic_reader = Arc::clone(&ctx.peer_ctrl);
        let quic_reader_task = tokio::spawn(async move {
            while let Ok(Some(msg)) = peer_quic_reader.recv_control().await {
                if quic_ctrl_tx.send(msg).await.is_err() {
                    break;
                }
            }
        });
        let mut handled_closing = false;
        let mut webrtc_open = true;
        loop {
            let msg = tokio::select! {
                _ = ctx.cancel_ctrl.cancelled() => break,
                maybe_p2p = webrtc_ctrl_rx.recv(), if webrtc_open => match maybe_p2p {
                    Some(ControlMessage::P2pUpgradeSignal(_)) => continue,
                    Some(msg) => msg,
                    None => {
                        webrtc_open = false;
                        continue;
                    }
                },
                received = quic_ctrl_rx.recv() => match received {
                    Some(msg) => msg,
                    None => break,
                }
            };

            if !ctx.peer_ctrl.connection_purpose().allows_host_control(&msg) {
                continue;
            }
            if let ControlMessage::Ping { seq, client_ts_us } = msg {
                let _ = ctx.webrtc_slot.try_enqueue_or_p2p(
                    &ctx.peer_ctrl,
                    ControlMessage::Pong {
                        seq,
                        client_ts_us,
                        host_rx_us: now_unix_us(),
                    },
                );
                continue;
            }
            if let ControlMessage::DiagProbeRequest {
                probe_id,
                client_send_us,
                echo_bytes,
                ..
            } = msg
            {
                reply_diag_probe_request(
                    &ctx.peer_ctrl,
                    Some(&ctx.webrtc_slot),
                    DiagProbeReplyArgs {
                        probe_id,
                        client_send_us,
                        echo_bytes,
                        hw_encode: ctx.active_hw_encode.load(Ordering::Relaxed),
                        capture_backend: ctx.capture_backend,
                        missing_permissions: ctx.system_control.capabilities().missing_permissions,
                    },
                );
                continue;
            }

            if try_intercept_blocking_display_msg(&ctx, &msg) {
                continue;
            }

            let closing = matches!(msg, ControlMessage::SessionClosing { .. });
            if ctx.granted_mode == AccessMode::FullControl
                && is_keyboard_injection_message(&msg)
                && let Some((writer, _, _)) = clip_writer.as_ref()
                && !barrier_clipboard_before_paste(
                    writer,
                    &ctx.cancel_ctrl,
                    HOST_CLIPBOARD_BEFORE_INPUT_WAIT,
                    "desktop-host",
                )
                .await
            {
                break;
            }
            let is_interactive_input_msg = matches!(
                msg,
                ControlMessage::InputReliable(ref ev)
                    if !matches!(ev, ghostdesk_protocol::ReliableInputEvent::ReleaseAllModifiers)
            );
            let mut media_profile_transaction = None;
            let handle_res = match &msg {
                ControlMessage::UpdateProfile(profile) => ctx
                    .orchestrator
                    .handle_profile_update_control(ctx.session_id, profile)
                    .map(|tx| media_profile_transaction = Some(tx)),
                _ => {
                    let mut inj = ctx
                        .injector_for_ctrl
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    ctx.orchestrator
                        .handle_control_message(ctx.session_id, &msg, &mut **inj)
                }
            };
            match handle_res {
                Ok(()) => {
                    if is_interactive_input_msg
                        && ctx.input_uipi_blocked.swap(false, Ordering::AcqRel)
                    {
                        enqueue_system_control_ack(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            SystemControlKind::InputElevationRequired,
                            true,
                            None,
                        );
                    }
                    if ctx.app.is_some() && matches!(&msg, ControlMessage::ClipboardUpdate(_)) {
                        let epoch = ctx.clip_gate.token();
                        if clip_writer
                            .as_ref()
                            .is_some_and(|(_, _, token)| token.is_cancelled())
                            && let Some((_, handle, _)) = clip_writer.take()
                        {
                            handle.abort();
                        }
                        if clip_writer.is_none()
                            && let (Some(token), Some(clip)) = (epoch, ctx.clipboard.clone())
                        {
                            let writer = LatestClipboardWriter::default();
                            let handle = writer.spawn_worker(clip, token.clone());
                            clip_writer = Some((writer, handle, token));
                        }
                    }
                    dispatch_authorized_side_effects(
                        &ctx,
                        clip_writer.as_ref().map(|(w, _, _)| w),
                        msg,
                        media_profile_transaction,
                    );
                }
                Err(err) => {
                    debug!(session_id = %ctx.session_id, "Handling the control message was refused or failed: {err}");
                    if is_interactive_input_msg
                        && ctx.granted_mode == AccessMode::FullControl
                        && matches!(err, ghostdesk_application::AppError::PermissionDenied(_))
                        && !ctx.input_uipi_blocked.swap(true, Ordering::AcqRel)
                    {
                        enqueue_system_control_ack(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            SystemControlKind::InputElevationRequired,
                            false,
                            Some(err.to_string()),
                        );
                    } else if matches!(msg, ControlMessage::MobileViewportFitRequest { .. }) {
                        let _ = ctx.webrtc_slot.try_enqueue_or_p2p(
                            &ctx.peer_ctrl,
                            ControlMessage::MobileViewportFitAck {
                                active: false,
                                user_overridden: false,
                                detail: Some(err.to_string()),
                            },
                        );
                    } else if let Some((action, request_seq)) = match &msg {
                        ControlMessage::TrackedSetPrivacyMode { request_seq, .. } => {
                            Some((SystemControlKind::PrivacyScreen, *request_seq))
                        }
                        ControlMessage::TrackedLockRemoteInput { request_seq, .. } => {
                            Some((SystemControlKind::LockRemoteInput, *request_seq))
                        }
                        _ => None,
                    } {
                        let owner = format!("host-session:{}", ctx.session_id.0);
                        send_system_control_ack_tracked(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            &ctx.system_control,
                            &ctx.proactive_push_mailbox,
                            &ctx.security_ack_tx_lock,
                            TrackedSystemAckRequest {
                                action,
                                owner: Some(&owner),
                                request_seq,
                                accepted: false,
                                detail: Some(err.to_string()),
                            },
                        )
                        .await;
                    } else if let Some(action) = system_control_kind_for(&msg) {
                        enqueue_system_control_ack(
                            &ctx.peer_ctrl,
                            &ctx.webrtc_slot,
                            action,
                            false,
                            Some(err.to_string()),
                        );
                    }
                }
            }
            if closing {
                handled_closing = true;
                break;
            }
        }
        quic_reader_task.abort();
        if let Some(task) = cursor_privacy_task {
            task.abort();
        }
        if let Some((_, handle, token)) = clip_writer {
            token.cancel();
            handle.abort();
        }
        if let Some(app) = &ctx.app {
            if tokio::time::timeout(std::time::Duration::from_secs(2), app.shutdown())
                .await
                .is_err()
            {
                tracing::warn!("Timed out closing the single app session");
            }
            if let Err(error) = ctx
                .orchestrator
                .disconnect_session(
                    ctx.session_id,
                    "app control ended",
                    ShutdownDeadline::from_timeout(Duration::from_secs(2)),
                )
                .await
            {
                tracing::warn!(%error,"Failed to close the app connection");
            }
            ctx.reclaim_notify.cancel();
            if let Some(task) = recovery_task {
                task.abort();
            }
            return;
        }
        ctx.vclip_mount.withdraw();
        ctx.local_clip_shelf.clear_and_withdraw();

        cleanup_voice_state_on_disconnect(
            &ctx.cancel_ctrl,
            &ctx.voice_op_lock,
            &ctx.mic_passthrough_enabled,
            &ctx.voice_intercom_enabled,
            &ctx.mic_player,
            ctx.deps.audio_endpoint.as_ref(),
        )
        .await;

        if !handled_closing && ctx.granted_mode == AccessMode::FullControl {
            let mut inj = ctx
                .injector_for_ctrl
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let _ = inj.release_all_modifiers();
        }
        let _ = ctx
            .orchestrator
            .disconnect_session(
                ctx.session_id,
                "control channel ended",
                ShutdownDeadline::from_timeout(Duration::from_secs(2)),
            )
            .await;
        restore_power_guard_bounded(ctx.power_guard.clone(), handled_closing).await;
        ctx.reclaim_notify.cancel();
        if let Some(task) = recovery_task {
            task.abort();
        }
    })
}
