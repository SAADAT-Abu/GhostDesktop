//! @author kongweiguang

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, AuthMethod, FileTransferService, ViewerConnectRequest,
    ports::{
        media::{DecodedFrame, EncodedFrame, VideoDecoder},
        transport::{PeerAddress, TransportEndpoint},
    },
};
use ghostdesk_domain::{AccessMode, DeviceOs, SessionPhase, StreamProfile};

use super::*;

fn make_teardown_test_session() -> Arc<LiveViewerSession> {
    use ghostdesk_application::ports::transport::RelayPolicy;
    use ghostdesk_domain::EndpointIdentity;

    struct IdleEndpoint {
        local_id: EndpointIdentity,
    }

    #[async_trait::async_trait]
    impl TransportEndpoint for IdleEndpoint {
        fn local_endpoint_id(&self) -> EndpointIdentity {
            self.local_id.clone()
        }

        async fn apply_relay_policy(&self, _policy: RelayPolicy) -> Result<(), AppError> {
            Ok(())
        }

        async fn connect(
            &self,
            _target: PeerAddress,
            _deadline: Instant,
        ) -> Result<Box<dyn ghostdesk_application::ports::transport::PeerTransport>, AppError>
        {
            Err(AppError::Transport("unused test endpoint".to_owned()))
        }

        async fn accept(
            &self,
        ) -> Result<Box<dyn ghostdesk_application::ports::transport::PeerTransport>, AppError>
        {
            Err(AppError::Transport("unused test endpoint".to_owned()))
        }

        async fn shutdown(&self, _deadline: Instant) -> Result<(), AppError> {
            Ok(())
        }
    }

    let local_id = EndpointIdentity::parse("gd1local00010").expect("local id");
    let target_id = EndpointIdentity::parse("gd1peera00010").expect("peer id");
    let endpoint = Arc::new(IdleEndpoint {
        local_id: local_id.clone(),
    });
    LiveViewerSession::create(crate::viewer_session::ViewerSessionInit {
        device_name: "reg-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint,
        request: ViewerConnectRequest {
            target: PeerAddress::from_endpoint(target_id),
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: Vec::new(),
            capabilities: ghostdesk_protocol::CodecCapabilities::baseline(),
            client_name: "issue24-teardown-test".to_owned(),
            client_os: DeviceOs::Windows,
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: std::env::temp_dir(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create idle viewer session")
}

struct BlockingDecoder {
    entered_tx: std::sync::mpsc::Sender<()>,
    release_rx: std::sync::mpsc::Receiver<()>,
}

impl VideoDecoder for BlockingDecoder {
    fn kind(&self) -> ghostdesk_domain::VideoCodecKind {
        ghostdesk_domain::VideoCodecKind::H264
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn decode(&mut self, _frame: &EncodedFrame) -> Result<Option<DecodedFrame>, AppError> {
        let _ = self.entered_tx.send(());
        let _ = self.release_rx.recv_timeout(Duration::from_secs(3));
        Ok(None)
    }

    fn flush(&mut self) {}
}

fn blocking_test_encoded_frame() -> EncodedFrame {
    let flags = FrameFlags::empty()
        .with(FrameFlags::KEY_FRAME)
        .with(FrameFlags::END_OF_ACCESS_UNIT);
    let header = ghostdesk_protocol::VideoFrameHeader::new(
        1,
        0,
        0,
        ghostdesk_protocol::WireVideoCodec::H264,
        flags,
        4,
    );
    let bytes = header.to_bytes().expect("encode frame header");
    EncodedFrame {
        header: ghostdesk_protocol::VideoFrameHeader::decode(&bytes).expect("decode frame header"),
        payload: vec![0, 0, 0, 1, 0x65],
    }
}

#[tokio::test]
async fn user_disconnect_during_teardown_skips_remote_failure_recording() {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let runner = ViewerMediaRunner::spawn(
        Box::new(BlockingDecoder {
            entered_tx,
            release_rx,
        }),
        8,
        None,
    )
    .expect("spawn blocking decoder runner");
    assert!(runner.try_submit_encoded(blocking_test_encoded_frame()));
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("blocking decoder should enter decode call");

    let session = make_teardown_test_session();
    let cancel = CancellationToken::new();
    let coordinator = Arc::new(ViewerTerminationCoordinator::new(
        Arc::clone(&session),
        session.snapshot().generation,
        Arc::new(Mutex::new(Some(runner))),
        Arc::new(Mutex::new(HashMap::new())),
        cancel.clone(),
    ));
    let finish_coordinator = Arc::clone(&coordinator);
    let finish_task = tokio::spawn(async move {
        finish_coordinator
            .finish_remote_termination(
                "The remote stopped sending video; the connection was interrupted".to_owned(),
            )
            .await
    });

    let cancel_deadline = Instant::now() + Duration::from_secs(2);
    while !cancel.is_cancelled() {
        assert!(
            Instant::now() < cancel_deadline,
            "teardown should cancel pipeline token at start"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    session.closed_by_user.store(true, Ordering::Release);
    release_tx.send(()).expect("unblock decoder");

    let result = finish_task.await.expect("teardown task must not panic");
    assert!(
        result.is_none(),
        "must not record failure or reconnect after user explicitly disconnected during teardown"
    );
    assert!(
        session
            .remote_failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none(),
        "explicit disconnect must not record remote_failure"
    );
    assert_ne!(
        session.snapshot().phase,
        SessionPhase::Failed,
        "explicit disconnect must not show remote failure card"
    );
}

#[test]
fn failed_switch_display_releases_only_unused_expected_slots() {
    use crate::viewer_session::should_release_expected_display_after_switch_failure;

    assert!(should_release_expected_display_after_switch_failure(
        3,
        Some(0),
        &[2]
    ));
    assert!(!should_release_expected_display_after_switch_failure(
        3,
        Some(3),
        &[]
    ));
    assert!(!should_release_expected_display_after_switch_failure(
        3,
        Some(0),
        &[3, 2]
    ));
}
