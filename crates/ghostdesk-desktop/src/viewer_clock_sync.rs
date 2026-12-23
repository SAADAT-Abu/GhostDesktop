//! @author kongweiguang

use std::{
    collections::VecDeque,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub const CLOCK_SYNC_WINDOW_CAP: usize = 32;

pub const MAX_VALID_PING_RTT_US: u64 = 10_000_000;

pub const MAX_CLOCK_ESTIMATED_CAPTURE_TO_RX_US: i64 = 500_000;

#[derive(Clone, Copy, Debug)]
pub struct MonotonicUnixClock {
    base_instant: Instant,
    base_unix_us: u64,
}

impl MonotonicUnixClock {
    pub fn capture_system_anchor() -> Self {
        let base_instant = Instant::now();
        let base_unix_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|dur| dur.as_micros().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(1_700_000_000_000_000);
        Self {
            base_instant,
            base_unix_us,
        }
    }

    pub const fn from_anchor(base_instant: Instant, base_unix_us: u64) -> Self {
        Self {
            base_instant,
            base_unix_us,
        }
    }

    pub fn at_instant(&self, now: Instant) -> u64 {
        let elapsed_us = now
            .saturating_duration_since(self.base_instant)
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;
        self.base_unix_us.saturating_add(elapsed_us)
    }

    pub fn now_us(&self) -> u64 {
        self.at_instant(Instant::now())
    }
}

pub fn monotonic_unix_us() -> u64 {
    static PROCESS_CLOCK: OnceLock<MonotonicUnixClock> = OnceLock::new();
    PROCESS_CLOCK
        .get_or_init(MonotonicUnixClock::capture_system_anchor)
        .now_us()
}

#[derive(Debug)]
pub struct ClockSyncFilter {
    last_rtt_us: AtomicU64,
    min_rtt_us: AtomicU64,
    offset_us: AtomicI64,
    synced: AtomicBool,
    samples: Mutex<VecDeque<(u64, i64)>>,
}

impl Default for ClockSyncFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockSyncFilter {
    pub fn new() -> Self {
        Self {
            last_rtt_us: AtomicU64::new(0),
            min_rtt_us: AtomicU64::new(0),
            offset_us: AtomicI64::new(0),
            synced: AtomicBool::new(false),
            samples: Mutex::new(VecDeque::with_capacity(CLOCK_SYNC_WINDOW_CAP)),
        }
    }

    pub fn record_pong(&self, client_ts_us: u64, host_rx_us: u64, local_rx_us: u64) -> Option<u64> {
        if client_ts_us == 0 || local_rx_us < client_ts_us {
            return None;
        }
        let rtt_us = local_rx_us - client_ts_us;
        if rtt_us > MAX_VALID_PING_RTT_US {
            return None;
        }
        self.last_rtt_us.store(rtt_us, Ordering::Relaxed);
        if host_rx_us > 0 {
            let midpoint = client_ts_us.saturating_add(rtt_us / 2);
            let sample_offset = (i128::from(host_rx_us) - i128::from(midpoint))
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                as i64;
            let mut guard = self.samples.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() >= CLOCK_SYNC_WINDOW_CAP {
                guard.pop_front();
            }
            guard.push_back((rtt_us, sample_offset));
            let mut best: Option<(u64, i64)> = None;
            for &(r, off) in guard.iter() {
                if best.is_none_or(|(best_r, _)| r <= best_r) {
                    best = Some((r, off));
                }
            }
            if let Some((best_r, best_off)) = best {
                self.min_rtt_us.store(best_r, Ordering::Relaxed);
                self.offset_us.store(best_off, Ordering::Release);
                self.synced.store(true, Ordering::Release);
            }
        }
        Some(rtt_us)
    }

    pub fn is_synced(&self) -> bool {
        self.synced.load(Ordering::Acquire)
    }

    pub fn clock_offset_us(&self) -> Option<i64> {
        self.is_synced()
            .then(|| self.offset_us.load(Ordering::Acquire))
    }

    pub fn last_rtt_us(&self) -> u64 {
        self.last_rtt_us.load(Ordering::Relaxed)
    }

    pub fn window_min_rtt_us(&self) -> Option<u64> {
        self.is_synced()
            .then(|| self.min_rtt_us.load(Ordering::Relaxed))
    }

    pub fn sample_count(&self) -> usize {
        self.samples.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn clear_last_rtt(&self) {
        self.last_rtt_us.store(0, Ordering::Relaxed);
    }

    pub fn host_to_local_us(&self, host_us: u64) -> Option<u64> {
        u64::try_from(i128::from(host_us) - i128::from(self.clock_offset_us()?)).ok()
    }

    pub fn local_to_host_us(&self, local_us: u64) -> Option<u64> {
        u64::try_from(i128::from(local_us) + i128::from(self.clock_offset_us()?)).ok()
    }
}

#[derive(Debug, Default)]
pub struct EncodeTimingTracker {
    frame_header_encode_us: AtomicU32,
    pong_fallback_encode_us: AtomicU32,
    clock_estimated_encode_us: AtomicU32,
}

impl EncodeTimingTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_video_frame(
        &self,
        header_encode_us: u32,
        capture_timestamp_us: u64,
        local_rx_us: u64,
        clock_sync: &ClockSyncFilter,
    ) {
        if header_encode_us > 0 {
            self.frame_header_encode_us
                .store(header_encode_us, Ordering::Release);
            return;
        }
        self.frame_header_encode_us.store(0, Ordering::Release);
        if capture_timestamp_us > 0
            && let Some(host_now_us) = clock_sync.local_to_host_us(local_rx_us)
        {
            let capture_to_rx = i128::from(host_now_us) - i128::from(capture_timestamp_us);
            if (0..=i128::from(MAX_CLOCK_ESTIMATED_CAPTURE_TO_RX_US)).contains(&capture_to_rx) {
                let rtt_ref = clock_sync
                    .window_min_rtt_us()
                    .unwrap_or_else(|| clock_sync.last_rtt_us());
                let est =
                    (capture_to_rx - i128::from(rtt_ref / 2)).clamp(0, i128::from(u32::MAX)) as u32;
                self.clock_estimated_encode_us.store(est, Ordering::Release);
            }
        }
    }

    pub fn on_telemetry_pong(&self, host_encode_us: u32) {
        if host_encode_us > 0 {
            self.pong_fallback_encode_us
                .store(host_encode_us, Ordering::Release);
        }
    }

    pub fn effective_encode_us(&self) -> u32 {
        let header_us = self.frame_header_encode_us.load(Ordering::Acquire);
        if header_us > 0 {
            return header_us;
        }
        let pong_us = self.pong_fallback_encode_us.load(Ordering::Acquire);
        if pong_us > 0 {
            return pong_us;
        }
        self.clock_estimated_encode_us.load(Ordering::Acquire)
    }
}
