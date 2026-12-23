//! Pure layout logic for kernel-level (KMS) capture: which planes to draw, in which order and
//! where. Kept free of any device access so it is testable everywhere.
//!
//! @author kongweiguang

/// Kind of a hardware plane; the order is the drawing order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum PlaneKind {
    Primary,
    Overlay,
    Cursor,
}

impl PlaneKind {
    /// Converts the value of the kernel's plane `type` property.
    pub const fn from_property(value: u64) -> Self {
        match value {
            1 => Self::Primary,
            2 => Self::Cursor,
            _ => Self::Overlay,
        }
    }
}

/// What one plane currently shows. Two equal snapshots mean that nothing was flipped or moved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaneState {
    pub kind: PlaneKind,
    pub plane_id: u32,
    pub framebuffer_id: u32,
    pub zpos: u64,
    /// Destination on the display in pixels; the cursor may start left of or above it.
    pub dst: (i32, i32, u32, u32),
    /// Source rectangle in the framebuffer, 16.16 fixed point as the kernel reports it.
    pub src: (u32, u32, u32, u32),
}

/// Sorts planes from bottom to top. The kind decides first because some drivers report the same
/// `zpos` for every plane.
pub fn sort_bottom_to_top(planes: &mut [PlaneState]) {
    planes.sort_by_key(|plane| (plane.kind, plane.zpos, plane.plane_id));
}

/// Destination rectangle as fractions of the display: `x, y, width, height`.
pub fn normalized_dst(dst: (i32, i32, u32, u32), display: (u32, u32)) -> [f32; 4] {
    let width = display.0.max(1) as f32;
    let height = display.1.max(1) as f32;
    [
        dst.0 as f32 / width,
        dst.1 as f32 / height,
        dst.2 as f32 / width,
        dst.3 as f32 / height,
    ]
}

/// Source rectangle as fractions of the framebuffer: `x, y, width, height`.
pub fn normalized_src(src: (u32, u32, u32, u32), framebuffer: (u32, u32)) -> [f32; 4] {
    let fixed = |value: u32| value as f32 / 65_536.0;
    let width = framebuffer.0.max(1) as f32;
    let height = framebuffer.1.max(1) as f32;
    [
        fixed(src.0) / width,
        fixed(src.1) / height,
        fixed(src.2) / width,
        fixed(src.3) / height,
    ]
}
