//! @author kongweiguang

use std::{
    error::Error,
    sync::atomic::{AtomicUsize, Ordering},
};

use ghostdesk_domain::PrivacyScreenMode;
use ghostdesk_infrastructure::{
    BRAND_ICON_PNG, CURTAIN_ARTWORK_PNG, CURTAIN_FALLBACK_BG_RGB, OverlayRect,
    compute_cover_crop_rect, compute_overlay_layout, compute_overlay_layout_with_measured,
    decode_brand_icon_bgra_from_bytes, decode_curtain_artwork_bgra_from_bytes,
    decode_default_curtain_artwork_bgra, fallback_measured_text, load_curtain_artwork_for_mode,
    rasterize_aa_rounded_rect_bgra, rasterize_radial_glow_bgra,
};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn embedded_privacy_artwork_and_brand_icon_decode_cleanly() -> TestResult {
    let artwork = decode_default_curtain_artwork_bgra()?;
    assert!(artwork.width >= 640 && artwork.height >= 360);
    assert_eq!(
        u64::from(artwork.width) * 9,
        u64::from(artwork.height) * 16,
        "embedded wallpaper must maintain 16:9 aspect ratio, got {}x{}",
        artwork.width,
        artwork.height
    );
    assert_eq!(
        artwork.bgra.len(),
        artwork.width as usize * artwork.height as usize * 4
    );
    assert!(
        artwork
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 0xFF),
        "wallpaper must be a fully opaque bitmap"
    );
    assert!(
        CURTAIN_ARTWORK_PNG.starts_with(&[0x89, b'P', b'N', b'G']),
        "embedded wallpaper must be a valid PNG byte stream"
    );

    let brand = decode_brand_icon_bgra_from_bytes(BRAND_ICON_PNG)?;
    assert_eq!((brand.width, brand.height), (256, 256));
    assert_eq!(brand.bgra.len(), 256 * 256 * 4);
    let mut has_translucent = false;
    for px in brand.bgra.as_chunks::<4>().0 {
        let alpha = px[3];
        if alpha < 255 {
            has_translucent = true;
        }
        assert!(
            px[0] <= alpha && px[1] <= alpha && px[2] <= alpha,
            "premultiplied BGRA channels must not exceed alpha"
        );
    }
    assert!(
        has_translucent,
        "brand icon rounded corners/shadow must retain alpha channel"
    );
    assert_eq!(CURTAIN_FALLBACK_BG_RGB, (0x06, 0x0D, 0x1B));
    Ok(())
}

#[test]
fn cover_crop_rect_covers_all_aspect_ratios_without_stretch_or_letterbox() -> TestResult {
    let src_w = 1344u32;
    let src_h = 756u32;

    let same =
        compute_cover_crop_rect(src_w, src_h, 1920, 1080).ok_or("16:9 should return crop")?;
    assert_eq!((same.x, same.y, same.width, same.height), (0, 0, 1344, 756));

    let wide_16_10 =
        compute_cover_crop_rect(src_w, src_h, 1920, 1200).ok_or("16:10 should return crop")?;
    assert_eq!(wide_16_10.height, 756);
    assert!(wide_16_10.width < 1344);
    assert_eq!(wide_16_10.x, (1344 - wide_16_10.width) / 2);
    assert_eq!(wide_16_10.y, 0);

    for (dst_w, dst_h) in [(3440, 1440), (3840, 1080)] {
        let ultra = compute_cover_crop_rect(src_w, src_h, dst_w, dst_h)
            .ok_or("ultrawide should return crop")?;
        assert_eq!(ultra.width, 1344);
        assert!(ultra.height < 756);
        assert_eq!(ultra.x, 0);
        assert_eq!(ultra.y, (756 - ultra.height) / 2);
    }

    let standard_4_3 =
        compute_cover_crop_rect(src_w, src_h, 1024, 768).ok_or("4:3 should return crop")?;
    assert_eq!(standard_4_3.height, 756);
    assert_eq!(standard_4_3.width, 1008);
    assert_eq!(standard_4_3.x, 168);
    assert_eq!(standard_4_3.y, 0);

    let portrait = compute_cover_crop_rect(src_w, src_h, 1080, 1920)
        .ok_or("9:16 portrait should return crop")?;
    assert_eq!(portrait.height, 756);
    assert!(portrait.width < 1344);
    assert_eq!(portrait.x, (1344 - portrait.width) / 2);
    assert_eq!(portrait.y, 0);

    for (sw, sh, dw, dh) in [
        (0, 756, 1920, 1080),
        (1344, 0, 1920, 1080),
        (1344, 756, 0, 1080),
        (1344, 756, 1920, 0),
    ] {
        assert_eq!(
            compute_cover_crop_rect(sw, sh, dw, dh),
            None,
            "zero-sized input must safely return None: {sw}x{sh} -> {dw}x{dh}"
        );
    }
    Ok(())
}

#[test]
fn overlay_layout_stays_inside_bounds_across_dpis_and_displays() -> TestResult {
    let displays = [
        (1920, 1080, false),
        (1280, 720, false),
        (3440, 1440, false),
        (3840, 1080, false),
        (1024, 768, false),
        (1080, 1920, true),
        (720, 1280, true),
        (640, 480, false),
        (320, 240, false),
    ];
    let dpis = [96u32, 120, 144, 192, 240];
    for (client_w, client_h, portrait) in displays {
        for dpi in dpis {
            let layout = compute_overlay_layout(client_w, client_h, dpi);
            assert_eq!(layout.client_width, client_w);
            assert_eq!(layout.client_height, client_h);
            assert_eq!(layout.dpi, dpi);
            assert!(layout.title_font_px > 0);
            assert!(layout.subtitle_font_px > 0);
            assert!(layout.brand_font_px > 0);
            assert!(layout.hint_font_px > 0);
            assert!(layout.keycap_font_px > 0);
            assert!(layout.fit > 0.0 && layout.fit <= 1.0);
            if portrait {
                assert!(
                    layout.stacked_hint,
                    "portrait {client_w}x{client_h}@{dpi} DPI hint bar should stack onto two lines"
                );
            }
            for rect in layout.all_rects() {
                assert!(
                    rect.is_inside(client_w, client_h),
                    "layout rect out of bounds: {client_w}x{client_h}@{dpi} DPI -> {rect:?}"
                );
                if client_w >= 640 && client_h >= 480 {
                    assert!(
                        rect.width > 0 && rect.height > 0,
                        "elements must not collapse to 0 on standard displays: {client_w}x{client_h}@{dpi} DPI -> {rect:?}"
                    );
                }
            }
            let bar = layout.hint_bar;
            for inner in [
                layout.hint_prefix,
                layout.keycap_ctrl,
                layout.plus_ctrl_alt,
                layout.keycap_alt,
                layout.plus_alt_p,
                layout.keycap_p,
                layout.hint_action,
            ] {
                assert!(
                    contains_rect(bar, inner),
                    "hint bar child exceeds outer frame: {client_w}x{client_h}@{dpi} DPI -> {inner:?} in {bar:?}"
                );
            }
        }
    }
    let zero = compute_overlay_layout(0, 1080, 144);
    assert_eq!(zero.client_width, 0);
    assert!(
        zero.all_rects()
            .iter()
            .all(|r| r.width == 0 && r.height == 0)
    );
    Ok(())
}

#[test]
fn measured_layout_shrinks_uniformly_for_oversized_text_metrics() -> TestResult {
    let mut measured = fallback_measured_text(96);
    measured.title.0 = 900.0;
    measured.action.0 = 260.0;
    let layout = compute_overlay_layout_with_measured(800, 600, 192, &measured);
    assert!(
        layout.fit < 1.0,
        "oversized text must trigger shrinking on a 192 DPI small screen"
    );
    for rect in layout.all_rects() {
        assert!(
            rect.is_inside(800, 600),
            "shrunk layout rect must remain within bounds: {rect:?}"
        );
    }
    assert!(
        layout.stacked_hint,
        "hint bar should wrap to two lines when single line does not fit"
    );
    for inner in [
        layout.hint_prefix,
        layout.keycap_ctrl,
        layout.plus_ctrl_alt,
        layout.keycap_alt,
        layout.plus_alt_p,
        layout.keycap_p,
        layout.hint_action,
    ] {
        assert!(contains_rect(layout.hint_bar, inner));
    }
    Ok(())
}

fn contains_rect(outer: OverlayRect, inner: OverlayRect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

#[test]
fn sdf_rounded_rect_is_anti_aliased_with_premultiplied_bgra() {
    let bitmap =
        rasterize_aa_rounded_rect_bgra(64, 40, 12.0, [12, 24, 46, 188], [96, 165, 250, 76], 1.0);
    assert_eq!((bitmap.width, bitmap.height), (64, 40));
    assert_eq!(bitmap.bgra.len(), 64 * 40 * 4);
    let mut has_translucent = false;
    let mut max_alpha = 0u8;
    for px in bitmap.bgra.as_chunks::<4>().0 {
        let alpha = px[3];
        max_alpha = max_alpha.max(alpha);
        if alpha > 0 && alpha < 255 {
            has_translucent = true;
        }
        assert!(
            px[0] <= alpha && px[1] <= alpha && px[2] <= alpha,
            "premultiplied BGRA channels must not exceed alpha"
        );
    }
    assert!(
        has_translucent,
        "rounded corner/stroke edges must have intermediate alpha anti-aliased pixels"
    );
    assert!(
        max_alpha > 0,
        "glass surface interior must have opaque premultiplied pixels"
    );
    let corner = &bitmap.bgra[..4];
    assert_eq!(
        corner[3], 0,
        "pixels outside rounded corners must be fully transparent to eliminate hard edges"
    );
}

#[test]
fn radial_glow_fades_to_zero_with_premultiplied_bgra() {
    let bitmap = rasterize_radial_glow_bgra(96, [59, 130, 246, 56]);
    assert_eq!((bitmap.width, bitmap.height), (96, 96));
    assert_eq!(bitmap.bgra.len(), 96 * 96 * 4);
    let center = &bitmap.bgra[(48 * 96 + 48) * 4..(48 * 96 + 48) * 4 + 4];
    assert!(
        center[3] >= 45 && center[3] <= 56,
        "center should retain roughly 0.22 alpha (got {})",
        center[3]
    );
    assert!(
        center[0] > center[2],
        "blue glow B channel should exceed R channel"
    );
    let corner = &bitmap.bgra[..4];
    assert_eq!(
        corner[3], 0,
        "four corners outside radius must be fully transparent"
    );
    let mut prev_alpha = center[3];
    for x in 48..96 {
        let alpha = bitmap.bgra[(48 * 96 + x) * 4 + 3];
        assert!(
            alpha <= prev_alpha,
            "alpha must be monotonically non-increasing outward along radius: x={x} alpha={alpha} prev={prev_alpha}"
        );
        if alpha > 0 && alpha < center[3] {
            let px = &bitmap.bgra[(48 * 96 + x) * 4..(48 * 96 + x) * 4 + 4];
            assert!(px[0] <= alpha && px[1] <= alpha && px[2] <= alpha);
        }
        prev_alpha = alpha;
    }
    assert_eq!(
        prev_alpha, 0,
        "glow at outer edge must decay completely to 0"
    );
}

#[test]
fn invalid_png_bytes_return_clean_error_for_fallback() {
    let err = decode_curtain_artwork_bgra_from_bytes(b"not a png")
        .expect_err("corrupt wallpaper should error");
    assert!(err.contains("PNG") || err.contains("decode"));
    let err = decode_brand_icon_bgra_from_bytes(&[0x89, b'P', b'N', b'G', 0, 1, 2])
        .expect_err("corrupt icon should error");
    assert!(err.contains("PNG") || err.contains("decode"));
}

#[test]
fn monitor_power_off_render_mode_bypasses_artwork_decode_completely() -> TestResult {
    let calls = AtomicUsize::new(0);
    let result = load_curtain_artwork_for_mode(PrivacyScreenMode::MonitorPowerOff, || {
        calls.fetch_add(1, Ordering::SeqCst);
        decode_default_curtain_artwork_bgra()
    })?;
    assert!(result.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let result = load_curtain_artwork_for_mode(PrivacyScreenMode::Off, || {
        calls.fetch_add(1, Ordering::SeqCst);
        decode_default_curtain_artwork_bgra()
    })?;
    assert!(result.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let result = load_curtain_artwork_for_mode(PrivacyScreenMode::BlackoutCurtain, || {
        calls.fetch_add(1, Ordering::SeqCst);
        decode_default_curtain_artwork_bgra()
    })?;
    assert!(result.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg(windows)]
#[test]
fn native_gdi_curtain_render_and_measured_text_fit() -> TestResult {
    for dpi in [96u32, 144] {
        let frame = ghostdesk_infrastructure::render_blackout_curtain_to_bgra(1920, 1080, dpi)
            .map_err(|err| format!("offscreen render failed ({dpi} DPI): {err}"))?;
        assert_eq!((frame.width, frame.height), (1920, 1080));
        assert_eq!(frame.bgra.len(), 1920 * 1080 * 4);
        let first = &frame.bgra[..3];
        assert!(
            frame
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| &px[..3] != first),
            "rendered frame must not be a solid color ({dpi} DPI)"
        );
        assert!(
            frame.bgra.as_chunks::<4>().0.iter().any(|px| px[3] == 0xFF),
            "rendered output should contain opaque pixels"
        );
        assert_native_text_fits(1920, 1080, dpi)?;
    }

    for (width, height, dpi) in [
        (1280, 720, 144),
        (1080, 1920, 192),
        (640, 480, 96),
        (320, 240, 144),
    ] {
        assert_native_text_fits(width, height, dpi).map_err(|err| {
            format!("small/portrait screen zero-clipping text check failed: {err}")
        })?;
    }

    if let Ok(path) = std::env::var("GHOSTDESK_DUMP_CURTAIN_PREVIEW") {
        let frame = ghostdesk_infrastructure::render_blackout_curtain_to_bgra(1920, 1080, 96)
            .map_err(|err| format!("export preview render failed: {err}"))?;
        let mut rgba = Vec::with_capacity(frame.bgra.len());
        for px in frame.bgra.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let image = image::RgbaImage::from_raw(1920, 1080, rgba)
            .ok_or("preview RGBA buffer dimensions mismatch")?;
        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        image
            .save(&path)
            .map_err(|err| format!("failed to save privacy curtain preview PNG ({path}): {err}"))?;
    }
    Ok(())
}

#[cfg(windows)]
fn assert_native_text_fits(width: u32, height: u32, dpi: u32) -> Result<(), Box<dyn Error>> {
    use windows::Win32::{
        Foundation::SIZE,
        Graphics::Gdi::{
            CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontIndirectW,
            DEFAULT_CHARSET, DEFAULT_PITCH, DeleteDC, DeleteObject, FW_NORMAL, FW_SEMIBOLD,
            GetTextExtentPoint32W, HDC, HFONT, LOGFONTW, OUT_DEFAULT_PRECIS, SelectObject,
        },
    };

    struct OwnedDc(HDC);
    impl Drop for OwnedDc {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                let _ = unsafe { DeleteDC(self.0) };
            }
        }
    }
    struct OwnedFont(HFONT);
    impl Drop for OwnedFont {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                let _ = unsafe { DeleteObject(self.0.into()) };
            }
        }
    }
    fn make_font(px: i32, weight: i32) -> Result<OwnedFont, String> {
        let mut lf = LOGFONTW {
            lfHeight: -px.max(1),
            lfWeight: weight,
            lfCharSet: DEFAULT_CHARSET,
            lfOutPrecision: OUT_DEFAULT_PRECIS,
            lfClipPrecision: CLIP_DEFAULT_PRECIS,
            lfQuality: CLEARTYPE_QUALITY,
            lfPitchAndFamily: DEFAULT_PITCH.0,
            ..Default::default()
        };
        for (dst, ch) in lf
            .lfFaceName
            .iter_mut()
            .zip("Microsoft YaHei UI".encode_utf16())
        {
            *dst = ch;
        }
        let font = unsafe { CreateFontIndirectW(&lf) };
        if font.is_invalid() {
            return Err("CreateFontIndirectW failed to create test font".to_owned());
        }
        Ok(OwnedFont(font))
    }

    let layout = ghostdesk_infrastructure::curtain_layout_for_test(width, height, dpi)?;
    let hdc = OwnedDc(unsafe { CreateCompatibleDC(None) });
    if hdc.0.is_invalid() {
        return Err("CreateCompatibleDC failed to create the test DC".into());
    }
    let brand = make_font(layout.brand_font_px, FW_SEMIBOLD.0 as i32)?;
    let title = make_font(layout.title_font_px, FW_SEMIBOLD.0 as i32)?;
    let subtitle = make_font(layout.subtitle_font_px, FW_NORMAL.0 as i32)?;
    let hint = make_font(layout.hint_font_px, FW_NORMAL.0 as i32)?;
    let keycap = make_font(layout.keycap_font_px, FW_SEMIBOLD.0 as i32)?;
    let measure = |font: &OwnedFont, text: &str| -> Result<(i32, i32), String> {
        let old = unsafe { SelectObject(hdc.0, font.0.into()) };
        if old.is_invalid() {
            return Err(format!("SelectObject failed to select test font ({text})"));
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let ok = unsafe { GetTextExtentPoint32W(hdc.0, &wide, &mut size) };
        let _ = unsafe { SelectObject(hdc.0, old) };
        if !ok.as_bool() || size.cx <= 0 || size.cy <= 0 {
            return Err(format!("native measurement failed for text {text}"));
        }
        Ok((size.cx, size.cy))
    };
    let checks = [
        ("brand", "GhostDesk", layout.brand_label, &brand),
        ("title", "Privacy mode is on", layout.title, &title),
        (
            "subtitle",
            "This screen is under remote security protection",
            layout.subtitle,
            &subtitle,
        ),
        ("prefix", "Press", layout.hint_prefix, &hint),
        ("keycap_ctrl", "Ctrl", layout.keycap_ctrl, &keycap),
        ("plus_ctrl_alt", "+", layout.plus_ctrl_alt, &hint),
        ("keycap_alt", "Alt", layout.keycap_alt, &keycap),
        ("plus_alt_p", "+", layout.plus_alt_p, &hint),
        ("keycap_p", "P", layout.keycap_p, &keycap),
        (
            "hint_action",
            "to exit and lock the screen",
            layout.hint_action,
            &hint,
        ),
    ];
    for (label, text, rect, font) in checks {
        let (mw, mh) = measure(font, text)?;
        if mw > rect.width.max(0) || mh > rect.height.max(0) {
            return Err(format!(
                "text {label} overflows layout rect: measured {mw}x{mh}px, allocated {}x{}px ({width}x{height}@{dpi} DPI)",
                rect.width, rect.height
            )
            .into());
        }
    }
    Ok(())
}
