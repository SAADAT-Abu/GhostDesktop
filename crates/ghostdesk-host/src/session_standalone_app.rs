//! @author kongweiguang

use ghostdesk_application::{
    ControlMessage as Message, HostSessionRecord,
    host::standalone_app::{PointerCoalescer, is_coalescible_pointer},
    ports::{media::EncoderConfig, system::HostPowerControlPort},
};
use ghostdesk_infrastructure::HostViewportFitController;
use ghostdesk_transport::{AbrConfig, IrohPeerTransport};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
#[path = "standalone_windows.rs"]
mod windows;

pub(crate) struct Start {
    pub peer: Arc<IrohPeerTransport>,
    pub record: HostSessionRecord,
    pub orchestrator: Arc<ghostdesk_application::HostSessionOrchestrator>,
    pub system: Arc<dyn HostPowerControlPort>,
    pub viewport: Option<Arc<HostViewportFitController>>,
    pub hardware: bool,
    pub vram: bool,
    pub config: EncoderConfig,
    pub abr: AbrConfig,
    pub cancel: CancellationToken,
    pub withdraw: Box<dyn Fn() + Send>,
}

#[derive(Clone, Default)]
pub(crate) struct InputPumpState {
    gate: Arc<Mutex<()>>,
    pointers: Arc<Mutex<PointerCoalescer>>,
}

impl InputPumpState {
    fn drain_pointers(&self, sender: &mpsc::SyncSender<Message>) {
        let mut pending = std::mem::take(
            &mut *self
                .pointers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        );
        for message in pending.take() {
            if sender.try_send(message).is_err() {
                break;
            }
        }
    }

    #[cfg(windows)]
    pub(crate) fn remove_pointers_binding(
        &self,
        window_id: u64,
        stream_slot: u16,
        generation: u64,
    ) {
        let _gate = self
            .gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.pointers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove_binding(window_id, stream_slot, generation);
    }

    #[cfg(windows)]
    pub(crate) fn take_pointers(&self) -> Vec<Message> {
        let _gate = self
            .gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.pointers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
    }
}

#[derive(Clone)]
pub(crate) struct AppPump {
    sender: mpsc::SyncSender<Message>,
    input: InputPumpState,
    cancel: CancellationToken,
    clean: Arc<AtomicBool>,
    done: CancellationToken,
}

impl AppPump {
    pub fn start(start: Start) -> Self {
        let (sender, receiver) = mpsc::sync_channel(256);
        let input = InputPumpState::default();
        let pump = Self {
            sender,
            input: input.clone(),
            cancel: start.cancel.clone(),
            clean: Arc::new(false.into()),
            done: CancellationToken::new(),
        };
        let done = pump.done.clone().drop_guard();
        let clean = pump.clean.clone();
        tokio::task::spawn_blocking(move || {
            let _done = done;
            #[cfg(windows)]
            windows::run(start, receiver, clean, input);
            #[cfg(not(windows))]
            {
                start.cancel.cancel();
                (start.withdraw)();
                drop((
                    start.peer,
                    start.record,
                    start.orchestrator,
                    start.system,
                    start.viewport,
                    start.hardware,
                    start.vram,
                    start.config,
                    start.abr,
                    receiver,
                    clean,
                ));
            }
        });
        pump
    }

    pub fn submit(&self, message: Message) {
        if ghostdesk_application::host::standalone_app::resize_preview(&message) {
            return;
        }
        if matches!(message, Message::SessionClosing { .. }) {
            self.clean.store(true, Ordering::Release);
            self.cancel.cancel();
            return;
        }
        if is_coalescible_pointer(&message) {
            let _ = self
                .input
                .pointers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(message);
            return;
        }
        let _gate = self
            .input
            .gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.input.drain_pointers(&self.sender);
        if self.sender.try_send(message).is_err() {
            tracing::warn!(
                cancellation_reason = "InputQueueFull",
                queue_depth = 256,
                "The single app reliable input queue is exhausted; cancelling the session to avoid losing the key-up barrier"
            );
            self.cancel.cancel();
        }
    }

    pub async fn shutdown(&self) {
        self.cancel.cancel();
        self.done.cancelled().await;
    }
}

pub(crate) fn interactive() -> bool {
    #[cfg(windows)]
    {
        windows::desktop().is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub(crate) fn icons(
    peer: Arc<IrohPeerTransport>,
    system: Arc<dyn HostPowerControlPort>,
    paths: Vec<String>,
    cancel: CancellationToken,
    slot: crate::host_ext_handlers::WebRtcSessionSlot,
) {
    static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let Ok(permit) = LIMIT.try_acquire() else {
        slot.try_enqueue_or_p2p(&peer, Message::AppIconsResponse { icons: vec![] });
        return;
    };
    tokio::spawn(async move {
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            ghostdesk_application::host::standalone_app::app_icons(paths, |path| {
                match system.extract_app_icon_png(path) {
                    Ok(icon) => icon,
                    Err(error) => {
                        tracing::warn!(%error,"Icon extraction failed");
                        None
                    }
                }
            })
        });
        tokio::select! {
            _=cancel.cancelled()=>{},
            result=tokio::time::timeout(std::time::Duration::from_secs(6),task)=>{
                let reply=match result{Ok(Ok(message))=>message,_=>Message::AppIconsResponse{icons:vec![]}};
                if let Err(error)=slot.send_control_prefer_p2p(&peer,&reply).await {tracing::warn!(%error,"Icon response failed");}
            }
        }
    });
}
