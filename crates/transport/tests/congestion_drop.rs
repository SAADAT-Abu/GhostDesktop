//! Integration tests of the Plane 2 video zero-backlog queue and congestion drop-old (`reset()`):
//! verifies keyframe priority protection and zero bufferbloat.
//!
//! @author kongweiguang

use std::{
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use ghostdesk_application::ports::transport::{PeerTransport, TransportEndpoint};
use ghostdesk_domain::TransportPathKind;
use ghostdesk_protocol::{ControlMessage, FrameFlags, VideoFrameHeader, WireVideoCodec};
use ghostdesk_transport::{
    EndpointConfig, IrohTransportEndpoint, QueuedVideoFrame, VideoFrameBacklog, VideoQueueConfig,
    video_plane::{
        VideoWriteGuard, VideoWriteOutcome, execute_guarded_video_write, in_flight_budget_for_link,
    },
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Helper: builds a `VideoFrameHeader` with the given sequence number, keyframe flag and payload
/// size.
fn make_video_header(seq: u64, keyframe: bool, payload_len: usize) -> VideoFrameHeader {
    let flags = if keyframe {
        FrameFlags::empty()
            .with(FrameFlags::KEY_FRAME)
            .with(FrameFlags::END_OF_ACCESS_UNIT)
    } else {
        FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT)
    };
    VideoFrameHeader::new(
        seq,
        seq * 16_666,
        0,
        WireVideoCodec::Hevc,
        flags,
        payload_len as u32,
    )
}

/// Verifies that when the pending backlog exceeds 2 frames the oldest non-keyframe is evicted
/// first, strictly protecting keyframes from being pushed out by ordinary P-frames.
#[test]
fn backlog_drops_oldest_delta_and_protects_keyframe() -> Result<(), Box<dyn std::error::Error>> {
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig {
        max_pending_frames: 2,
        frame_timeout: Duration::from_millis(120),
        keyframe_timeout_multiplier: 2,
    });
    let base = Instant::now();

    let push_frame = |q: &mut VideoFrameBacklog, seq: u64, kf: bool, at: Instant| {
        q.push(
            QueuedVideoFrame {
                header: make_video_header(seq, kf, 1024),
                payload: Bytes::from_static(&[0x11; 16]),
                enqueued_at: at,
            },
            at,
        )
    };

    assert!(push_frame(&mut backlog, 1, true, base).is_empty());
    assert!(push_frame(&mut backlog, 2, false, base).is_empty());
    // After frame 3 (an ordinary delta frame) is enqueued, the oldest ordinary delta frame #2
    // should be evicted;
    // the following tail frame #3 that depends on #2 can no longer be decoded, so it must be
    // cleared too and the break marker set (not hidden by the keyframe #1 ahead).
    let evicted = push_frame(&mut backlog, 3, false, base);
    assert_eq!(evicted, vec![2, 3]);
    assert_eq!(backlog.len(), 1);
    assert!(
        backlog.take_drop_idr_demand(),
        "evicting delta frames breaks the reference chain and must set the broken-chain flag even while keyframe #1 is still at the front of the queue"
    );
    // New P-frames arriving after the break still depend on the dropped frame and must keep being
    // dropped until the next new IDR rebuilds the reference chain.
    let evicted_followup = push_frame(&mut backlog, 4, false, base);
    assert_eq!(evicted_followup, vec![4]);
    assert_eq!(backlog.len(), 1);

    let first = backlog
        .pop_next(base)
        .ok_or("expected to pop keyframe #1")?;
    assert_eq!(first.header.frame_seq, 1);
    assert!(first.is_keyframe());
    assert!(backlog.pop_next(base).is_none());
    assert_eq!(backlog.metrics().dropped_backlog_frames, 3);
    // After a new IDR rebuilds the reference chain, later P-frames are accepted again.
    assert!(push_frame(&mut backlog, 5, true, base).is_empty());
    assert!(push_frame(&mut backlog, 6, false, base).is_empty());
    assert_eq!(backlog.len(), 2);
    Ok(())
}

/// Verifies that a new keyframe (IDR) arriving immediately clears every older non-keyframe from the
/// queue, and that expired frames are cleaned up correctly on timeout.
#[test]
fn new_keyframe_evicts_stale_deltas_and_timeout_prunes_expired()
-> Result<(), Box<dyn std::error::Error>> {
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig {
        max_pending_frames: 2,
        frame_timeout: Duration::from_millis(100),
        keyframe_timeout_multiplier: 2,
    });
    let t0 = Instant::now();

    for seq in 1..=2 {
        let _ = backlog.push(
            QueuedVideoFrame {
                header: make_video_header(seq, false, 512),
                payload: Bytes::from_static(&[0x22; 8]),
                enqueued_at: t0,
            },
            t0,
        );
    }

    // A new IDR #3 should immediately clear old delta frames #1 and #2, recorded as a normal
    // reference chain replacement (never faking congestion drops that blur ABR).
    let evicted = backlog.push(
        QueuedVideoFrame {
            header: make_video_header(3, true, 2048),
            payload: Bytes::from_static(&[0x33; 8]),
            enqueued_at: t0,
        },
        t0,
    );
    assert_eq!(evicted, vec![1, 2]);
    assert_eq!(backlog.len(), 1);
    assert_eq!(backlog.metrics().superseded_by_keyframe_frames, 2);
    assert_eq!(backlog.metrics().total_send_drops(), 0);

    // After 150ms: beyond the 100ms for ordinary frames but still within the 200ms keyframe
    // protection, keyframe #3 should be kept.
    assert!(
        backlog
            .prune_expired(t0 + Duration::from_millis(150))
            .is_empty()
    );
    assert_eq!(backlog.len(), 1);

    // After 250ms: beyond the 200ms keyframe cap, it should be fully expired and evicted, so a
    // badly stale picture is not sent.
    let expired = backlog.prune_expired(t0 + Duration::from_millis(250));
    assert_eq!(expired, vec![3]);
    assert!(backlog.is_empty());
    assert_eq!(backlog.metrics().dropped_expired_frames, 1);
    Ok(())
}

/// Simulates a burst of high frame rate large frames on a real dual Iroh Endpoint loopback
/// connection:
/// verifies Plane 2 strictly applies congestion drop-old/reset with no unbounded backlog, and the
/// control stream stays clear after keyframes are delivered.
#[tokio::test]
async fn real_iroh_burst_video_triggers_congestion_drop_without_breaking_connection()
-> Result<(), Box<dyn std::error::Error>> {
    let tight_queue = VideoQueueConfig {
        max_pending_frames: 2,
        frame_timeout: Duration::from_millis(80),
        keyframe_timeout_multiplier: 2,
    };
    let host_ep =
        IrohTransportEndpoint::bind(EndpointConfig::loopback().with_video_queue(tight_queue))
            .await?;
    let viewer_ep =
        IrohTransportEndpoint::bind(EndpointConfig::loopback().with_video_queue(tight_queue))
            .await?;
    let host_addr = host_ep.local_peer_address()?;
    let deadline = Instant::now() + Duration::from_secs(10);

    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer = viewer_res?;
    let host = host_res?;

    // Pushes a burst of 24 large-payload (256 KiB/frame) video frames back to back, where frame 1
    // and the last frame #24 are keyframes.
    let big_delta = vec![0x55u8; 256 * 1024];
    let big_keyframe = vec![0xAAu8; 256 * 1024];

    for seq in 1..=24u64 {
        let is_kf = seq == 1 || seq == 24;
        let payload = if is_kf { &big_keyframe } else { &big_delta };
        let header = make_video_header(seq, is_kf, payload.len());
        host.send_video_frame(&header, payload).await?;
    }

    // Deliberately holds off for a short while to simulate decoder processing jitter, letting the
    // sender queue back up and evict/reset old frames.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut received_seqs = Vec::new();
    let collect_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < collect_deadline {
        match tokio::time::timeout(Duration::from_millis(250), viewer.recv_video_frame()).await {
            Ok(Ok(Some(frame))) => {
                received_seqs.push(frame.header.frame_seq);
                if frame.header.frame_seq == 24 {
                    break;
                }
            }
            _ => break,
        }
    }

    let sender_metrics = host.video_queue_metrics();
    assert_eq!(sender_metrics.enqueued_frames, 24);
    assert!(
        sender_metrics.total_send_drops() > 0,
        "burst of 24 large frames should trigger zero-backlog eviction or stream reset, metrics: {sender_metrics:?}"
    );
    assert!(
        received_seqs.len() < 24,
        "after congestion drop takes effect, all 24 frames should not queue up and be delivered in full, received {} frames",
        received_seqs.len()
    );
    assert!(
        received_seqs.contains(&24),
        "latest keyframe #24 must be delivered with priority, received seqs: {received_seqs:?}"
    );

    // After congestion drop-old and reset, the connection and the Plane 0 control plane must stay
    // 100% healthy and usable.
    let ping = ControlMessage::Ping {
        seq: 777,
        client_ts_us: 42_000,
    };
    viewer.send_control(&ping).await?;
    assert_eq!(host.recv_control().await?, Some(ping));

    let close_deadline = Instant::now() + Duration::from_secs(5);
    viewer.close("congestion test done", close_deadline).await?;
    host.close("congestion test done", close_deadline).await?;
    viewer_ep.shutdown(close_deadline).await?;
    host_ep.shutdown(close_deadline).await?;
    Ok(())
}

/// Regression test: runs `recv_video_frame()` and `close()` concurrently; many rounds of stress
/// testing never trigger a lost `Notify` wakeup deadlock.
#[tokio::test]
async fn concurrent_recv_video_frame_and_close_never_deadlocks()
-> Result<(), Box<dyn std::error::Error>> {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let host_addr = host_ep.local_peer_address()?;

    for round in 0..12 {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (viewer_res, host_res) = tokio::join!(
            viewer_ep.connect_peer(host_addr.clone(), deadline),
            host_ep.accept_peer()
        );
        let viewer = viewer_res?;
        let host = host_res?;

        // Starts receive and close concurrently, precisely covering the race window between
        // `IncomingVideoQueue::pop` and `close`.
        let recv_fut =
            async { tokio::time::timeout(Duration::from_secs(2), viewer.recv_video_frame()).await };
        let close_fut = async {
            if round % 2 == 1 {
                tokio::task::yield_now().await;
            }
            viewer
                .close("race close", Instant::now() + Duration::from_secs(2))
                .await
        };
        let (recv_result, close_result) = tokio::join!(recv_fut, close_fut);
        close_result?;
        let frame = recv_result.map_err(|_| {
            format!("round {round} concurrent pop+close suspected deadlock timeout")
        })??;
        assert!(frame.is_none());

        host.close("peer closed", Instant::now() + Duration::from_secs(2))
            .await?;
    }

    let shutdown_deadline = Instant::now() + Duration::from_secs(5);
    viewer_ep.shutdown(shutdown_deadline).await?;
    host_ep.shutdown(shutdown_deadline).await?;
    Ok(())
}

/// Regression test: on a high-latency Relay (`rtt = 240ms`) the timeout budget scales dynamically,
/// an undelivered first frame is protected from preemption,
/// and when a real async slow write exceeds 300ms the first IDR keyframe must be fully delivered
/// rather than killed by the old fixed 240ms timeout.
#[tokio::test]
async fn high_latency_relay_protects_first_keyframe_and_completes_slow_write()
-> Result<(), Box<dyn std::error::Error>> {
    let backlog = Arc::new(StdMutex::new(VideoFrameBacklog::new(
        VideoQueueConfig::default(),
    )));
    let now = Instant::now();
    let kf1 = QueuedVideoFrame {
        header: make_video_header(1, true, 128 * 1024),
        payload: Bytes::from_static(&[0xAA; 64]),
        enqueued_at: now,
    };
    let delta = QueuedVideoFrame {
        header: make_video_header(2, false, 16 * 1024),
        payload: Bytes::from_static(&[0xBB; 32]),
        enqueued_at: now,
    };
    let kf2 = QueuedVideoFrame {
        header: make_video_header(3, true, 128 * 1024),
        payload: Bytes::from_static(&[0xCC; 64]),
        enqueued_at: now,
    };

    let first_kf_budget = {
        let mut guard = backlog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.update_link_state(Duration::from_millis(240), TransportPathKind::Relay);
        assert!(!guard.has_delivered_first_frame());

        let kf_budget = guard.frame_budget(&kf1);
        let delta_budget = guard.frame_budget(&delta);
        assert!(
            kf_budget >= Duration::from_millis(4_000),
            "high-latency Relay IDR budget before first frame delivery should be >= 4000ms, got={kf_budget:?}"
        );
        assert_eq!(
            delta_budget,
            Duration::from_millis(160),
            "Relay normal P-frame deadline must converge strictly to 160ms and never bloat to 1000ms+"
        );

        // While the first frame is not yet delivered, even with a newer keyframe waiting in the
        // queue, the slow-starting first frame IDR must not be preempted.
        let _ = guard.push(kf2.clone(), now);
        assert!(
            !guard.should_preempt_in_flight(true),
            "high-latency Relay link before first frame delivery must never preempt the in-flight initial IDR keyframe"
        );
        kf_budget
    };

    // A real async slow write of 350ms (beyond the old fixed 240ms timeout), injecting a new
    // keyframe preemption signal at 120ms:
    // the first keyframe must finish writing and return Sent, never producing a 0 fps black screen
    // loop.
    let preempt_notify = Arc::new(Notify::new());
    let shutdown = CancellationToken::new();
    let trigger_backlog = Arc::clone(&backlog);
    let trigger_notify = Arc::clone(&preempt_notify);
    let trigger = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let _ = trigger_backlog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(
                QueuedVideoFrame {
                    header: make_video_header(4, true, 128 * 1024),
                    payload: Bytes::from_static(&[0xDD; 64]),
                    enqueued_at: Instant::now(),
                },
                Instant::now(),
            );
        trigger_notify.notify_waiters();
    });

    let slow_write = async {
        tokio::time::sleep(Duration::from_millis(350)).await;
        Ok::<(), ()>(())
    };
    let outcome = execute_guarded_video_write(
        slow_write,
        VideoWriteGuard {
            budget: first_kf_budget,
            is_keyframe: true,
            backlog: &backlog,
            preempt_notify: &preempt_notify,
            shutdown: &shutdown,
        },
        |_| false,
    )
    .await;
    trigger.await?;
    assert_eq!(
        outcome,
        VideoWriteOutcome::Sent,
        "slow first-frame write over 300ms on high-latency Relay must be delivered intact"
    );

    // After marking the first frame delivered: later new IDRs can preempt old IDRs normally again,
    // and the steady IDR budget stays >= 2000ms.
    let mut guard = backlog
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.record_sent();
    assert!(guard.has_delivered_first_frame());
    assert!(
        guard.frame_budget(&kf1) >= Duration::from_millis(2_000),
        "after first frame delivery, 240ms Relay IDR budget should still be >= 2000ms"
    );
    assert!(
        guard.should_preempt_in_flight(true),
        "after first frame delivery, a new IDR arrival should preempt a slow stale IDR"
    );
    Ok(())
}

/// Regression test: during the `send.stopped()` wait for the peer's QUIC ACK, enqueueing ordinary
/// P-frames never kills the in-flight frame by mistake;
/// preemption only triggers once the first frame has been delivered and a newer IDR keyframe
/// appears in the queue.
#[test]
fn awaiting_delivery_ack_never_preempts_on_delta_frames() {
    let mut backlog = VideoFrameBacklog::new(VideoQueueConfig::default());
    backlog.update_link_state(Duration::from_millis(260), TransportPathKind::Relay);
    let now = Instant::now();

    // Before the first frame is delivered, even with a new IDR waiting in the queue, the first
    // frame waiting for ACK is not preempted.
    let _ = backlog.push(
        QueuedVideoFrame {
            header: make_video_header(1, true, 100 * 1024),
            payload: Bytes::from_static(&[1; 32]),
            enqueued_at: now,
        },
        now,
    );
    assert!(!backlog.should_preempt_awaiting_ack());

    // Simulate the first frame delivered and old IDRs cleared, then push only several ordinary
    // P-frames: the ACK wait must never be preempted.
    let _ = backlog.pop_next(now);
    backlog.record_sent();
    for seq in 2..=5 {
        let _ = backlog.push(
            QueuedVideoFrame {
                header: make_video_header(seq, false, 16 * 1024),
                payload: Bytes::from_static(&[2; 32]),
                enqueued_at: now,
            },
            now,
        );
    }
    assert!(
        !backlog.should_preempt_awaiting_ack(),
        "enqueuing a normal P-frame must never preempt an in-flight frame waiting for ACK in send.stopped()"
    );

    // After pushing a newer IDR, the old in-flight stream may be preempted and abandoned
    // immediately.
    let _ = backlog.push(
        QueuedVideoFrame {
            header: make_video_header(6, true, 120 * 1024),
            payload: Bytes::from_static(&[3; 32]),
            enqueued_at: now,
        },
        now,
    );
    assert!(backlog.should_preempt_awaiting_ack());
}

/// Regression test: the pipeline's in-flight stream count and byte window scale precisely by path
/// and RTT,
/// a low-latency domestic relay (e.g. 56ms) allows 4 concurrent streams to break the stop-and-wait
/// lock, while a high-latency overseas relay still throttles strictly against bufferbloat.
#[test]
fn in_flight_budget_scales_with_path_and_rtt() {
    let (lan_streams, lan_bytes) = in_flight_budget_for_link(TransportPathKind::DirectLan, 1);
    let (wan_streams, wan_bytes) = in_flight_budget_for_link(TransportPathKind::DirectWan, 35);
    let (fast_relay_s, fast_relay_b) = in_flight_budget_for_link(TransportPathKind::Relay, 56);
    let (mid_relay_s, mid_relay_b) = in_flight_budget_for_link(TransportPathKind::Relay, 220);
    let (slow_relay_s, slow_relay_b) = in_flight_budget_for_link(TransportPathKind::Relay, 450);

    assert!(lan_streams >= wan_streams && wan_streams >= fast_relay_s);
    // The Relay byte watermark is computed coupled to the 80ms rate window of the default path
    // bitrate cap, fully removing the old fixed 192~384 KiB buffer:
    // 56ms -> 10000 kbps -> 1250000 B/s * 80ms = 100000 B
    // 220ms -> 10000 kbps -> 1250000 B/s * 80ms = 100000 B
    // 450ms -> 4000 kbps -> 500000 B/s * 80ms = 40000 B
    assert_eq!((fast_relay_s, fast_relay_b), (4, 100_000));
    assert_eq!((mid_relay_s, mid_relay_b), (3, 100_000));
    assert_eq!((slow_relay_s, slow_relay_b), (2, 40_000));
    assert!(lan_bytes > wan_bytes && wan_bytes > fast_relay_b);
}

/// Regression test: 30fps 1080P consecutive frames (1 IDR + 29 P-frames) under pipelined sending
/// and the receive-side order gate
/// must arrive strictly in increasing `1..=30` order with zero drops, so no middle P-frame loss or
/// reordering breaks the reference chain.
#[tokio::test]
async fn pipelined_loopback_30fps_delivers_ordered_p_frames_without_drops()
-> Result<(), Box<dyn std::error::Error>> {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let host_addr = host_ep.local_peer_address()?;
    let deadline = Instant::now() + Duration::from_secs(10);

    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer = viewer_res?;
    let host = host_res?;

    let recv_task = tokio::spawn(async move {
        let mut seqs = Vec::with_capacity(30);
        for _ in 0..30 {
            match tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame()).await {
                Ok(Ok(Some(frame))) => seqs.push(frame.header.frame_seq),
                _ => break,
            }
        }
        (viewer, seqs)
    });

    let idr = vec![0xA5u8; 90 * 1024];
    let delta = vec![0x5Au8; 12 * 1024];
    for seq in 1..=30u64 {
        let is_kf = seq == 1;
        let payload = if is_kf { &idr } else { &delta };
        let header = make_video_header(seq, is_kf, payload.len());
        host.send_video_frame(&header, payload).await?;
        tokio::time::sleep(Duration::from_millis(16)).await;
    }

    let (viewer, received_seqs) = recv_task.await?;
    let expected: Vec<u64> = (1..=30).collect();
    assert_eq!(
        received_seqs, expected,
        "pipelined transmission of 30 continuous frames must be strictly ordered with zero loss"
    );

    let close_deadline = Instant::now() + Duration::from_secs(5);
    viewer.close("ordered test done", close_deadline).await?;
    host.close("ordered test done", close_deadline).await?;
    viewer_ep.shutdown(close_deadline).await?;
    host_ep.shutdown(close_deadline).await?;
    Ok(())
}

/// Regression test: under single GoP order-preserving streams, consecutive large P-frames (180 KiB)
/// followed closely by tiny P-frames (1 KiB) never let small frames overtake out of order,
/// and when a new IDR is sent normally midway to refresh the reference chain, the congestion drop
/// counter `total_send_drops()` must stay 0 (fully removing the IDR->ABR slowdown loop).
#[tokio::test]
async fn gop_ordered_stream_prevents_small_overtaking_large_and_idr_false_drops()
-> Result<(), Box<dyn std::error::Error>> {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let host_addr = host_ep.local_peer_address()?;
    let deadline = Instant::now() + Duration::from_secs(10);

    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer = viewer_res?;
    let host = host_res?;

    let (gop1_done_tx, gop1_done_rx) = tokio::sync::oneshot::channel::<()>();
    let mut gop1_done_rx = Some(gop1_done_rx);
    let recv_task = tokio::spawn(async move {
        let mut seqs = Vec::with_capacity(30);
        let mut gop1_done_tx = Some(gop1_done_tx);
        for _ in 0..30 {
            match tokio::time::timeout(Duration::from_secs(5), viewer.recv_video_frame()).await {
                Ok(Ok(Some(frame))) => {
                    seqs.push(frame.header.frame_seq);
                    if frame.header.frame_seq == 15
                        && let Some(tx) = gop1_done_tx.take()
                    {
                        let _ = tx.send(());
                    }
                }
                _ => break,
            }
        }
        (viewer, seqs)
    });

    let idr = vec![0xA1u8; 160 * 1024];
    let large_delta = vec![0xB2u8; 180 * 1024];
    let tiny_delta = vec![0xC3u8; 1024];

    for seq in 1..=30u64 {
        if seq == 16
            && let Some(rx) = gop1_done_rx.take()
        {
            // Wait for the first GoP (1..=15) to be fully delivered to the receiver before sending
            // a new IDR, so on slow CI virtual machines
            // large frames not yet drained are not legitimately reset and pushed out by the new
            // IDR, causing timing jitter.
            let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
        }
        let is_kf = seq == 1 || seq == 16;
        let payload = if is_kf {
            &idr
        } else if seq % 2 == 0 {
            &large_delta
        } else {
            &tiny_delta
        };
        let header = make_video_header(seq, is_kf, payload.len());
        host.send_video_frame(&header, payload).await?;
        // Simulates the normal 60fps streaming rhythm, making sure large P-frames and the tiny
        // P-frames right after them are written alternately to the same GoP stream.
        tokio::time::sleep(Duration::from_millis(8)).await;
    }

    let (viewer, received_seqs) = recv_task.await?;
    let expected: Vec<u64> = (1..=30).collect();
    assert_eq!(
        received_seqs, expected,
        "single-stream GoP ordered delivery of alternating large/small P-frames must never reorder or drop frames"
    );
    let metrics = host.video_queue_metrics();
    assert_eq!(
        metrics.total_send_drops(),
        0,
        "normal new IDR refreshing GoP must never count as a congestion drop (which would cause ABR positive-feedback blur): {metrics:?}"
    );
    assert!(
        metrics.superseded_by_keyframe_frames >= 1,
        "frame #16 new IDR switching GoP should be counted in superseded_by_keyframe_frames: {metrics:?}"
    );

    let close_deadline = Instant::now() + Duration::from_secs(5);
    viewer
        .close("gop ordered test done", close_deadline)
        .await?;
    host.close("gop ordered test done", close_deadline).await?;
    viewer_ep.shutdown(close_deadline).await?;
    host_ep.shutdown(close_deadline).await?;
    Ok(())
}

/// Regression test: when the host hot rebuilds the media pipeline and sends a new IDR with wrapped
/// sequence numbers (e.g. `10 -> 11 -> 12 -> 1(IDR) -> 2 -> 3`),
/// the receiver's `IncomingVideoQueue` must reset the delivered sequence watermark when the new IDR
/// arrives, never misjudging the later `2, 3` delta P-frames as expired and dropping them forever.
#[tokio::test]
async fn backward_idr_seq_resets_incoming_queue_cursor_for_subsequent_deltas()
-> Result<(), Box<dyn std::error::Error>> {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let host_addr = host_ep.local_peer_address()?;
    let deadline = Instant::now() + Duration::from_secs(10);

    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer = viewer_res?;
    let host = host_res?;

    let recv_task = tokio::spawn(async move {
        let mut seqs = Vec::with_capacity(6);
        for _ in 0..6 {
            match tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame()).await {
                Ok(Ok(Some(frame))) => seqs.push(frame.header.frame_seq),
                _ => break,
            }
        }
        (viewer, seqs)
    });

    let payload = vec![0x7Au8; 4096];
    let plan = [
        (10u64, true),
        (11, false),
        (12, false),
        (1, true),
        (2, false),
        (3, false),
    ];
    for (seq, is_kf) in plan {
        let header = make_video_header(seq, is_kf, payload.len());
        host.send_video_frame(&header, &payload).await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let (viewer, received_seqs) = recv_task.await?;
    assert_eq!(
        received_seqs,
        vec![10, 11, 12, 1, 2, 3],
        "P-frames 2 and 3 immediately following a wrapped-sequence new IDR must be delivered intact and not misclassified as stale"
    );

    let close_deadline = Instant::now() + Duration::from_secs(5);
    viewer
        .close("backward seq test done", close_deadline)
        .await?;
    host.close("backward seq test done", close_deadline).await?;
    viewer_ep.shutdown(close_deadline).await?;
    host_ep.shutdown(close_deadline).await?;
    Ok(())
}

/// Regression test: verifies that `IrohPeerTransport::try_enqueue_video_frame_owned` zero-copy
/// synchronous enqueueing delivers regular and keepalive frames losslessly,
/// and counts `sent_keepalive_frames` precisely (without breaking ABR's static idle sensing).
#[tokio::test]
async fn try_enqueue_video_frame_owned_delivers_zero_copy_and_tracks_keepalive()
-> Result<(), Box<dyn std::error::Error>> {
    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let host_addr = host_ep.local_peer_address()?;
    let deadline = Instant::now() + Duration::from_secs(10);

    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer = viewer_res?;
    let host = host_res?;

    let recv_task = tokio::spawn(async move {
        let mut received = Vec::with_capacity(2);
        for _ in 0..2 {
            match tokio::time::timeout(Duration::from_secs(3), viewer.recv_video_frame()).await {
                Ok(Ok(Some(frame))) => received.push(frame),
                _ => break,
            }
        }
        (viewer, received)
    });

    let idr_payload = vec![0xA5u8; 2048];
    let idr_hdr = make_video_header(1, true, idr_payload.len());
    host.try_enqueue_video_frame_owned(idr_hdr, idr_payload.clone(), false)?;

    let ka_payload = vec![0x5Au8; 256];
    let mut ka_hdr = make_video_header(2, false, ka_payload.len());
    ka_hdr.flags |= FrameFlags::STILL_KEEPALIVE;
    host.try_enqueue_video_frame_owned(ka_hdr, ka_payload.clone(), true)?;

    let (viewer, received) = recv_task.await?;
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].header.frame_seq, 1);
    assert_eq!(received[0].payload, idr_payload);
    assert_eq!(received[1].header.frame_seq, 2);
    assert_eq!(received[1].payload, ka_payload);

    let metrics = host.video_queue_metrics();
    assert_eq!(metrics.sent_frames, 2);
    assert_eq!(metrics.sent_keepalive_frames, 1);
    assert_eq!(metrics.regular_sent_frames(), 1);

    let close_deadline = Instant::now() + Duration::from_secs(5);
    viewer
        .close("owned enqueue test done", close_deadline)
        .await?;
    host.close("owned enqueue test done", close_deadline)
        .await?;
    viewer_ep.shutdown(close_deadline).await?;
    host_ep.shutdown(close_deadline).await?;
    Ok(())
}
