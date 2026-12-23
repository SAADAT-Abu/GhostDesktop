//! @author kongweiguang

use ghostdesk_application::{NormalizedCoord, ReliableInputEvent};
use gpui_kit::ScrollDelta;

pub const WHEEL_PIXELS_PER_NOTCH: f32 = 40.0;
pub const WHEEL_MICRO_STEPS_PER_NOTCH: f32 = 120.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScaleMode {
    #[default]
    Fit,
    NativeOneToOne,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportGeometry {
    container_width: f32,
    container_height: f32,
    remote_width: u32,
    remote_height: u32,
    scale_factor: f32,
    image_bounds: (f32, f32, f32, f32),
}

impl ViewportGeometry {
    pub fn new(
        container_width: f32,
        container_height: f32,
        remote_width: u32,
        remote_height: u32,
        mode: ScaleMode,
    ) -> Self {
        Self::new_with_scale_factor(
            container_width,
            container_height,
            remote_width,
            remote_height,
            mode,
            1.0,
        )
    }

    pub fn new_with_scale_factor(
        container_width: f32,
        container_height: f32,
        remote_width: u32,
        remote_height: u32,
        mode: ScaleMode,
        scale_factor: f32,
    ) -> Self {
        let sf = sanitize_scale_factor(scale_factor);
        let fit = mode == ScaleMode::Fit;
        Self {
            container_width,
            container_height,
            remote_width,
            remote_height,
            scale_factor: sf,
            image_bounds: Self::compute_image_bounds_with_scale(
                container_width,
                container_height,
                remote_width,
                remote_height,
                fit,
                sf,
            ),
        }
    }

    pub fn compute_image_bounds(
        container_width: f32,
        container_height: f32,
        remote_width: u32,
        remote_height: u32,
        fit: bool,
    ) -> (f32, f32, f32, f32) {
        Self::compute_image_bounds_with_scale(
            container_width,
            container_height,
            remote_width,
            remote_height,
            fit,
            1.0,
        )
    }

    pub fn compute_image_bounds_with_scale(
        container_width: f32,
        container_height: f32,
        remote_width: u32,
        remote_height: u32,
        fit: bool,
        scale_factor: f32,
    ) -> (f32, f32, f32, f32) {
        if !container_width.is_finite()
            || !container_height.is_finite()
            || container_width <= 0.0
            || container_height <= 0.0
            || remote_width == 0
            || remote_height == 0
        {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let sf = f64::from(sanitize_scale_factor(scale_factor));
        let cw = f64::from(container_width);
        let ch = f64::from(container_height);
        let rw = f64::from(remote_width);
        let rh = f64::from(remote_height);
        let scale = if fit {
            (cw / rw).min(ch / rh)
        } else {
            1.0 / sf
        };
        let width = rw * scale;
        let height = rh * scale;
        let origin_x = (cw - width) / 2.0;
        let origin_y = (ch - height) / 2.0;
        (
            (if fit { origin_x } else { origin_x.max(0.0) }) as f32,
            (if fit { origin_y } else { origin_y.max(0.0) }) as f32,
            width as f32,
            height as f32,
        )
    }

    pub fn clamp_native_scroll(
        container_width: f32,
        container_height: f32,
        remote_width: u32,
        remote_height: u32,
        scroll: (f32, f32),
    ) -> (f32, f32) {
        Self::clamp_native_scroll_with_scale(
            container_width,
            container_height,
            remote_width,
            remote_height,
            1.0,
            scroll,
        )
    }

    pub fn clamp_native_scroll_with_scale(
        container_width: f32,
        container_height: f32,
        remote_width: u32,
        remote_height: u32,
        scale_factor: f32,
        scroll: (f32, f32),
    ) -> (f32, f32) {
        if !container_width.is_finite()
            || !container_height.is_finite()
            || container_width <= 0.0
            || container_height <= 0.0
        {
            return (0.0, 0.0);
        }
        let sf = sanitize_scale_factor(scale_factor);
        let logical_w = remote_width as f32 / sf;
        let logical_h = remote_height as f32 / sf;
        let clamp = |value: f32, max_overflow: f32| {
            if value.is_finite() {
                value.clamp(0.0, max_overflow.max(0.0))
            } else {
                0.0
            }
        };
        (
            clamp(scroll.0, logical_w - container_width),
            clamp(scroll.1, logical_h - container_height),
        )
    }

    pub fn with_native_scroll(mut self, scroll: (f32, f32)) -> Self {
        let clamped = Self::clamp_native_scroll_with_scale(
            self.container_width,
            self.container_height,
            self.remote_width,
            self.remote_height,
            self.scale_factor,
            scroll,
        );
        self.image_bounds.0 -= clamped.0;
        self.image_bounds.1 -= clamped.1;
        self
    }

    pub const fn image_bounds(&self) -> (f32, f32, f32, f32) {
        self.image_bounds
    }

    pub const fn remote_resolution(&self) -> (u32, u32) {
        (self.remote_width, self.remote_height)
    }

    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub fn display_scale(&self) -> (f32, f32) {
        if self.remote_width == 0 || self.remote_height == 0 {
            return (0.0, 0.0);
        }
        (
            self.image_bounds.2 / self.remote_width as f32,
            self.image_bounds.3 / self.remote_height as f32,
        )
    }

    pub fn map_to_remote_pixel(&self, local_x: f32, local_y: f32) -> Option<(u32, u32)> {
        let (rel_x, rel_y, w, h) = self.map_relative(local_x, local_y)?;
        let max_x = self.remote_width.saturating_sub(1);
        let max_y = self.remote_height.saturating_sub(1);
        let px_x = ((rel_x * f64::from(self.remote_width) / w).floor() as u32).min(max_x);
        let px_y = ((rel_y * f64::from(self.remote_height) / h).floor() as u32).min(max_y);
        Some((px_x, px_y))
    }

    pub fn map_to_normalized(&self, local_x: f32, local_y: f32) -> Option<NormalizedCoord> {
        let (rel_x, rel_y, w, h) = self.map_relative(local_x, local_y)?;
        Some(NormalizedCoord::from_unit_f32(
            (rel_x / w) as f32,
            (rel_y / h) as f32,
        ))
    }

    fn map_relative(&self, local_x: f32, local_y: f32) -> Option<(f64, f64, f64, f64)> {
        let (origin_x, origin_y, width, height) = self.image_bounds;
        if !local_x.is_finite()
            || !local_y.is_finite()
            || width <= 0.0
            || height <= 0.0
            || local_x < 0.0
            || local_y < 0.0
            || local_x >= self.container_width
            || local_y >= self.container_height
        {
            return None;
        }
        let rel_x = f64::from(local_x) - f64::from(origin_x);
        let rel_y = f64::from(local_y) - f64::from(origin_y);
        let w = f64::from(width);
        let h = f64::from(height);
        if rel_x < 0.0 || rel_y < 0.0 || rel_x >= w || rel_y >= h {
            return None;
        }
        Some((rel_x, rel_y, w, h))
    }
}

fn sanitize_scale_factor(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

pub fn map_scroll_delta_to_wheel(delta: ScrollDelta) -> Option<ReliableInputEvent> {
    let (delta_x, delta_y, high_resolution) = match delta {
        ScrollDelta::Lines(lines) => (
            round_nonzero_scroll(lines.x),
            round_nonzero_scroll(lines.y),
            false,
        ),
        ScrollDelta::Pixels(pixels) => {
            let ratio = WHEEL_MICRO_STEPS_PER_NOTCH / WHEEL_PIXELS_PER_NOTCH;
            (
                round_nonzero_scroll(f32::from(pixels.x) * ratio),
                round_nonzero_scroll(f32::from(pixels.y) * ratio),
                true,
            )
        }
    };
    if delta_x == 0 && delta_y == 0 {
        return None;
    }
    Some(ReliableInputEvent::MouseWheel {
        delta_x,
        delta_y,
        high_resolution,
    })
}

fn round_nonzero_scroll(value: f32) -> i16 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    let clamped = value
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    if clamped == 0 {
        if value.is_sign_positive() { 1 } else { -1 }
    } else {
        clamped
    }
}

pub fn compute_cursor_overlay_bounds(
    geometry: &ViewportGeometry,
    pointer_local: (f32, f32),
    cursor_width: u16,
    cursor_height: u16,
    hotspot_x: u16,
    hotspot_y: u16,
) -> Option<(f32, f32, f32, f32)> {
    if cursor_width == 0 || cursor_height == 0 {
        return None;
    }
    geometry.map_to_normalized(pointer_local.0, pointer_local.1)?;
    compute_cursor_overlay_bounds_at(
        geometry,
        pointer_local,
        cursor_width,
        cursor_height,
        hotspot_x,
        hotspot_y,
    )
}

pub fn compute_cursor_overlay_bounds_at(
    geometry: &ViewportGeometry,
    pointer_local: (f32, f32),
    cursor_width: u16,
    cursor_height: u16,
    hotspot_x: u16,
    hotspot_y: u16,
) -> Option<(f32, f32, f32, f32)> {
    if cursor_width == 0 || cursor_height == 0 {
        return None;
    }
    let (scale_x, scale_y) = geometry.display_scale();
    if scale_x <= 0.0 || scale_y <= 0.0 {
        return None;
    }
    let draw_w = f32::from(cursor_width) * scale_x;
    let draw_h = f32::from(cursor_height) * scale_y;
    let draw_x = pointer_local.0 - f32::from(hotspot_x) * scale_x;
    let draw_y = pointer_local.1 - f32::from(hotspot_y) * scale_y;
    Some((draw_x, draw_y, draw_w, draw_h))
}
