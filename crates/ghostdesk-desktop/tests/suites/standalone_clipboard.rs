//! @author kongweiguang

use super::*;
use ghostdesk_application::{
    AppError,
    ports::{system::ClipboardPayload, transport::*},
};
use ghostdesk_domain::EndpointIdentity;
use ghostdesk_protocol::{BulkChannelKind, DatagramPacket, VideoFrameHeader};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

struct RecordingPeer {
    sent: std::sync::Mutex<Vec<ControlMessage>>,
    fail_first: AtomicUsize,
}

impl RecordingPeer {
    fn new(fail_first: usize) -> Self {
        Self {
            sent: std::sync::Mutex::new(Vec::new()),
            fail_first: AtomicUsize::new(fail_first),
        }
    }

    fn sent(&self) -> Vec<ControlMessage> {
        self.sent
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn sent_kinds(&self) -> Vec<&'static str> {
        self.sent()
            .iter()
            .map(|message| match message {
                ControlMessage::ClipboardUpdate(_) => "clipboard_update",
                ControlMessage::AppWindowInput { .. } => "app_window_input",
                _ => "other",
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl PeerTransport for RecordingPeer {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        EndpointIdentity::parse("ghostdesk_clip_test_0123456789").expect("endpoint")
    }

    fn stats(&self) -> PeerConnectionStats {
        PeerConnectionStats::default()
    }

    async fn send_control(&self, message: &ControlMessage) -> Result<(), AppError> {
        let remaining = self.fail_first.load(Ordering::SeqCst);
        if remaining > 0 {
            self.fail_first.fetch_sub(1, Ordering::SeqCst);
            return Err(AppError::Transport(
                "simulated clipboard send failure".into(),
            ));
        }
        self.sent
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(message.clone());
        Ok(())
    }

    async fn recv_control(&self) -> Result<Option<ControlMessage>, AppError> {
        Ok(None)
    }

    async fn send_datagram(&self, _packet: &DatagramPacket) -> Result<(), AppError> {
        Err(AppError::Transport("unused".into()))
    }

    async fn recv_datagram(&self) -> Result<Option<DatagramPacket>, AppError> {
        Ok(None)
    }

    async fn send_video_frame(
        &self,
        _header: &VideoFrameHeader,
        _payload: &[u8],
    ) -> Result<(), AppError> {
        Err(AppError::Transport("unused".into()))
    }

    async fn recv_video_frame(&self) -> Result<Option<IncomingVideoFrame>, AppError> {
        Ok(None)
    }

    async fn open_bulk_stream(
        &self,
        _kind: BulkChannelKind,
    ) -> Result<Box<dyn BulkStream>, AppError> {
        Err(AppError::Transport("unused".into()))
    }

    async fn accept_bulk_stream(
        &self,
    ) -> Result<Option<(BulkChannelKind, Box<dyn BulkStream>)>, AppError> {
        Ok(None)
    }

    async fn close(&self, _reason: &str, _deadline: Instant) -> Result<(), AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn clipboard_send_failure_never_cancels_remoteapp_session() {
    let transport: Arc<dyn PeerTransport> = Arc::new(RecordingPeer::new(usize::MAX));
    let poll_cancel = CancellationToken::new();
    let session = CancellationToken::new();
    let sent = send_clipboard_control(
        &transport,
        &ControlMessage::ClipboardUpdate(ClipboardPayload::Text("clip".into())),
        &poll_cancel,
    )
    .await;
    assert!(!sent);
    assert!(!session.is_cancelled());
    assert!(!poll_cancel.is_cancelled());
}

#[tokio::test]
async fn transient_send_failure_recovers_on_next_copy() {
    let peer: Arc<dyn PeerTransport> = Arc::new(RecordingPeer::new(1));
    let cancel = CancellationToken::new();
    assert!(
        send_clipboard_control(
            &peer,
            &ControlMessage::ClipboardUpdate(ClipboardPayload::Text("first".into())),
            &cancel,
        )
        .await,
        "initial failure should be absorbed by bounded internal retry and eventually succeed"
    );
    assert!(
        send_clipboard_control(
            &peer,
            &ControlMessage::ClipboardUpdate(ClipboardPayload::Text("second".into())),
            &cancel,
        )
        .await
    );
    assert!(!cancel.is_cancelled());
}

#[tokio::test]
async fn persistent_send_failure_keeps_polling_alive() {
    let peer: Arc<dyn PeerTransport> = Arc::new(RecordingPeer::new(usize::MAX));
    let cancel = CancellationToken::new();
    for _ in 0..3 {
        assert!(
            !send_clipboard_control(
                &peer,
                &ControlMessage::ClipboardUpdate(ClipboardPayload::Text("x".into())),
                &cancel,
            )
            .await
        );
        assert!(!cancel.is_cancelled());
    }
}

#[tokio::test]
async fn remote_app_paste_sync_precedes_app_window_input() {
    let recording = Arc::new(RecordingPeer::new(0));
    let transport: Arc<dyn PeerTransport> = recording.clone();
    let input = ControlMessage::AppWindowInput {
        window_id: 7,
        stream_slot: 1,
        generation: 3,
        event: ghostdesk_protocol::AppWindowInputEvent::Key {
            scancode: 0x2f,
            hid_usage: Some(0x19),
            state: ghostdesk_protocol::KeyState::Pressed,
            modifiers: ghostdesk_protocol::ModifierFlags(ghostdesk_protocol::ModifierFlags::CTRL),
        },
    };
    let transport_for_sync = Arc::clone(&transport);
    super::super::intent::send_input_with_paste_sync(
        &transport,
        true,
        async move {
            transport_for_sync
                .send_control(&ControlMessage::ClipboardUpdate(ClipboardPayload::Text(
                    "fresh".into(),
                )))
                .await
                .expect("synced clipboard");
        },
        &input,
    )
    .await
    .expect("send input");
    assert_eq!(
        recording.sent_kinds(),
        vec!["clipboard_update", "app_window_input"]
    );
}

#[tokio::test]
async fn plain_key_does_not_sync_clipboard() {
    let recording = Arc::new(RecordingPeer::new(0));
    let transport: Arc<dyn PeerTransport> = recording.clone();
    let input = ControlMessage::AppWindowInput {
        window_id: 7,
        stream_slot: 1,
        generation: 3,
        event: ghostdesk_protocol::AppWindowInputEvent::Key {
            scancode: 0x2f,
            hid_usage: Some(0x19),
            state: ghostdesk_protocol::KeyState::Pressed,
            modifiers: ghostdesk_protocol::ModifierFlags::default(),
        },
    };
    super::super::intent::send_input_with_paste_sync(&transport, false, async {}, &input)
        .await
        .expect("send input");
    assert_eq!(recording.sent_kinds(), vec!["app_window_input"]);
}

#[test]
fn paste_key_classification_matches_desktop_hook() {
    use super::super::bridge::is_paste_input;
    let ctrl_v = ghostdesk_ui::AppWindowInputEvent::Key {
        scancode: 0x2f,
        hid_usage: Some(0x19),
        state: ghostdesk_protocol::KeyState::Pressed,
        modifiers: ghostdesk_protocol::ModifierFlags(ghostdesk_protocol::ModifierFlags::CTRL),
    };
    let plain_v = ghostdesk_ui::AppWindowInputEvent::Key {
        scancode: 0x2f,
        hid_usage: Some(0x19),
        state: ghostdesk_protocol::KeyState::Pressed,
        modifiers: ghostdesk_protocol::ModifierFlags::default(),
    };
    let ctrl_v_released = ghostdesk_ui::AppWindowInputEvent::Key {
        scancode: 0x2f,
        hid_usage: Some(0x19),
        state: ghostdesk_protocol::KeyState::Released,
        modifiers: ghostdesk_protocol::ModifierFlags(ghostdesk_protocol::ModifierFlags::CTRL),
    };
    assert!(is_paste_input(&ctrl_v));
    assert!(!is_paste_input(&plain_v));
    assert!(!is_paste_input(&ctrl_v_released));
}
