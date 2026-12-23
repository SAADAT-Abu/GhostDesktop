//! @author kongweiguang

use std::sync::{Arc, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use ghostdesk_application::{
    ControlMessage, CursorCaptureMode, CursorMode, CursorPresentationUpdate,
};
use ghostdesk_media::CursorMailbox;

use super::shared_contract::host_cursor::{CursorPublisher, HostCursorRegistry};
use super::shared_contract::{
    FakeMode, attach, boundary, drain, next_generation, presentations, registry, snapshot, wire,
    wire_outcome,
};

fn presentation(messages: &[ControlMessage]) -> CursorPresentationUpdate {
    let updates = presentations(messages);
    assert_eq!(
        updates.len(),
        1,
        "each frame should keep exactly one presentation boundary"
    );
    updates.into_iter().next().expect("presentation")
}

#[test]
fn direct_subordinate_attachment_restores_real_runner_binding() {
    let registry = HostCursorRegistry::default();
    registry.ensure_subordinate_display(7);
    let mailbox = Arc::new(CursorMailbox::new());
    let (snapshot, _) = snapshot(&mailbox, CursorCaptureMode::Separate, 0, 1);
    let identity = snapshot.identity;
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(7, generation, snapshot));
    assert!(registry.runner_binding_matches(7, generation, identity));
    assert!(!registry.runner_binding_matches(7, generation, identity + 1));
}

#[test]
fn queued_intermediate_frame_keeps_boundary_after_rapid_reversal() {
    let registry = registry("SCK", true);
    let (publisher, mut rx) = CursorPublisher::channel(16);
    registry.attach_publisher(publisher);
    let mailbox = Arc::new(CursorMailbox::new());
    let (generation, feed) = attach(&registry, 1, &mailbox, CursorCaptureMode::Excluded);
    let _ = wire(&registry, 1, generation, 1, 1);
    drain(&mut rx);

    let backend = FakeMode::new(CursorCaptureMode::Excluded);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let _ = registry.apply_runner_cursor_mode(1, generation, &backend);
    feed.send_boundary(boundary(1, CursorCaptureMode::Embedded, 2));

    registry.set_requested_mode(CursorMode::DesktopLocal);
    let _ = registry.apply_runner_cursor_mode(1, generation, &backend);

    let _ = wire(&registry, 1, generation, 2, 41);
    let first = presentation(&drain(&mut rx));
    assert_eq!(first.capture_mode, CursorCaptureMode::Embedded);
    assert_eq!(first.effective_from_frame_seq, 41);

    feed.send_boundary(boundary(2, CursorCaptureMode::Excluded, 3));
    let _ = wire(&registry, 1, generation, 3, 42);
    let second = presentation(&drain(&mut rx));
    assert_eq!(second.capture_mode, CursorCaptureMode::Excluded);
    assert_eq!(second.effective_from_frame_seq, 42);
    assert!(second.epoch > first.epoch);
}

#[test]
fn canceled_preparation_does_not_publish_or_block_next_boundary() {
    let registry = registry("DXGI", true);
    let (publisher, mut rx) = CursorPublisher::channel(4);
    registry.attach_publisher(publisher);
    let mailbox = Arc::new(CursorMailbox::new());
    let (generation, feed) = attach(&registry, 1, &mailbox, CursorCaptureMode::Separate);
    let _ = wire(&registry, 1, generation, 1, 1);
    drain(&mut rx);

    feed.send_boundary(boundary(1, CursorCaptureMode::Excluded, 2));
    assert!(registry.prepare_wire_frame(1, generation, 2));
    registry.cancel_wire_frame(1, generation, 2);
    {
        let state = registry.lock();
        let stream = HostCursorRegistry::stream_ref(&state, 1).expect("stream");
        assert!(stream.publication.presentations.is_empty());
        assert_eq!(stream.prepared_wire_frame_seq, None);
        assert_eq!(stream.prepared_wire_generation, 0);
    }

    feed.send_boundary(boundary(2, CursorCaptureMode::Separate, 3));
    let _ = wire_outcome(&registry, 1, generation, 3, 42);
    let updates = presentations(&drain(&mut rx));
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].capture_mode, CursorCaptureMode::Excluded);
    assert_eq!(updates[0].effective_from_frame_seq, 42);
    assert_eq!(updates[1].capture_mode, CursorCaptureMode::Separate);
    assert_eq!(updates[1].effective_from_frame_seq, 42);
    assert!(updates[1].epoch > updates[0].epoch);
}

#[test]
fn canceled_preparation_keeps_boundary_for_next_forwarded_frame() {
    let registry = registry("SCK", true);
    let (publisher, mut rx) = CursorPublisher::channel(4);
    registry.attach_publisher(publisher);
    let mailbox = Arc::new(CursorMailbox::new());
    let (generation, feed) = attach(&registry, 1, &mailbox, CursorCaptureMode::Excluded);
    let _ = wire(&registry, 1, generation, 1, 1);
    drain(&mut rx);

    let expected = boundary(1, CursorCaptureMode::Embedded, 2);
    feed.send_boundary(expected);
    assert!(registry.prepare_wire_frame(1, generation, 2));
    registry.cancel_wire_frame(1, generation, 2);
    {
        let state = registry.lock();
        let stream = HostCursorRegistry::stream_ref(&state, 1).expect("stream");
        assert!(stream.publication.presentations.is_empty());
        assert!(stream.prepared_wire_boundaries.is_empty());
        assert_eq!(stream.prepared_wire_frame_seq, None);
    }
    assert_eq!(stream_feed_peek(&registry, generation, 2), vec![expected]);

    let _ = wire(&registry, 1, generation, 3, 43);
    let update = presentation(&drain(&mut rx));
    assert_eq!(update.capture_mode, CursorCaptureMode::Embedded);
    assert_eq!(update.effective_from_frame_seq, 43);
}

fn stream_feed_peek(
    registry: &HostCursorRegistry,
    _generation: u64,
    runner_frame_seq: u64,
) -> Vec<ghostdesk_media::CursorCaptureBoundary> {
    let state = registry.lock();
    let stream = HostCursorRegistry::stream_ref(&state, 1).expect("stream");
    stream
        .boundary_feed
        .as_ref()
        .expect("feed")
        .peek_up_to(runner_frame_seq)
}

#[test]
fn fifo_capacity_rejection_does_not_consume_boundary_feed() {
    let registry = registry("DXGI", true);
    let (publisher, mut rx) = CursorPublisher::channel(1);
    registry.attach_publisher(publisher);
    let mailbox = Arc::new(CursorMailbox::new());
    let (generation, feed) = attach(&registry, 1, &mailbox, CursorCaptureMode::Excluded);
    let _ = wire(&registry, 1, generation, 1, 1);
    drain(&mut rx);
    registry
        .lock()
        .publisher
        .as_ref()
        .expect("publisher")
        .try_reserve()
        .expect("fill publisher slot")
        .send(ControlMessage::Ping {
            seq: 1,
            client_ts_us: 0,
        });
    for runner_seq in 2..=129 {
        feed.send_boundary(boundary(0, CursorCaptureMode::Embedded, runner_seq));
        let outcome = wire_outcome(&registry, 1, generation, runner_seq, runner_seq);
        assert!(outcome.backpressured);
    }
    let rejected = boundary(1, CursorCaptureMode::Excluded, 130);
    feed.send_boundary(rejected);
    assert!(!registry.prepare_wire_frame(1, generation, 130));
    assert_eq!(stream_feed_peek(&registry, generation, 130), vec![rejected]);
}

#[test]
fn saturated_switch_flushes_old_display_and_installs_new_binding() {
    let registry = registry("SCK", true);
    let (publisher, mut rx) = CursorPublisher::channel(1);
    registry.attach_publisher(publisher.clone());
    let mailbox = Arc::new(CursorMailbox::new());
    let (primary_snapshot, feed) = snapshot(&mailbox, CursorCaptureMode::Separate, 0, 1);
    let generation = next_generation();
    assert!(registry.attach_runner_with_generation(1, generation, primary_snapshot.clone()));
    let _ = wire(&registry, 1, generation, 1, 1);
    drain(&mut rx);
    publisher
        .try_reserve()
        .expect("fill display A outbound slot")
        .send(ControlMessage::Ping {
            seq: 1,
            client_ts_us: 0,
        });
    feed.send_boundary(boundary(1, CursorCaptureMode::Embedded, 2));
    assert!(wire_outcome(&registry, 1, generation, 2, 2).backpressured);
    assert!(registry.prepare_primary_display_switch(2, "SCK", generation, primary_snapshot,));

    let (started_tx, started_rx) = std_mpsc::channel();
    let (result_tx, result_rx) = std_mpsc::channel();
    let switched = registry.clone();
    let thread = thread::spawn(move || {
        started_tx.send(()).expect("signal start");
        result_tx
            .send(switched.prepare_wire_frame(2, generation, 2))
            .expect("send prepare result");
    });
    started_rx.recv().expect("prepare thread started");
    assert!(result_rx.recv_timeout(Duration::from_millis(80)).is_err());
    assert!(rx.try_recv().is_ok(), "old display A still occupies FIFO");
    assert_eq!(registry.primary_display_id(), Some(1));
    publisher.notify_capacity();
    assert!(
        result_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("B prepare")
    );
    thread.join().expect("prepare thread");

    assert_eq!(rx.len(), 1, "A presentation must occupy sole FIFO slot");
    let outcome = registry.on_wire_frame(2, generation, 2, 1);
    assert!(outcome.display_switched);
    assert_eq!(registry.primary_display_id(), Some(2));
    assert!(outcome.backpressured);
    let old_presentation = presentation(&drain(&mut rx));
    assert_eq!(old_presentation.capture_mode, CursorCaptureMode::Embedded);
    assert_eq!(old_presentation.effective_from_frame_seq, 2);
    publisher.notify_capacity();
    let new_presentation = presentation(&drain(&mut rx));
    assert_eq!(new_presentation.capture_mode, CursorCaptureMode::Embedded);
    assert_eq!(new_presentation.effective_from_frame_seq, 1);
    assert!(matches!(
        new_presentation.stream,
        ghostdesk_application::CursorStreamScope::Display { display_id: 2, .. }
    ));
}

#[test]
fn capacity_one_preserves_both_wire_boundaries_in_fifo_order() {
    let registry = registry("SCK", true);
    let (publisher, mut rx) = CursorPublisher::channel(1);
    registry.attach_publisher(publisher.clone());
    let mailbox = Arc::new(CursorMailbox::new());
    let (generation, feed) = attach(&registry, 1, &mailbox, CursorCaptureMode::Excluded);
    let _ = wire(&registry, 1, generation, 1, 1);
    drain(&mut rx);
    publisher
        .try_reserve()
        .expect("fill the only publisher slot")
        .send(ControlMessage::Ping {
            seq: 999,
            client_ts_us: 0,
        });

    let backend = FakeMode::new(CursorCaptureMode::Excluded);
    registry.set_requested_mode(CursorMode::RemoteRendered);
    let _ = registry.apply_runner_cursor_mode(1, generation, &backend);
    feed.send_boundary(boundary(1, CursorCaptureMode::Embedded, 2));
    let first_outcome = wire_outcome(&registry, 1, generation, 2, 41);
    assert!(first_outcome.backpressured);
    let _ = registry.reannounce_all();

    registry.set_requested_mode(CursorMode::DesktopLocal);
    let _ = registry.apply_runner_cursor_mode(1, generation, &backend);
    feed.send_boundary(boundary(2, CursorCaptureMode::Excluded, 3));
    let second_outcome = wire_outcome(&registry, 1, generation, 3, 42);
    assert!(second_outcome.backpressured);

    assert!(matches!(
        drain(&mut rx).as_slice(),
        [ControlMessage::Ping { seq: 999, .. }]
    ));
    let _ = registry.pump_next(1, generation);
    let first = presentation(&drain(&mut rx));
    assert_eq!(first.capture_mode, CursorCaptureMode::Embedded);
    assert_eq!(first.effective_from_frame_seq, 41);

    let _ = registry.pump_next(1, generation);
    let second = presentation(&drain(&mut rx));
    assert_eq!(second.capture_mode, CursorCaptureMode::Excluded);
    assert_eq!(second.effective_from_frame_seq, 42);
    assert!(second.epoch > first.epoch);
}
