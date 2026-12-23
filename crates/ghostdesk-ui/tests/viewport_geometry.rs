//! @author kongweiguang

use ghostdesk_application::ports::media::{DecodedFrame, PixelFormat};
use ghostdesk_ui::{ScaleMode, VideoFrameStore, ViewportGeometry};

#[test]
fn fit_mode_centers_letterboxed_and_pillarboxed_frames() {
    let letterbox = ViewportGeometry::new(1000.0, 1000.0, 1920, 1080, ScaleMode::Fit);
    let (ox, oy, w, h) = letterbox.image_bounds();
    assert!((ox - 0.0).abs() < 0.01);
    assert!((w - 1000.0).abs() < 0.01);
    assert!((h - 562.5).abs() < 0.1);
    assert!((oy - 218.75).abs() < 0.1);
    assert_eq!(letterbox.map_to_remote_pixel(500.0, 100.0), None);
    assert_eq!(letterbox.map_to_normalized(500.0, 100.0), None);

    let pillarbox = ViewportGeometry::new(2560.0, 1080.0, 1920, 1080, ScaleMode::Fit);
    let (pox, poy, pw, ph) = pillarbox.image_bounds();
    assert!((pox - 320.0).abs() < 0.01);
    assert!((poy - 0.0).abs() < 0.01);
    assert!((pw - 1920.0).abs() < 0.01);
    assert!((ph - 1080.0).abs() < 0.01);
    assert_eq!(pillarbox.map_to_remote_pixel(319.9, 540.0), None);
    assert_eq!(pillarbox.map_to_remote_pixel(2240.0, 540.0), None);
    assert_eq!(pillarbox.map_to_remote_pixel(320.0, 0.0), Some((0, 0)));
    assert_eq!(
        pillarbox.map_to_remote_pixel(2239.9, 1079.9),
        Some((1919, 1079))
    );
}

#[test]
fn native_one_to_one_clamps_scroll_and_maps_scrolled_coordinates() {
    let clamped = ViewportGeometry::clamp_native_scroll(1000.0, 600.0, 1920, 1080, (9999.0, -50.0));
    assert_eq!(clamped, (920.0, 0.0));

    let nan_clamped =
        ViewportGeometry::clamp_native_scroll(1000.0, 600.0, 1920, 1080, (f32::NAN, f32::INFINITY));
    assert_eq!(nan_clamped, (0.0, 0.0));

    let scrolled = ViewportGeometry::new(1000.0, 600.0, 1920, 1080, ScaleMode::NativeOneToOne)
        .with_native_scroll((500.0, 200.0));
    assert_eq!(scrolled.map_to_remote_pixel(10.0, 20.0), Some((510, 220)));

    let norm = scrolled.map_to_normalized(10.0, 20.0);
    assert!(norm.is_some());
    if let Some(coord) = norm {
        let (rx, ry) = coord.to_pixel(1920, 1080);
        assert!(rx.abs_diff(510) <= 1);
        assert!(ry.abs_diff(220) <= 1);
    }
}

#[test]
fn invalid_dimensions_and_nan_pointers_are_safely_rejected() {
    let zero_container = ViewportGeometry::new(0.0, 800.0, 1920, 1080, ScaleMode::Fit);
    assert_eq!(zero_container.image_bounds(), (0.0, 0.0, 0.0, 0.0));
    assert_eq!(zero_container.map_to_remote_pixel(10.0, 10.0), None);

    let valid = ViewportGeometry::new(1920.0, 1080.0, 1920, 1080, ScaleMode::Fit);
    assert_eq!(valid.map_to_remote_pixel(f32::NAN, 10.0), None);
    assert_eq!(valid.map_to_remote_pixel(-1.0, 10.0), None);
    assert_eq!(valid.map_to_remote_pixel(1920.0, 10.0), None);
}

#[test]
fn video_frame_store_validates_bgra_stride_and_retires_previous_frames() {
    let mut store = VideoFrameStore::default();

    let invalid_format = DecodedFrame {
        frame_seq: 1,
        capture_timestamp_us: 100,
        decode_time_us: 10,
        width: 4,
        height: 4,
        stride: 16,
        pixel_format: PixelFormat::Nv12,
        data: vec![0u8; 64],
    };
    assert!(store.push_decoded_frame(&invalid_format).is_err());

    let frame1 = DecodedFrame {
        frame_seq: 1,
        capture_timestamp_us: 100,
        decode_time_us: 10,
        width: 4,
        height: 2,
        stride: 24,
        pixel_format: PixelFormat::Bgra8,
        data: vec![0xFF; 48],
    };
    assert!(store.push_decoded_frame(&frame1).is_ok());
    assert_eq!(store.resolution(), (4, 2));
    assert_eq!(store.last_frame_seq(), 1);
    assert_eq!(store.retired_count(), 0);
    store.mark_current_painted();

    let frame2 = DecodedFrame {
        frame_seq: 2,
        capture_timestamp_us: 200,
        decode_time_us: 12,
        width: 8,
        height: 4,
        stride: 32,
        pixel_format: PixelFormat::Bgra8,
        data: vec![0x7F; 128],
    };
    assert!(store.push_decoded_frame(&frame2).is_ok());
    assert_eq!(store.resolution(), (8, 4));
    assert_eq!(store.last_frame_seq(), 2);
    assert_eq!(store.retired_count(), 1);
    store.mark_current_painted();

    let all = store.drain_all();
    assert_eq!(all.len(), 2);
    assert!(store.current_image().is_none());
}

#[test]
fn unrendered_background_frames_never_accumulate_in_retired_queue() {
    let mut store = VideoFrameStore::default();
    for seq in 1..=120u64 {
        let frame = DecodedFrame {
            frame_seq: seq,
            capture_timestamp_us: seq * 7_000,
            decode_time_us: 1_200,
            width: 16,
            height: 8,
            stride: 64,
            pixel_format: PixelFormat::Bgra8,
            data: vec![(seq & 0xFF) as u8; 512],
        };
        assert!(store.push_decoded_frame(&frame).is_ok());
        assert_eq!(store.retired_count(), 0);
    }
    assert_eq!(store.last_frame_seq(), 120);
    assert!(store.drain_all().is_empty());
    assert!(store.current_image().is_none());
}
