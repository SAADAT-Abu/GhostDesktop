//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_desktop::{
    shared_peer::now_unix_us,
    viewer_clock_sync::{
        CLOCK_SYNC_WINDOW_CAP, ClockSyncFilter, EncodeTimingTracker, MAX_VALID_PING_RTT_US,
        MonotonicUnixClock, monotonic_unix_us,
    },
};

#[test]
fn monotonic_unix_clock_advances_deterministically_without_wall_clock_regression() {
    let t0 = Instant::now();
    let base_us = 1_735_000_000_000_000_u64;
    let clock = MonotonicUnixClock::from_anchor(t0, base_us);

    assert_eq!(clock.at_instant(t0), base_us);
    assert_eq!(
        clock.at_instant(t0 + Duration::from_micros(1_250)),
        base_us + 1_250
    );
    assert_eq!(
        clock.at_instant(t0 + Duration::from_millis(500)),
        base_us + 500_000
    );
    if let Some(earlier) = t0.checked_sub(Duration::from_millis(200)) {
        assert_eq!(
            clock.at_instant(earlier),
            base_us,
            "samples earlier than baseline must clamp to anchor without underflow or going backwards"
        );
    }

    let mut prev = monotonic_unix_us();
    assert!(prev > 0);
    for _ in 0..64 {
        let next = now_unix_us();
        assert!(
            next >= prev,
            "process-wide monotonic clock must never go backwards"
        );
        prev = next;
    }
}

#[test]
fn clock_sync_filter_rejects_wall_clock_rollback_and_extreme_outliers() {
    let filter = ClockSyncFilter::new();
    assert!(!filter.is_synced());
    assert_eq!(filter.clock_offset_us(), None);

    assert_eq!(filter.record_pong(0, 1_000_000, 1_002_000), None);
    assert_eq!(filter.record_pong(5_000_000, 5_100_000, 4_850_000), None);
    assert!(!filter.is_synced());
    assert_eq!(filter.sample_count(), 0);

    assert_eq!(
        filter.record_pong(10_000_000, 10_081_000, 10_002_000),
        Some(2_000)
    );
    assert!(filter.is_synced());
    assert_eq!(filter.clock_offset_us(), Some(80_000));

    assert_eq!(
        filter.record_pong(
            20_000_000,
            25_000_000,
            20_000_000 + MAX_VALID_PING_RTT_US + 1
        ),
        None
    );
    assert_eq!(filter.record_pong(30_000_000, 29_000_000, 29_900_000), None);
    assert_eq!(filter.clock_offset_us(), Some(80_000));
    assert_eq!(filter.window_min_rtt_us(), Some(2_000));
    assert_eq!(filter.sample_count(), 1);
}

#[test]
fn clock_sync_filter_resists_asymmetric_awdl_and_hol_spikes_across_32_sample_window() {
    let filter = ClockSyncFilter::new();
    let true_offset_us: i64 = 150_000;
    let one_way_min_us: u64 = 1_000;

    let t_send_0 = 1_000_000_u64;
    let host_rx_0 = (t_send_0 + one_way_min_us) as i64 + true_offset_us;
    assert_eq!(
        filter.record_pong(t_send_0, host_rx_0 as u64, t_send_0 + 2 * one_way_min_us),
        Some(2_000)
    );
    assert_eq!(filter.clock_offset_us(), Some(true_offset_us));

    for i in 1..CLOCK_SYNC_WINDOW_CAP {
        let t_send = t_send_0 + (i as u64) * 500_000;
        let asymmetric_up_stall_us = if i % 2 == 0 { 90_000_u64 } else { 240_000_u64 };
        let host_rx = (t_send + one_way_min_us + asymmetric_up_stall_us) as i64 + true_offset_us;
        let local_rx = t_send + 2 * one_way_min_us + asymmetric_up_stall_us;
        let rtt = filter
            .record_pong(t_send, host_rx as u64, local_rx)
            .expect("valid sample");
        assert_eq!(rtt, 2_000 + asymmetric_up_stall_us);
        assert_eq!(
            filter.clock_offset_us(),
            Some(true_offset_us),
            "asymmetric spike #{i} must not pollute minimum-RTT clock sync"
        );
    }
    assert_eq!(filter.sample_count(), CLOCK_SYNC_WINDOW_CAP);
    assert_eq!(filter.host_to_local_us(2_150_000), Some(2_000_000));
    assert_eq!(filter.local_to_host_us(2_000_000), Some(2_150_000));

    let drifted_offset_us: i64 = 150_400;
    let t_send_32 = t_send_0 + 32 * 500_000;
    let host_rx_32 = (t_send_32 + 2_000) as i64 + drifted_offset_us;
    filter.record_pong(t_send_32, host_rx_32 as u64, t_send_32 + 4_000);
    assert_eq!(filter.sample_count(), CLOCK_SYNC_WINDOW_CAP);
    assert_eq!(filter.window_min_rtt_us(), Some(4_000));
    assert_eq!(filter.clock_offset_us(), Some(drifted_offset_us));
}

#[test]
fn encode_timing_tracker_prioritizes_frame_header_and_isolates_late_telemetry_pong() {
    let clock_sync = ClockSyncFilter::new();
    let tracker = EncodeTimingTracker::new();
    assert_eq!(tracker.effective_encode_us(), 0);

    tracker.on_video_frame(0, 1_000_000, 1_180_000, &clock_sync);
    assert_eq!(tracker.effective_encode_us(), 0);

    tracker.on_video_frame(1_850, 1_016_000, 1_020_000, &clock_sync);
    assert_eq!(tracker.effective_encode_us(), 1_850);

    tracker.on_telemetry_pong(26_400);
    assert_eq!(
        tracker.effective_encode_us(),
        1_850,
        "late TelemetryPong must never overwrite the exact encode_time_us carried in the frame header"
    );

    tracker.on_video_frame(2_150, 1_032_000, 1_036_000, &clock_sync);
    assert_eq!(tracker.effective_encode_us(), 2_150);

    tracker.on_video_frame(0, 1_048_000, 1_052_000, &clock_sync);
    assert_eq!(tracker.effective_encode_us(), 26_400);

    let clock_only_tracker = EncodeTimingTracker::new();
    clock_sync.record_pong(2_000_000, 1_952_000, 2_004_000);
    assert_eq!(clock_sync.clock_offset_us(), Some(-50_000));

    clock_only_tracker.on_video_frame(0, 2_950_000, 3_005_400, &clock_sync);
    assert_eq!(clock_only_tracker.effective_encode_us(), 3_400);
}
