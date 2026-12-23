//! @author kongweiguang
#![cfg(target_os = "linux")]

use ghostdesk_media::capture::linux_kms::plan::{
    PlaneKind, PlaneState, normalized_dst, normalized_src, sort_bottom_to_top,
};

fn plane(kind: PlaneKind, plane_id: u32, zpos: u64) -> PlaneState {
    PlaneState {
        kind,
        plane_id,
        framebuffer_id: 1,
        zpos,
        dst: (0, 0, 1, 1),
        src: (0, 0, 1 << 16, 1 << 16),
    }
}

#[test]
fn cursor_is_drawn_last_even_when_the_driver_reports_equal_positions() {
    let mut planes = [
        plane(PlaneKind::from_property(2), 1, 0),
        plane(PlaneKind::from_property(0), 4, 2),
        plane(PlaneKind::from_property(0), 3, 1),
        plane(PlaneKind::from_property(1), 9, 0),
    ];
    sort_bottom_to_top(&mut planes);
    assert_eq!(planes.map(|plane| plane.plane_id), [9, 3, 4, 1]);
}

#[test]
fn rectangles_become_fractions() {
    // A cursor partly outside the top left corner keeps its negative position.
    assert_eq!(
        normalized_dst((-10, 50, 20, 100), (100, 200)),
        [-0.1, 0.25, 0.2, 0.5]
    );
    let src = (0, 50 << 16, 100 << 16, 100 << 16);
    assert_eq!(normalized_src(src, (200, 200)), [0.0, 0.25, 0.5, 0.5]);
}
