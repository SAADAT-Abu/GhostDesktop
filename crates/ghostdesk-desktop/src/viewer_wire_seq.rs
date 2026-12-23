//! @author kongweiguang

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireSeqObservation {
    Baseline,
    Contiguous,
    Gap { missing: u64 },
    Rewound,
}

impl WireSeqObservation {
    pub const fn is_gap(self) -> bool {
        matches!(self, Self::Gap { .. })
    }
}

#[derive(Debug, Default, Clone)]
pub struct DisplayWireSeqTracker {
    last_seq: HashMap<u16, u64>,
}

impl DisplayWireSeqTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, display_id: u16, frame_seq: u64) -> WireSeqObservation {
        let result = match self.last_seq.get(&display_id).copied() {
            None => WireSeqObservation::Baseline,
            Some(prev) if frame_seq == prev.saturating_add(1) => WireSeqObservation::Contiguous,
            Some(prev) if frame_seq > prev => WireSeqObservation::Gap {
                missing: frame_seq - prev - 1,
            },
            Some(_) => WireSeqObservation::Rewound,
        };
        self.last_seq.insert(display_id, frame_seq);
        result
    }

    pub fn reset_display(&mut self, display_id: u16) {
        self.last_seq.remove(&display_id);
    }

    pub fn clear(&mut self) {
        self.last_seq.clear();
    }

    pub fn last_seq(&self, display_id: u16) -> Option<u64> {
        self.last_seq.get(&display_id).copied()
    }
}
