//! @author kongweiguang

use std::time::{Duration, Instant};

pub const UI_TRANSITION_DURATION: Duration = Duration::from_millis(140);

pub const fn motion_allowed(system_reduce_motion: bool, user_reduce_motion: bool) -> bool {
    !system_reduce_motion && !user_reduce_motion
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OpacityTransition {
    from: f32,
    to: f32,
    started_at: Option<Instant>,
    duration: Duration,
}

impl OpacityTransition {
    pub fn start(&mut self, from: f32, to: f32, allow_motion: bool, now: Instant) {
        let clamped_from = from.clamp(0.0, 1.0);
        let clamped_to = to.clamp(0.0, 1.0);
        if !allow_motion || (clamped_from - clamped_to).abs() <= f32::EPSILON {
            self.from = clamped_to;
            self.to = clamped_to;
            self.started_at = None;
            self.duration = Duration::ZERO;
            return;
        }
        self.from = clamped_from;
        self.to = clamped_to;
        self.started_at = Some(now);
        self.duration = UI_TRANSITION_DURATION;
    }

    pub fn settle(&mut self, value: f32) {
        let clamped = value.clamp(0.0, 1.0);
        self.from = clamped;
        self.to = clamped;
        self.started_at = None;
        self.duration = Duration::ZERO;
    }

    pub fn value(&self, now: Instant) -> f32 {
        let Some(started_at) = self.started_at else {
            return self.to;
        };
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(started_at).as_secs_f32();
        let linear = (elapsed / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - linear).powi(3);
        self.from + (self.to - self.from) * eased
    }

    pub fn is_running(&self, now: Instant) -> bool {
        self.started_at
            .is_some_and(|started| now.saturating_duration_since(started) < self.duration)
    }
}
