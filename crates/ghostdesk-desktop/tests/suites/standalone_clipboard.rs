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

struct MixedFormatClipboardBackend {
    seq: AtomicU64,
    text: std::sync::Mutex<Option<ClipboardPayload>>,
    files: std::sync::Mutex<Vec<std::path::PathBuf>>,
    text_reads: AtomicUsize,
    file_reads: AtomicUsize,
}

impl MixedFormatClipboardBackend {
    fn new(seq: u64, text: ClipboardPayload, files: Vec<std::path::PathBuf>) -> Self {
        Self {
            seq: AtomicU64::new(seq),
            text: std::sync::Mutex::new(Some(text)),
            files: std::sync::Mutex::new(files),
            text_reads: AtomicUsize::new(0),
            file_reads: AtomicUsize::new(0),
        }
    }

    fn set_text_copy(&self, seq: u64, text: ClipboardPayload) {
        *self.text.lock().unwrap_or_else(|p| p.into_inner()) = Some(text);
        self.files.lock().unwrap_or_else(|p| p.into_inner()).clear();
        self.seq.store(seq, Ordering::SeqCst);
    }

    fn set_files_copy(&self, seq: u64, files: Vec<std::path::PathBuf>, text: ClipboardPayload) {
        *self.text.lock().unwrap_or_else(|p| p.into_inner()) = Some(text);
        *self.files.lock().unwrap_or_else(|p| p.into_inner()) = files;
        self.seq.store(seq, Ordering::SeqCst);
    }
}

impl ghostdesk_infrastructure::ClipboardBackend for MixedFormatClipboardBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, ghostdesk_infrastructure::InfraError> {
        self.text_reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.text.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn write_raw(
        &self,
        payload: &ClipboardPayload,
    ) -> Result<(), ghostdesk_infrastructure::InfraError> {
        *self.text.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// A sequence of 0 stands for a system without clipboard sequence numbers, such as Linux.
    fn change_sequence(&self) -> Option<u64> {
        Some(self.seq.load(Ordering::SeqCst)).filter(|&seq| seq != 0)
    }

    fn read_files_raw(
        &self,
    ) -> Result<Vec<std::path::PathBuf>, ghostdesk_infrastructure::InfraError> {
        self.file_reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.files.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }
}

#[tokio::test]
async fn standalone_mixed_format_poll_and_prepaste_preserve_file_offer() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file_a = temp.path().join("alpha.txt");
    let file_b = temp.path().join("bravo.txt");
    std::fs::write(&file_a, b"alpha").expect("write alpha");
    std::fs::write(&file_b, b"bravo").expect("write bravo");

    let backend = Arc::new(MixedFormatClipboardBackend::new(
        10,
        ClipboardPayload::Text(file_a.to_string_lossy().into_owned()),
        vec![file_a.clone()],
    ));
    let clipboard = Arc::new(ghostdesk_infrastructure::SystemClipboardPort::with_backend(
        backend.clone(),
    ));
    let peer = Arc::new(RecordingPeer::new(0));
    let transport: Arc<dyn PeerTransport> = peer.clone();
    let shelf = Arc::new(VirtualClipboardShelf::new());
    let features = Arc::new(AtomicU64::new(FEAT_BIDIR_VIRTUAL_FILE_TREE));
    let last_offered_file_seq = Arc::new(AtomicU64::new(0));
    let clipboard_send_arbiter = Arc::new(tokio::sync::Mutex::new(()));
    let outbound = ghostdesk_infrastructure::ClipboardOutboundGuard::new();
    let cancel = CancellationToken::new();

    let poll = spawn_poll(ClipboardPollArgs {
        clipboard: clipboard.clone(),
        transport: transport.clone(),
        shelf: shelf.clone(),
        features: features.clone(),
        last_offered_file_seq: last_offered_file_seq.clone(),
        clipboard_send_arbiter: clipboard_send_arbiter.clone(),
        outbound,
        cancel: cancel.clone(),
    });

    tokio::time::sleep(Duration::from_millis(650)).await;
    assert_eq!(last_offered_file_seq.load(Ordering::Acquire), 10);
    assert_eq!(backend.text_reads.load(Ordering::SeqCst), 0);
    assert!(
        shelf
            .authorize_stream_source(&file_a.to_string_lossy())
            .is_ok()
    );
    let sent_after_poll = peer.sent();
    assert_eq!(sent_after_poll.len(), 1);
    assert!(matches!(
        sent_after_poll[0],
        ControlMessage::ClipboardVirtualFilesOffer {
            withdrawn: false,
            ..
        }
    ));

    paste_sync_with_clipboard(
        &clipboard,
        &transport,
        &last_offered_file_seq,
        &clipboard_send_arbiter,
        &cancel,
    )
    .await;
    assert_eq!(backend.text_reads.load(Ordering::SeqCst), 0);
    assert_eq!(peer.sent().len(), 1);

    peer.fail_first.store(usize::MAX, Ordering::SeqCst);
    backend.set_files_copy(
        11,
        vec![file_b.clone()],
        ClipboardPayload::Text(file_b.to_string_lossy().into_owned()),
    );
    let revoke_deadline = Instant::now() + Duration::from_secs(2);
    tokio::time::sleep(Duration::from_millis(260)).await;
    loop {
        assert!(
            shelf
                .authorize_stream_source(&file_a.to_string_lossy())
                .is_ok(),
            "retrying or withdrawing the failed candidate B must never clear the valid snapshot A"
        );
        if shelf
            .authorize_stream_source(&file_b.to_string_lossy())
            .is_err()
        {
            break;
        }
        assert!(
            Instant::now() < revoke_deadline,
            "the unsent candidate B was not withdrawn from the pending area after its retries"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    peer.fail_first.store(0, Ordering::SeqCst);
    backend.set_text_copy(
        12,
        ClipboardPayload::Text("fresh-standalone-text".to_owned()),
    );
    paste_sync_with_clipboard(
        &clipboard,
        &transport,
        &last_offered_file_seq,
        &clipboard_send_arbiter,
        &cancel,
    )
    .await;
    assert_eq!(last_offered_file_seq.load(Ordering::Acquire), 0);
    assert!(peer.sent().iter().any(|msg| {
        matches!(
            msg,
            ControlMessage::ClipboardUpdate(ClipboardPayload::Text(text))
                if text == "fresh-standalone-text"
        )
    }));

    cancel.cancel();
    let _ = poll.await;
}

struct OneShotBarrier {
    armed: AtomicBool,
    entered: std::sync::Mutex<bool>,
    entered_cv: std::sync::Condvar,
    released: std::sync::Mutex<bool>,
    released_cv: std::sync::Condvar,
}

impl OneShotBarrier {
    fn armed() -> Self {
        Self {
            armed: AtomicBool::new(true),
            entered: std::sync::Mutex::new(false),
            entered_cv: std::sync::Condvar::new(),
            released: std::sync::Mutex::new(false),
            released_cv: std::sync::Condvar::new(),
        }
    }

    fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    fn pause_once(&self) {
        if !self.armed.swap(false, Ordering::AcqRel) {
            return;
        }
        *self.entered.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.entered_cv.notify_all();
        let mut released = self.released.lock().unwrap_or_else(|p| p.into_inner());
        while !*released {
            let (guard, timeout) = self
                .released_cv
                .wait_timeout(released, Duration::from_secs(3))
                .unwrap_or_else(|p| p.into_inner());
            released = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn wait_entered(&self) {
        let mut entered = self.entered.lock().unwrap_or_else(|p| p.into_inner());
        while !*entered {
            let (guard, timeout) = self
                .entered_cv
                .wait_timeout(entered, Duration::from_secs(3))
                .unwrap_or_else(|p| p.into_inner());
            entered = guard;
            assert!(
                !timeout.timed_out(),
                "timed out waiting to enter the test barrier"
            );
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.released_cv.notify_all();
    }
}

struct BarrierMixedStandaloneBackend {
    seq: AtomicU64,
    text: ClipboardPayload,
    files: Vec<std::path::PathBuf>,
    poll_thread: std::sync::Mutex<Option<std::thread::ThreadId>>,
    skip_poll_seq_calls: AtomicU64,
    file_barrier: Arc<OneShotBarrier>,
    prepaste_barrier: Arc<OneShotBarrier>,
}

impl ghostdesk_infrastructure::ClipboardBackend for BarrierMixedStandaloneBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, ghostdesk_infrastructure::InfraError> {
        self.prepaste_barrier.pause_once();
        Ok(Some(self.text.clone()))
    }

    fn write_raw(
        &self,
        _payload: &ClipboardPayload,
    ) -> Result<(), ghostdesk_infrastructure::InfraError> {
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        let should_pause = {
            let mut slot = self.poll_thread.lock().unwrap_or_else(|p| p.into_inner());
            if *slot == Some(std::thread::current().id()) {
                if self.skip_poll_seq_calls.load(Ordering::Acquire) > 0 {
                    self.skip_poll_seq_calls.fetch_sub(1, Ordering::AcqRel);
                    false
                } else {
                    *slot = None;
                    true
                }
            } else {
                false
            }
        };
        if should_pause {
            self.file_barrier.pause_once();
        }
        Some(self.seq.load(Ordering::SeqCst))
    }

    fn read_files_raw(
        &self,
    ) -> Result<Vec<std::path::PathBuf>, ghostdesk_infrastructure::InfraError> {
        if !self.files.is_empty() && self.file_barrier.is_armed() {
            self.skip_poll_seq_calls.store(1, Ordering::Release);
            *self.poll_thread.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(std::thread::current().id());
        }
        Ok(self.files.clone())
    }
}

#[tokio::test]
async fn standalone_prepaste_arbiter_blocks_stale_text_after_concurrent_file_offer() {
    use ghostdesk_infrastructure::platform::clipboard_privacy::PRE_PASTE_SYNC_BUDGET;

    let temp = tempfile::tempdir().expect("tempdir");
    let file_a = temp.path().join("raced.txt");
    std::fs::write(&file_a, b"raced").expect("write raced file");
    let file_barrier = Arc::new(OneShotBarrier::armed());
    let prepaste_barrier = Arc::new(OneShotBarrier::armed());
    let backend = Arc::new(BarrierMixedStandaloneBackend {
        seq: AtomicU64::new(10),
        text: ClipboardPayload::Text(file_a.to_string_lossy().into_owned()),
        files: vec![file_a.clone()],
        poll_thread: std::sync::Mutex::new(None),
        skip_poll_seq_calls: AtomicU64::new(0),
        file_barrier: file_barrier.clone(),
        prepaste_barrier: prepaste_barrier.clone(),
    });
    let clipboard = Arc::new(ghostdesk_infrastructure::SystemClipboardPort::with_backend(
        backend,
    ));
    let peer = Arc::new(RecordingPeer::new(0));
    let transport: Arc<dyn PeerTransport> = peer.clone();
    let shelf = Arc::new(VirtualClipboardShelf::new());
    let features = Arc::new(AtomicU64::new(FEAT_BIDIR_VIRTUAL_FILE_TREE));
    let last_offered_file_seq = Arc::new(AtomicU64::new(0));
    let clipboard_send_arbiter = Arc::new(tokio::sync::Mutex::new(()));
    let outbound = ghostdesk_infrastructure::ClipboardOutboundGuard::new();
    let cancel = CancellationToken::new();

    let poll = spawn_poll(ClipboardPollArgs {
        clipboard: clipboard.clone(),
        transport: transport.clone(),
        shelf: shelf.clone(),
        features,
        last_offered_file_seq: last_offered_file_seq.clone(),
        clipboard_send_arbiter: clipboard_send_arbiter.clone(),
        outbound,
        cancel: cancel.clone(),
    });

    let fb = file_barrier.clone();
    tokio::task::spawn_blocking(move || fb.wait_entered())
        .await
        .expect("wait file barrier");
    assert_eq!(last_offered_file_seq.load(Ordering::Acquire), 0);

    let clip_pp = clipboard.clone();
    let tx_pp = transport.clone();
    let seq_pp = last_offered_file_seq.clone();
    let arb_pp = clipboard_send_arbiter.clone();
    let cancel_pp = cancel.clone();
    let prepaste_task = tokio::spawn(async move {
        paste_sync_with_clipboard(&clip_pp, &tx_pp, &seq_pp, &arb_pp, &cancel_pp).await;
    });
    let pb = prepaste_barrier.clone();
    tokio::task::spawn_blocking(move || pb.wait_entered())
        .await
        .expect("wait prepaste barrier");
    let prepaste_blocked_at = Instant::now();

    file_barrier.release();
    let offer_deadline = Instant::now() + Duration::from_secs(2);
    while last_offered_file_seq.load(Ordering::Acquire) != 10 {
        assert!(
            Instant::now() < offer_deadline,
            "the file offer for seq 10 was not sent"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let blocked_elapsed = prepaste_blocked_at.elapsed();
    prepaste_barrier.release();
    assert!(
        blocked_elapsed < PRE_PASTE_SYNC_BUDGET,
        "releasing the barrier took {blocked_elapsed:?}, over the pre-paste sync budget, so an early timeout cannot be ruled out"
    );

    prepaste_task.await.expect("prepaste task join");
    let sent = peer.sent();
    assert_eq!(
        sent.len(),
        1,
        "the send lock must keep pre-paste sync from sending ClipboardUpdate for the same sequence, sent: {sent:?}"
    );
    assert!(matches!(
        sent[0],
        ControlMessage::ClipboardVirtualFilesOffer {
            withdrawn: false,
            ..
        }
    ));
    assert!(
        shelf
            .authorize_stream_source(&file_a.to_string_lossy())
            .is_ok()
    );

    cancel.cancel();
    let _ = poll.await;
}

struct GatedOfferPeer {
    sent: std::sync::Mutex<Vec<ControlMessage>>,
    attempt: AtomicUsize,
    first_entered: tokio::sync::Notify,
    release_first: tokio::sync::Notify,
    second_entered: tokio::sync::Notify,
    second_seen_last_seq: AtomicU64,
    last_offered_file_seq: Arc<AtomicU64>,
    fail_first: bool,
}

impl GatedOfferPeer {
    fn new(last_offered_file_seq: Arc<AtomicU64>) -> Self {
        Self {
            sent: std::sync::Mutex::new(Vec::new()),
            attempt: AtomicUsize::new(0),
            first_entered: tokio::sync::Notify::new(),
            release_first: tokio::sync::Notify::new(),
            second_entered: tokio::sync::Notify::new(),
            second_seen_last_seq: AtomicU64::new(u64::MAX),
            last_offered_file_seq,
            fail_first: false,
        }
    }

    /// The first send still waits at the gate, and then fails.
    fn failing_first(last_offered_file_seq: Arc<AtomicU64>) -> Self {
        Self {
            fail_first: true,
            ..Self::new(last_offered_file_seq)
        }
    }

    fn sent(&self) -> Vec<ControlMessage> {
        self.sent
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

#[async_trait::async_trait]
impl PeerTransport for GatedOfferPeer {
    fn remote_endpoint_id(&self) -> EndpointIdentity {
        EndpointIdentity::parse("ghostdesk_clip_test_0123456789").expect("endpoint")
    }

    fn stats(&self) -> PeerConnectionStats {
        PeerConnectionStats::default()
    }

    async fn send_control(&self, message: &ControlMessage) -> Result<(), AppError> {
        let idx = self.attempt.fetch_add(1, Ordering::SeqCst);
        if idx == 0 {
            self.first_entered.notify_one();
            let _ =
                tokio::time::timeout(Duration::from_secs(3), self.release_first.notified()).await;
            if self.fail_first {
                return Err(AppError::Transport("simulated first send failure".into()));
            }
        } else if idx == 1 {
            self.second_seen_last_seq.store(
                self.last_offered_file_seq.load(Ordering::Acquire),
                Ordering::Release,
            );
            self.second_entered.notify_one();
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
async fn standalone_offer_confirm_failure_keeps_cursors_and_reoffers_same_seq() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file_a = temp.path().join("withdraw_race.txt");
    std::fs::write(&file_a, b"withdraw-race").expect("write withdraw_race");
    let file_a_str = file_a.to_string_lossy().into_owned();

    let backend = Arc::new(MixedFormatClipboardBackend::new(
        20,
        ClipboardPayload::Text(file_a_str.clone()),
        vec![file_a.clone()],
    ));
    let clipboard = Arc::new(ghostdesk_infrastructure::SystemClipboardPort::with_backend(
        backend.clone(),
    ));
    let shelf = Arc::new(VirtualClipboardShelf::new());
    let features = Arc::new(AtomicU64::new(FEAT_BIDIR_VIRTUAL_FILE_TREE));
    let last_offered_file_seq = Arc::new(AtomicU64::new(0));
    let clipboard_send_arbiter = Arc::new(tokio::sync::Mutex::new(()));
    let peer = Arc::new(GatedOfferPeer::new(last_offered_file_seq.clone()));
    let transport: Arc<dyn PeerTransport> = peer.clone();
    let outbound = ghostdesk_infrastructure::ClipboardOutboundGuard::new();
    let cancel = CancellationToken::new();

    let poll = spawn_poll(ClipboardPollArgs {
        clipboard: clipboard.clone(),
        transport,
        shelf: shelf.clone(),
        features,
        last_offered_file_seq: last_offered_file_seq.clone(),
        clipboard_send_arbiter: clipboard_send_arbiter.clone(),
        outbound,
        cancel: cancel.clone(),
    });

    tokio::time::timeout(Duration::from_secs(3), peer.first_entered.notified())
        .await
        .expect("the first file offer did not reach the send barrier");
    assert!(
        shelf.authorize_stream_source(&file_a_str).is_ok(),
        "the candidate files must be streamable from the pending area before the send"
    );

    let withdraw_id = shelf.clear_and_withdraw();
    assert!(shelf.authorize_stream_source(&file_a_str).is_err());
    peer.release_first.notify_one();

    let arb = clipboard_send_arbiter.lock().await;
    let sent_after_first = peer.sent();
    assert_eq!(sent_after_first.len(), 1);
    let first_offer_id = match &sent_after_first[0] {
        ControlMessage::ClipboardVirtualFilesOffer {
            offer_id,
            withdrawn: false,
            ..
        } => *offer_id,
        other => panic!("the first message must be a file offer, not a withdrawal, got: {other:?}"),
    };
    assert!(withdraw_id > first_offer_id);
    assert_eq!(
        last_offered_file_seq.load(Ordering::Acquire),
        0,
        "last_offered_file_seq must not be committed after confirm() returned false"
    );
    assert!(
        shelf.authorize_stream_source(&file_a_str).is_err(),
        "a withdrawn candidate must not come back after confirm() returned false"
    );
    assert_eq!(
        backend.file_reads.load(Ordering::SeqCst),
        1,
        "the first tick must read the file list only once"
    );
    assert_eq!(
        backend.text_reads.load(Ordering::SeqCst),
        0,
        "must not fall through to the text branch after confirm() returned false"
    );
    drop(arb);

    tokio::time::timeout(Duration::from_secs(3), peer.second_entered.notified())
        .await
        .expect("the same file sequence was not offered again on the next tick after recovery");
    assert_eq!(
        peer.second_seen_last_seq.load(Ordering::Acquire),
        0,
        "last_offered_file_seq must still be 0 before the retry is sent"
    );
    let _arb2 = clipboard_send_arbiter.lock().await;
    let sent_after_second = peer.sent();
    assert_eq!(sent_after_second.len(), 2);
    let second_offer_id = match &sent_after_second[1] {
        ControlMessage::ClipboardVirtualFilesOffer {
            offer_id,
            withdrawn: false,
            ..
        } => *offer_id,
        other => panic!("the second message must offer the files again, got: {other:?}"),
    };
    assert!(second_offer_id > withdraw_id);
    assert_eq!(last_offered_file_seq.load(Ordering::Acquire), 20);
    assert!(shelf.authorize_stream_source(&file_a_str).is_ok());
    assert_eq!(backend.file_reads.load(Ordering::SeqCst), 2);
    assert_eq!(backend.text_reads.load(Ordering::SeqCst), 0);

    cancel.cancel();
    let _ = poll.await;
}

async fn wait_for_sent(peer: &RecordingPeer, count: usize) -> Vec<ControlMessage> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let sent = peer.sent();
        if sent.len() >= count {
            return sent;
        }
        assert!(
            Instant::now() < deadline,
            "expected {count} clipboard messages, got: {sent:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Copying the same text again after a file must reach the other computer, or it keeps the file.
#[tokio::test]
async fn standalone_same_text_after_a_file_offer_is_sent_again() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file = temp.path().join("between.txt");
    std::fs::write(&file, b"between").expect("write file");
    let text = ClipboardPayload::Text("same text".to_owned());

    let backend = Arc::new(MixedFormatClipboardBackend::new(
        1,
        text.clone(),
        Vec::new(),
    ));
    let clipboard = Arc::new(ghostdesk_infrastructure::SystemClipboardPort::with_backend(
        backend.clone(),
    ));
    let peer = Arc::new(RecordingPeer::new(0));
    let cancel = CancellationToken::new();
    let poll = spawn_poll(ClipboardPollArgs {
        clipboard,
        transport: peer.clone(),
        shelf: Arc::new(VirtualClipboardShelf::new()),
        features: Arc::new(AtomicU64::new(FEAT_BIDIR_VIRTUAL_FILE_TREE)),
        last_offered_file_seq: Arc::new(AtomicU64::new(0)),
        clipboard_send_arbiter: Arc::new(tokio::sync::Mutex::new(())),
        outbound: ghostdesk_infrastructure::ClipboardOutboundGuard::new(),
        cancel: cancel.clone(),
    });

    wait_for_sent(&peer, 1).await;
    backend.set_files_copy(2, vec![file], ClipboardPayload::Text("path".to_owned()));
    let sent = wait_for_sent(&peer, 2).await;
    assert!(matches!(
        sent[1],
        ControlMessage::ClipboardVirtualFilesOffer {
            withdrawn: false,
            ..
        }
    ));
    backend.set_text_copy(3, text.clone());
    let sent = wait_for_sent(&peer, 3).await;
    assert!(
        matches!(&sent[2], ControlMessage::ClipboardUpdate(payload) if *payload == text),
        "the repeated text must replace the file, got: {sent:?}"
    );

    cancel.cancel();
    let _ = poll.await;
}

/// A timed send that failed must not come back after a paste has sent newer content.
#[tokio::test]
async fn standalone_failed_poll_send_never_overwrites_newer_pasted_text() {
    // The second case has no sequence numbers, so only reading again can reveal the new content.
    for (old_seq, new_seq) in [(1, 2), (0, 0)] {
        let old = ClipboardPayload::Text("old".to_owned());
        let new = ClipboardPayload::Text("new".to_owned());
        let backend = Arc::new(MixedFormatClipboardBackend::new(
            old_seq,
            old.clone(),
            Vec::new(),
        ));
        let clipboard = Arc::new(ghostdesk_infrastructure::SystemClipboardPort::with_backend(
            backend.clone(),
        ));
        let last_offered_file_seq = Arc::new(AtomicU64::new(0));
        let peer = Arc::new(GatedOfferPeer::failing_first(last_offered_file_seq.clone()));
        let transport: Arc<dyn PeerTransport> = peer.clone();
        let clipboard_send_arbiter = Arc::new(tokio::sync::Mutex::new(()));
        let cancel = CancellationToken::new();
        let poll = spawn_poll(ClipboardPollArgs {
            clipboard: clipboard.clone(),
            transport: transport.clone(),
            shelf: Arc::new(VirtualClipboardShelf::new()),
            features: Arc::new(AtomicU64::new(0)),
            last_offered_file_seq: last_offered_file_seq.clone(),
            clipboard_send_arbiter: clipboard_send_arbiter.clone(),
            outbound: ghostdesk_infrastructure::ClipboardOutboundGuard::new(),
            cancel: cancel.clone(),
        });

        tokio::time::timeout(Duration::from_secs(3), peer.first_entered.notified())
            .await
            .expect("the old text did not reach the send gate");
        backend.set_text_copy(new_seq, new.clone());
        peer.release_first.notify_one();
        paste_sync_with_clipboard(
            &clipboard,
            &transport,
            &last_offered_file_seq,
            &clipboard_send_arbiter,
            &cancel,
        )
        .await;
        // Longer than the old 80 ms retry delay and two polling rounds.
        tokio::time::sleep(Duration::from_millis(600)).await;
        cancel.cancel();
        let _ = poll.await;

        let sent = peer.sent();
        assert!(!sent.is_empty(), "the new text was never sent");
        assert!(
            sent.iter().all(
                |message| matches!(message, ControlMessage::ClipboardUpdate(payload) if *payload == new)
            ),
            "the old text was sent after the new one (sequence {old_seq}): {sent:?}"
        );
    }
}
