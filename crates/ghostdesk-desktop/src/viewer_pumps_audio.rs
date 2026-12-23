//! @author kongweiguang

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use ghostdesk_application::ports::media::{AudioFrame, AudioPlayer};
use ghostdesk_media::{
    CpalAudioPlayer,
    audio::{AudioRenderReferenceTap, monotonic_now_us},
};
use tracing::warn;

const AUDIO_CONTROL_QUEUE_CAPACITY: usize = 32;
const AUDIO_FRAME_QUEUE_CAPACITY: usize = 8;
type ViewerAudioQueueItem = (AudioFrame, f32, u64, Option<u64>);

pub enum ViewerAudioCommand {
    Frame(AudioFrame, f32),
    SelectOutputDevice(Option<String>),
}

impl ViewerAudioCommand {
    pub(crate) fn spawn_worker_split(
        initial_device: Option<String>,
        aec_tap: Arc<AudioRenderReferenceTap>,
    ) -> (Sender<ViewerAudioCommand>, ViewerAudioFrameSender) {
        spawn_split(initial_device, aec_tap)
    }
}

#[derive(Clone)]
pub struct ViewerAudioFrameSender {
    tx: Sender<ViewerAudioQueueItem>,
    rx_for_drop: Receiver<ViewerAudioQueueItem>,
    dropped_frames: Arc<AtomicU64>,
    generation: Option<u64>,
}

impl ViewerAudioFrameSender {
    pub fn with_generation(mut self, generation: u64) -> Self {
        self.generation = Some(generation);
        self
    }

    pub fn try_send_frame(&self, frame: AudioFrame, volume: f32) -> bool {
        self.try_send_frame_at(frame, volume, monotonic_now_us())
    }

    pub fn try_send_frame_at(&self, frame: AudioFrame, volume: f32, arrived_us: u64) -> bool {
        let mut item = (frame, volume, arrived_us, self.generation);
        for _ in 0..(AUDIO_FRAME_QUEUE_CAPACITY + 2) {
            match self.tx.try_send(item) {
                Ok(()) => return true,
                Err(TrySendError::Full(returned)) => {
                    item = returned;
                    if self.rx_for_drop.try_recv().is_ok() {
                        self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(TrySendError::Disconnected(_)) => return false,
            }
        }
        self.dropped_frames.fetch_add(1, Ordering::Relaxed);
        false
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }
}

struct ViewerAudioWorkerContext {
    player: Option<CpalAudioPlayer>,
    selected_device: Option<String>,
    last_open_attempt: Option<Instant>,
    aec_tap: Arc<AudioRenderReferenceTap>,
    reopen_backoff: Duration,
}

fn spawn_split(
    initial_device: Option<String>,
    aec_tap: Arc<AudioRenderReferenceTap>,
) -> (Sender<ViewerAudioCommand>, ViewerAudioFrameSender) {
    const AUDIO_REOPEN_BACKOFF: Duration = Duration::from_secs(2);
    let (control_tx, control_rx) = bounded::<ViewerAudioCommand>(AUDIO_CONTROL_QUEUE_CAPACITY);
    let (frame_tx, frame_rx) = bounded::<ViewerAudioQueueItem>(AUDIO_FRAME_QUEUE_CAPACITY);
    let dropped_frames = Arc::new(AtomicU64::new(0));
    let frame_sender = ViewerAudioFrameSender {
        tx: frame_tx.clone(),
        rx_for_drop: frame_rx.clone(),
        dropped_frames: Arc::clone(&dropped_frames),
        generation: None,
    };

    let _ = std::thread::Builder::new()
        .name("ghostdesk-viewer-audio".to_owned())
        .spawn(move || {
            let mut context = ViewerAudioWorkerContext {
                player: None,
                selected_device: initial_device,
                last_open_attempt: None,
                aec_tap,
                reopen_backoff: AUDIO_REOPEN_BACKOFF,
            };

            let handle_control =
                |cmd: ViewerAudioCommand, context: &mut ViewerAudioWorkerContext| match cmd {
                    ViewerAudioCommand::SelectOutputDevice(next_dev) => {
                        context.selected_device = next_dev;
                        if let Some(p) = context.player.as_mut() {
                            if let Err(err) = p.select_device(context.selected_device.as_deref()) {
                                warn!("Failed to hot switch the local playback output sound card; it will be rebuilt on the next packet: {err}");
                                context.player = None;
                                context.last_open_attempt = None;
                            }
                        } else {
                            context.last_open_attempt = None;
                        }
                    }
                    ViewerAudioCommand::Frame(frame, volume) => {
                        handle_audio_frame(frame, volume, monotonic_now_us(), None, context);
                    }
                };

            let mut control_open = true;
            let mut frame_open = true;
            loop {
                if !control_open && !frame_open {
                    break;
                }
                if control_open && frame_open {
                    crossbeam_channel::select_biased! {
                        recv(control_rx) -> msg => match msg {
                            Ok(cmd) => handle_control(cmd, &mut context),
                            Err(_) => control_open = false,
                        },
                        recv(frame_rx) -> msg => match msg {
                            Ok((frame, volume, arrived_us, generation)) => handle_audio_frame(
                                frame,
                                volume,
                                arrived_us,
                                generation,
                                &mut context,
                            ),
                            Err(_) => frame_open = false,
                        },
                    }
                } else if control_open {
                    match control_rx.recv() {
                        Ok(cmd) => handle_control(cmd, &mut context),
                        Err(_) => control_open = false,
                    }
                } else {
                    match frame_rx.recv() {
                        Ok((frame, volume, arrived_us, generation)) => {
                            handle_audio_frame(frame, volume, arrived_us, generation, &mut context)
                        }
                        Err(_) => frame_open = false,
                    }
                }
            }
        });

    (control_tx, frame_sender)
}

fn handle_audio_frame(
    frame: AudioFrame,
    volume: f32,
    arrived_us: u64,
    generation: Option<u64>,
    context: &mut ViewerAudioWorkerContext,
) {
    if !volume.is_finite() || volume <= f32::EPSILON {
        return;
    }
    if context.player.is_none()
        && context
            .last_open_attempt
            .is_none_or(|prev| prev.elapsed() >= context.reopen_backoff)
    {
        context.last_open_attempt = Some(Instant::now());
        context.player = CpalAudioPlayer::new_with_reference_tap(
            context.selected_device.as_deref(),
            Some(Arc::clone(&context.aec_tap)),
        )
        .ok();
    }
    if let Some(p) = context.player.as_mut() {
        p.set_volume(volume);
        let play_result = match generation {
            Some(generation) => p.play_with_generation_at(&frame, arrived_us, generation),
            None => p.play_at(&frame, arrived_us),
        };
        if play_result.is_err() {
            context.player = None;
            context.last_open_attempt = Some(Instant::now());
        }
    }
}

#[cfg(test)]
#[path = "../tests/suites/viewer_audio_frame_queue.rs"]
mod audio_frame_queue_tests;
