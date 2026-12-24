//! Pure logic that normalizes the system wheel factor and accumulates remainders per axis (no OS or I/O dependencies).
//!
//! Why: the pinned `gpui-pre-windows` multiplies `ScrollDelta::Lines` by the system's
//! `SPI_GETWHEELSCROLLLINES/CHARS` (including raw `0` and `WHEEL_PAGESCROLL = u32::MAX`),
//! `gpui-pre-linux` always multiplies by `3.0`, and `gpui-pre-macos` keeps the raw factor `1.0`.
//! Undoing that and accumulating per axis happens only here, so the desktop and single-app canvases follow the same contract:
//! whole notches stay discrete (`high_resolution = false`), while fractions and `Pixels` become `1/120` high-resolution steps.
//!
//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_application::ReliableInputEvent;
use gpui_kit::ScrollDelta;

/// Logical pixels of touchpad or precise scrolling that count as one standard wheel notch (120 steps).
pub const WHEEL_PIXELS_PER_NOTCH: f32 = 40.0;
/// Steps per standard notch in the protocol's high-resolution mode (`high_resolution = true`).
pub const WHEEL_MICRO_STEPS_PER_NOTCH: f32 = 120.0;
/// Safe default when the system wheel factor cannot be read (the usual Windows and Linux default).
pub const DEFAULT_SYSTEM_SCROLL_LINES: f64 = 3.0;
/// Idle time after which a high-resolution sequence resets its remainder and mode.
pub const WHEEL_SEQUENCE_RESET_TIMEOUT: Duration = Duration::from_millis(300);

/// Tolerance for treating a float as an integer: absorbs rounding such as `u32::MAX as f32 / u32::MAX as f64` or `0.1px x 10`.
const WHEEL_EPSILON: f64 = 1e-6;

/// Meaning of one axis' system wheel factor; separates "disabled by the system" (`0`) from a real factor (including `WHEEL_PAGESCROLL`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelAxisScale {
    /// The system disabled scrolling on this axis (such as `0` from Windows SPI); the normalized output is always zero.
    Disabled,
    /// The positive finite factor the system applied to `ScrollDelta::Lines`; normalizing divides by it.
    Scale(f64),
}

impl WheelAxisScale {
    /// Builds one axis from the result of Windows `SPI_GETWHEELSCROLLLINES/CHARS`.
    ///
    /// `Some(0)` disables scrolling; `Some(u32::MAX)` (`WHEEL_PAGESCROLL`) keeps its raw value as the divisor.
    /// It never falls back to `3.0`, which would give about `1.4e9` notches; only a failed query (`None`) uses the default `3.0`.
    pub const fn from_windows_spi(raw: Option<u32>) -> Self {
        match raw {
            Some(0) => Self::Disabled,
            Some(value) => Self::Scale(value as f64),
            None => Self::Scale(DEFAULT_SYSTEM_SCROLL_LINES),
        }
    }

    /// Builds a positive finite factor; an invalid value (not finite or `<= 0`) becomes `1.0`, avoiding division by zero and flipped signs.
    pub fn from_factor(factor: f64) -> Self {
        if factor.is_finite() && factor > 0.0 {
            Self::Scale(factor)
        } else {
            Self::Scale(1.0)
        }
    }

    /// Turns this axis' raw `ScrollDelta::Lines` value into standard wheel notches.
    pub fn normalize_lines(self, value: f32) -> f64 {
        let raw = f64::from(value);
        if !raw.is_finite() || raw == 0.0 {
            return 0.0;
        }
        match self {
            Self::Disabled => 0.0,
            Self::Scale(scale) if scale.is_finite() && scale > 0.0 => {
                let normalized = raw / scale;
                if normalized.is_finite() && normalized != 0.0 {
                    normalized
                } else {
                    0.0
                }
            }
            Self::Scale(_) => 0.0,
        }
    }
}

/// System wheel factors for all platforms (horizontal and vertical separately).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelSystemScrollScale {
    pub horizontal: WheelAxisScale,
    pub vertical: WheelAxisScale,
}

impl Default for WheelSystemScrollScale {
    fn default() -> Self {
        Self::identity()
    }
}

impl WheelSystemScrollScale {
    /// Factor `(1.0, 1.0)`: for native macOS `Lines` and the default test stub.
    pub const fn identity() -> Self {
        Self {
            horizontal: WheelAxisScale::Scale(1.0),
            vertical: WheelAxisScale::Scale(1.0),
        }
    }

    /// Default factor `(3.0, 3.0)` of the pinned `gpui-pre-linux` (its `SCROLL_LINES = 3.0`).
    pub const fn linux_default() -> Self {
        Self {
            horizontal: WheelAxisScale::Scale(DEFAULT_SYSTEM_SCROLL_LINES),
            vertical: WheelAxisScale::Scale(DEFAULT_SYSTEM_SCROLL_LINES),
        }
    }

    /// Built from Windows `SPI_GETWHEELSCROLLLINES` (vertical) and `SPI_GETWHEELSCROLLCHARS` (horizontal).
    pub const fn from_windows_spi(lines: Option<u32>, chars: Option<u32>) -> Self {
        Self {
            horizontal: WheelAxisScale::from_windows_spi(chars),
            vertical: WheelAxisScale::from_windows_spi(lines),
        }
    }

    /// Built from explicit `(horizontal, vertical)` factors (invalid values become `1.0`).
    pub fn from_factors(horizontal: f64, vertical: f64) -> Self {
        Self {
            horizontal: WheelAxisScale::from_factor(horizontal),
            vertical: WheelAxisScale::from_factor(vertical),
        }
    }
}

/// Input kind of the current sequence, so switching between `Lines` and `Pixels` clears the old remainder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WheelSource {
    Lines,
    Pixels,
}

/// Accumulator that keeps the wheel remainder per axis and the state of a high-resolution sequence.
///
/// Main trade-offs:
/// - remainders are `f64` (in `1/120` steps in high-resolution mode), so adding values such as `0.1px` does not drift;
/// - if any non-zero axis has a fraction or comes from `Pixels`, or a high-resolution sequence has not timed out,
///   both axes use `high_resolution = true`, so the single protocol flag does not flip and make the host drop its remainder;
/// - a reversal clears only the axis that reversed, and a zero axis never clears the other one's remainder;
/// - a new factor, another source or more than `300ms` idle resets the remainder and the mode.
#[derive(Clone, Debug, Default)]
pub struct WheelDeltaAccumulator {
    remainder_x: f64,
    remainder_y: f64,
    last_activity: Option<Instant>,
    active_high_resolution: bool,
    last_source: Option<WheelSource>,
    last_scale: Option<WheelSystemScrollScale>,
}

impl WheelDeltaAccumulator {
    /// Creates an empty accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears both remainders, the mode and the last activity time; used on focus loss, screen switch, new generation and stream end.
    pub fn reset(&mut self) {
        self.remainder_x = 0.0;
        self.remainder_y = 0.0;
        self.last_activity = None;
        self.active_high_resolution = false;
        self.last_source = None;
        self.last_scale = None;
    }

    /// Feeds one GPUI wheel event at the current monotonic time and tries to produce a protocol `MouseWheel` event.
    pub fn push(
        &mut self,
        delta: ScrollDelta,
        scale: WheelSystemScrollScale,
    ) -> Option<ReliableInputEvent> {
        self.push_at(delta, scale, Instant::now())
    }

    /// Feeds a wheel event with an explicit `now`, so tests can check the `300ms` idle reset exactly.
    pub fn push_at(
        &mut self,
        delta: ScrollDelta,
        scale: WheelSystemScrollScale,
        now: Instant,
    ) -> Option<ReliableInputEvent> {
        if let Some(last) = self.last_activity
            && now.saturating_duration_since(last) > WHEEL_SEQUENCE_RESET_TIMEOUT
        {
            self.reset();
        }
        if self.last_scale != Some(scale) {
            self.remainder_x = 0.0;
            self.remainder_y = 0.0;
            self.active_high_resolution = false;
            self.last_scale = Some(scale);
        }

        let (source, norm_x, norm_y) = match delta {
            ScrollDelta::Lines(lines) => (
                WheelSource::Lines,
                scale.horizontal.normalize_lines(lines.x),
                scale.vertical.normalize_lines(lines.y),
            ),
            ScrollDelta::Pixels(pixels) => {
                let ratio = f64::from(WHEEL_MICRO_STEPS_PER_NOTCH / WHEEL_PIXELS_PER_NOTCH);
                let x = sanitize_finite_nonzero(f64::from(f32::from(pixels.x)) * ratio);
                let y = sanitize_finite_nonzero(f64::from(f32::from(pixels.y)) * ratio);
                (WheelSource::Pixels, x, y)
            }
        };

        if norm_x == 0.0 && norm_y == 0.0 {
            return None;
        }

        if self.last_source != Some(source) {
            self.remainder_x = 0.0;
            self.remainder_y = 0.0;
            self.active_high_resolution = false;
            self.last_source = Some(source);
        }
        self.last_activity = Some(now);

        let use_high_res = match source {
            WheelSource::Pixels => {
                self.active_high_resolution = true;
                true
            }
            WheelSource::Lines => {
                let fractional = !is_whole_line(norm_x) || !is_whole_line(norm_y);
                if fractional {
                    self.active_high_resolution = true;
                }
                self.active_high_resolution
            }
        };

        let (step_x, step_y) = match (source, use_high_res) {
            (WheelSource::Pixels, _) => (norm_x, norm_y),
            (WheelSource::Lines, true) => {
                let micro = f64::from(WHEEL_MICRO_STEPS_PER_NOTCH);
                (norm_x * micro, norm_y * micro)
            }
            (WheelSource::Lines, false) => {
                let delta_x = clamp_whole_line(norm_x);
                let delta_y = clamp_whole_line(norm_y);
                self.remainder_x = 0.0;
                self.remainder_y = 0.0;
                return (delta_x != 0 || delta_y != 0).then_some(ReliableInputEvent::MouseWheel {
                    delta_x,
                    delta_y,
                    high_resolution: false,
                });
            }
        };

        apply_axis_step(&mut self.remainder_x, step_x);
        apply_axis_step(&mut self.remainder_y, step_y);

        let delta_x = extract_whole_steps(&mut self.remainder_x);
        let delta_y = extract_whole_steps(&mut self.remainder_y);
        if delta_x == 0 && delta_y == 0 {
            return None;
        }
        Some(ReliableInputEvent::MouseWheel {
            delta_x,
            delta_y,
            high_resolution: true,
        })
    }
}

/// Filters `NaN`, infinity and `-0.0`, which would spoil the remainder or the sign check.
fn sanitize_finite_nonzero(value: f64) -> f64 {
    if value.is_finite() && value != 0.0 {
        value
    } else {
        0.0
    }
}

/// Whether a normalized `Lines` value counts as whole notches (with a tolerance for float division).
fn is_whole_line(value: f64) -> bool {
    value == 0.0 || (value - value.round()).abs() <= WHEEL_EPSILON
}

/// Clamps a whole-notch `Lines` value to the protocol's `i16`.
fn clamp_whole_line(value: f64) -> i16 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    value
        .round()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// Adds one axis' delta to its remainder; zero keeps the remainder, and a reversal clears only this axis.
fn apply_axis_step(remainder: &mut f64, step: f64) {
    if !step.is_finite() || step == 0.0 {
        return;
    }
    if *remainder != 0.0 && (*remainder > 0.0) != (step > 0.0) {
        *remainder = 0.0;
    }
    *remainder += step;
}

/// Takes the whole steps that can be sent from one axis; near-integers are rounded, and on overflow the output is clamped and the rest dropped.
fn extract_whole_steps(remainder: &mut f64) -> i16 {
    if !remainder.is_finite() {
        *remainder = 0.0;
        return 0;
    }
    let rounded = remainder.round();
    let aligned = if (*remainder - rounded).abs() <= WHEEL_EPSILON {
        rounded
    } else {
        *remainder
    };
    let whole = aligned.trunc();
    if whole == 0.0 {
        *remainder = aligned;
        return 0;
    }
    let min = f64::from(i16::MIN);
    let max = f64::from(i16::MAX);
    if whole < min || whole > max {
        // An abnormally large input is clamped and its excess dropped, so later events do not keep scrolling.
        *remainder = 0.0;
        return whole.clamp(min, max) as i16;
    }
    let next = aligned - whole;
    *remainder = if next.abs() <= WHEEL_EPSILON {
        0.0
    } else {
        next
    };
    whole as i16
}
