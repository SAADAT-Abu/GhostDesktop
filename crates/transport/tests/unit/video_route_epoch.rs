//! Route generation switch regression: queue epoch isolation, old IDR discard, instant interruption
//! of blocked send operations and a single IDR callback. @author kongweiguang

use std::{
    future::Future,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use ghostdesk_application::ports::transport::TransportEndpoint;
use ghostdesk_domain::stream::DisplayBudgetAssignment;
use ghostdesk_protocol::{FrameFlags, PROTOCOL_ALPN, VideoFrameHeader, WireVideoCodec};
use iroh::{
    Endpoint, RelayMode,
    endpoint::{QuicTransportConfig, VarInt, presets},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    endpoint::{EndpointConfig, IrohTransportEndpoint},
    multiplexer_sidecar::{MediaRoute, RouteEpochOutcome, run_until_route_epoch},
    quic_adapter::QuicConn,
    ticket_addr::peer_address_to_endpoint_addr,
    video_display_hub::{IdrCallbackSlots, VideoSendHub},
    video_gop_stream::{
        ActiveGopStream, DrainingGopSlot, GopBudgetWaitCtx, GopPacingSample, GopStreamEstimator,
    },
    video_idr_demand::IdrNeededCallback,
    video_queue::{QueuedVideoFrame, VideoFrameBacklog, VideoQueueConfig},
    video_sender::SenderSlotHooks,
    video_sender_recovery::{
        SenderDeferredOutcome, SenderFrameSelection, SenderRecoveryCoordinator,
    },
};

/// Sets up a pair of real loopback-only Iroh connections, keeping the endpoint handles until the
/// test ends.
async fn loopback_connections() -> (
    IrohTransportEndpoint,
    IrohTransportEndpoint,
    iroh::endpoint::Connection,
    iroh::endpoint::Connection,
) {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback())
        .await
        .expect("bind host endpoint");
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback())
        .await
        .expect("bind viewer endpoint");
    let host_addr = host_ep.local_peer_address().expect("host address");
    let endpoint_addr =
        peer_address_to_endpoint_addr(&host_addr, true).expect("convert endpoint address");
    let host_raw = host_ep
        .current_endpoint()
        .expect("host underlying endpoint");
    let viewer_raw = viewer_ep
        .current_endpoint()
        .expect("viewer underlying endpoint");
    let accept = tokio::spawn(async move {
        let incoming = host_raw.accept().await.expect("accept inbound connection");
        incoming.await.expect("complete inbound handshake")
    });
    let client = viewer_raw
        .connect(endpoint_addr, PROTOCOL_ALPN)
        .await
        .expect("initiate loopback connection");
    let server = accept.await.expect("accept task did not panic");
    (host_ep, viewer_ep, client, server)
}

/// Sets up a real loopback connection allowing only one active Uni-Stream, to make the next
/// `open_uni` deterministically return Pending.
async fn loopback_connection_with_single_uni_stream() -> (
    Endpoint,
    Endpoint,
    iroh::endpoint::Connection,
    iroh::endpoint::Connection,
) {
    let transport_config = || {
        QuicTransportConfig::builder()
            .max_concurrent_uni_streams(VarInt::from_u32(1))
            .build()
    };
    let server_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr((Ipv4Addr::LOCALHOST, 0))
        .expect("configure server loopback address")
        .alpns(vec![PROTOCOL_ALPN.to_vec()])
        .transport_config(transport_config())
        .bind()
        .await
        .expect("bind single-stream server endpoint");
    let client_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr((Ipv4Addr::LOCALHOST, 0))
        .expect("configure client loopback address")
        .transport_config(transport_config())
        .bind()
        .await
        .expect("bind single-stream client endpoint");
    let server_addr = server_ep.addr();
    let accept = tokio::spawn(async move {
        let incoming = server_ep.accept().await.expect("accept inbound connection");
        let connection = incoming.await.expect("complete inbound handshake");
        (server_ep, connection)
    });
    let client = client_ep
        .connect(server_addr, PROTOCOL_ALPN)
        .await
        .expect("initiate single-stream loopback connection");
    let (server_ep, server) = accept.await.expect("accept task did not panic");
    (server_ep, client_ep, client, server)
}

/// Builds a video frame for tests.
fn make_sized_frame(seq: u64, keyframe: bool, payload_len: usize, at: Instant) -> QueuedVideoFrame {
    let flags = if keyframe {
        FrameFlags::empty()
            .with(FrameFlags::KEY_FRAME)
            .with(FrameFlags::END_OF_ACCESS_UNIT)
    } else {
        FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT)
    };
    let payload = Bytes::from(vec![0x33; payload_len]);
    let header = VideoFrameHeader::new(
        seq,
        seq.saturating_mul(16_666),
        0,
        WireVideoCodec::Hevc,
        flags,
        payload.len() as u32,
    );
    QueuedVideoFrame {
        header,
        payload,
        enqueued_at: at,
    }
}

/// Builds a test frame with the default 128-byte payload.
fn make_frame(seq: u64, keyframe: bool, at: Instant) -> QueuedVideoFrame {
    make_sized_frame(seq, keyframe, 128, at)
}

/// Builds the precondition "repairing IDR dequeued, with the reference chain and one-shot recovery
/// demand both cleared".
///
/// Design: the hub first completes the pause/resume and really dequeues the repairing IDR, then the
/// two states are asserted cleared,
/// so later reset assertions do not misattribute a break preset by the hub to the
/// `frame_is_keyframe` branch.
fn dequeued_repair_idr_without_demand(
    generation: u64,
    seq: u64,
    now: Instant,
) -> (Arc<StdMutex<VideoFrameBacklog>>, QueuedVideoFrame, bool) {
    assert!(seq > 0, "repair seq must be positive");
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
    assert!(backlog.push(make_frame(seq - 1, true, now), now).is_empty());
    backlog.on_hub_budget_pause(generation);
    backlog.on_hub_budget_resume(generation);
    assert!(backlog.push(make_frame(seq, true, now), now).is_empty());
    let outcome = backlog
        .dequeue_for_sender_if_generation(now, generation)
        .expect("repair IDR must dequeue in current generation");
    assert!(outcome.keyframe_repairs_chain);
    let (frame, keepalive) = outcome.frame.expect("dequeued repair IDR");
    let backlog = Arc::new(StdMutex::new(backlog));
    {
        let mut guard = backlog.lock().expect("backlog");
        assert!(!guard.is_reference_chain_broken());
        assert!(!guard.take_drop_idr_demand());
    }
    (backlog, frame, keepalive)
}

/// Builds an atomically counted IDR callback, so regression tests can assert the number of recovery
/// requests precisely.
fn counting_callback() -> (IdrNeededCallback, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let callback: IdrNeededCallback = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    (callback, count)
}

/// Builds a budget pause state for tests with an explicit generation, reproducing the real publish
/// sequence before watch coalescing.
fn budget_pause_state(generation: u64, paused: bool) -> BudgetPauseState {
    BudgetPauseState { generation, paused }
}

/// Lets already-ready later loop iterations run fully, replacing a real-time `sleep` window so
/// scheduling latency jitter cannot affect the dedup assertions.
async fn yield_until_quiescent() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// Sends a barrier notification after the future's first poll returns Pending, guaranteeing the
/// test has entered the blocking path before switching epochs.
async fn notify_when_pending<F: Future>(entered: Arc<Notify>, future: F) -> F::Output {
    let mut future = Box::pin(future);
    let mut notified = false;
    std::future::poll_fn(move |cx| {
        let poll = future.as_mut().poll(cx);
        if poll.is_pending() && !notified {
            notified = true;
            entered.notify_one();
        }
        poll
    })
    .await
}

/// A route generation switch must clear old epoch delayed keyframes, sync the skip flag, and
/// request one clean IDR immediately in the next round.
#[test]
fn route_epoch_reset_clears_deferred_keyframe_and_requests_fresh_idr() {
    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let skip_flag = AtomicBool::new(false);
    let callback_count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&callback_count);
    let on_idr_needed: IdrNeededCallback = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let mut recovery = SenderRecoveryCoordinator::new();
    let t0 = Instant::now();

    // After the first IDR frame is written it enters drain protection.
    {
        let mut guard = backlog.lock().expect("backlog");
        assert!(guard.push(make_frame(1, true, t0), t0).is_empty());
    }
    let first = backlog.lock().expect("backlog").dequeue_for_sender(t0);
    let (first_frame, first_keepalive) = first.frame.expect("first-frame IDR");
    match recovery.handle_dequeued_frame(
        &backlog,
        first_frame,
        first_keepalive,
        t0,
        &skip_flag,
        &on_idr_needed,
    ) {
        SenderFrameSelection::Ready { .. } => {}
        other => panic!("first-frame IDR should be immediately ready: {other:?}"),
    }
    recovery.record_frame_write_success(&backlog, true, false, true, &skip_flag);
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .is_first_idr_stream_draining()
    );

    // During drain protection a second IDR is delayed into the deferred slot.
    let deferred_at = t0 + Duration::from_millis(10);
    {
        let mut guard = backlog.lock().expect("backlog");
        assert!(
            guard
                .push(make_frame(2, true, deferred_at), deferred_at)
                .is_empty()
        );
    }
    let second = backlog
        .lock()
        .expect("backlog")
        .dequeue_for_sender(deferred_at);
    let (second_frame, second_keepalive) = second.frame.expect("deferred keyframe");
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            second_frame,
            second_keepalive,
            deferred_at,
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::Deferred
    ));
    assert!(recovery.has_deferred_keyframe());

    // Route epoch switch: the queue does epoch isolation first, then the recovery coordinator is
    // fully reset.
    let reset_at = t0 + Duration::from_millis(20);
    backlog.lock().expect("backlog").reset_for_route_epoch(1);
    recovery.on_route_epoch_reset(reset_at, &skip_flag);
    assert!(
        !recovery.has_deferred_keyframe(),
        "stale epoch deferred keyframe must be cleared"
    );
    assert!(skip_flag.load(Ordering::Acquire));
    assert!(matches!(
        recovery.resolve_deferred_keyframe(&backlog, reset_at),
        SenderDeferredOutcome::Idle
    ));

    // The next round immediately fires one clean IDR request for the new link, without duplicate
    // immediate callbacks.
    assert!(recovery.begin_cycle(&backlog, reset_at, &skip_flag, &on_idr_needed));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
    assert!(!recovery.begin_cycle(&backlog, reset_at, &skip_flag, &on_idr_needed));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
}

/// Queue epoch isolation must evict old epoch IDRs and refuse late old frames, while keeping new
/// epoch keyframes and the strict repair sequence.
#[test]
fn route_epoch_reset_evicts_old_idr_and_preserves_only_repairing_new_epoch_keyframe() {
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
    backlog.update_link_state(
        Duration::ZERO,
        ghostdesk_domain::TransportPathKind::DirectLan,
    );
    let t0 = Instant::now();

    assert!(
        backlog
            .push_for_epoch(make_frame(2, true, t0), false, 0, t0)
            .is_empty()
    );
    assert!(backlog.has_pending_keyframe());

    backlog.reset_for_route_epoch(1);
    assert_eq!(backlog.route_epoch(), 1);
    assert!(
        backlog.is_empty(),
        "stale epoch IDR must be evicted precisely"
    );
    assert!(backlog.is_reference_chain_broken());
    assert_eq!(backlog.broken_after_seq(), Some(2));
    assert!(backlog.take_drop_idr_demand());

    // Monotonic protection: repeated/backwards resets are fully idempotent; late old epoch frames
    // must not be enqueued again.
    backlog.reset_for_route_epoch(1);
    backlog.reset_for_route_epoch(0);
    assert_eq!(
        backlog.push_for_epoch(make_frame(4, true, t0), false, 0, t0),
        vec![4]
    );
    assert!(backlog.is_empty());

    // The new epoch IDR-C strictly exceeds the numbers seen in the old generation and must be able
    // to repair the reference chain.
    let new_idr = make_frame(3, true, t0);
    assert!(
        backlog
            .push_for_epoch(new_idr.clone(), false, 1, t0)
            .is_empty()
    );
    assert!(backlog.has_pending_keyframe());
    assert!(backlog.keyframe_repairs_reference_chain(&new_idr));
    let outcome = backlog.dequeue_for_sender(t0);
    assert!(!outcome.chain_broken);
    assert!(outcome.keyframe_repairs_chain);
    let (frame, _) = outcome.frame.expect("new epoch IDR-C");
    assert_eq!(frame.header.frame_seq, 3);
    assert!(!backlog.is_reference_chain_broken());
    assert_eq!(backlog.broken_after_seq(), None);

    // An IDR that already belongs to the new epoch must not be deleted by mistake on reset.
    let mut preserved = VideoFrameBacklog::new(VideoQueueConfig::default());
    preserved.update_link_state(
        Duration::ZERO,
        ghostdesk_domain::TransportPathKind::DirectLan,
    );
    assert!(
        preserved
            .push_for_epoch(make_frame(10, false, t0), false, 0, t0)
            .is_empty()
    );
    assert_eq!(
        preserved.push_for_epoch(make_frame(11, true, t0), false, 1, t0),
        vec![10],
        "enqueuing new IDR replaces pending stale frame per existing semantics"
    );
    preserved.reset_for_route_epoch(1);
    assert_eq!(preserved.len(), 1);
    let outcome = preserved.dequeue_for_sender(t0);
    let (frame, _) = outcome.frame.expect("retained new epoch IDR");
    assert_eq!(frame.header.frame_seq, 11);
}

/// After the one-shot break notification is consumed by `maintain_for_sender`, the continuing break
/// state must still refuse old IDRs that are not new enough.
#[test]
fn persistent_break_rejects_old_idr_after_drop_notification_was_consumed() {
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
    backlog.update_link_state(
        Duration::ZERO,
        ghostdesk_domain::TransportPathKind::DirectLan,
    );
    let t0 = Instant::now();

    assert!(backlog.push(make_frame(10, true, t0), t0).is_empty());
    for seq in 11..=15 {
        let _ = backlog.push(make_frame(seq, false, t0), t0);
    }
    assert!(backlog.is_reference_chain_broken());
    assert_eq!(backlog.broken_after_seq(), Some(15));
    assert!(backlog.has_pending_keyframe());

    // First consume the one-shot notification, simulating maintain_for_sender having already taken
    // drop_broke_reference_chain.
    let maintenance = backlog.maintain_for_sender(t0);
    assert!(maintenance.chain_broken);
    assert!(!backlog.take_drop_idr_demand());

    // Then dequeue the old IDR(seq=10): this dequeue no longer carries chain_broken, but the
    // continuing break still exists.
    let outcome = backlog.dequeue_for_sender(t0);
    assert!(!outcome.chain_broken);
    assert!(!outcome.keyframe_repairs_chain);
    let (old_idr, old_keepalive) = outcome
        .frame
        .expect("stale IDR should be popped for adjudication");
    assert_eq!(old_idr.header.frame_seq, 10);

    let backlog = Arc::new(StdMutex::new(backlog));
    let skip_flag = AtomicBool::new(false);
    let (on_idr_needed, callback_count) = counting_callback();
    let mut recovery = SenderRecoveryCoordinator::new();
    let selection = recovery.handle_dequeued_frame(
        &backlog,
        old_idr,
        old_keepalive,
        t0,
        &skip_flag,
        &on_idr_needed,
    );

    assert!(
        matches!(selection, SenderFrameSelection::SkippedDelta),
        "stale IDR under persistent broken chain must never enter Ready: {selection:?}"
    );
    assert!(
        !backlog
            .lock()
            .expect("backlog")
            .is_first_idr_stream_draining(),
        "rejected stale IDR must not re-arm first-frame drain protection"
    );
    assert!(backlog.lock().expect("backlog").is_reference_chain_broken());
    assert_eq!(
        backlog.lock().expect("backlog").broken_after_seq(),
        Some(15)
    );
    assert!(recovery.idr_state().is_skipping_deltas());
    assert!(skip_flag.load(Ordering::Acquire));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
}

/// If a new frame is lost while a deferred IDR is staged, it must be recognized as stale and
/// dropped before release, keeping the IDR request.
#[test]
fn deferred_idr_becomes_stale_when_new_loss_raises_break_threshold() {
    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    backlog.lock().expect("backlog").update_link_state(
        Duration::ZERO,
        ghostdesk_domain::TransportPathKind::DirectLan,
    );
    let t0 = Instant::now();
    let skip_flag = AtomicBool::new(false);
    let (on_idr_needed, callback_count) = counting_callback();
    let mut recovery = SenderRecoveryCoordinator::new();

    // After the first IDR(seq=1) is written it enters drain protection.
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(1, true, t0), t0)
            .is_empty()
    );
    let first = backlog.lock().expect("backlog").dequeue_for_sender(t0);
    let (first_frame, first_keepalive) = first.frame.expect("first-frame IDR");
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            first_frame,
            first_keepalive,
            t0,
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::Ready { .. }
    ));
    recovery.record_frame_write_success(&backlog, true, false, true, &skip_flag);
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .is_first_idr_stream_draining()
    );

    // During drain protection IDR(seq=10) is put into the deferred slot.
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(10, true, t0), t0)
            .is_empty()
    );
    let second = backlog.lock().expect("backlog").dequeue_for_sender(t0);
    let (deferred_frame, deferred_keepalive) = second.frame.expect("deferred IDR");
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            deferred_frame,
            deferred_keepalive,
            t0,
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::Deferred
    ));
    assert!(recovery.has_deferred_keyframe());

    // P-frames overflow while it is staged, raising the repair threshold to 15; then the first
    // frame drain ends.
    {
        let mut guard = backlog.lock().expect("backlog");
        for seq in 11..=15 {
            let _ = guard.push(make_frame(seq, false, t0), t0);
        }
        assert!(guard.is_reference_chain_broken());
        assert_eq!(guard.broken_after_seq(), Some(15));
        guard.mark_first_idr_stream_drained();
    }

    let outcome = recovery.resolve_deferred_keyframe(&backlog, t0);
    assert!(
        matches!(outcome, SenderDeferredOutcome::Stale),
        "deferred IDR(seq=10) is below broken_after_seq=15 and must be classified as stale: {outcome:?}"
    );
    assert!(!recovery.has_deferred_keyframe());

    // Simulates the Stale branch of video_sender: only the recovery request is kept, without
    // entering the send path.
    recovery.maintain_idr_request_for_stale_keyframe(t0, &skip_flag, &on_idr_needed);
    assert!(skip_flag.load(Ordering::Acquire));
    assert!(recovery.idr_state().is_skipping_deltas());
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
    assert!(
        !backlog
            .lock()
            .expect("backlog")
            .is_first_idr_stream_draining()
    );
}

/// The large IDR budget for a 70 kbps single-display relay target must be estimated at the 64 kbps
/// encoder floor, clearly above the 350 kbps basis and still bound by the 8s cap.
#[test]
fn large_keyframe_budget_uses_encoder_min_bitrate_floor_and_stays_capped() {
    let t0 = Instant::now();
    let large_idr = make_sized_frame(1, true, 256 * 1024, t0);
    let budget_for = |target_kbps: u32| {
        let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
        backlog.update_link_state(
            Duration::from_millis(50),
            ghostdesk_domain::TransportPathKind::Relay,
        );
        backlog.update_target_bitrate(target_kbps);
        // Marks the first frame delivered, so the 6s first frame slow link floor does not mask the
        // difference in large_keyframe_size_budget.
        backlog.begin_first_idr_stream_drain();
        backlog.mark_first_idr_stream_drained();
        backlog.frame_budget(&large_idr)
    };

    let at_70_kbps = budget_for(70);
    let at_350_kbps = budget_for(350);
    assert_eq!(
        at_70_kbps,
        Duration::from_secs(8),
        "70 kbps basis should significantly raise estimate and hit MAX_KEYFRAME_BUDGET cap"
    );
    assert!(
        at_350_kbps < at_70_kbps,
        "70 kbps estimate must be significantly larger than 350 kbps basis: 70={at_70_kbps:?}, 350={at_350_kbps:?}"
    );
    assert!(
        at_70_kbps.saturating_sub(at_350_kbps) >= Duration::from_secs(1),
        "bitrate basis difference must genuinely affect serialization time: 70={at_70_kbps:?}, 350={at_350_kbps:?}"
    );
    assert!(
        at_70_kbps <= Duration::from_secs(8),
        "large keyframe total timeout must remain bounded"
    );
}

/// A real async blocked stream open, send budget wait and guarded write must be interrupted
/// immediately by the watch signal when the route epoch changes.
#[tokio::test]
async fn route_epoch_change_interrupts_blocked_open_budget_wait_and_guarded_write() {
    let (_host_ep, _viewer_ep, client, _server) = loopback_connections().await;
    let route = MediaRoute::new(client.clone());
    let base_epoch = route.snapshot().0;

    // Verifies wait_epoch_change separately: publishing a new generation after the first poll
    // registers the listener should wake it immediately.
    let waiter_entered = Arc::new(Notify::new());
    let waiter = {
        let route = route.clone();
        let entered = Arc::clone(&waiter_entered);
        tokio::spawn(async move {
            notify_when_pending(entered, route.wait_epoch_change(base_epoch)).await
        })
    };
    tokio::time::timeout(Duration::from_secs(1), waiter_entered.notified())
        .await
        .expect("wait_epoch_change must begin listening first");
    let first_epoch = route.publish(QuicConn::Iroh(client.clone()));
    assert_eq!(first_epoch, base_epoch + 1);
    tokio::time::timeout(Duration::from_millis(200), waiter)
        .await
        .expect("wait_epoch_change should wake promptly")
        .expect("wait task did not panic");

    // Three blocked tasks wait on the current epoch together and are then interrupted by the same
    // publish.
    let blocking_epoch = route.snapshot().0;

    // 1) Simulates a blocked open_uni future (never completes).
    let open_entered = Arc::new(Notify::new());
    let open_task = {
        let route = route.clone();
        let entered = Arc::clone(&open_entered);
        tokio::spawn(async move {
            matches!(
                notify_when_pending(
                    entered,
                    run_until_route_epoch(&route, blocking_epoch, std::future::pending::<()>()),
                )
                .await,
                RouteEpochOutcome::RouteChanged
            )
        })
    };

    // 2) Simulates a real long wait_for_gop_send_budget: a very low rate and constant overrun, so
    //    it can only exit on the epoch signal.
    let budget_entered = Arc::new(Notify::new());
    let budget_task = {
        let route = route.clone();
        let entered = Arc::clone(&budget_entered);
        tokio::spawn(async move {
            let start = Instant::now();
            let mut estimator = GopStreamEstimator::new(start);
            estimator.record_written(8 * 1024 * 1024, false, start, 1);
            let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
                VideoQueueConfig::default(),
            )));
            let preempt = Arc::new(Notify::new());
            let shutdown = CancellationToken::new();
            let mut sample = || GopPacingSample {
                slot_bps: 1,
                budget_bytes: 4_096,
                route_changed: false,
                strict_relay_pacing: true,
            };
            let ctx = GopBudgetWaitCtx {
                estimator: &mut estimator,
                frame_bytes: 1_024,
                enqueued_at: start,
                budget: Duration::from_secs(10),
                backlog: &backlog,
                bp_handle: None,
                preempt_notify: &preempt,
                shutdown: &shutdown,
                sample_pacing: &mut sample,
            };
            matches!(
                notify_when_pending(
                    entered,
                    run_until_route_epoch(&route, blocking_epoch, wait_for_gop_send_budget(ctx)),
                )
                .await,
                RouteEpochOutcome::RouteChanged
            )
        })
    };

    // 3) Simulates a real blocked execute_guarded_video_write (a long 10s budget and a write future
    //    that never completes).
    let write_entered = Arc::new(Notify::new());
    let write_task = {
        let route = route.clone();
        let entered = Arc::clone(&write_entered);
        tokio::spawn(async move {
            let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
                VideoQueueConfig::default(),
            )));
            let preempt = Arc::new(Notify::new());
            let shutdown = CancellationToken::new();
            let guard = VideoWriteGuard {
                budget: Duration::from_secs(10),
                is_keyframe: false,
                backlog: &backlog,
                preempt_notify: &preempt,
                shutdown: &shutdown,
            };
            let write_fut = std::future::pending::<Result<(), std::io::Error>>();
            matches!(
                notify_when_pending(
                    entered,
                    run_until_route_epoch(
                        &route,
                        blocking_epoch,
                        execute_guarded_video_write(write_fut, guard, |_| false),
                    ),
                )
                .await,
                RouteEpochOutcome::RouteChanged
            )
        })
    };

    for entered in [&open_entered, &budget_entered, &write_entered] {
        tokio::time::timeout(Duration::from_secs(1), entered.notified())
            .await
            .expect("blocking Future must enter Pending barrier first");
    }

    let switched_at = Instant::now();
    let second_epoch = route.publish(QuicConn::Iroh(client));
    assert_eq!(second_epoch, blocking_epoch + 1);

    for (name, task) in [
        ("open_uni", open_task),
        ("gop_budget_wait", budget_task),
        ("guarded_write", write_task),
    ] {
        let interrupted = tokio::time::timeout(Duration::from_millis(300), task)
            .await
            .expect("epoch change should interrupt blocking op within 300ms")
            .expect("blocking task did not panic");
        assert!(
            interrupted,
            "{name} blocking op must exit with RouteChanged"
        );
    }
    assert!(
        switched_at.elapsed() < Duration::from_millis(250),
        "epoch switch should return immediately instead of waiting for timeout polling"
    );
}

/// Combined regression: while a blocked write is interrupted by the epoch switch, the old epoch
/// IDR-B is evicted by queue isolation, and the new epoch IDR-C is kept and can repair the chain.
#[tokio::test]
async fn pending_old_epoch_idr_evicted_while_blocked_write_interrupted_and_new_epoch_idr_preserved()
{
    let (_host_ep, _viewer_ep, client, _server) = loopback_connections().await;
    let route = MediaRoute::new(client.clone());
    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let blocking_epoch = route.snapshot().0;

    let write_entered = Arc::new(Notify::new());
    let write_task = {
        let route = route.clone();
        let backlog = Arc::clone(&backlog);
        let entered = Arc::clone(&write_entered);
        tokio::spawn(async move {
            let preempt = Arc::new(Notify::new());
            let shutdown = CancellationToken::new();
            let guard = VideoWriteGuard {
                budget: Duration::from_secs(10),
                is_keyframe: false,
                backlog: &backlog,
                preempt_notify: &preempt,
                shutdown: &shutdown,
            };
            let write_fut = std::future::pending::<Result<(), std::io::Error>>();
            notify_when_pending(
                entered,
                run_until_route_epoch(
                    &route,
                    blocking_epoch,
                    execute_guarded_video_write(write_fut, guard, |_| false),
                ),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(1), write_entered.notified())
        .await
        .expect("write must enter blocking barrier first");

    // The old epoch IDR-B is enqueued during the block, then the route switch runs queue isolation
    // at the same time.
    let t0 = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push_for_epoch(make_frame(2, true, t0), false, blocking_epoch, t0)
            .is_empty()
    );
    let new_epoch = route.publish(QuicConn::Iroh(client));
    {
        let mut guard = backlog.lock().expect("backlog");
        guard.reset_for_route_epoch(new_epoch);
        assert!(guard.is_empty(), "stale epoch IDR-B must be evicted");
        assert!(guard.is_reference_chain_broken());
        assert_eq!(guard.broken_after_seq(), Some(2));
        assert!(guard.take_drop_idr_demand());
    }

    let outcome = tokio::time::timeout(Duration::from_millis(300), write_task)
        .await
        .expect("epoch change must immediately interrupt blocking write")
        .expect("write task did not panic");
    assert!(matches!(outcome, RouteEpochOutcome::RouteChanged));

    // The new epoch IDR-C must be kept after enqueueing, strictly exceeding the old generation
    // repair threshold.
    let new_idr = make_frame(3, true, Instant::now());
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push_for_epoch(new_idr.clone(), false, new_epoch, Instant::now())
            .is_empty()
    );
    let outcome = backlog
        .lock()
        .expect("backlog")
        .dequeue_for_sender(Instant::now());
    assert!(outcome.keyframe_repairs_chain);
    assert!(!outcome.chain_broken);
    let (frame, _) = outcome.frame.expect("new epoch IDR-C must be retained");
    assert_eq!(frame.header.frame_seq, 3);
}

/// A budget pause must fully interrupt the blocked write and clean up old GOP/deferred/IDR state;
/// after resuming old P-frames are still skipped,
/// and only after a new clean IDR repairs the reference chain may later deltas resume sending.
#[tokio::test]
async fn blocked_write_and_deferred_idr_interrupted_on_budget_pause_then_resumed_requires_idr() {
    let (_host_ep, _viewer_ep, client, server) = loopback_connections().await;
    let route = MediaRoute::new(client.clone());
    let route_epoch = route.snapshot().0;
    let mut send = client.open_uni().await.expect("open old GOP Uni-Stream");
    send.write_all(&[0x5a])
        .await
        .expect("trigger old GOP stream creation");
    let mut server_recv = server
        .accept_uni()
        .await
        .expect("accept old GOP Uni-Stream");
    let mut initial = [0u8; 1];
    server_recv
        .read_exact(&mut initial)
        .await
        .expect("read first byte of old GOP");
    assert_eq!(initial, [0x5a]);
    let mut active_gop = Some(ActiveGopStream::new(send, Instant::now()));
    let mut draining_gop = DrainingGopSlot::new();

    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let t0 = Instant::now();
    let skip_flag = AtomicBool::new(false);
    let (on_idr_needed, callback_count) = counting_callback();
    let mut recovery = SenderRecoveryCoordinator::new();

    // Builds the pre-pause state of "first frame drain protection + deferred IDR(seq=10) + pending
    // old P-frame(seq=11)".
    backlog
        .lock()
        .expect("backlog")
        .begin_first_idr_stream_drain();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(10, true, t0), t0)
            .is_empty()
    );
    let deferred = backlog.lock().expect("backlog").dequeue_for_sender(t0);
    let (deferred_frame, deferred_keepalive) = deferred.frame.expect("deferred IDR");
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            deferred_frame,
            deferred_keepalive,
            t0,
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::Deferred
    ));
    assert!(recovery.has_deferred_keyframe());
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(11, false, t0), t0)
            .is_empty()
    );

    // Uses a real guarded write future to simulate the old GOP's blocked write, using
    // notify_when_pending to make sure it has entered Pending.
    let (pause_tx, pause_rx) = tokio::sync::watch::channel(budget_pause_state(0, false));
    let mut operation_pause_rx = pause_rx.clone();
    let write_entered = Arc::new(Notify::new());
    let write_task = {
        let route = route.clone();
        let entered = Arc::clone(&write_entered);
        tokio::spawn(async move {
            let write_backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
                VideoQueueConfig::default(),
            )));
            let preempt = Arc::new(Notify::new());
            let shutdown = CancellationToken::new();
            let guard = VideoWriteGuard {
                budget: Duration::from_secs(10),
                is_keyframe: false,
                backlog: &write_backlog,
                preempt_notify: &preempt,
                shutdown: &shutdown,
            };
            let write_fut = std::future::pending::<Result<(), std::io::Error>>();
            notify_when_pending(
                entered,
                run_until_sender_interrupt(
                    &route,
                    route_epoch,
                    &mut operation_pause_rx,
                    0,
                    execute_guarded_video_write(write_fut, guard, |_| false),
                ),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(1), write_entered.notified())
        .await
        .expect("blocking write must enter Pending barrier first");

    pause_tx
        .send(budget_pause_state(1, true))
        .expect("publish budget pause");
    let outcome = tokio::time::timeout(Duration::from_millis(300), write_task)
        .await
        .expect("budget pause must immediately interrupt blocking write")
        .expect("write task did not panic");
    assert!(matches!(outcome, SenderOperationOutcome::BudgetPaused));

    cleanup_budget_pause(
        (&mut active_gop, &mut draining_gop),
        &backlog,
        &mut recovery,
        &skip_flag,
        None,
        VarInt::from_u32(VIDEO_RESET_ERROR_CODE),
        1,
    );
    assert!(
        active_gop.is_none(),
        "old active GOP must be taken and reset"
    );
    assert!(backlog.lock().expect("backlog").is_empty());
    assert!(!recovery.has_deferred_keyframe());
    assert!(!skip_flag.load(Ordering::Acquire));
    assert_eq!(callback_count.load(Ordering::SeqCst), 0);

    // The peer must observe the old stream reset with 0x1002, rather than keep waiting for half
    // frame data.
    let mut byte = [0u8; 1];
    let read_result =
        tokio::time::timeout(Duration::from_secs(1), server_recv.read_exact(&mut byte))
            .await
            .expect("read old GOP after reset");
    assert!(
        matches!(
            read_result,
            Err(iroh::endpoint::ReadExactError::ReadError(
                iroh::endpoint::ReadError::Reset(_)
            ))
        ),
        "old GOP must terminate with Reset: {read_result:?}"
    );

    // Even if the gate runs a round by mistake during the pause, no IDR callback is allowed.
    assert!(!recovery.begin_cycle(&backlog, Instant::now(), &skip_flag, &on_idr_needed,));
    yield_until_quiescent().await;
    assert_eq!(callback_count.load(Ordering::SeqCst), 0);

    // Simulates the encoder not pausing in sync and one old P-frame arriving late before the
    // resume; a clean IDR must still be forced on resume.
    let late_at = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(11, false, late_at), late_at)
            .is_empty()
    );
    pause_tx
        .send(budget_pause_state(1, false))
        .expect("publish budget resume");
    prepare_budget_resume(&backlog, &mut recovery, &skip_flag, Instant::now());
    assert!(backlog.lock().expect("backlog").is_reference_chain_broken());
    assert_eq!(
        backlog.lock().expect("backlog").broken_after_seq(),
        Some(11)
    );
    assert!(recovery.begin_cycle(&backlog, Instant::now(), &skip_flag, &on_idr_needed,));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);

    // Old P-frames after the resume must be skipped and cannot occupy the send path.
    let outcome = backlog
        .lock()
        .expect("backlog")
        .dequeue_for_sender(Instant::now());
    let (old_delta, old_keepalive) = outcome.frame.expect("stale P-frame from before resume");
    assert!(!old_delta.is_keyframe());
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            old_delta,
            old_keepalive,
            Instant::now(),
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::SkippedDelta
    ));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);

    // The new IDR(seq=12) strictly exceeds the repair threshold, and only after dequeueing may the
    // skip state be lifted.
    let repair_at = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(12, true, repair_at), repair_at)
            .is_empty()
    );
    let outcome = backlog
        .lock()
        .expect("backlog")
        .dequeue_for_sender(repair_at);
    assert!(outcome.keyframe_repairs_chain);
    let (repair_idr, repair_keepalive) = outcome.frame.expect("recovery IDR");
    match recovery.handle_dequeued_frame(
        &backlog,
        repair_idr,
        repair_keepalive,
        repair_at,
        &skip_flag,
        &on_idr_needed,
    ) {
        SenderFrameSelection::Ready {
            keyframe_repairs_chain,
            ..
        } => assert!(keyframe_repairs_chain),
        other => panic!("clean IDR must repair reference chain and enter send path: {other:?}"),
    }
    recovery.record_frame_write_success(&backlog, true, false, true, &skip_flag);
    assert!(!skip_flag.load(Ordering::Acquire));

    // After the reference chain is repaired, later deltas return to normal send selection.
    let delta_at = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(13, false, delta_at), delta_at)
            .is_empty()
    );
    let outcome = backlog
        .lock()
        .expect("backlog")
        .dequeue_for_sender(delta_at);
    let (delta, delta_keepalive) = outcome.frame.expect("delta frame after repair");
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            delta,
            delta_keepalive,
            delta_at,
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::Ready { .. }
    ));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
}

/// The real send task must clear its backlog and wait silently while paused, fire only one IDR
/// request after resuming, and resume deltas once a clean IDR is written.
#[tokio::test]
async fn budget_pause_actual_sender_is_silent_then_resume_requests_clean_idr() {
    let (_host_ep, _viewer_ep, client, server) = loopback_connections().await;
    let _server_reader = tokio::spawn(async move {
        if let Ok(mut recv) = server.accept_uni().await {
            let mut byte = [0u8; 1];
            let _ = recv.read_exact(&mut byte).await;
        }
    });

    let route = MediaRoute::new(client);
    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let video_notify = Arc::new(Notify::new());
    let skip_flag = Arc::new(AtomicBool::new(false));
    let (pause_tx, pause_rx) = tokio::sync::watch::channel(budget_pause_state(1, true));
    let requests = Arc::new(AtomicUsize::new(0));
    let callback_notify = Arc::new(Notify::new());
    let counter = Arc::clone(&requests);
    let notify = Arc::clone(&callback_notify);
    let on_idr_needed: IdrNeededCallback = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        notify.notify_one();
    });

    // Pause before the send task starts and preset an old backlog; once the queue is cleared, the
    // pause cleanup is confirmed deterministically as complete.
    let t0 = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(19, false, t0), t0)
            .is_empty()
    );
    let shutdown = CancellationToken::new();
    let hooks = SenderSlotHooks {
        shared_skip_flag: Arc::clone(&skip_flag),
        bp_handle: None,
        active_slot_count: Arc::new(AtomicUsize::new(1)),
        target_bitrate_kbps: Arc::new(AtomicU32::new(0)),
        budget_pause_rx: pause_rx,
    };
    let task = tokio::spawn(run_video_sender_with_slot(
        route,
        Arc::clone(&backlog),
        Arc::clone(&video_notify),
        Arc::new(Notify::new()),
        on_idr_needed,
        hooks,
        shutdown.clone(),
    ));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !backlog.lock().expect("backlog").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pause cleanup must clear stale backlog");

    // Old P-frames arriving late during the pause must not be sent, nor produce IDR callbacks.
    let late_at = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(20, false, late_at), late_at)
            .is_empty()
    );
    video_notify.notify_one();
    yield_until_quiescent().await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(backlog.lock().expect("backlog").len(), 1);

    let callback = callback_notify.notified();
    tokio::pin!(callback);
    callback.as_mut().enable();
    pause_tx
        .send(budget_pause_state(1, false))
        .expect("resume budget");
    tokio::time::timeout(Duration::from_secs(2), callback)
        .await
        .expect("must immediately request a clean IDR after resume");
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    // The old P-frames were skipped and the queue drained, but the reference chain still stays
    // broken awaiting repair.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !backlog.lock().expect("backlog").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stale P-frame after resume must be skipped");
    assert!(backlog.lock().expect("backlog").is_reference_chain_broken());

    // After the new IDR repairs the reference chain and is really written, the shared skip flag is
    // lifted with no extra IDR callback.
    let repair_at = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(21, true, repair_at), repair_at)
            .is_empty()
    );
    video_notify.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let sent = backlog.lock().expect("backlog").metrics().sent_frames;
            if sent >= 1 && !skip_flag.load(Ordering::Acquire) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("clean IDR must repair reference chain and finish writing");
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("sender coroutine should respond to cancellation")
        .expect("sender task did not panic");
}

/// When a unit scenario calls `route.publish` directly (not through SidecarMux::switch), the send
/// loop must do the queue epoch isolation itself,
/// while still firing only one IDR callback.
#[tokio::test]
async fn direct_route_publish_without_switch_still_isolates_backlog_and_fires_once() {
    let (_host_ep, _viewer_ep, client, _server) = loopback_connections().await;
    let route = MediaRoute::new(client.clone());
    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let t0 = Instant::now();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push_for_epoch(make_frame(2, true, t0), false, 0, t0)
            .is_empty()
    );

    // Publish the new generation directly, without calling switch, pre-clearing the queue or waking
    // actively.
    let new_epoch = route.publish(QuicConn::Iroh(client));
    assert_eq!(new_epoch, 1);

    let requests = Arc::new(AtomicUsize::new(0));
    let notified = Arc::new(Notify::new());
    let counter = Arc::clone(&requests);
    let callback_notify = Arc::clone(&notified);
    let on_idr_needed: IdrNeededCallback = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        callback_notify.notify_one();
    });
    let callback = notified.notified();
    tokio::pin!(callback);
    callback.as_mut().enable();

    let shutdown = CancellationToken::new();
    let hooks = SenderSlotHooks {
        shared_skip_flag: Arc::new(AtomicBool::new(false)),
        bp_handle: None,
        active_slot_count: Arc::new(AtomicUsize::new(1)),
        target_bitrate_kbps: Arc::new(AtomicU32::new(0)),
        budget_pause_rx: tokio::sync::watch::channel(budget_pause_state(0, false)).1,
    };
    let task = tokio::spawn(run_video_sender_with_slot(
        route,
        Arc::clone(&backlog),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        on_idr_needed,
        hooks,
        shutdown.clone(),
    ));

    tokio::time::timeout(Duration::from_secs(2), callback)
        .await
        .expect("sender loop must detect route.publish on its own and trigger one IDR");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    {
        let guard = backlog.lock().expect("backlog");
        assert!(guard.is_empty(), "sender loop must evict stale epoch IDR-B");
        assert!(guard.is_reference_chain_broken());
        assert_eq!(guard.broken_after_seq(), Some(2));
    }
    yield_until_quiescent().await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "direct publish without SidecarMux::switch must not double-send either"
    );

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("sender loop should respond to cancellation")
        .expect("sender task did not panic");
}

/// `SidecarMux::switch` and the send loop epoch reset must produce only one IDR callback, never
/// firing twice.
#[tokio::test]
async fn sidecar_switch_and_sender_epoch_reset_fire_idr_exactly_once() {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback())
        .await
        .expect("bind host endpoint");
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback())
        .await
        .expect("bind viewer endpoint");
    let host_addr = host_ep.local_peer_address().expect("host address");
    let deadline = Instant::now() + Duration::from_secs(5);
    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer = viewer_res.expect("viewer connect");
    let host = host_res.expect("host accept");

    let requests = Arc::new(AtomicUsize::new(0));
    let notified = Arc::new(Notify::new());
    let counter = Arc::clone(&requests);
    let callback_notify = Arc::clone(&notified);
    host.set_on_display_idr_needed(Arc::new(move |_display_id| {
        counter.fetch_add(1, Ordering::SeqCst);
        callback_notify.notify_one();
    }));

    // Creates an active display slot; normal enqueueing should not fire an IDR callback.
    let _ = host
        .video_hub
        .enqueue(make_frame(1, false, Instant::now()), false);

    let callback = notified.notified();
    tokio::pin!(callback);
    callback.as_mut().enable();
    let epoch = host.mux.switch(QuicConn::Iroh(host.conn.clone()));
    assert_eq!(epoch, 1);

    tokio::time::timeout(Duration::from_secs(2), callback)
        .await
        .expect("sender loop epoch reset must trigger one IDR callback");
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    // After letting ready later iterations run, there must still be only one, proving switch and
    // sender no longer each fire.
    yield_until_quiescent().await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "SidecarMux::switch and sender epoch reset must not duplicate IDR callbacks"
    );

    drop(host);
    drop(viewer);
    let shutdown_at = Instant::now() + Duration::from_secs(2);
    let _ = host_ep.shutdown(shutdown_at).await;
    let _ = viewer_ep.shutdown(shutdown_at).await;
}

/// Builds a test frame for a given display, explicitly overriding the generic builder's default
/// display_id=0, so high-ID primary display cases do not test display 0 by mistake.
fn make_display_frame(display_id: u16, seq: u64, keyframe: bool, at: Instant) -> QueuedVideoFrame {
    let mut frame = make_frame(seq, keyframe, at);
    frame.header.display_id = display_id;
    frame
}

/// The authoritative topology must override the old wrong primary choice caused by a secondary
/// display arriving first, constraining both existing and new send slots.
/// Unregistered displays must stay paused until a later authoritative snapshot admits them
/// explicitly.
#[tokio::test]
async fn authoritative_display_budget_keeps_high_id_primary_active_even_if_secondary_arrived_first()
{
    let (_host_ep, _viewer_ep, client, _server) = loopback_connections().await;
    let hub = VideoSendHub::new(
        MediaRoute::new(client),
        VideoQueueConfig::default(),
        CancellationToken::new(),
        IdrCallbackSlots::default(),
    );

    // Secondary display 0 arriving first would make the old fallback logic wrongly choose it as
    // primary; the rest then arrive in the unsorted order 0, 4, 1, 2, 3.
    for (index, display_id) in [0, 4, 1, 2, 3].into_iter().enumerate() {
        let seq = index as u64 + 1;
        let evicted = hub.enqueue(
            make_display_frame(display_id, seq, true, Instant::now()),
            false,
        );
        assert!(
            evicted.is_empty(),
            "initial slot {display_id} should not drop frames spuriously"
        );
    }
    hub.set_target_bitrate_kbps(256);

    let assignment = DisplayBudgetAssignment {
        total_bitrate_kbps: 256,
        primary_display_id: 4,
        active_display_ids: vec![4, 0, 1, 2],
        paused_display_ids: vec![3],
        primary_bitrate_kbps: 64,
        secondary_bitrate_kbps: 64,
    };
    hub.apply_display_budget(&assignment);
    assert_eq!(hub.target_bitrate_kbps(), 256);

    let primary_seq = 40;
    let primary_evicted = hub.enqueue(
        make_display_frame(4, primary_seq, true, Instant::now()),
        false,
    );
    assert!(
        !primary_evicted.contains(&primary_seq),
        "real high-ID primary display must clear stale fallback pause and allow enqueuing"
    );

    let paused_seq = 30;
    let paused_evicted = hub.enqueue(
        make_display_frame(3, paused_seq, true, Instant::now()),
        false,
    );
    assert_eq!(
        paused_evicted,
        vec![paused_seq],
        "display in authoritative paused_display_ids must reject new frames"
    );

    // A display in the pause list must not slip a first frame in with the default active state,
    // even if its slot is rebuilt only after the snapshot is delivered.
    assert!(hub.release_display(3));
    let recreated_paused_seq = 31;
    let recreated_evicted = hub.enqueue(
        make_display_frame(3, recreated_paused_seq, true, Instant::now()),
        false,
    );
    assert_eq!(recreated_evicted, vec![recreated_paused_seq]);

    // A new unregistered display outside the snapshot must start paused, and cannot bypass the
    // four-display budget cap by "not being in the paused list".
    let arriving_seq = 50;
    let arriving_evicted = hub.enqueue(
        make_display_frame(5, arriving_seq, true, Instant::now()),
        false,
    );
    assert_eq!(arriving_evicted, vec![arriving_seq]);

    // Only once a later authoritative snapshot explicitly puts 5 into active_display_ids may
    // enqueueing resume.
    let admitted_assignment = DisplayBudgetAssignment {
        total_bitrate_kbps: 320,
        primary_display_id: 4,
        active_display_ids: vec![4, 0, 1, 2, 5],
        paused_display_ids: vec![3],
        primary_bitrate_kbps: 64,
        secondary_bitrate_kbps: 64,
    };
    hub.apply_display_budget(&admitted_assignment);
    let admitted_seq = 51;
    let admitted_evicted = hub.enqueue(
        make_display_frame(5, admitted_seq, true, Instant::now()),
        false,
    );
    assert!(!admitted_evicted.contains(&admitted_seq));

    hub.abort_all();
}

/// A repairing IDR arriving after the hub resumes but before the sender handles the coalesced
/// generation must be kept, and the watermark must not be raised by new frames.
#[tokio::test(flavor = "current_thread")]
async fn early_resume_idr_arriving_before_sender_wakes_is_accepted_not_dropped() {
    let (_host_ep, _viewer_ep, client, _server) = loopback_connections().await;
    let hub = VideoSendHub::new(
        MediaRoute::new(client),
        VideoQueueConfig::default(),
        CancellationToken::new(),
        IdrCallbackSlots::default(),
    );
    let initial = DisplayBudgetAssignment {
        total_bitrate_kbps: 128,
        primary_display_id: 0,
        active_display_ids: vec![0, 1],
        paused_display_ids: Vec::new(),
        primary_bitrate_kbps: 64,
        secondary_bitrate_kbps: 64,
    };
    hub.apply_display_budget(&initial);

    // The current single-threaded runtime does not run the sender before the first await, so the
    // coalesced generation can be built deterministically.
    let at = Instant::now() + Duration::from_secs(30);
    assert!(
        hub.enqueue(make_display_frame(1, 100, true, at), false)
            .is_empty()
    );
    let paused = DisplayBudgetAssignment {
        total_bitrate_kbps: 64,
        primary_display_id: 0,
        active_display_ids: vec![0],
        paused_display_ids: vec![1],
        primary_bitrate_kbps: 64,
        secondary_bitrate_kbps: 0,
    };
    hub.apply_display_budget(&paused);
    // Let the sender first finish the first generation's pause cleanup and enter the resume wait,
    // then create the second coalesced change.
    yield_until_quiescent().await;
    let resumed = DisplayBudgetAssignment {
        total_bitrate_kbps: 128,
        primary_display_id: 0,
        active_display_ids: vec![0, 1],
        paused_display_ids: Vec::new(),
        primary_bitrate_kbps: 64,
        secondary_bitrate_kbps: 64,
    };
    hub.apply_display_budget(&resumed);
    // Complete another pause/resume round during the wait; the final watch value is false with
    // generation=2, and early frames must still be protected.
    hub.apply_display_budget(&paused);
    hub.apply_display_budget(&resumed);

    // The hub has pinned the repair threshold at 100; 101 and 102 must enter the queue before the
    // sender handles the latest generation.
    assert!(
        hub.enqueue(make_display_frame(1, 101, true, at), false)
            .is_empty()
    );
    assert!(
        hub.enqueue(make_display_frame(1, 102, false, at), false)
            .is_empty()
    );
    assert_eq!(
        hub.display_metrics(1)
            .expect("secondary display slot")
            .enqueued_frames,
        3
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if hub
                .display_metrics(1)
                .expect("secondary display slot")
                .sent_frames
                >= 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("delayed generation cleanup must not delete early-arriving IDR(101) and P(102)");

    let metrics = hub.display_metrics(1).expect("secondary display slot");
    assert_eq!(metrics.dropped_backlog_frames, 0);
    assert!(
        hub.skipping_displays().is_empty(),
        "IDR(101) must repair reference chain and clear delta-skip state"
    );
    hub.abort_all();
}

/// `pause -> resume` coalesced by watch must still reset the half-frame old stream immediately and
/// clean up old deferred/pending items.
#[tokio::test(flavor = "current_thread")]
async fn fast_pause_then_resume_generation_still_resets_half_written_gop_and_deferred() {
    let (_host_ep, _viewer_ep, client, server) = loopback_connections().await;
    let route = MediaRoute::new(client.clone());
    let route_epoch = route.snapshot().0;
    let mut send = client.open_uni().await.expect("open old GOP Uni-Stream");
    send.write_all(&[0x5a])
        .await
        .expect("trigger old GOP stream creation");
    let mut server_recv = server
        .accept_uni()
        .await
        .expect("accept old GOP Uni-Stream");
    let mut initial = [0u8; 1];
    server_recv
        .read_exact(&mut initial)
        .await
        .expect("read first byte of old GOP");
    assert_eq!(initial, [0x5a]);
    let mut active_gop = Some(ActiveGopStream::new(send, Instant::now()));
    let mut draining_gop = DrainingGopSlot::new();

    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let t0 = Instant::now();
    let skip_flag = AtomicBool::new(false);
    let (on_idr_needed, callback_count) = counting_callback();
    let mut recovery = SenderRecoveryCoordinator::new();
    backlog
        .lock()
        .expect("backlog")
        .begin_first_idr_stream_drain();
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(10, true, t0), t0)
            .is_empty()
    );
    let deferred = backlog.lock().expect("backlog").dequeue_for_sender(t0);
    let (deferred_frame, deferred_keepalive) = deferred.frame.expect("deferred IDR");
    assert!(matches!(
        recovery.handle_dequeued_frame(
            &backlog,
            deferred_frame,
            deferred_keepalive,
            t0,
            &skip_flag,
            &on_idr_needed,
        ),
        SenderFrameSelection::Deferred
    ));
    assert!(recovery.has_deferred_keyframe());
    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(11, false, t0), t0)
            .is_empty()
    );

    let (pause_tx, pause_rx) = tokio::sync::watch::channel(budget_pause_state(0, false));
    let mut operation_pause_rx = pause_rx.clone();
    let write_entered = Arc::new(Notify::new());
    let write_task = {
        let route = route.clone();
        let entered = Arc::clone(&write_entered);
        tokio::spawn(async move {
            let write_backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
                VideoQueueConfig::default(),
            )));
            let preempt = Arc::new(Notify::new());
            let shutdown = CancellationToken::new();
            let guard = VideoWriteGuard {
                budget: Duration::from_secs(10),
                is_keyframe: false,
                backlog: &write_backlog,
                preempt_notify: &preempt,
                shutdown: &shutdown,
            };
            let write_fut = std::future::pending::<Result<(), std::io::Error>>();
            notify_when_pending(
                entered,
                run_until_sender_interrupt(
                    &route,
                    route_epoch,
                    &mut operation_pause_rx,
                    0,
                    execute_guarded_video_write(write_fut, guard, |_| false),
                ),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(1), write_entered.notified())
        .await
        .expect("blocking write must enter Pending barrier first");

    // Publishing consecutively in the same task without awaiting, the receiver can only observe the
    // final false, but the generation has already advanced to 1.
    pause_tx
        .send(budget_pause_state(1, true))
        .expect("publish budget pause");
    pause_tx
        .send(budget_pause_state(1, false))
        .expect("immediately publish budget resume");
    let merged = *pause_rx.borrow();
    assert!(!merged.paused);
    assert_eq!(merged.generation, 1);

    let outcome = tokio::time::timeout(Duration::from_millis(300), write_task)
        .await
        .expect("generation must interrupt blocking write even after coalesced resume")
        .expect("write task did not panic");
    assert!(matches!(outcome, SenderOperationOutcome::BudgetPaused));

    let reset_code = VarInt::from_u32(VIDEO_RESET_ERROR_CODE);
    reset_active_gop_for_budget_pause(&mut active_gop, &backlog, reset_code, true);
    assert!(
        active_gop.is_none(),
        "half-frame old GOP must be taken and reset immediately"
    );
    cleanup_budget_pause(
        (&mut active_gop, &mut draining_gop),
        &backlog,
        &mut recovery,
        &skip_flag,
        None,
        reset_code,
        1,
    );
    assert!(backlog.lock().expect("backlog").is_empty());
    assert!(!recovery.has_deferred_keyframe());

    let mut byte = [0u8; 1];
    let read_result =
        tokio::time::timeout(Duration::from_secs(1), server_recv.read_exact(&mut byte))
            .await
            .expect("read old GOP after reset");
    assert!(
        matches!(
            read_result,
            Err(iroh::endpoint::ReadExactError::ReadError(
                iroh::endpoint::ReadError::Reset(_)
            ))
        ),
        "coalesced resume must not let half-frame old stream pass: {read_result:?}"
    );

    prepare_budget_resume(&backlog, &mut recovery, &skip_flag, Instant::now());
    let guard = backlog.lock().expect("backlog");
    assert!(guard.is_reference_chain_broken());
    assert_eq!(guard.broken_after_seq(), Some(11));
    drop(guard);
    assert!(recovery.begin_cycle(&backlog, Instant::now(), &skip_flag, &on_idr_needed));
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
}

/// An old generation must not dequeue the new recovery IDR; a keyframe interrupted before open_uni
/// sets up the stream must also keep its recovery demand.
#[test]
fn stale_generation_loop_cannot_dequeue_new_generation_resume_idr_nor_lose_recovery_on_open_uni_abort()
 {
    let now = Instant::now();

    // Case A: the old generation=0 loop tries to dequeue after the hub has published generation=1.
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
    assert!(backlog.push(make_frame(100, true, now), now).is_empty());
    backlog.on_hub_budget_pause(1);
    backlog.on_hub_budget_resume(1);
    assert!(backlog.push(make_frame(101, true, now), now).is_empty());

    assert!(
        backlog.dequeue_for_sender_if_generation(now, 0).is_none(),
        "old generation must not pop new-generation IDR"
    );
    assert_eq!(
        backlog.len(),
        1,
        "failed generation check must not consume queued frame"
    );
    assert!(backlog.is_reference_chain_broken());
    assert_eq!(backlog.broken_after_seq(), Some(100));
    let outcome = backlog
        .dequeue_for_sender_if_generation(now, 1)
        .expect("new generation must be able to dequeue");
    assert!(outcome.keyframe_repairs_chain);
    let (frame, _) = outcome.frame.expect("new-generation IDR must be retained");
    assert_eq!(frame.header.frame_seq, 101);

    // Case B: the repairing IDR is dequeued with the reference chain/demand both cleared, and
    // open_uni has not created active_gop yet.
    let (backlog, frame, keepalive) = dequeued_repair_idr_without_demand(1, 100, now);
    let mut recovery = SenderRecoveryCoordinator::new();
    let skip_flag = AtomicBool::new(false);
    let (on_idr_needed, callback_count) = counting_callback();
    assert!(matches!(
        recovery
            .handle_dequeued_frame(&backlog, frame, keepalive, now, &skip_flag, &on_idr_needed,),
        SenderFrameSelection::Ready {
            keyframe_repairs_chain: true,
            ..
        }
    ));
    {
        let mut guard = backlog.lock().expect("backlog");
        assert!(!guard.is_reference_chain_broken());
        assert!(!guard.take_drop_idr_demand());
    }

    let mut active_gop = None;
    let reset_code = VarInt::from_u32(VIDEO_RESET_ERROR_CODE);
    // Simulates BudgetPaused precisely before open_uni: there is no active stream, but the current
    // frame is a keyframe.
    reset_active_gop_for_budget_pause(&mut active_gop, &backlog, reset_code, true);
    assert!(active_gop.is_none());
    {
        let mut guard = backlog.lock().expect("backlog");
        assert!(
            guard.take_drop_idr_demand(),
            "frame_is_keyframe branch alone must re-establish recovery demand"
        );
        // The take assertion consumes the one-shot flag; after restoring the state it continues
        // through the real cleanup/prepare, verifying the reference chain and callback.
        guard.mark_budget_pause_reset();
    }

    let mut draining_gop = DrainingGopSlot::new();
    cleanup_budget_pause(
        (&mut active_gop, &mut draining_gop),
        &backlog,
        &mut recovery,
        &skip_flag,
        None,
        reset_code,
        1,
    );
    prepare_budget_resume(&backlog, &mut recovery, &skip_flag, now);
    assert!(backlog.lock().expect("backlog").is_reference_chain_broken());
    assert!(
        recovery.begin_cycle(&backlog, now, &skip_flag, &on_idr_needed),
        "repair IDR interrupted before open_uni must preserve recovery demand"
    );
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);

    assert!(
        backlog
            .lock()
            .expect("backlog")
            .push(make_frame(101, true, now), now)
            .is_empty()
    );
    let outcome = backlog
        .lock()
        .expect("backlog")
        .dequeue_for_sender_if_generation(now, 1)
        .expect("new cycle after resume must dequeue");
    assert!(outcome.keyframe_repairs_chain);
    let (frame, keepalive) = outcome.frame.expect("recovery IDR(101)");
    assert!(matches!(
        recovery
            .handle_dequeued_frame(&backlog, frame, keepalive, now, &skip_flag, &on_idr_needed,),
        SenderFrameSelection::Ready {
            keyframe_repairs_chain: true,
            ..
        }
    ));
}

/// After a real `Poll::Pending` `open_uni` is interrupted by a budget pause, an unwritten keyframe
/// must fire the IDR callback again.
#[tokio::test(flavor = "current_thread")]
async fn pending_open_uni_budget_pause_restores_unwritten_idr_demand() {
    let (_server_ep, _client_ep, client, server) =
        loopback_connection_with_single_uni_stream().await;
    let mut first_send = client.open_uni().await.expect("occupy the only Uni-Stream");
    first_send
        .write_all(&[0x5a])
        .await
        .expect("activate first Uni-Stream");
    let mut first_recv = server.accept_uni().await.expect("accept first Uni-Stream");
    let mut initial = [0u8; 1];
    first_recv
        .read_exact(&mut initial)
        .await
        .expect("read first Uni-Stream");
    assert_eq!(initial, [0x5a]);

    let now = Instant::now();
    let (backlog, frame, keepalive) = dequeued_repair_idr_without_demand(1, 101, now);
    let mut recovery = SenderRecoveryCoordinator::new();
    let skip_flag = AtomicBool::new(false);
    let (on_idr_needed, callback_count) = counting_callback();
    assert!(matches!(
        recovery
            .handle_dequeued_frame(&backlog, frame, keepalive, now, &skip_flag, &on_idr_needed,),
        SenderFrameSelection::Ready {
            keyframe_repairs_chain: true,
            ..
        }
    ));

    let mut active_gop = None;
    let route = MediaRoute::new(client.clone());
    let route_epoch = route.snapshot().0;
    let (pause_tx, pause_rx) = tokio::sync::watch::channel(budget_pause_state(1, false));
    let mut operation_pause_rx = pause_rx.clone();
    let open_entered = Arc::new(Notify::new());
    let open_task = {
        let route = route.clone();
        let client = client.clone();
        let entered = Arc::clone(&open_entered);
        tokio::spawn(async move {
            notify_when_pending(
                entered,
                run_until_sender_interrupt(
                    &route,
                    route_epoch,
                    &mut operation_pause_rx,
                    1,
                    client.open_uni(),
                ),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), open_entered.notified())
        .await
        .expect("real open_uni must return Poll::Pending first");
    assert!(active_gop.is_none());
    {
        let mut guard = backlog.lock().expect("backlog");
        assert!(!guard.is_reference_chain_broken());
        assert!(!guard.take_drop_idr_demand());
    }

    pause_tx
        .send(budget_pause_state(2, true))
        .expect("publish budget pause");
    let outcome = tokio::time::timeout(Duration::from_millis(300), open_task)
        .await
        .expect("BudgetPaused must interrupt Pending open_uni")
        .expect("open_uni task did not panic");
    assert!(matches!(outcome, SenderOperationOutcome::BudgetPaused));

    let reset_code = VarInt::from_u32(VIDEO_RESET_ERROR_CODE);
    reset_active_gop_for_budget_pause(&mut active_gop, &backlog, reset_code, true);
    assert!(active_gop.is_none());
    pause_tx
        .send(budget_pause_state(2, false))
        .expect("publish new-generation resume");

    // Without going through the full cleanup that creates its own watermark, verifies directly that
    // the reset demand drives the real prepare and callback.
    prepare_budget_resume(&backlog, &mut recovery, &skip_flag, now);
    assert!(backlog.lock().expect("backlog").is_reference_chain_broken());
    assert!(
        recovery.begin_cycle(&backlog, now, &skip_flag, &on_idr_needed),
        "unwritten repair IDR must re-trigger IDR callback upon resume"
    );
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
}

/// A stale gen1 cleanup must not consume gen2's recovery marker, nor clear gen2's IDR/P-frames.
#[test]
fn stale_gen1_cleanup_cannot_consume_gen2_resume_marker_or_wipe_gen2_frames() {
    let now = Instant::now();
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
    assert!(backlog.push(make_frame(100, true, now), now).is_empty());

    // 1) The sender reads the gen1 pause; 2) the hub completes the gen1 resume.
    backlog.on_hub_budget_pause(1);
    backlog.on_hub_budget_resume(1);
    // 3) The hub enters the gen2 pause; 4) the hub completes the gen2 resume and admits
    //    IDR(201)/P(202).
    backlog.on_hub_budget_pause(2);
    backlog.on_hub_budget_resume(2);
    assert!(backlog.push(make_frame(201, true, now), now).is_empty());
    assert!(backlog.push(make_frame(202, false, now), now).is_empty());
    assert_eq!(backlog.len(), 2);

    // 5) The stale gen1 cleanup must have no side effects at all.
    backlog.cleanup_budget_pause_for_generation(1);
    assert_eq!(backlog.len(), 2, "stale gen1 must not delete gen2 frames");
    assert!(backlog.is_reference_chain_broken());
    assert_eq!(backlog.broken_after_seq(), Some(100));

    // 6) Only the gen2 cleanup can consume its own marker; if gen1 consumed it by mistake, this
    //    degrades into a full clear and exposes the problem.
    backlog.cleanup_budget_pause_for_generation(2);
    assert_eq!(backlog.len(), 2, "gen2 cleanup must retain recovery IDR/P");
    assert!(backlog.is_reference_chain_broken());
    assert_eq!(backlog.broken_after_seq(), Some(100));

    let first = backlog
        .dequeue_for_sender_if_generation(now, 2)
        .expect("gen2 IDR must still be dequeueable");
    assert!(first.keyframe_repairs_chain);
    let (frame, _) = first.frame.expect("IDR(201)");
    assert_eq!(frame.header.frame_seq, 201);
    assert_eq!(
        backlog.len(),
        1,
        "P(202) must not be mistakenly deleted by any generation cleanup"
    );
    let second = backlog
        .dequeue_for_sender_if_generation(now, 2)
        .expect("gen2 P-frame must still be dequeueable");
    let (frame, _) = second.frame.expect("P(202)");
    assert_eq!(frame.header.frame_seq, 202);
    assert!(!frame.is_keyframe());
}
