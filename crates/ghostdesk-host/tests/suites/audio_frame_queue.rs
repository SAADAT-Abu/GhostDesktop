//! @author kongweiguang

use ghostdesk_application::ports::media::AudioFrame;

use super::HeadlessAudioFrameQueue;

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
fn headless_audio_frame_queue_drops_oldest_and_counts_explicitly() {
    let queue = HeadlessAudioFrameQueue::new(2);
    queue.push_drop_oldest(frame(1));
    queue.push_drop_oldest(frame(2));
    queue.push_drop_oldest(frame(3));

    assert_eq!(queue.dropped_frames(), 1);
    assert_eq!(queue.pop_frame_or_closed().0.expect("seq2").seq, 2);
    assert_eq!(queue.pop_frame_or_closed().0.expect("seq3").seq, 3);
    assert_eq!(queue.pop_frame_or_closed(), (None, false));
    assert_eq!(queue.dropped_frames(), 1);
}

#[test]
fn headless_audio_frame_queue_close_drains_then_is_observable() {
    let queue = HeadlessAudioFrameQueue::new(2);
    queue.push_drop_oldest(frame(1));
    queue.close();

    let (frame, closed) = queue.pop_frame_or_closed();
    assert!(closed);
    assert_eq!(frame.expect("buffered frame").seq, 1);
    assert_eq!(queue.pop_frame_or_closed(), (None, true));
}
