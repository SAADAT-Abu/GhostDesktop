//! @author kongweiguang

use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::bounded;
use ghostdesk_application::ports::media::AudioFrame;
use tokio::sync::Notify;

use super::push_frame_drop_oldest;

fn frame(seq: u32) -> AudioFrame {
    AudioFrame {
        seq,
        timestamp_us: 0,
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 10,
        payload: vec![seq as u8],
    }
}

#[test]
fn desktop_host_audio_queue_drops_oldest_and_counts_explicitly() {
    let (tx, rx) = bounded::<AudioFrame>(2);
    let rx_for_drop = rx.clone();
    let dropped = AtomicU64::new(0);
    let notify = Notify::new();

    assert!(push_frame_drop_oldest(
        &tx,
        &rx_for_drop,
        frame(1),
        &dropped,
        &notify
    ));
    assert!(push_frame_drop_oldest(
        &tx,
        &rx_for_drop,
        frame(2),
        &dropped,
        &notify
    ));
    assert!(push_frame_drop_oldest(
        &tx,
        &rx_for_drop,
        frame(3),
        &dropped,
        &notify
    ));

    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    assert_eq!(rx.try_recv().expect("seq2").seq, 2);
    assert_eq!(rx.try_recv().expect("seq3").seq, 3);
    assert!(rx.try_recv().is_err());
}
