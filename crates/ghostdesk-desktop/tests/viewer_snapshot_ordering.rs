//! @author kongweiguang

use ghostdesk_application::ports::media::{DecodedFrame, PixelFormat};
use ghostdesk_desktop::viewer_session::{
    SNAPSHOT_POLL_INTERVAL_MS, should_sync_snapshot_before_frame,
};
use ghostdesk_domain::SessionPhase;
use ghostdesk_ui::{VideoFrameStore, session::should_clear_frame_store_for_snapshot};

fn test_frame(frame_seq: u64, fill: u8) -> DecodedFrame {
    DecodedFrame {
        frame_seq,
        capture_timestamp_us: frame_seq,
        decode_time_us: 1,
        width: 2,
        height: 2,
        stride: 8,
        pixel_format: PixelFormat::Bgra8,
        data: vec![fill; 16],
    }
}

#[test]
fn snapshot_syncs_before_frame_push_even_within_poll_interval() {
    assert_eq!(SNAPSHOT_POLL_INTERVAL_MS, 240);
    assert!(should_sync_snapshot_before_frame(false, true, 0));
    assert!(should_sync_snapshot_before_frame(false, true, 239));
    assert!(!should_sync_snapshot_before_frame(false, false, 239));
    assert!(should_sync_snapshot_before_frame(false, false, 240));
    assert!(should_sync_snapshot_before_frame(true, false, 0));

    let mut store = VideoFrameStore::default();
    store
        .push_decoded_frame(&test_frame(1, 1))
        .expect("push old frame");
    assert!(store.current_image().is_some());

    assert!(should_clear_frame_store_for_snapshot(
        false,
        SessionPhase::NegotiatingStream,
        SessionPhase::Streaming
    ));
    store.clear();
    store
        .push_decoded_frame_owned(test_frame(2, 2))
        .expect("push fresh frame after snapshot sync");
    assert_eq!(store.last_frame_seq(), 2);
    assert!(store.current_image().is_some());
}
