//! @author kongweiguang

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use crossbeam_channel::bounded;
use ghostdesk_application::ports::media::AudioFrame;

use super::ViewerAudioFrameSender;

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
fn viewer_audio_frame_sender_drops_oldest_and_keeps_freshest() {
    let (tx, rx) = bounded::<(AudioFrame, f32, u64, Option<u64>)>(2);
    let rx_for_drop = rx.clone();
    let dropped = Arc::new(AtomicU64::new(0));
    let sender = ViewerAudioFrameSender {
        tx: tx.clone(),
        rx_for_drop,
        dropped_frames: Arc::clone(&dropped),
        generation: None,
    }
    .with_generation(7);

    assert!(sender.try_send_frame(frame(1), 1.0));
    assert!(sender.try_send_frame(frame(2), 1.0));
    assert!(sender.try_send_frame(frame(3), 1.0));

    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    let second = rx.try_recv().expect("seq2");
    assert_eq!(second.0.seq, 2);
    assert_eq!(second.3, Some(7));
    let third = rx.try_recv().expect("seq3");
    assert_eq!(third.0.seq, 3);
    assert_eq!(third.3, Some(7));
    assert!(rx.try_recv().is_err());
    assert_eq!(sender.dropped_frames(), 1);
}
