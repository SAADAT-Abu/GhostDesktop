//! Full chain loopback verification of real frame software/hardware encode -> decode, and
//! end-to-end `HostMediaRunner` / `ViewerMediaRunner` pipeline tests.
//!
//! @author kongweiguang
#![cfg(feature = "desktop")]

use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{AppError, ShutdownDeadline};
use ghostdesk_domain::{ChromaSubsampling, ColorDepth, VideoCodecKind};
use ghostdesk_media::{
    CaptureOutcome, CapturedFrame, CodecBackendKind, DecoderFactory, DisplayInfo, EncodedFrame,
    EncoderConfig, EncoderFactory, FrameBufferPool, HostMediaConfig, HostMediaRunner, PixelFormat,
    ScreenCapturer, ViewerMediaRunner, probe_local_codecs,
};
use ghostdesk_protocol::{FrameFlags, VideoFrameHeader, WireVideoCodec};

/// Probes at runtime whether a physical GPU adapter that is not a software renderer exists:
/// on Windows, DXGI filters out `DXGI_ADAPTER_FLAG_SOFTWARE` (such as the Microsoft Basic Render
/// Driver of GPU-less CI VMs),
/// avoiding false crash reports in hardware encode/decode tests when only software/virtual MFTs are
/// registered; on non-Windows platforms `probe_local_codecs()` decides.
#[cfg(windows)]
fn has_physical_gpu_adapter() -> bool {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
    };

    // SAFETY: read-only enumeration of the system's display adapters through DXGI, checking the
    // hardware flag bits.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return false;
        };
        let mut idx = 0u32;
        loop {
            let adapter = match factory.EnumAdapters1(idx) {
                Ok(adapter) => adapter,
                Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => break,
            };
            idx += 1;
            if let Ok(desc) = adapter.GetDesc1()
                && (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) == 0
            {
                return true;
            }
        }
    }
    false
}

/// On non-Windows platforms `probe_local_codecs()` reflects local hardware codec availability
/// faithfully, with no DXGI adapter probing needed.
#[cfg(not(windows))]
fn has_physical_gpu_adapter() -> bool {
    true
}

/// Generates BGRA8 synthetic test frames with a moving bright block, for checking color and
/// resolution are restored correctly after real encoding and decoding.
fn make_synthetic_frame(width: u32, height: u32, frame_idx: u32) -> CapturedFrame {
    let stride = width * 4;
    let mut data = vec![0u8; (stride as usize) * (height as usize)];
    let shift = (frame_idx * 16) % width;
    for y in 0..height {
        for x in 0..width {
            let off = (y * stride + x * 4) as usize;
            let in_patch =
                x >= shift && x < (shift + 64).min(width) && y >= 32 && y < 128.min(height);
            let (b, g, r) = if in_patch {
                (30, 220, 40)
            } else if x < width / 2 {
                (210, 50, 40)
            } else {
                (40, 60, 210)
            };
            data[off] = b;
            data[off + 1] = g;
            data[off + 2] = r;
            data[off + 3] = 255;
        }
    }
    CapturedFrame {
        display_id: 0,
        width,
        height,
        stride,
        pixel_format: PixelFormat::Bgra8,
        capture_timestamp_us: u64::from(frame_idx) * 16_667,
        dirty_rects: Vec::new(),
        data,
        cursor: None,
    }
}

/// Samples the mean dominant color of the left and right halves of a decoded frame, verifying the
/// chroma channels have no red/blue swap or all-black corruption.
fn assert_left_blue_right_red(bgra: &[u8], width: u32, height: u32, stride: u32) {
    let sample_y = (height * 3 / 4) as usize;
    let left_x = (width / 4) as usize;
    let right_x = (width * 3 / 4) as usize;
    let left_off = sample_y * (stride as usize) + left_x * 4;
    let right_off = sample_y * (stride as usize) + right_x * 4;
    let (lb, _lg, lr) = (bgra[left_off], bgra[left_off + 1], bgra[left_off + 2]);
    let (rb, _rg, rr) = (bgra[right_off], bgra[right_off + 1], bgra[right_off + 2]);

    assert!(
        lb > lr.saturating_add(60),
        "left region should be bluish rather than red/blue swapped: B={lb}, R={lr}"
    );
    assert!(
        rr > rb.saturating_add(60),
        "right region should be reddish rather than red/blue swapped: B={rb}, R={rr}"
    );
}

/// Verifies OpenH264 software encode -> OpenH264 software decode full frame loopback, forced IDR
/// and hot reconfiguration.
#[test]
fn openh264_software_encode_decode_loopback() {
    let width = 320u32;
    let height = 192u32;
    let cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 2_500,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };

    let (enc_backend, mut encoder) =
        EncoderFactory::create(VideoCodecKind::H264, cfg.clone(), false)
            .expect("OpenH264 encoder must initialize");
    let (dec_backend, mut decoder) = DecoderFactory::create(VideoCodecKind::H264, false)
        .expect("OpenH264 decoder must initialize");
    assert_eq!(enc_backend, CodecBackendKind::OpenH264Software);
    assert_eq!(dec_backend, CodecBackendKind::OpenH264Software);
    assert!(!encoder.is_hardware());
    assert!(!decoder.is_hardware());

    let mut packet_buf = Vec::new();
    let mut decoded_count = 0usize;
    for idx in 0..6u32 {
        if idx == 3 {
            encoder.request_keyframe();
        }
        let frame = make_synthetic_frame(width, height, idx);
        let meta = encoder
            .encode(&frame, &mut packet_buf)
            .expect("OpenH264 encode must succeed");
        assert!(
            !packet_buf.is_empty(),
            "encoded output for frame {idx} must not be empty"
        );
        if idx == 0 || idx == 3 {
            assert!(
                meta.is_keyframe,
                "first frame and frame {idx} after requesting IDR must be keyframes"
            );
        }

        let header = VideoFrameHeader::new(
            u64::from(idx + 1),
            frame.capture_timestamp_us,
            0,
            WireVideoCodec::H264,
            FrameFlags::empty(),
            packet_buf.len() as u32,
        );
        let encoded = EncodedFrame {
            header,
            payload: packet_buf.clone(),
        };
        if let Some(decoded) = decoder
            .decode(&encoded)
            .expect("OpenH264 decode must succeed")
        {
            assert_eq!(decoded.width, width);
            assert_eq!(decoded.height, height);
            assert_eq!(decoded.pixel_format, PixelFormat::Bgra8);
            assert_left_blue_right_red(
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
            decoded_count += 1;
        }
    }
    assert!(
        decoded_count >= 4,
        "should successfully decode at least 4 frames, got {decoded_count}"
    );

    // Verifies that hot reconfiguring bitrate/frame rate and flushing the decoder immediately
    // triggers a rebuild and outputs a keyframe (pure bitrate changes are debounced within 2s).
    let mut updated = cfg;
    updated.bitrate_kbps = 4_000;
    updated.target_fps = 30;
    encoder
        .reconfigure(&updated)
        .expect("OpenH264 reconfigure must succeed");
    decoder.flush();
    let frame = make_synthetic_frame(width, height, 10);
    let meta = encoder
        .encode(&frame, &mut packet_buf)
        .expect("reconfigured encode must succeed");
    assert!(
        meta.is_keyframe,
        "first frame after reconfigure should be a keyframe"
    );
}

/// Verifies real hardware H.264 encode -> hardware/software decode loopback on Windows hosts with a
/// hardware MFT.
#[test]
fn hardware_h264_encode_decode_loopback_when_available() {
    let report = probe_local_codecs();
    let has_h264_hw_enc = report
        .best_encoder(VideoCodecKind::H264)
        .is_some_and(|d| d.is_hardware);
    if !has_physical_gpu_adapter() || !has_h264_hw_enc {
        eprintln!(
            "skip: no physical GPU or H.264 hardware encoder in current environment, skipping hardware H.264 encode/decode loopback test"
        );
        return;
    }

    let width = 640u32;
    let height = 360u32;
    let cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 4_000,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };

    let (enc_backend, mut encoder) =
        EncoderFactory::create(VideoCodecKind::H264, cfg.clone(), true)
            .expect("H.264 encoder creation must succeed");
    if !encoder.is_hardware() {
        eprintln!(
            "skip: local H.264 hardware encoding did not activate and gracefully fell back to {enc_backend:?}, skipping hardware loopback assertions"
        );
        return;
    }
    let (dec_backend, mut decoder) = DecoderFactory::create(VideoCodecKind::H264, true)
        .expect("H.264 decoder creation must succeed");
    println!("HW H.264 Loopback: enc={enc_backend:?}, dec={dec_backend:?}");

    let mut packet_buf = Vec::new();
    let mut encoded_packets = 0usize;
    let mut decoded_frames = 0usize;

    for idx in 0..10u32 {
        if idx == 5 {
            encoder.request_keyframe();
        }
        let frame = make_synthetic_frame(width, height, idx);
        let meta = encoder
            .encode(&frame, &mut packet_buf)
            .expect("hardware H.264 encode must succeed");
        if packet_buf.is_empty() {
            continue;
        }
        encoded_packets += 1;
        let flags = if meta.is_keyframe {
            FrameFlags::empty().with(FrameFlags::KEY_FRAME)
        } else {
            FrameFlags::empty()
        };
        let encoded = EncodedFrame {
            header: VideoFrameHeader::new(
                u64::from(idx + 1),
                frame.capture_timestamp_us,
                0,
                WireVideoCodec::H264,
                flags,
                packet_buf.len() as u32,
            ),
            payload: packet_buf.clone(),
        };
        if let Some(decoded) = decoder.decode(&encoded).expect("H.264 decode must succeed") {
            assert_eq!(decoded.width, width);
            assert_eq!(decoded.height, height);
            assert_left_blue_right_red(
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
            decoded_frames += 1;
        }
    }

    assert!(
        encoded_packets >= 6,
        "hardware H.264 should produce a valid bitstream"
    );
    assert!(
        decoded_frames >= 3,
        "hardware H.264 loopback should decode at least 3 frames, got {decoded_frames}"
    );

    // Verifies dynamic bitrate hot updates do not crash.
    let mut updated = cfg;
    updated.bitrate_kbps = 8_000;
    encoder
        .reconfigure(&updated)
        .expect("hardware H.264 dynamic bitrate reconfigure must succeed");
}

/// Verifies real hardware HEVC encode -> hardware HEVC decode loopback on Windows hosts with an
/// HEVC hardware MFT.
#[test]
fn hardware_hevc_encode_decode_loopback_when_available() {
    let report = probe_local_codecs();
    let has_hevc_enc = report
        .best_encoder(VideoCodecKind::Hevc)
        .is_some_and(|d| d.is_hardware);
    let has_hevc_dec = report
        .best_decoder(VideoCodecKind::Hevc)
        .is_some_and(|d| d.is_hardware);
    if !has_physical_gpu_adapter() || !has_hevc_enc || !has_hevc_dec {
        eprintln!(
            "skip: no physical GPU or missing HEVC hardware codec in current environment (enc={has_hevc_enc}, dec={has_hevc_dec}), skipping hardware HEVC encode/decode loopback test"
        );
        return;
    }

    let width = 640u32;
    let height = 360u32;
    let cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 4_000,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };

    let (enc_backend, mut encoder) = EncoderFactory::create(VideoCodecKind::Hevc, cfg, true)
        .expect("hardware HEVC encoder must initialize when probed");
    let (dec_backend, mut decoder) = DecoderFactory::create(VideoCodecKind::Hevc, true)
        .expect("hardware HEVC decoder must initialize when probed");
    println!("HW HEVC Loopback: enc={enc_backend:?}, dec={dec_backend:?}");

    let mut packet_buf = Vec::new();
    let mut decoded_frames = 0usize;
    for idx in 0..10u32 {
        let frame = make_synthetic_frame(width, height, idx);
        let meta = encoder
            .encode(&frame, &mut packet_buf)
            .expect("hardware HEVC encode must succeed");
        if packet_buf.is_empty() {
            continue;
        }
        let flags = if meta.is_keyframe {
            FrameFlags::empty().with(FrameFlags::KEY_FRAME)
        } else {
            FrameFlags::empty()
        };
        let encoded = EncodedFrame {
            header: VideoFrameHeader::new(
                u64::from(idx + 1),
                frame.capture_timestamp_us,
                0,
                WireVideoCodec::Hevc,
                flags,
                packet_buf.len() as u32,
            ),
            payload: packet_buf.clone(),
        };
        if let Some(decoded) = decoder
            .decode(&encoded)
            .expect("hardware HEVC decode must succeed")
        {
            assert_eq!(decoded.width, width);
            assert_eq!(decoded.height, height);
            assert_left_blue_right_red(
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
            decoded_frames += 1;
        }
    }
    assert!(
        decoded_frames >= 3,
        "hardware HEVC loopback should decode at least 3 frames, got {decoded_frames}"
    );
}

/// In-memory synthetic test capturer: first produces several changing frames, then outputs
/// `Unchanged` to verify 0fps power saving on still pictures.
struct SyntheticCapturer {
    width: u32,
    height: u32,
    emitted: Arc<AtomicU32>,
    max_frames: u32,
}

impl ScreenCapturer for SyntheticCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Synthetic-Display-0".to_owned(),
            model_name: None,
            width: self.width,
            height: self.height,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        let idx = self.emitted.fetch_add(1, Ordering::Relaxed);
        if idx < self.max_frames {
            Ok(CaptureOutcome::Frame(make_synthetic_frame(
                self.width,
                self.height,
                idx,
            )))
        } else {
            std::thread::sleep(Duration::from_millis(u64::from(timeout_ms.min(5))));
            Ok(CaptureOutcome::Unchanged)
        }
    }
}

/// Verifies zero-blocking cooperation and bounded graceful exit of the separate high priority OS
/// threads of `HostMediaRunner` and `ViewerMediaRunner`.
#[test]
fn host_and_viewer_media_runners_loopback_and_clean_shutdown() {
    let width = 320u32;
    let height = 192u32;
    let pool = FrameBufferPool::with_prewarm(4, 2, (width * height * 4) as usize);
    let capturer = Box::new(SyntheticCapturer {
        width,
        height,
        emitted: Arc::new(AtomicU32::new(0)),
        max_frames: 12,
    });
    let cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 2_000,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };
    let (_, encoder) = EncoderFactory::create(VideoCodecKind::H264, cfg, false)
        .expect("pipeline OpenH264 encoder");
    let (_, decoder) =
        DecoderFactory::create(VideoCodecKind::H264, false).expect("pipeline OpenH264 decoder");

    let mut host = HostMediaRunner::spawn(
        capturer,
        encoder,
        HostMediaConfig {
            target_fps: 120,
            capture_timeout_ms: 5,
            ..HostMediaConfig::default()
        },
        Some(pool.clone()),
    )
    .expect("spawn HostMediaRunner");
    let mut viewer =
        ViewerMediaRunner::spawn(decoder, 8, Some(pool)).expect("spawn ViewerMediaRunner");

    let slot = viewer.latest_frame_slot();
    let mut forwarded = 0usize;
    let mut observed_frames = 0usize;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);

    while std::time::Instant::now() < deadline
        && (viewer.stats().decoded_frames < 4 || observed_frames == 0)
    {
        if let Ok(encoded) = host
            .encoded_receiver()
            .recv_timeout(Duration::from_millis(10))
            && viewer.try_submit_encoded(encoded)
        {
            forwarded += 1;
        }
        if let Some(decoded) = slot.take_latest() {
            assert_eq!(decoded.width, width);
            assert_eq!(decoded.height, height);
            assert_left_blue_right_red(
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
            observed_frames += 1;
        }
    }

    let viewer_stats = viewer.stats();
    assert!(
        forwarded >= 4,
        "should forward at least 4 encoded packets, got {forwarded}"
    );
    assert!(
        viewer_stats.decoded_frames >= 4,
        "viewer decode thread should decode at least 4 frames, got {}",
        viewer_stats.decoded_frames
    );
    assert!(
        observed_frames >= 1,
        "viewer latest frame slot should deliver at least 1 valid frame"
    );
    assert!(host.stats().unchanged_polls > 0 || host.stats().encoded_frames >= 4);

    let shutdown_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
    host.shutdown(shutdown_deadline)
        .expect("HostMediaRunner must shut down cleanly within deadline");
    viewer
        .shutdown(shutdown_deadline)
        .expect("ViewerMediaRunner must shut down cleanly within deadline");
    assert!(slot.is_closed());
}

/// Cross-thread hardware regression test: creates real hardware H.264 codecs on the main thread and
/// hands them to a separate worker OS thread to run and drop,
/// verifying per-thread paired COM initialization and the last-position drop order of `_runtime`
/// give zero crashes and zero leaks.
#[test]
fn hardware_runners_cross_thread_move_and_shutdown_cleanly() {
    let report = probe_local_codecs();
    let has_h264_hw_enc = report
        .best_encoder(VideoCodecKind::H264)
        .is_some_and(|d| d.is_hardware);
    let has_h264_hw_dec = report
        .best_decoder(VideoCodecKind::H264)
        .is_some_and(|d| d.is_hardware);
    if !has_physical_gpu_adapter() || !has_h264_hw_enc || !has_h264_hw_dec {
        eprintln!(
            "skip: no physical GPU or missing H.264 hardware codec in current environment (enc={has_h264_hw_enc}, dec={has_h264_hw_dec}), skipping cross-thread hardware media pipeline regression test"
        );
        return;
    }

    let width = 640u32;
    let height = 360u32;
    let pool = FrameBufferPool::with_prewarm(4, 2, (width * height * 4) as usize);
    let capturer = Box::new(SyntheticCapturer {
        width,
        height,
        emitted: Arc::new(AtomicU32::new(0)),
        max_frames: 24,
    });
    let cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 4_000,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };
    let (_, encoder) = EncoderFactory::create(VideoCodecKind::H264, cfg, true)
        .expect("cross-thread HW H.264 encoder");
    let (_, decoder) =
        DecoderFactory::create(VideoCodecKind::H264, true).expect("cross-thread HW H.264 decoder");
    if !encoder.is_hardware() || !decoder.is_hardware() {
        eprintln!(
            "skip: cross-thread H.264 codec fell back to software path (enc_hw={}, dec_hw={}), skipping hardware pipeline assertions",
            encoder.is_hardware(),
            decoder.is_hardware()
        );
        return;
    }

    let mut host = HostMediaRunner::spawn(
        capturer,
        encoder,
        HostMediaConfig {
            target_fps: 60,
            capture_timeout_ms: 5,
            ..HostMediaConfig::default()
        },
        Some(pool.clone()),
    )
    .expect("spawn HW HostMediaRunner");
    let mut viewer =
        ViewerMediaRunner::spawn(decoder, 8, Some(pool)).expect("spawn HW ViewerMediaRunner");

    let slot = viewer.latest_frame_slot();
    let mut observed_frames = 0usize;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline
        && (viewer.stats().decoded_frames < 3 || observed_frames == 0)
    {
        if let Ok(encoded) = host
            .encoded_receiver()
            .recv_timeout(Duration::from_millis(10))
        {
            let _ = viewer.try_submit_encoded(encoded);
        }
        if let Some(decoded) = slot.take_latest() {
            assert_eq!(decoded.width, width);
            assert_eq!(decoded.height, height);
            assert_left_blue_right_red(
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
            observed_frames += 1;
        }
    }
    let viewer_stats = viewer.stats();
    assert!(
        viewer_stats.decoded_frames >= 3,
        "cross-thread hardware pipeline should decode at least 3 frames, got {}",
        viewer_stats.decoded_frames
    );
    assert!(
        observed_frames >= 1,
        "cross-thread hardware latest frame slot should deliver at least 1 valid frame"
    );

    let shutdown_deadline = ShutdownDeadline::from_timeout(Duration::from_secs(2));
    host.shutdown(shutdown_deadline)
        .expect("HW HostMediaRunner must shut down cleanly");
    viewer
        .shutdown(shutdown_deadline)
        .expect("HW ViewerMediaRunner must shut down cleanly");
}

/// Generates 1080p high contrast BGRA8 synthetic frames simulating a real desktop IDE/document
/// interface (with a sidebar, title bar, realistic multi-line code blocks and scroll offsets),
/// for regression tests of real hardware encode -> hardware decode quality (PSNR) and dynamic
/// bitrate hot reconfiguration.
fn make_desktop_text_frame(width: u32, height: u32, scroll_y: u32) -> CapturedFrame {
    let stride = width * 4;
    let mut data = vec![0u8; (stride as usize) * (height as usize)];
    for y in 0..height {
        let vy = y.wrapping_add(scroll_y);
        let line_idx = vy / 28;
        let row_in_line = vy % 28;
        // Each line has 14px character height with left indentation varying by line number,
        // simulating real code/document layout (not a full-screen 1px Nyquist checkerboard).
        let line_indent = 280 + ((line_idx * 37) % 5) * 24;
        let line_end = (line_indent + 320 + ((line_idx * 173) % 700)).min(width - 80);
        let is_text_band = (6..20).contains(&row_in_line) && (line_idx % 5 != 4);
        for x in 0..width {
            let off = (y * stride + x * 4) as usize;
            let (b, g, r) = if y < 44 {
                // Top title bar
                (44, 40, 38)
            } else if x < 240 {
                // Left navigation bar and 2px divider
                if x >= 238 {
                    (66, 62, 60)
                } else if (vy % 36) >= 10
                    && (vy % 36) < 22
                    && (24..168).contains(&x)
                    && ((x / 10) % 4 != 3)
                {
                    (210, 212, 216)
                } else {
                    (34, 30, 28)
                }
            } else if is_text_band && x >= line_indent && x < line_end {
                // 2px thick glyph strokes + word spacing, close to the distribution of real crisp
                // text at 1080p
                let char_cell = (x - line_indent) % 12;
                let word_gap = ((x - line_indent) / 12) % 7 == 6;
                let glyph_stroke = !word_gap
                    && (char_cell < 2
                        || (char_cell < 8 && (row_in_line == 6 || row_in_line == 12))
                        || ((char_cell == 6 || char_cell == 7) && row_in_line >= 12));
                if glyph_stroke {
                    (236, 234, 228)
                } else {
                    (24, 22, 20)
                }
            } else {
                // Dark editor background
                (24, 22, 20)
            };
            data[off] = b;
            data[off + 1] = g;
            data[off + 2] = r;
            data[off + 3] = 255;
        }
    }
    CapturedFrame {
        display_id: 0,
        width,
        height,
        stride,
        pixel_format: PixelFormat::Bgra8,
        capture_timestamp_us: u64::from(scroll_y) * 16_667,
        dirty_rects: Vec::new(),
        data,
        cursor: None,
    }
}

/// Computes the luma (BT.709 Y) peak signal-to-noise ratio PSNR (dB) of two same-size BGRA8 images,
/// quantifying picture sharpness and detail restoration.
fn compute_luma_psnr_db(src: &[u8], dst: &[u8], width: u32, height: u32, dst_stride: u32) -> f64 {
    let mut mse_sum = 0.0f64;
    let total_pixels = f64::from(width) * f64::from(height);
    let src_stride = (width * 4) as usize;
    let dst_stride = dst_stride as usize;
    for y in 0..height as usize {
        let srow = &src[y * src_stride..(y + 1) * src_stride];
        let drow = &dst[y * dst_stride..y * dst_stride + src_stride];
        for x in 0..width as usize {
            let o = x * 4;
            let sy = 0.0722 * f64::from(srow[o])
                + 0.7152 * f64::from(srow[o + 1])
                + 0.2126 * f64::from(srow[o + 2]);
            let dy = 0.0722 * f64::from(drow[o])
                + 0.7152 * f64::from(drow[o + 1])
                + 0.2126 * f64::from(drow[o + 2]);
            let diff = sy - dy;
            mse_sum += diff * diff;
        }
    }
    let mse = mse_sum / total_pixels;
    if mse <= 1e-9 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}

/// Real hardware regression and sharpness baseline: on a physical GPU (RTX 5080 and so on), uses
/// 1080p high contrast thin text desktop frames to verify
/// the high PSNR sharpness of HEVC VBR + Spatial AQ + Two-Pass + AutoProcessingMode(false) and that
/// dynamic bitrate/frame rate hot reconfiguration takes effect.
#[test]
fn hardware_hevc_desktop_clarity_psnr_and_dynamic_reconfigure_when_available() {
    let report = probe_local_codecs();
    let has_hevc_hw = report
        .best_encoder(VideoCodecKind::Hevc)
        .is_some_and(|d| d.is_hardware)
        && report
            .best_decoder(VideoCodecKind::Hevc)
            .is_some_and(|d| d.is_hardware);
    if !has_physical_gpu_adapter() || !has_hevc_hw {
        eprintln!(
            "skip: no physical GPU or HEVC hardware codec in current environment, skipping 1080p sharpness and hot-reconfigure test"
        );
        return;
    }

    let width = 1920u32;
    let height = 1080u32;
    let mut cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 20_000,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };
    let (enc_backend, mut encoder) =
        EncoderFactory::create(VideoCodecKind::Hevc, cfg.clone(), true)
            .expect("HEVC encoder creation must succeed");
    if !encoder.is_hardware() {
        return;
    }
    let (dec_backend, mut decoder) = DecoderFactory::create(VideoCodecKind::Hevc, true)
        .expect("HEVC decoder creation must succeed");

    let mut packet_buf = Vec::with_capacity(512 * 1024);
    let mut idr_psnr = 0.0f64;
    let mut steady_psnr = 0.0f64;

    // 1) 20 Mbps LAN high contrast thin text scrolling + still convergence test: verifies both IDR
    //    and P frames keep high PSNR sharpness.
    for idx in 0..8u32 {
        let scroll = if idx < 4 { idx * 12 } else { 36 };
        let frame = make_desktop_text_frame(width, height, scroll);
        let meta = encoder
            .encode(&frame, &mut packet_buf)
            .expect("1080p desktop HEVC encode must succeed");
        let flags = if meta.is_keyframe {
            FrameFlags::empty()
                .with(FrameFlags::KEY_FRAME)
                .with(FrameFlags::END_OF_ACCESS_UNIT)
        } else {
            FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT)
        };
        let encoded = EncodedFrame {
            header: VideoFrameHeader::new(
                u64::from(idx + 1),
                frame.capture_timestamp_us,
                0,
                WireVideoCodec::Hevc,
                flags,
                packet_buf.len() as u32,
            ),
            payload: packet_buf.clone(),
        };
        if let Some(decoded) = decoder
            .decode(&encoded)
            .expect("1080p desktop HEVC decode must succeed")
        {
            let psnr = compute_luma_psnr_db(
                &frame.data,
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
            println!(
                "  frame[{idx}] kf={} bytes={} psnr={psnr:.2}dB",
                meta.is_keyframe,
                packet_buf.len()
            );
            if idx == 0 {
                idr_psnr = psnr;
            }
            steady_psnr = psnr;
        } else {
            println!(
                "  frame[{idx}] kf={} bytes={} (decoder buffered)",
                meta.is_keyframe,
                packet_buf.len()
            );
        }
    }

    println!(
        "[CLARITY] 1080p HEVC ({enc_backend:?} -> {dec_backend:?}) @ 20Mbps: IDR_PSNR={idr_psnr:.2}dB, Steady_PSNR={steady_psnr:.2}dB"
    );
    assert!(
        idr_psnr >= 28.0 && steady_psnr >= 45.0,
        "1080p 20Mbps desktop fine text should reach high sharpness (>=45dB) after convergence: IDR={idr_psnr:.2}dB, Steady={steady_psnr:.2}dB"
    );

    // 2) Dynamic hot reconfiguration of bitrate and frame rate (20M/60 -> 4M/30 -> 30M/60): every
    //    hot reconfiguration must take effect and keep producing a decodable bitstream.
    //    Note: Apple Silicon VideoToolbox HEVC is nearly lossless on two-color synthetic desktop
    //    scrolling at 4Mbps already (>50dB, using only ~1KB/frame),
    //    so `high_bytes > low_bytes` is only asserted on non-VideoToolbox backends, while all
    //    platforms uniformly assert a two-phase encode/decode loop with no dropped frames and high
    //    sharpness.
    let mut low_bytes = 0usize;
    cfg.bitrate_kbps = 4_000;
    cfg.target_fps = 30;
    encoder
        .reconfigure(&cfg)
        .expect("HW encoder hot reconfigure 20M/60 -> 4M/30 must succeed");
    for idx in 0..6u32 {
        let frame = make_desktop_text_frame(width, height, 60 + idx * 18);
        let meta = encoder
            .encode(&frame, &mut packet_buf)
            .expect("4M/30 encode must succeed");
        low_bytes += packet_buf.len();
        let flags = if meta.is_keyframe {
            FrameFlags::empty()
                .with(FrameFlags::KEY_FRAME)
                .with(FrameFlags::END_OF_ACCESS_UNIT)
        } else {
            FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT)
        };
        let encoded = EncodedFrame {
            header: VideoFrameHeader::new(
                u64::from(9 + idx),
                frame.capture_timestamp_us,
                0,
                WireVideoCodec::Hevc,
                flags,
                packet_buf.len() as u32,
            ),
            payload: packet_buf.clone(),
        };
        let _ = decoder
            .decode(&encoded)
            .expect("4M/30 reconfigured frame decode must succeed");
    }

    let mut high_bytes = 0usize;
    let mut high_psnr = 0.0f64;
    cfg.bitrate_kbps = 30_000;
    cfg.target_fps = 60;
    encoder
        .reconfigure(&cfg)
        .expect("HW encoder hot reconfigure 4M/30 -> 30M/60 must succeed");
    for idx in 0..6u32 {
        let frame = make_desktop_text_frame(width, height, 200 + idx * 18);
        let meta = encoder
            .encode(&frame, &mut packet_buf)
            .expect("30M/60 encode must succeed");
        high_bytes += packet_buf.len();
        let flags = if meta.is_keyframe {
            FrameFlags::empty()
                .with(FrameFlags::KEY_FRAME)
                .with(FrameFlags::END_OF_ACCESS_UNIT)
        } else {
            FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT)
        };
        let encoded = EncodedFrame {
            header: VideoFrameHeader::new(
                u64::from(15 + idx),
                frame.capture_timestamp_us,
                0,
                WireVideoCodec::Hevc,
                flags,
                packet_buf.len() as u32,
            ),
            payload: packet_buf.clone(),
        };
        if let Some(decoded) = decoder
            .decode(&encoded)
            .expect("30M/60 reconfigured frame decode must succeed")
        {
            high_psnr = compute_luma_psnr_db(
                &frame.data,
                &decoded.data,
                decoded.width,
                decoded.height,
                decoded.stride,
            );
        }
    }

    println!(
        "[RECONFIGURE] 6-frame scroll payload ({enc_backend:?}): 4Mbps/30fps={low_bytes}B vs 30Mbps/60fps={high_bytes}B, high_psnr={high_psnr:.2}dB"
    );
    assert!(
        low_bytes > 0 && high_bytes > 0,
        "both hot-reconfigure phases must keep producing valid bitstreams: low={low_bytes}B, high={high_bytes}B"
    );
    assert!(
        high_psnr >= 40.0,
        "image should maintain high sharpness (>=40dB) after hot-reconfiguring bitrate up to 30Mbps: high_psnr={high_psnr:.2}dB"
    );
    if enc_backend != ghostdesk_media::CodecBackendKind::VideoToolbox {
        assert!(
            high_bytes > low_bytes,
            "scrolling bitstream after raising bitrate to 30Mbps should be significantly higher than 4Mbps, confirming hot-reconfigure took effect: low={low_bytes}B, high={high_bytes}B"
        );
    }
}

/// Static desktop regression capturer: emits only 1 frame then keeps returning `Unchanged`,
/// producing one cursor update through `take_pending_cursor` while still.
struct StaticDesktopCapturer {
    width: u32,
    height: u32,
    emitted: bool,
    pending_cursor: Option<ghostdesk_application::ports::media::CursorInfo>,
}

impl ScreenCapturer for StaticDesktopCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Static-Display".to_owned(),
            model_name: None,
            width: self.width,
            height: self.height,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: true,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        if !self.emitted {
            self.emitted = true;
            return Ok(CaptureOutcome::Frame(make_synthetic_frame(
                self.width,
                self.height,
                0,
            )));
        }
        std::thread::sleep(Duration::from_millis(u64::from(timeout_ms.min(5))));
        Ok(CaptureOutcome::Unchanged)
    }

    fn take_pending_cursor(&mut self) -> Option<ghostdesk_application::ports::media::CursorInfo> {
        if self.emitted {
            self.pending_cursor.take()
        } else {
            None
        }
    }
}

/// Regression test:
/// 1) on a static desktop (continuous `CaptureOutcome::Unchanged`) cursor shape changes are still
///    delivered immediately;
/// 2) after still convergence enters the still keepalive state, receiving `request_idr()` must
///    immediately reuse the cached still frame to re-encode an IDR keyframe, never freezing
///    permanently;
/// 3) when rebuilding `HostMediaRunner` with the old instance's `next_frame_seq()` passed in, the
///    new instance's first frame sequence increases strictly monotonically without going backwards.
#[test]
fn host_runner_reencodes_idr_delivers_cursor_on_static_desktop_and_keeps_seq_monotonic() {
    let width = 320u32;
    let height = 192u32;
    let cfg = EncoderConfig {
        width,
        height,
        target_fps: 60,
        bitrate_kbps: 2_000,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        intra_refresh: false,
    };
    let (_, encoder) = EncoderFactory::create(VideoCodecKind::H264, cfg.clone(), false)
        .expect("static desktop OpenH264 encoder");
    let capturer = Box::new(StaticDesktopCapturer {
        width,
        height,
        emitted: false,
        pending_cursor: Some(ghostdesk_application::ports::media::CursorInfo {
            visible: true,
            x: 120,
            y: 80,
            shape_update: Some(ghostdesk_protocol::CursorShapeUpdate {
                shape_id: 0x1234_5678,
                visible: true,
                width: 2,
                height: 2,
                hotspot_x: 1,
                hotspot_y: 1,
                rgba_pixels: vec![255; 16],
            }),
        }),
    });

    let mut host = HostMediaRunner::spawn(
        capturer,
        encoder,
        HostMediaConfig {
            target_fps: 60,
            capture_timeout_ms: 5,
            ..HostMediaConfig::default()
        },
        None,
    )
    .expect("spawn static HostMediaRunner");

    // 1) Verifies pending cursor deltas on a still picture are delivered immediately through the
    //    `Unchanged` branch.
    let cursor = host
        .cursor_receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("cursor-only change on a static screen must be delivered via cursor_receiver");
    assert_eq!((cursor.x, cursor.y), (120, 80));

    // 2) Drains the first frame and still refinement frames until the pipeline enters still
    //    refinement convergence/the static keepalive state.
    let mut last_seq = 0u64;
    let mut saw_initial_kf = false;
    let drain_deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut quiet_polls = 0u32;
    while std::time::Instant::now() < drain_deadline && quiet_polls < 10 {
        match host
            .encoded_receiver()
            .recv_timeout(Duration::from_millis(30))
        {
            Ok(pkt) => {
                if pkt.header.frame_flags().is_ok_and(FrameFlags::is_key_frame) {
                    saw_initial_kf = true;
                }
                last_seq = pkt.header.frame_seq;
                quiet_polls = 0;
            }
            Err(_) => {
                if saw_initial_kf {
                    quiet_polls += 1;
                }
            }
        }
    }
    assert!(
        saw_initial_kf && last_seq >= 1,
        "should emit initial keyframe first"
    );

    // 3) Now the desktop is completely still (the capturer only ever returns Unchanged), so sending
    //    request_idr() must emit a new IDR immediately!
    //    Note: on heavily loaded CI (such as a macOS Runner), in-flight refinement P frames or
    //    750ms static keepalive pulse P frames (KeepalivePFrame) may already be queued just before
    //    request_idr() is sent, so monotonically increasing sequences are checked continuously
    //    within the timeout window
    //    until the resent IDR frame with the KEY_FRAME flag arrives.
    let seq_before_idr = last_seq;
    host.request_idr();
    let idr_deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut recovery_idr = None;
    while let Some(remaining) = idr_deadline.checked_duration_since(std::time::Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        match host.encoded_receiver().recv_timeout(remaining) {
            Ok(pkt) => {
                assert!(
                    pkt.header.frame_seq > last_seq,
                    "static desktop re-encode/keepalive output frame sequence must strictly increase (got {} <= {})",
                    pkt.header.frame_seq,
                    last_seq
                );
                last_seq = pkt.header.frame_seq;
                if pkt.header.frame_flags().is_ok_and(FrameFlags::is_key_frame) {
                    recovery_idr = Some(pkt);
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let recovery_idr = recovery_idr.expect(
        "static desktop receiving request_idr must immediately re-encode and emit a keyframe with KEY_FRAME flag instead of stalling forever",
    );
    assert!(
        recovery_idr.header.frame_seq > seq_before_idr,
        "supplemental IDR frame sequence number must strictly increase"
    );

    let carry_seq = host.next_frame_seq();
    assert!(
        carry_seq > recovery_idr.header.frame_seq,
        "next_frame_seq ({carry_seq}) should be greater than latest sent frame seq ({})",
        recovery_idr.header.frame_seq
    );
    host.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .expect("first host shutdown");

    // 4) Rebuilds a second generation HostMediaRunner with carry_seq, verifying the first frame
    //    sequence does not go backwards.
    let (_, encoder2) =
        EncoderFactory::create(VideoCodecKind::H264, cfg, false).expect("second OpenH264 encoder");
    let capturer2 = Box::new(StaticDesktopCapturer {
        width,
        height,
        emitted: false,
        pending_cursor: None,
    });
    let mut host2 = HostMediaRunner::spawn(
        capturer2,
        encoder2,
        HostMediaConfig {
            target_fps: 60,
            capture_timeout_ms: 5,
            ..HostMediaConfig::default()
        }
        .with_initial_frame_seq(carry_seq),
        None,
    )
    .expect("spawn second HostMediaRunner");
    let first_after_rebuild = host2
        .encoded_receiver()
        .recv_timeout(Duration::from_secs(2))
        .expect("rebuilt host must emit initial IDR");
    assert_eq!(
        first_after_rebuild.header.frame_seq, carry_seq,
        "rebuilt HostMediaRunner must continue frame sequence strictly from carry_seq"
    );
    host2
        .shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(2)))
        .expect("second host shutdown");
}
