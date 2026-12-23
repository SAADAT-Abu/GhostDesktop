//! @author kongweiguang

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use ghostdesk_application::{
    AppError, AudioEndpointPort, SystemControlKind, ports::media::AudioPlayer,
};
use ghostdesk_media::{
    CpalAudioPlayer, PairedVirtualMicRoute, classify_virtual_audio_family,
    enumerate_audio_output_devices, probe_paired_virtual_mic,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::{
    host_control::{ControlRxContext, send_system_control_ack},
    host_control_os::run_blocking_bounded,
};

pub(crate) const MISSING_PAIRED_VIRTUAL_MIC_DETAIL: &str = "The host has no paired virtual sound card configured (enable the Steam virtual sound card or install VB-Cable in “Settings → Drivers” on the host)";

pub async fn cleanup_voice_state_on_disconnect(
    cancel: &CancellationToken,
    voice_op_lock: &AsyncMutex<()>,
    mic_passthrough_enabled: &AtomicBool,
    voice_intercom_enabled: &AtomicBool,
    mic_player: &Mutex<Option<Box<dyn AudioPlayer>>>,
    audio_endpoint: Option<&Arc<dyn AudioEndpointPort>>,
) {
    cancel.cancel();
    let _voice_guard = voice_op_lock.lock().await;
    mic_passthrough_enabled.store(false, Ordering::SeqCst);
    voice_intercom_enabled.store(false, Ordering::SeqCst);
    *mic_player.lock().unwrap_or_else(|p| p.into_inner()) = None;
    if let Some(ep) = audio_endpoint {
        let _ = ep.restore_original_default_mic();
    }
}

pub fn format_voice_intercom_opened_detail(
    host_audio_muted: bool,
    default_output_virtual_name: Option<&str>,
) -> String {
    let virtual_hint = default_output_virtual_name
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (host_audio_muted, virtual_hint) {
        (true, Some(name)) => format!(
            "Voice chat on (note: the host is muted, so unmute it first if the other side should hear; also the default output device is the virtual sound card “{name}”)"
        ),
        (true, None) => {
            "Voice chat on (note: the host is muted, so unmute it first if the other side should hear)".to_owned()
        }
        (false, Some(name)) => format!(
            "Host speaker voice chat on (note: the system default output is the virtual sound card “{name}”; if there is no sound, check the system default speaker)"
        ),
        (false, None) => "Host speaker voice chat on".to_owned(),
    }
}

pub fn open_paired_virtual_mic_with<P, FProbe, FPlayer>(
    preferred_input: Option<&str>,
    audio_ep: Option<&Arc<dyn AudioEndpointPort>>,
    probe: FProbe,
    open_player: FPlayer,
) -> Result<Option<(P, String)>, AppError>
where
    P: AudioPlayer,
    FProbe: FnOnce(Option<&str>) -> Option<PairedVirtualMicRoute>,
    FPlayer: FnOnce(&str) -> Result<P, AppError>,
{
    let Some(route) = probe(preferred_input) else {
        return Ok(None);
    };
    let player = open_player(&route.render_device_name)?;
    let mut detail = format!(
        "Virtual microphone activated ({}): {}",
        route.family.display_name(),
        route.capture_device_name
    );
    if let Some(ep) = audio_ep {
        match ep.activate_virtual_mic_as_default(Some(route.capture_device_id.as_str())) {
            Ok(Some(switched)) => {
                detail = format!(
                    "Switched the system default microphone to the virtual sound card automatically ({}): {}",
                    route.family.display_name(),
                    switched.name
                );
            }
            Ok(None) => {}
            Err(err) => {
                warn!(
                    "Failed to switch the default recording endpoint to the paired virtual microphone automatically: {err}"
                );
            }
        }
    }
    Ok(Some((player, detail)))
}

pub(crate) fn spawn_mic_passthrough_op(ctx: Arc<ControlRxContext>, enabled: bool) {
    tokio::spawn(async move {
        let _voice_guard = ctx.voice_op_lock.lock().await;
        if ctx.cancel_ctrl.is_cancelled() {
            return;
        }
        if !enabled {
            let was_mic = ctx.mic_passthrough_enabled.swap(false, Ordering::SeqCst);
            if was_mic || !ctx.voice_intercom_enabled.load(Ordering::SeqCst) {
                *ctx.mic_player.lock().unwrap_or_else(|p| p.into_inner()) = None;
            }
            if let Some(ref ep) = ctx.deps.audio_endpoint {
                let _ = ep.restore_original_default_mic();
            }
            send_system_control_ack(
                &ctx.peer_ctrl,
                &ctx.webrtc_slot,
                SystemControlKind::MicPassthrough,
                true,
                None,
            )
            .await;
            return;
        }

        let session_preferred = ctx
            .selected_input_device
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .filter(|s| {
                let t = s.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("default")
                    && !t.eq_ignore_ascii_case("auto")
            });
        let preferred_input = session_preferred.or_else(|| {
            ctx.preferred_virtual_mic
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        });
        let audio_ep = ctx.deps.audio_endpoint.clone();

        let open_res = run_blocking_bounded(
            "Open the host virtual microphone injection channel",
            move || {
                open_paired_virtual_mic_with(
                    preferred_input.as_deref(),
                    audio_ep.as_ref(),
                    probe_paired_virtual_mic,
                    CpalAudioPlayer::new_for_device_name,
                )
            },
        )
        .await;

        match open_res {
            Ok(Some((player, detail))) => {
                {
                    let mut guard = ctx.mic_player.lock().unwrap_or_else(|p| p.into_inner());
                    if ctx.cancel_ctrl.is_cancelled() {
                        drop(guard);
                        drop(player);
                        ctx.mic_passthrough_enabled.store(false, Ordering::SeqCst);
                        if let Some(ref ep) = ctx.deps.audio_endpoint {
                            let _ = ep.restore_original_default_mic();
                        }
                        return;
                    }
                    ctx.voice_intercom_enabled.store(false, Ordering::SeqCst);
                    *guard = Some(Box::new(player));
                }
                ctx.mic_passthrough_enabled.store(true, Ordering::SeqCst);
                info!(session_id = %ctx.session_id, %detail, "Desktop host virtual microphone ready");
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::MicPassthrough,
                    true,
                    Some(detail),
                )
                .await;
            }
            Ok(None) => {
                ctx.mic_passthrough_enabled.store(false, Ordering::SeqCst);
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::MicPassthrough,
                    false,
                    Some(MISSING_PAIRED_VIRTUAL_MIC_DETAIL.to_owned()),
                )
                .await;
            }
            Err(reason) => {
                ctx.mic_passthrough_enabled.store(false, Ordering::SeqCst);
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::MicPassthrough,
                    false,
                    Some(reason),
                )
                .await;
            }
        }
    });
}

pub(crate) fn spawn_voice_intercom_op(ctx: Arc<ControlRxContext>, enabled: bool) {
    tokio::spawn(async move {
        let _voice_guard = ctx.voice_op_lock.lock().await;
        if ctx.cancel_ctrl.is_cancelled() {
            return;
        }
        if !enabled {
            let was_intercom = ctx.voice_intercom_enabled.swap(false, Ordering::SeqCst);
            if was_intercom || !ctx.mic_passthrough_enabled.load(Ordering::SeqCst) {
                *ctx.mic_player.lock().unwrap_or_else(|p| p.into_inner()) = None;
            }
            send_system_control_ack(
                &ctx.peer_ctrl,
                &ctx.webrtc_slot,
                SystemControlKind::VoiceIntercom,
                true,
                None,
            )
            .await;
            return;
        }

        let host_audio_muted = ctx.power_guard.is_host_audio_muted();
        let open_res =
            run_blocking_bounded("Open the host speaker voice chat channel", move || {
                let default_virtual_output = enumerate_audio_output_devices()
                    .into_iter()
                    .find(|dev| {
                        dev.is_default
                            && (dev.is_virtual
                                || classify_virtual_audio_family(&dev.name).is_some())
                    })
                    .map(|dev| dev.name);
                let player =
                    CpalAudioPlayer::new_with_reference_tap(None, None).map_err(|err| {
                        AppError::Media(format!(
                            "The host has no usable speaker playback endpoint, so voice chat cannot be turned on: {err}"
                        ))
                    })?;
                let detail = format_voice_intercom_opened_detail(
                    host_audio_muted,
                    default_virtual_output.as_deref(),
                );
                Ok((player, detail))
            })
            .await;

        match open_res {
            Ok((player, detail)) => {
                let was_mic = {
                    let mut guard = ctx.mic_player.lock().unwrap_or_else(|p| p.into_inner());
                    if ctx.cancel_ctrl.is_cancelled() {
                        drop(guard);
                        drop(player);
                        ctx.voice_intercom_enabled.store(false, Ordering::SeqCst);
                        return;
                    }
                    let was_mic = ctx.mic_passthrough_enabled.swap(false, Ordering::SeqCst);
                    *guard = Some(Box::new(player));
                    was_mic
                };
                if was_mic && let Some(ref ep) = ctx.deps.audio_endpoint {
                    let _ = ep.restore_original_default_mic();
                }
                ctx.voice_intercom_enabled.store(true, Ordering::SeqCst);
                info!(session_id = %ctx.session_id, %detail, "Desktop host speaker voice chat ready");
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::VoiceIntercom,
                    true,
                    Some(detail),
                )
                .await;
            }
            Err(reason) => {
                ctx.voice_intercom_enabled.store(false, Ordering::SeqCst);
                send_system_control_ack(
                    &ctx.peer_ctrl,
                    &ctx.webrtc_slot,
                    SystemControlKind::VoiceIntercom,
                    false,
                    Some(reason),
                )
                .await;
            }
        }
    });
}

pub(crate) fn spawn_rebind_virtual_mic_op(ctx: Arc<ControlRxContext>, preferred: Option<String>) {
    tokio::spawn(async move {
        let _voice_guard = ctx.voice_op_lock.lock().await;
        if ctx.cancel_ctrl.is_cancelled()
            || !ctx.mic_passthrough_enabled.load(Ordering::SeqCst)
            || ctx.voice_intercom_enabled.load(Ordering::SeqCst)
        {
            return;
        }
        let effective_preferred = preferred
            .filter(|s| {
                let t = s.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("default")
                    && !t.eq_ignore_ascii_case("auto")
            })
            .or_else(|| {
                ctx.preferred_virtual_mic
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            });
        let audio_ep = ctx.deps.audio_endpoint.clone();
        let rebind_res = run_blocking_bounded(
            "Hot switch the virtual microphone paired sound card",
            move || {
                open_paired_virtual_mic_with(
                    effective_preferred.as_deref(),
                    audio_ep.as_ref(),
                    probe_paired_virtual_mic,
                    CpalAudioPlayer::new_for_device_name,
                )
            },
        )
        .await;
        match rebind_res {
            Ok(Some((player, detail))) => {
                if ctx.cancel_ctrl.is_cancelled()
                    || !ctx.mic_passthrough_enabled.load(Ordering::SeqCst)
                    || ctx.voice_intercom_enabled.load(Ordering::SeqCst)
                {
                    drop(player);
                    if let Some(ref ep) = ctx.deps.audio_endpoint {
                        let _ = ep.restore_original_default_mic();
                    }
                    return;
                }
                *ctx.mic_player.lock().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(player));
                info!(session_id = %ctx.session_id, %detail, "The desktop host virtual microphone hot switched to a same-family endpoint");
            }
            Ok(None) => {
                warn!(
                    session_id = %ctx.session_id,
                    "The hot switched virtual microphone input device did not match a paired virtual sound card; keeping the existing channel"
                );
            }
            Err(err) => {
                warn!(session_id = %ctx.session_id, "Failed to hot switch the virtual microphone endpoint: {err}");
            }
        }
    });
}
