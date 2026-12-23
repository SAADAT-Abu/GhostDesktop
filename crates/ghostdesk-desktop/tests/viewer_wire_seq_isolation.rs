//! @author kongweiguang

use ghostdesk_desktop::viewer_wire_seq::{DisplayWireSeqTracker, WireSeqObservation};

#[test]
fn interleaved_independent_display_sequences_never_report_false_gaps() {
    let mut tracker = DisplayWireSeqTracker::new();
    assert_eq!(tracker.observe(0, 100), WireSeqObservation::Baseline);
    assert_eq!(tracker.observe(1, 1), WireSeqObservation::Baseline);
    for step in 1..=50_u64 {
        assert_eq!(
            tracker.observe(0, 100 + step),
            WireSeqObservation::Contiguous
        );
        assert_eq!(tracker.observe(1, 1 + step), WireSeqObservation::Contiguous);
    }
}

#[test]
fn gap_is_attributed_only_to_the_display_that_lost_frames() {
    let mut tracker = DisplayWireSeqTracker::new();
    tracker.observe(0, 10);
    tracker.observe(2, 500);
    let secondary = tracker.observe(2, 504);
    assert_eq!(secondary, WireSeqObservation::Gap { missing: 3 });
    assert!(secondary.is_gap());
    assert_eq!(tracker.observe(0, 11), WireSeqObservation::Contiguous);
}

#[test]
fn rewound_sequence_rebaselines_without_gap() {
    let mut tracker = DisplayWireSeqTracker::new();
    tracker.observe(1, 900);
    let rewound = tracker.observe(1, 1);
    assert_eq!(rewound, WireSeqObservation::Rewound);
    assert!(!rewound.is_gap());
    assert_eq!(tracker.observe(1, 2), WireSeqObservation::Contiguous);
}

#[test]
fn stream_reset_clears_only_the_target_display_baseline() {
    let mut tracker = DisplayWireSeqTracker::new();
    tracker.observe(0, 7);
    tracker.observe(1, 70);
    tracker.reset_display(1);
    assert_eq!(tracker.last_seq(1), None);
    assert_eq!(tracker.last_seq(0), Some(7));
    assert_eq!(tracker.observe(1, 95), WireSeqObservation::Baseline);
    tracker.clear();
    assert_eq!(tracker.last_seq(0), None);
}
