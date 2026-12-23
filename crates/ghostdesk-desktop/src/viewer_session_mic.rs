//! @author kongweiguang

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use ghostdesk_application::{ControlMessage, SystemControlKind};
use ghostdesk_media::{
    AudioCapturerFactory,
    audio::{enumerate_audio_input_devices, enumerate_audio_output_devices},
};
use ghostdesk_protocol::DatagramPacket;
use ghostdesk_ui::{AudioDeviceItem, SystemControlAck};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::LiveViewerSession;
use crate::viewer_pumps::ViewerAudioCommand;

pub const RUNTIME_MIC_DISCONNECTED_DETAIL: &str =
    "The local microphone disconnected; turned off automatically and told the host to restore";

pub const fn should_keep_local_mic_capture(
    mic_requested: bool,
    mic_active: bool,
    intercom_requested: bool,
    intercom_active: bool,
) -> bool {
    mic_requested || mic_active || intercom_requested || intercom_active
}

pub fn runtime_mic_disconnect_actions(
    was_mic: bool,
    was_intercom: bool,
) -> Vec<(ControlMessage, SystemControlAck)> {
    let mut actions = Vec::new();
    let close_mic = was_mic || !was_intercom;
    if close_mic {
        actions.push((
            ControlMessage::SetMicPassthrough { enabled: false },
            SystemControlAck {
                action: SystemControlKind::MicPassthrough,
                accepted: false,
                detail: Some(RUNTIME_MIC_DISCONNECTED_DETAIL.to_owned()),
            },
        ));
    }
    if was_intercom {
        actions.push((
            ControlMessage::SetVoiceIntercom { enabled: false },
            SystemControlAck {
                action: SystemControlKind::VoiceIntercom,
                accepted: false,
                detail: Some(RUNTIME_MIC_DISCONNECTED_DETAIL.to_owned()),
            },
        ));
    }
    actions
}

impl LiveViewerSession {
    pub(crate) fn set_mic_requested(&self, requested: bool) {
        self.mic_requested.store(requested, Ordering::Release);
    }

    pub fn is_mic_requested(&self) -> bool {
        self.mic_requested.load(Ordering::Acquire)
    }

    pub(crate) fn set_voice_intercom_requested(&self, requested: bool) {
        self.voice_intercom_requested
            .store(requested, Ordering::Release);
    }

    pub fn is_voice_intercom_requested(&self) -> bool {
        self.voice_intercom_requested.load(Ordering::Acquire)
    }

    pub fn clear_pending_voice_requests(&self) {
        self.mic_requested.store(
            self.mic_passthrough.load(Ordering::Acquire),
            Ordering::Release,
        );
        self.voice_intercom_requested.store(
            self.voice_intercom.load(Ordering::Acquire),
            Ordering::Release,
        );
        self.stop_mic_capture_if_idle();
    }

    pub(crate) fn is_voice_kind_requested(&self, kind: SystemControlKind) -> bool {
        match kind {
            SystemControlKind::MicPassthrough => self.is_mic_requested(),
            SystemControlKind::VoiceIntercom => self.is_voice_intercom_requested(),
            _ => false,
        }
    }

    pub(crate) fn is_any_voice_requested_or_active(&self) -> bool {
        should_keep_local_mic_capture(
            self.mic_requested.load(Ordering::Acquire),
            self.mic_passthrough.load(Ordering::Acquire),
            self.voice_intercom_requested.load(Ordering::Acquire),
            self.voice_intercom.load(Ordering::Acquire),
        )
    }

    pub(crate) fn stop_mic_capture_if_idle(&self) {
        if !self.is_any_voice_requested_or_active() {
            self.stop_mic_capture_stream();
        }
    }

    pub(crate) fn reset_voice_state(&self) {
        self.mic_requested.store(false, Ordering::Release);
        self.voice_intercom_requested
            .store(false, Ordering::Release);
        self.stop_mic_capture_stream();
    }

    fn is_mic_capture_running(&self) -> bool {
        let cancel_alive = self
            .mic_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|c| !c.is_cancelled());
        let task_alive = self
            .mic_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|h| !h.is_finished());
        cancel_alive && task_alive
    }

    pub fn local_audio_output_devices(&self) -> Vec<AudioDeviceItem> {
        let mut items = vec![AudioDeviceItem::system_default(
            "System default output device",
        )];
        for dev in enumerate_audio_output_devices() {
            items.push(AudioDeviceItem {
                id: dev.id,
                name: dev.name,
                is_default: dev.is_default,
            });
        }
        items
    }

    pub fn selected_local_audio_output_device(&self) -> Option<String> {
        self.selected_local_output_device
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn select_local_audio_output_device(
        &self,
        device_id: Option<String>,
    ) -> Result<(), String> {
        let normalized = device_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != "default");
        *self
            .selected_local_output_device
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = normalized.clone();
        if let Some(tx) = self
            .audio_cmd_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let _ = tx.try_send(ViewerAudioCommand::SelectOutputDevice(normalized));
        }
        Ok(())
    }

    pub fn local_audio_input_devices(&self) -> Vec<AudioDeviceItem> {
        let mut items = vec![AudioDeviceItem::system_default("System default microphone")];
        for dev in enumerate_audio_input_devices() {
            items.push(AudioDeviceItem {
                id: dev.id,
                name: dev.name,
                is_default: dev.is_default,
            });
        }
        items
    }

    pub fn selected_local_audio_input_device(&self) -> Option<String> {
        self.selected_local_input_device
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn select_local_audio_input_device(&self, device_id: Option<String>) -> Result<(), String> {
        let normalized = device_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != "default");
        *self
            .selected_local_input_device
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = normalized.clone();
        if let Some(tx) = self
            .mic_device_cmd_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let _ = tx.try_send(normalized);
        }
        Ok(())
    }

    pub(crate) async fn confirm_and_start_voice_capture(
        self: &Arc<Self>,
        action: SystemControlKind,
        detail: Option<String>,
        session_cancel: CancellationToken,
    ) {
        if session_cancel.is_cancelled() || !self.is_voice_kind_requested(action) {
            return;
        }
        let Some(transport) = self.active_transport() else {
            self.clear_voice_kind_state(action);
            self.stop_mic_capture_if_idle();
            let mode_name = voice_mode_label(action);
            self.push_system_control_ack(SystemControlAck {
                action,
                accepted: false,
                detail: Some(format!(
                    "The current session is not connected, so {mode_name} cannot be turned on"
                )),
            });
            return;
        };

        if self.is_mic_capture_running() {
            if session_cancel.is_cancelled() || !self.is_voice_kind_requested(action) {
                return;
            }
            self.commit_exclusive_voice_active(action);
            self.push_system_control_ack(SystemControlAck {
                action,
                accepted: true,
                detail,
            });
            return;
        }

        self.stop_mic_capture_stream();
        let selected_dev = self.selected_local_audio_input_device();
        let aec_tap = Arc::clone(&self.aec_reference_tap);
        let open_res = tokio::task::spawn_blocking(move || {
            AudioCapturerFactory::create_microphone_input_with_aec(
                selected_dev.as_deref(),
                Some(aec_tap),
            )
        })
        .await;

        let mut capturer = match open_res {
            Ok(Ok(cap)) => cap,
            Ok(Err(err)) => {
                self.fail_voice_startup(
                    action,
                    &transport,
                    format!("Failed to open the local microphone: {err}"),
                )
                .await;
                return;
            }
            Err(err) => {
                self.fail_voice_startup(
                    action,
                    &transport,
                    format!("The local microphone initialization thread failed: {err}"),
                )
                .await;
                return;
            }
        };

        if session_cancel.is_cancelled()
            || !self.is_voice_kind_requested(action)
            || self.active_transport().is_none()
        {
            drop(capturer);
            self.clear_voice_kind_active(action);
            return;
        }
        self.commit_exclusive_voice_active(action);

        let cancel = session_cancel.child_token();
        let (frame_tx, mut frame_rx) = mpsc::channel(16);
        let (dev_cmd_tx, dev_cmd_rx) = crossbeam_channel::bounded::<Option<String>>(4);
        let cap_cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            while !cap_cancel.is_cancelled() {
                while let Ok(next_dev) = dev_cmd_rx.try_recv() {
                    if let Err(err) = capturer.select_device(next_dev.as_deref()) {
                        warn!("Failed to hot switch the local microphone input device: {err}");
                    }
                }
                match capturer.capture_next(20) {
                    Ok(Some(frame)) => {
                        if let Err(mpsc::error::TrySendError::Closed(_)) = frame_tx.try_send(frame)
                        {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!("The local microphone capture loop terminated abnormally: {err}");
                        break;
                    }
                }
            }
        });

        let send_cancel = cancel.clone();
        let session_weak = Arc::downgrade(self);
        let send_task = self.runtime.spawn(async move {
            let mut failure_detail: Option<String> = None;
            loop {
                let frame = tokio::select! {
                    _ = send_cancel.cancelled() => break,
                    maybe = frame_rx.recv() => match maybe {
                        Some(frame) => frame,
                        None => {
                            if !send_cancel.is_cancelled() {
                                failure_detail = Some("The local microphone capture stream was interrupted unexpectedly".to_owned());
                            }
                            break;
                        }
                    }
                };
                if let Err(err) = transport
                    .send_datagram(&DatagramPacket::MicAudio {
                        seq: frame.seq,
                        timestamp_us: frame.timestamp_us,
                        channels: frame.channels,
                        frame_ms: frame.frame_ms,
                        payload: frame.payload,
                    })
                    .await
                {
                    warn!("Failed to send the voice datagram; stopping local microphone capture: {err}");
                    send_cancel.cancel();
                    failure_detail = Some(format!("Voice audio sending was interrupted: {err}"));
                    break;
                }
            }
            send_cancel.cancel();
            if let Some(session) = session_weak.upgrade() {
                let was_intercom = session.voice_intercom.swap(false, Ordering::SeqCst);
                let was_mic = session.mic_passthrough.swap(false, Ordering::SeqCst);
                if let Some(detail) = failure_detail {
                    warn!(reason = %detail, was_mic, was_intercom, "The local microphone was interrupted at runtime; told the host to restore and reset the UI automatically");
                    let was_mic_req = session.mic_requested.swap(false, Ordering::SeqCst);
                    let was_intercom_req = session
                        .voice_intercom_requested
                        .swap(false, Ordering::SeqCst);
                    let cleanup_actions = runtime_mic_disconnect_actions(
                        was_mic || was_mic_req,
                        was_intercom || was_intercom_req,
                    );
                    for (close_msg, ack) in cleanup_actions {
                        session.push_system_control_ack(ack);
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            transport.send_control(&close_msg),
                        )
                        .await;
                    }
                }
            }
        });

        *self
            .mic_device_cmd_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(dev_cmd_tx);
        *self.mic_cancel.lock().unwrap_or_else(|p| p.into_inner()) = Some(cancel);
        *self.mic_task.lock().unwrap_or_else(|p| p.into_inner()) = Some(send_task);
        if session_cancel.is_cancelled() || !self.is_voice_kind_requested(action) {
            self.clear_voice_kind_active(action);
            self.stop_mic_capture_if_idle();
            return;
        }
        self.push_system_control_ack(SystemControlAck {
            action,
            accepted: true,
            detail,
        });
    }

    fn commit_exclusive_voice_active(&self, action: SystemControlKind) {
        match action {
            SystemControlKind::MicPassthrough => {
                self.voice_intercom.store(false, Ordering::SeqCst);
                self.voice_intercom_requested.store(false, Ordering::SeqCst);
                self.mic_passthrough.store(true, Ordering::SeqCst);
            }
            SystemControlKind::VoiceIntercom => {
                self.mic_passthrough.store(false, Ordering::SeqCst);
                self.mic_requested.store(false, Ordering::SeqCst);
                self.voice_intercom.store(true, Ordering::SeqCst);
            }
            _ => {}
        }
    }

    fn clear_voice_kind_state(&self, action: SystemControlKind) {
        match action {
            SystemControlKind::MicPassthrough => {
                self.mic_requested.store(false, Ordering::Release);
                self.mic_passthrough.store(false, Ordering::Release);
            }
            SystemControlKind::VoiceIntercom => {
                self.voice_intercom_requested
                    .store(false, Ordering::Release);
                self.voice_intercom.store(false, Ordering::Release);
            }
            _ => {}
        }
    }

    fn clear_voice_kind_active(&self, action: SystemControlKind) {
        match action {
            SystemControlKind::MicPassthrough => {
                self.mic_passthrough.store(false, Ordering::Release);
            }
            SystemControlKind::VoiceIntercom => {
                self.voice_intercom.store(false, Ordering::Release);
            }
            _ => {}
        }
    }

    async fn fail_voice_startup(
        &self,
        action: SystemControlKind,
        transport: &Arc<dyn ghostdesk_application::ports::transport::PeerTransport>,
        reason: String,
    ) {
        self.clear_voice_kind_state(action);
        self.stop_mic_capture_if_idle();
        self.push_system_control_ack(SystemControlAck {
            action,
            accepted: false,
            detail: Some(reason),
        });
        let close_msg = match action {
            SystemControlKind::VoiceIntercom => ControlMessage::SetVoiceIntercom { enabled: false },
            _ => ControlMessage::SetMicPassthrough { enabled: false },
        };
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            transport.send_control(&close_msg),
        )
        .await;
    }

    pub fn stop_mic_capture_stream(&self) {
        *self
            .mic_device_cmd_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(cancel) = self
            .mic_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            cancel.cancel();
        }
        if let Some(handle) = self
            .mic_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
        self.mic_passthrough.store(false, Ordering::SeqCst);
        self.voice_intercom.store(false, Ordering::SeqCst);
    }

    pub fn set_audio_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.audio_volume
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn audio_volume(&self) -> f32 {
        f32::from_bits(self.audio_volume.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }
}

fn voice_mode_label(action: SystemControlKind) -> &'static str {
    match action {
        SystemControlKind::VoiceIntercom => "Voice chat",
        _ => "Virtual microphone",
    }
}
