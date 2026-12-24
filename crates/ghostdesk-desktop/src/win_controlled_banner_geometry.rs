//! Pure geometry of the Windows "being controlled" capsule:
//! - DPI conversion, normal and compact rectangles, fixed-point anchor round trips and clamping to a monitor's work area;
//! - the target spot for automatic avoidance (only predefined top or bottom center spots, never coordinates from the remote side).
//!
//! @author kongweiguang

use ghostdesk_ui::{BANNER_EDGE_MARGIN_DIP, banner_logical_size_dip};

use crate::controlled_banner_prefs::{BANNER_ANCHOR_SCALE, ControlledBannerAnchor};

/// Screen rectangle in physical pixels: `x/y` is the top-left corner, `width/height` the size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BannerScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A monitor's work area (`rcWork`, physical pixels).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WorkAreaRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Windows' base DPI at 100% scaling.
pub(crate) const STANDARD_DPI: f64 = 96.0;

/// Converts logical DIPs to non-negative physical pixels at the window's DPI (`dpi == 0` falls back to 96).
fn scale_dip_i64(dip: i32, dpi: u32) -> i64 {
    let effective_dpi = if dpi == 0 { STANDARD_DPI as u32 } else { dpi };
    let scale = f64::from(effective_dpi) / STANDARD_DPI;
    ((f64::from(dip) * scale).round() as i64).max(0)
}

/// Whether a physical point lies in the half-open rectangle `[x, x + width) x [y, y + height)`.
pub(crate) fn point_in_rect(point: (i32, i32), rect: BannerScreenRect) -> bool {
    let px = i64::from(point.0);
    let py = i64::from(point.1);
    let left = i64::from(rect.x);
    let top = i64::from(rect.y);
    let right = left + i64::from(rect.width).max(0);
    let bottom = top + i64::from(rect.height).max(0);
    px >= left && px < right && py >= top && py < bottom
}

/// Whether two rectangles overlap with a positive area, used to tell whether the window has left its old spot.
pub(crate) fn rects_overlap(a: BannerScreenRect, b: BannerScreenRect) -> bool {
    let a_left = i64::from(a.x);
    let a_top = i64::from(a.y);
    let a_right = a_left + i64::from(a.width).max(0);
    let a_bottom = a_top + i64::from(a.height).max(0);
    let b_left = i64::from(b.x);
    let b_top = i64::from(b.y);
    let b_right = b_left + i64::from(b.width).max(0);
    let b_bottom = b_top + i64::from(b.height).max(0);
    a_left < b_right && b_left < a_right && a_top < b_bottom && b_top < a_bottom
}

/// Pure placement: converts the logical size and the bottom margin to physical pixels at the window's DPI,
/// then centers it at the bottom of `work` and clamps it inside; never mixes physical `rcWork` with GPUI's logical DIPs.
pub(crate) fn compute_banner_rect_in_work_area(
    work: WorkAreaRect,
    dpi: u32,
    width_dip: i32,
    height_dip: i32,
    margin_dip: i32,
) -> BannerScreenRect {
    let desired_width = scale_dip_i64(width_dip, dpi).max(1);
    let desired_height = scale_dip_i64(height_dip, dpi).max(1);
    let margin = scale_dip_i64(margin_dip, dpi);
    let work_width = (i64::from(work.right) - i64::from(work.left)).max(1);
    let work_height = (i64::from(work.bottom) - i64::from(work.top)).max(1);
    let width = desired_width.min(work_width);
    let height = desired_height.min(work_height);
    let x = i64::from(work.left) + ((work_width - width) / 2).max(0);
    let y = (i64::from(work.bottom) - margin - height).max(i64::from(work.top));
    BannerScreenRect {
        x: x as i32,
        y: y as i32,
        width: width as i32,
        height: height as i32,
    }
}

/// Derives the fixed-point anchor (`0..=10000`) from the work area and the window rectangle, in `i64` to avoid overflow.
/// If there is no travel (the window is at least as large as the work area) the ratio is `0`.
pub(crate) fn compute_anchor_from_rect(
    work: WorkAreaRect,
    rect: BannerScreenRect,
) -> ControlledBannerAnchor {
    let work_width = (i64::from(work.right) - i64::from(work.left)).max(0);
    let work_height = (i64::from(work.bottom) - i64::from(work.top)).max(0);
    let travel_x = (work_width - i64::from(rect.width).max(0)).max(0);
    let travel_y = (work_height - i64::from(rect.height).max(0)).max(0);
    let ratio = |pos: i64, work_start: i64, travel: i64| -> u16 {
        if travel <= 0 {
            0
        } else {
            let offset = (pos - work_start).clamp(0, travel);
            (((offset as f64 / travel as f64) * f64::from(BANNER_ANCHOR_SCALE)).round() as i64)
                .clamp(0, i64::from(BANNER_ANCHOR_SCALE)) as u16
        }
    };
    ControlledBannerAnchor {
        x_ratio: ratio(i64::from(rect.x), i64::from(work.left), travel_x),
        y_ratio: ratio(i64::from(rect.y), i64::from(work.top), travel_y),
    }
}

/// Computes the final rectangle from the collapsed state and an optional anchor; a missing or invalid anchor means bottom center at `16 DIP`.
/// Collapsing and expanding always keep the original anchor, so repeated toggles never drift.
pub(crate) fn compute_banner_rect_for_anchor(
    work: WorkAreaRect,
    dpi: u32,
    collapsed: bool,
    anchor: Option<ControlledBannerAnchor>,
) -> BannerScreenRect {
    let (width_dip, height_dip) = banner_logical_size_dip(collapsed);
    let Some(valid_anchor) = anchor.filter(|a| a.is_valid()) else {
        return compute_banner_rect_in_work_area(
            work,
            dpi,
            width_dip,
            height_dip,
            BANNER_EDGE_MARGIN_DIP,
        );
    };
    let desired_width = scale_dip_i64(width_dip, dpi).max(1);
    let desired_height = scale_dip_i64(height_dip, dpi).max(1);
    let work_width = (i64::from(work.right) - i64::from(work.left)).max(1);
    let work_height = (i64::from(work.bottom) - i64::from(work.top)).max(1);
    let width = desired_width.min(work_width);
    let height = desired_height.min(work_height);
    let travel_x = (work_width - width).max(0);
    let travel_y = (work_height - height).max(0);
    let scale = f64::from(BANNER_ANCHOR_SCALE);
    let offset_x = ((travel_x as f64 * f64::from(valid_anchor.x_ratio) / scale).round() as i64)
        .clamp(0, travel_x);
    let offset_y = ((travel_y as f64 * f64::from(valid_anchor.y_ratio) / scale).round() as i64)
        .clamp(0, travel_y);
    BannerScreenRect {
        x: (i64::from(work.left) + offset_x) as i32,
        y: (i64::from(work.top) + offset_y) as i32,
        width: width as i32,
        height: height as i32,
    }
}

/// Second step for mixed DPI: after the first move the window's DPI is read again.
/// If it is valid the rectangle is computed again with it, otherwise the first DPI is used, so the size is right across monitors.
pub(crate) fn compute_banner_rect_for_observed_dpi(
    work: WorkAreaRect,
    initial_dpi: u32,
    observed_dpi: u32,
    collapsed: bool,
    anchor: Option<ControlledBannerAnchor>,
) -> BannerScreenRect {
    let effective_dpi = if observed_dpi == 0 {
        initial_dpi
    } else {
        observed_dpi
    };
    compute_banner_rect_for_anchor(work, effective_dpi, collapsed, anchor)
}

/// Computes the target rectangle for automatic avoidance:
/// - only the predefined top or bottom center spot on the other side of the work area (margin `16 DIP`), never a position chosen by remote coordinates;
/// - returns `None` if the work area is too small, the target equals the current spot, or it would still cover the pointer.
pub(crate) fn compute_avoidance_rect(
    work: WorkAreaRect,
    current: BannerScreenRect,
    cursor: (i32, i32),
    dpi: u32,
) -> Option<BannerScreenRect> {
    let work_width = i64::from(work.right) - i64::from(work.left);
    let work_height = i64::from(work.bottom) - i64::from(work.top);
    if work_width <= 0 || work_height <= 0 {
        return None;
    }
    let width = i64::from(current.width).max(1).min(work_width);
    let height = i64::from(current.height).max(1).min(work_height);
    let margin = scale_dip_i64(BANNER_EDGE_MARGIN_DIP, dpi);
    let current_center_y_2 = i64::from(current.y) * 2 + i64::from(current.height);
    let work_center_y_2 = i64::from(work.top) + i64::from(work.bottom);
    let target_y = if current_center_y_2 >= work_center_y_2 {
        // In the lower half of the work area now: dock at the top center, 16 DIP.
        let max_y = (i64::from(work.bottom) - height).max(i64::from(work.top));
        (i64::from(work.top) + margin).min(max_y)
    } else {
        // In the upper half of the work area now: dock at the bottom center, 16 DIP.
        (i64::from(work.bottom) - margin - height).max(i64::from(work.top))
    };
    let target_x = i64::from(work.left) + ((work_width - width) / 2).max(0);
    let candidate = BannerScreenRect {
        x: target_x as i32,
        y: target_y as i32,
        width: width as i32,
        height: height as i32,
    };
    if candidate == current || point_in_rect(cursor, candidate) {
        return None;
    }
    Some(candidate)
}
