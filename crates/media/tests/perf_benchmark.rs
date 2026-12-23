//! Wave 3 performance stress tests and regression verification: 300 consecutive frames of VRAM
//! zero-copy vs SIMD color conversion time,
//! P50/P95 per-frame encode/decode latency of NVENC H.264/HEVC real VRAM zero-copy, steady state
//! buffer pool reuse rate,
//! automatic fallback across GPU devices, and 4:4:4 / 10-bit negotiation degradation verification.
//!
//! @author kongweiguang
#![cfg(feature = "desktop")]

use std::time::Instant;

use ghostdesk_media::{ColorSpace, FrameBufferPool, Nv12Layout, bgra_to_nv12_into};

/// Computes the `pct` percentile (such as 50 / 95) of sorted time samples (microseconds).
fn percentile_us(samples: &mut [u64], pct: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let idx = ((samples.len() - 1) * pct) / 100;
    samples[idx]
}

/// Generates BGRA test frames with a pure blue left half (B=220,G=40,R=20), a pure red right half
/// (B=20,G=40,R=220) and a slightly moving scroll bar on the bottom edge,
/// ensuring the encoder sees real inter-frame motion while the middle color blocks stay stable for
/// checking color fidelity.
fn make_motion_pattern_bgra(width: u32, height: u32, frame_idx: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut bgra = vec![0u8; w * h * 4];
    let bar_x = ((frame_idx as usize) * 17) % w.max(1);
    for y in 0..h {
        let is_bar_row = y + 8 >= h;
        for x in 0..w {
            let off = (y * w + x) * 4;
            if is_bar_row && x.abs_diff(bar_x) < 24 {
                bgra[off] = 240;
                bgra[off + 1] = 240;
                bgra[off + 2] = 240;
                bgra[off + 3] = 255;
            } else if x < w / 2 {
                bgra[off] = 220;
                bgra[off + 1] = 40;
                bgra[off + 2] = 20;
                bgra[off + 3] = 255;
            } else {
                bgra[off] = 20;
                bgra[off + 1] = 40;
                bgra[off + 2] = 220;
                bgra[off + 3] = 255;
            }
        }
    }
    bgra
}

/// Cross-platform 300-frame benchmark of buffer pool zero steady state allocation and SIMD
/// BGRA->NV12.
#[test]
fn benchmark_300_frames_simd_and_pool_reuse() {
    let width = 1920u32;
    let height = 1080u32;
    let frame_bytes = (width as usize) * (height as usize) * 4;
    let pool = FrameBufferPool::with_prewarm(4, 2, frame_bytes);
    let src_bgra = make_motion_pattern_bgra(width, height, 0);
    let nv12_layout = Nv12Layout::packed(width, height).expect("1080p NV12 layout should be valid");
    let mut nv12_buf = Vec::with_capacity(nv12_layout.total_len);

    let mut simd_times_us = Vec::with_capacity(300);
    for idx in 0..300u32 {
        let mut pooled = pool.acquire_sized(frame_bytes);
        pooled[..16].copy_from_slice(&src_bgra[..16]);
        let _ = idx;
        let t0 = Instant::now();
        bgra_to_nv12_into(
            &src_bgra,
            width * 4,
            nv12_layout,
            ColorSpace::Bt709Limited,
            &mut nv12_buf,
        )
        .expect("SIMD BGRA->NV12 should succeed");
        simd_times_us.push(t0.elapsed().as_micros() as u64);
    }

    let stats = pool.stats();
    let total_acquires = stats.reuses + stats.allocations.saturating_sub(2);
    let reuse_pct = (stats.reuses as f64 / total_acquires.max(1) as f64) * 100.0;
    let p50 = percentile_us(&mut simd_times_us, 50);
    let p95 = percentile_us(&mut simd_times_us, 95);
    println!(
        "[PERF] 1080p SIMD BGRA->NV12 (300 frames): P50={p50}us P95={p95}us | Pool alloc={} reuse={} recycle={} ({reuse_pct:.1}%)",
        stats.allocations, stats.reuses, stats.recycles
    );
    assert!(
        stats.allocations <= 4,
        "steady-state 300 frames must not incur sustained heap allocations: allocations={}",
        stats.allocations
    );
    assert!(
        reuse_pct >= 98.0,
        "buffer pool reuse ratio should be >= 98%, got {reuse_pct:.1}%"
    );
}

#[cfg(windows)]
mod win_vram_perf {
    use super::*;

    use ghostdesk_application::ports::media::{
        DecodedFrame, EncodedFrame, EncoderConfig, PixelFormat, VideoEncoder,
    };
    use ghostdesk_domain::{ChromaSubsampling, ColorDepth, VideoCodecKind};
    use ghostdesk_media::{
        CodecBackendKind, D3d11VideoColorConverter, DecoderFactory, GpuCaptureOutcome,
        MfHardwareEncoder, capture::win_dxgi::DxgiScreenCapturer, nv12_to_bgra_into,
        probe_hardware_encoder_format_support, probe_local_codecs, texture_belongs_to_device,
    };
    use ghostdesk_protocol::{FrameFlags, VideoFrameHeader, WireVideoCodec};
    use windows::{
        Win32::Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
                D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Resource, ID3D11Texture2D,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
                IDXGIFactory1,
            },
        },
        core::Interface,
    };

    /// Checks the dominant colors of decoded output frames are blue left and red right, ruling out
    /// green screens, black screens or stride misalignment.
    fn assert_decoded_left_blue_right_red(decoded: &DecodedFrame) {
        let bgra = match decoded.pixel_format {
            PixelFormat::Bgra8 => decoded.data.clone(),
            PixelFormat::Nv12 => {
                let layout = Nv12Layout::with_strides(
                    decoded.width,
                    decoded.height,
                    decoded.stride,
                    decoded.stride,
                )
                .expect("decoded NV12 layout should be valid");
                let mut out = Vec::new();
                nv12_to_bgra_into(
                    &decoded.data,
                    layout,
                    ColorSpace::Bt709Limited,
                    decoded.width * 4,
                    &mut out,
                )
                .expect("converting decoded NV12 to BGRA should succeed");
                out
            }
            other => panic!("unexpected decoded pixel format: {other:?}"),
        };
        let w = decoded.width as usize;
        let h = decoded.height as usize;
        let y = h / 2;
        let left_off = (y * w + w / 4) * 4;
        let right_off = (y * w + (w * 3) / 4) * 4;

        let (lb, lg, lr) = (bgra[left_off], bgra[left_off + 1], bgra[left_off + 2]);
        let (rb, rg, rr) = (bgra[right_off], bgra[right_off + 1], bgra[right_off + 2]);
        assert!(
            lb > lr.saturating_add(80) && lb > lg.saturating_add(50),
            "left pixel should be bluish, got BGRA=({lb},{lg},{lr})"
        );
        assert!(
            rr > rb.saturating_add(80) && rr > rg.saturating_add(50),
            "right pixel should be reddish, got BGRA=({rb},{rg},{rr})"
        );
    }

    /// Enumerates physical DXGI hardware adapters and tries to create a separate D3D11 device
    /// supporting video acceleration.
    /// Returns `None` without a physical GPU (such as CI VMs with only the Microsoft Basic Render
    /// Driver),
    /// avoiding false hardware video pipeline failures on software renderers while real devices
    /// still go through strict hardware assertions.
    fn try_create_hardware_d3d11_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        // SAFETY: read-only enumeration of physical hardware adapters through DXGI, creating a
        // D3D11 device supporting BGRA and video processing.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut idx = 0u32;
            loop {
                let adapter = match factory.EnumAdapters1(idx) {
                    Ok(adapter) => adapter,
                    Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(_) => break,
                };
                idx += 1;
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                    continue;
                }
                let mut device = None;
                let mut context = None;
                if D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .is_ok()
                    && let (Some(device), Some(context)) = (device, context)
                {
                    return Some((device, context));
                }
            }
        }
        None
    }

    /// Probes whether a Windows Media Foundation hardware MFT encoder exists locally for the given
    /// codec standard (excluding the native-NVENC-only path).
    fn has_mf_hardware_encoder(codec: VideoCodecKind) -> bool {
        probe_local_codecs().encoders.iter().any(|entry| {
            entry.codec == codec
                && entry.is_hardware
                && entry.backend != CodecBackendKind::NvencNative
        })
    }

    /// Probes whether a hardware decoder exists locally for the given codec standard, to recognize
    /// GPU-less environments before VRAM hardware decode loopback stress tests.
    fn has_hardware_decoder(codec: VideoCodecKind) -> bool {
        probe_local_codecs()
            .best_decoder(codec)
            .is_some_and(|entry| entry.is_hardware)
    }

    /// Creates and initializes a BGRA8 VRAM texture on the given D3D11 device.
    fn create_bgra_gpu_texture(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: bgra.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        // SAFETY: the length of `bgra` satisfies `width * height * 4` bytes.
        unsafe {
            device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("creating BGRA GPU texture should succeed");
        }
        tex.expect("CreateTexture2D should return a valid texture")
    }

    /// Reads a GPU NV12 texture back into CPU bytes to verify GPU color conversion precision.
    fn readback_nv12_texture(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        nv12_tex: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: read-only query of the texture description, creating the matching staging
        // texture.
        unsafe {
            nv12_tex.GetDesc(&mut desc);
            assert_eq!(desc.Format, DXGI_FORMAT_NV12);
            let mut stg_desc = desc;
            stg_desc.Usage = D3D11_USAGE_STAGING;
            stg_desc.BindFlags = 0;
            stg_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            stg_desc.MiscFlags = 0;
            let mut stg = None;
            device
                .CreateTexture2D(&stg_desc, None, Some(&mut stg))
                .expect("creating NV12 staging texture should succeed");
            let stg = stg.expect("staging texture should be non-null");
            let dst: ID3D11Resource = stg.cast().expect("staging -> resource");
            let src: ID3D11Resource = nv12_tex.cast().expect("nv12 -> resource");
            context.CopyResource(&dst, &src);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("mapping NV12 staging texture should succeed");
            let pitch = mapped.RowPitch as usize;
            let w = width as usize;
            let h = height as usize;
            let mut out = vec![0u8; w * h + w * (h / 2)];
            let base = mapped.pData.cast::<u8>();
            for row in 0..h {
                std::ptr::copy_nonoverlapping(
                    base.add(row * pitch),
                    out.as_mut_ptr().add(row * w),
                    w,
                );
            }
            let uv_base = base.add((desc.Height as usize) * pitch);
            for row in 0..(h / 2) {
                std::ptr::copy_nonoverlapping(
                    uv_base.add(row * pitch),
                    out.as_mut_ptr().add(w * h + row * w),
                    w,
                );
            }
            context.Unmap(&dst, 0);
            out
        }
    }

    /// 300-frame 1080p pure VRAM `D3D11VideoProcessor` BGRA->NV12 vs CPU SIMD conversion
    /// performance and color precision comparison.
    #[test]
    fn benchmark_300_frames_vram_gpu_vs_simd_conversion() {
        let width = 1920u32;
        let height = 1080u32;
        let Some((device, context)) = try_create_hardware_d3d11_device() else {
            eprintln!(
                "skip: no physical DXGI hardware adapter or D3D11 video processor unsupported in current environment, skipping 300-frame VRAM GPU vs SIMD color conversion benchmark"
            );
            return;
        };
        let bgra = make_motion_pattern_bgra(width, height, 0);
        let gpu_bgra = create_bgra_gpu_texture(&device, width, height, &bgra);

        let mut vp = D3d11VideoColorConverter::new(
            device.clone(),
            &context,
            width,
            height,
            DXGI_FORMAT_NV12,
        )
        .expect("D3D11VideoProcessor initialization should succeed");

        let mut gpu_times_us = Vec::with_capacity(300);
        let mut last_nv12_tex = None;
        for _ in 0..300 {
            let t0 = Instant::now();
            let out_tex = vp
                .convert_bgra_to_yuv(&gpu_bgra)
                .expect("VRAM BGRA->NV12 should succeed");
            gpu_times_us.push(t0.elapsed().as_micros() as u64);
            last_nv12_tex = Some(out_tex);
        }

        let nv12_layout =
            Nv12Layout::packed(width, height).expect("1080p NV12 layout should be valid");
        let mut simd_scratch = Vec::with_capacity(nv12_layout.total_len);
        let mut simd_times_us = Vec::with_capacity(300);
        for _ in 0..300 {
            let t0 = Instant::now();
            bgra_to_nv12_into(
                &bgra,
                width * 4,
                nv12_layout,
                ColorSpace::Bt709Limited,
                &mut simd_scratch,
            )
            .expect("SIMD BGRA->NV12 should succeed");
            simd_times_us.push(t0.elapsed().as_micros() as u64);
        }

        let gpu_p50 = percentile_us(&mut gpu_times_us, 50);
        let gpu_p95 = percentile_us(&mut gpu_times_us, 95);
        let simd_p50 = percentile_us(&mut simd_times_us, 50);
        let simd_p95 = percentile_us(&mut simd_times_us, 95);
        println!(
            "[PERF] 1080p BGRA->NV12 (300 frames): VRAM VideoProcessor P50={gpu_p50}us P95={gpu_p95}us | CPU SIMD P50={simd_p50}us P95={simd_p95}us"
        );

        let last_tex = last_nv12_tex.expect("should produce at least one GPU NV12 texture");
        let nv12_bytes = readback_nv12_texture(&device, &context, &last_tex, width, height);
        let decoded = DecodedFrame {
            frame_seq: 300,
            capture_timestamp_us: 0,
            decode_time_us: 0,
            width,
            height,
            stride: width,
            pixel_format: PixelFormat::Nv12,
            data: nv12_bytes,
        };
        assert_decoded_left_blue_right_red(&decoded);
    }

    /// Runs a 300-frame VRAM zero-copy encode -> D3D11VA hardware decode loopback stress test for
    /// the given codec standard (H.264 / HEVC) on the local real GPU.
    fn run_300_frame_vram_loopback(codec: VideoCodecKind) {
        if try_create_hardware_d3d11_device().is_none()
            || !has_mf_hardware_encoder(codec)
            || !has_hardware_decoder(codec)
        {
            eprintln!(
                "skip: missing {codec:?} Windows MF hardware codec or physical D3D11 adapter, skipping 300-frame VRAM zero-copy loopback stress test"
            );
            return;
        }

        let width = 1920u32;
        let height = 1080u32;
        let cfg = EncoderConfig {
            width,
            height,
            target_fps: 60,
            bitrate_kbps: 16_000,
            chroma: ChromaSubsampling::Yuv420,
            color_depth: ColorDepth::Bit8,
            intra_refresh: false,
        };
        let mut encoder =
            MfHardwareEncoder::new(codec, cfg).expect("activating hardware encoder should succeed");
        let enc_device = encoder
            .d3d11_device()
            .expect("hardware encoder should bind a D3D11 device")
            .clone();
        assert!(
            encoder.supports_vram_input(),
            "{codec:?} hardware encoder should enable VRAM zero-copy input path"
        );

        let (dec_backend, mut decoder) = DecoderFactory::create(codec, true)
            .expect("activating hardware decoder should succeed");
        assert!(
            dec_backend.is_hardware(),
            "{codec:?} should activate hardware decoder, got {dec_backend:?}"
        );

        // Precreates 4 same-device GPU BGRA textures with a moving bottom bar to feed cyclically,
        // fully removing CPU upload time of the test itself.
        let gpu_frames: Vec<ID3D11Texture2D> = (0..4u32)
            .map(|i| {
                let bgra = make_motion_pattern_bgra(width, height, i);
                create_bgra_gpu_texture(&enc_device, width, height, &bgra)
            })
            .collect();

        let mut encoded_buf = Vec::with_capacity(256 * 1024);
        let mut enc_times_us = Vec::with_capacity(300);
        let mut dec_times_us = Vec::with_capacity(300);
        let mut decoded_count = 0usize;
        let mut total_bytes = 0usize;
        let mut last_decoded: Option<DecodedFrame> = None;

        for idx in 0..300u64 {
            let tex = &gpu_frames[(idx as usize) % gpu_frames.len()];
            let t_enc = Instant::now();
            let meta = encoder
                .encode_d3d11_texture(tex, idx * 16_666, &mut encoded_buf)
                .expect("VRAM zero-copy encoding should succeed");
            enc_times_us.push(t_enc.elapsed().as_micros() as u64);

            if !encoded_buf.is_empty() {
                total_bytes += encoded_buf.len();
                let mut flags = FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT);
                if meta.is_keyframe {
                    flags = flags.with(FrameFlags::KEY_FRAME);
                }
                let packet = EncodedFrame {
                    header: VideoFrameHeader::new(
                        idx + 1,
                        idx * 16_666,
                        0,
                        WireVideoCodec::from_domain(codec),
                        flags,
                        encoded_buf.len() as u32,
                    ),
                    payload: encoded_buf.clone(),
                };
                let t_dec = Instant::now();
                if let Some(decoded) = decoder
                    .decode(&packet)
                    .expect("hardware decoding should succeed")
                {
                    dec_times_us.push(t_dec.elapsed().as_micros() as u64);
                    if decoded_count == 0 {
                        assert_decoded_left_blue_right_red(&decoded);
                    }
                    decoded_count += 1;
                    last_decoded = Some(decoded);
                }
            }
        }

        assert!(
            encoder.supports_vram_input(),
            "{codec:?} 300-frame stress test must stay stably on VRAM zero-copy path with no unexpected fallback"
        );
        assert!(
            decoded_count >= 290,
            "{codec:?} 300-frame loopback should decode at least 290 frames, got {decoded_count}"
        );
        assert_decoded_left_blue_right_red(
            last_decoded
                .as_ref()
                .expect("final decoded frame should exist"),
        );

        let enc_p50 = percentile_us(&mut enc_times_us, 50);
        let enc_p95 = percentile_us(&mut enc_times_us, 95);
        let dec_p50 = percentile_us(&mut dec_times_us, 50);
        let dec_p95 = percentile_us(&mut dec_times_us, 95);
        println!(
            "[PERF] 1080p VRAM Zero-Copy {codec:?} ({} -> {dec_backend:?}, 300 frames): Enc P50={enc_p50}us P95={enc_p95}us | Dec P50={dec_p50}us P95={dec_p95}us | decoded={decoded_count} total_kb={}",
            encoder.friendly_name(),
            total_bytes / 1024
        );
    }

    /// 300-frame 1080p real VRAM zero-copy NVENC H.264 & HEVC -> D3D11VA hardware decode closed
    /// loop latency and zero-leak stress test.
    #[test]
    fn benchmark_300_frames_vram_zero_copy_nvenc_h264_and_hevc() {
        run_300_frame_vram_loopback(VideoCodecKind::H264);
        run_300_frame_vram_loopback(VideoCodecKind::Hevc);
    }

    /// Verifies that passing a cross-device/different-adapter `ID3D11Texture2D` into
    /// `encode_d3d11_texture` falls back seamlessly to the SIMD path without black screens or
    /// crashes.
    #[test]
    fn vram_cross_device_texture_falls_back_cleanly_to_simd() {
        if !has_mf_hardware_encoder(VideoCodecKind::H264) {
            eprintln!(
                "skip: missing H.264 Windows MF hardware encoder, skipping cross-device VRAM texture SIMD fallback test"
            );
            return;
        }
        let Some((foreign_dev, _foreign_ctx)) = try_create_hardware_d3d11_device() else {
            eprintln!(
                "skip: no physical DXGI hardware adapter, skipping cross-device VRAM texture SIMD fallback test"
            );
            return;
        };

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
        let mut encoder = MfHardwareEncoder::new(VideoCodecKind::H264, cfg)
            .expect("activating H.264 hardware encoder should succeed");
        let enc_dev = encoder
            .d3d11_device()
            .expect("encoder should bind D3D11 device");

        let bgra = make_motion_pattern_bgra(width, height, 3);
        let foreign_tex = create_bgra_gpu_texture(&foreign_dev, width, height, &bgra);
        assert!(
            !texture_belongs_to_device(&foreign_tex, enc_dev),
            "test texture must come from a separate D3D11 device to verify cross-device fallback"
        );

        let (_, mut decoder) =
            DecoderFactory::create(VideoCodecKind::H264, true).expect("decoder should be ready");
        let mut out = Vec::new();
        let mut decoded_ok = None;
        for idx in 0..8u64 {
            let meta = encoder
                .encode_d3d11_texture(&foreign_tex, idx * 16_666, &mut out)
                .expect("cross-device texture should automatically fall back to SIMD encoding");
            if !out.is_empty() {
                let mut flags = FrameFlags::empty().with(FrameFlags::END_OF_ACCESS_UNIT);
                if meta.is_keyframe {
                    flags = flags.with(FrameFlags::KEY_FRAME);
                }
                let pkt = EncodedFrame {
                    header: VideoFrameHeader::new(
                        idx + 1,
                        idx * 16_666,
                        0,
                        WireVideoCodec::H264,
                        flags,
                        out.len() as u32,
                    ),
                    payload: out.clone(),
                };
                if let Some(frame) = decoder
                    .decode(&pkt)
                    .expect("fallback bitstream decoding should succeed")
                {
                    decoded_ok = Some(frame);
                }
            }
        }
        assert!(
            encoder.supports_vram_input(),
            "single-frame cross-device fallback must not permanently disable subsequent same-device VRAM zero-copy"
        );
        assert_decoded_left_blue_right_red(
            decoded_ok
                .as_ref()
                .expect("fallback bitstream must decode properly"),
        );

        // Regression check 1: after explicitly requesting a keyframe and then taking the
        // cross-device fallback path, an IDR must still be produced without losing the forced
        // keyframe flag.
        encoder.request_keyframe();
        let idr_meta = encoder
            .encode_d3d11_texture(&foreign_tex, 999_999, &mut out)
            .expect("cross-device fallback forced IDR encoding should succeed");
        assert!(
            idr_meta.is_keyframe,
            "fallback path must not lose pending force_next_keyframe flag"
        );

        // Regression check 2: a pure bitrate hot reconfiguration must reuse the original
        // `ID3D11Device` (zero capturer rebuild jitter).
        let dev_before = encoder
            .d3d11_device()
            .expect("encoder should hold a D3D11 device")
            .as_raw() as usize;
        let bitrate_only = EncoderConfig {
            width,
            height,
            target_fps: 60,
            bitrate_kbps: 8_000,
            chroma: ChromaSubsampling::Yuv420,
            color_depth: ColorDepth::Bit8,
            intra_refresh: false,
        };
        encoder
            .reconfigure(&bitrate_only)
            .expect("bitrate-only hot reconfigure should succeed");
        let dev_after = encoder
            .d3d11_device()
            .expect("encoder should still hold a D3D11 device after hot reconfigure")
            .as_raw() as usize;
        assert_eq!(
            dev_before, dev_after,
            "bitrate-only hot reconfigure must retain the same ID3D11Device to avoid triggering DXGI capturer rebuild"
        );
    }

    /// Verifies probing, negotiation and safe degradation of the 4:4:4 sharp office mode and 10-bit
    /// HEVC on real hardware (with metadata reported faithfully).
    #[test]
    fn high_fidelity_444_and_10bit_negotiate_or_downgrade_safely() {
        let has_gpu = try_create_hardware_d3d11_device().is_some();
        let has_h264_mf = has_mf_hardware_encoder(VideoCodecKind::H264);
        let has_hevc_mf = has_mf_hardware_encoder(VideoCodecKind::Hevc);
        if !has_gpu || (!has_h264_mf && !has_hevc_mf) {
            eprintln!(
                "skip: no physical D3D11 hardware adapter or Windows MF hardware encoder, skipping 4:4:4 / 10-bit negotiation fallback test"
            );
            return;
        }

        let h264_support = probe_hardware_encoder_format_support(VideoCodecKind::H264);
        let hevc_support = probe_hardware_encoder_format_support(VideoCodecKind::Hevc);
        println!(
            "[PROBE] Hardware MFT Format Support: H264={h264_support:?} | HEVC={hevc_support:?}"
        );

        let width = 640u32;
        let height = 360u32;
        let bgra = make_motion_pattern_bgra(width, height, 1);
        let cpu_frame = ghostdesk_application::ports::media::CapturedFrame {
            display_id: 0,
            width,
            height,
            stride: width * 4,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: 1000,
            dirty_rects: Vec::new(),
            data: bgra,
            cursor: None,
        };

        // 1. Requests the 4:4:4 high bitrate sharp office mode (AYUV is enabled if supported,
        //    otherwise it degrades safely to NV12 high sharpness tuning).
        if has_h264_mf {
            let cfg_444 = EncoderConfig {
                width,
                height,
                target_fps: 60,
                bitrate_kbps: 25_000,
                chroma: ChromaSubsampling::Yuv444,
                color_depth: ColorDepth::Bit8,
                intra_refresh: false,
            };
            let mut enc_444 = MfHardwareEncoder::new(VideoCodecKind::H264, cfg_444)
                .expect("4:4:4 request should negotiate or fall back cleanly");
            let neg_444 = enc_444.negotiated_format();
            let mut out_444 = Vec::new();
            let meta_444 = enc_444
                .encode(&cpu_frame, &mut out_444)
                .expect("first frame encode after 4:4:4 negotiation/fallback should succeed");
            assert_eq!(meta_444.is_chroma_444, neg_444.is_chroma_444());
            assert!(
                !out_444.is_empty(),
                "first frame after 4:4:4 negotiation/fallback should produce non-empty bitstream"
            );
            println!(
                "[NEGOTIATED] 4:4:4 request -> {neg_444:?} (bytes={})",
                out_444.len()
            );
        } else {
            eprintln!(
                "skip: no H.264 MF hardware encoder, skipping H.264 4:4:4 negotiation fallback verification"
            );
        }

        // 2. Requests the HEVC 10-bit HDR mode (P010 is enabled if supported, otherwise it degrades
        //    safely to 8-bit NV12).
        if has_hevc_mf {
            let cfg_10bit = EncoderConfig {
                width,
                height,
                target_fps: 60,
                bitrate_kbps: 20_000,
                chroma: ChromaSubsampling::Yuv420,
                color_depth: ColorDepth::Bit10,
                intra_refresh: false,
            };
            let mut enc_10bit = MfHardwareEncoder::new(VideoCodecKind::Hevc, cfg_10bit)
                .expect("HEVC 10-bit request should negotiate or fall back cleanly");
            let neg_10bit = enc_10bit.negotiated_format();
            let mut out_10bit = Vec::new();
            let meta_10bit = enc_10bit
                .encode(&cpu_frame, &mut out_10bit)
                .expect("first frame encode after HEVC 10-bit negotiation/fallback should succeed");
            assert_eq!(meta_10bit.is_hdr10, neg_10bit.is_hdr10());
            assert!(
                !out_10bit.is_empty(),
                "first frame after HEVC 10-bit negotiation/fallback should produce non-empty bitstream"
            );
            println!(
                "[NEGOTIATED] 10-bit HEVC request -> {neg_10bit:?} (bytes={})",
                out_10bit.len()
            );
        } else {
            eprintln!(
                "skip: no HEVC MF hardware encoder, skipping HEVC 10-bit negotiation fallback verification"
            );
        }
    }

    /// Verifies same-device binding and crash-free capture of `DxgiScreenCapturer::new_with_device`
    /// and `capture_gpu_frame` on a real desktop.
    #[test]
    fn dxgi_shared_device_gpu_capture_smoke() {
        if try_create_hardware_d3d11_device().is_none()
            || !has_mf_hardware_encoder(VideoCodecKind::H264)
        {
            eprintln!(
                "skip: no physical D3D11 hardware adapter or H.264 MF hardware encoder, skipping DXGI shared-device GPU capture smoke test"
            );
            return;
        }

        let cfg = EncoderConfig {
            width: 1280,
            height: 720,
            target_fps: 60,
            bitrate_kbps: 10_000,
            chroma: ChromaSubsampling::Yuv420,
            color_depth: ColorDepth::Bit8,
            intra_refresh: false,
        };
        let encoder = MfHardwareEncoder::new(VideoCodecKind::H264, cfg)
            .expect("creating encoder should succeed");
        let pool = FrameBufferPool::new(2, 32 * 1024 * 1024);
        match DxgiScreenCapturer::new_with_device(None, pool, encoder.d3d11_device().cloned()) {
            Ok(mut capturer) => {
                let shared = capturer.is_sharing_encoder_device();
                let outcome = capturer
                    .capture_gpu_frame(32)
                    .expect("DXGI capture_gpu_frame must not crash");
                match outcome {
                    GpuCaptureOutcome::Frame(frame) => {
                        let surf = frame.as_frame_surface_descriptor();
                        assert!(surf.is_gpu_surface());
                        println!(
                            "[DXGI-GPU] Captured {}x{} GPU texture (shared_with_encoder={shared})",
                            frame.width, frame.height
                        );
                    }
                    other => {
                        println!(
                            "[DXGI-GPU] Non-blocking poll returned {other:?} (shared_with_encoder={shared})"
                        );
                    }
                }
            }
            Err(err) => {
                println!(
                    "[DXGI-GPU] skipping DXGI capture in non-interactive desktop session: {err}"
                );
            }
        }
    }
}
