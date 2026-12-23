//! @author kongweiguang

use std::time::{Duration, Instant};

use chrono::Local;
use ghostdesk_application::{
    AppError,
    ports::media::{CaptureOutcome, CapturedFrame, DisplayInfo, PixelFormat, ScreenCapturer},
};

use crate::shared_peer::now_unix_us;

const TARGET_FRAME_INTERVAL: Duration = Duration::from_millis(16);

pub struct AcceptanceDesktopCapturer {
    width: u32,
    height: u32,
    frame_index: u64,
    last_frame_at: Option<Instant>,
    background: Vec<u8>,
}

impl AcceptanceDesktopCapturer {
    pub fn new(width: u32, height: u32) -> Self {
        let mut background = vec![0u8; (width * height * 4) as usize];
        let mut canvas = BgraCanvas::new(&mut background, width, height);
        render_static_desktop(&mut canvas);
        Self {
            width,
            height,
            frame_index: 0,
            last_frame_at: None,
            background,
        }
    }

    pub fn display_info(width: u32, height: u32) -> DisplayInfo {
        DisplayInfo {
            id: 0,
            name: "Display 1".to_owned(),
            model_name: Some("GhostDesk Acceptance Display".to_owned()),
            width,
            height,
            refresh_hz: 60,
            x: 0,
            y: 0,
            is_primary: true,
            is_virtual: false,
            scale_percent: 100,
            dpi_scale_percent: 100,
        }
    }
}

impl ScreenCapturer for AcceptanceDesktopCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        Ok(vec![Self::display_info(self.width, self.height)])
    }

    fn select_display(&mut self, _display_id: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn capture_next(&mut self, _timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        if let Some(prev) = self.last_frame_at {
            let elapsed = prev.elapsed();
            if elapsed < TARGET_FRAME_INTERVAL {
                std::thread::sleep(TARGET_FRAME_INTERVAL - elapsed);
            }
        }
        self.last_frame_at = Some(Instant::now());

        let mut frame = self.background.clone();
        let mut canvas = BgraCanvas::new(&mut frame, self.width, self.height);
        render_dynamic_overlay(&mut canvas, self.frame_index);
        self.frame_index = self.frame_index.wrapping_add(1);

        Ok(CaptureOutcome::Frame(CapturedFrame {
            display_id: 0,
            width: self.width,
            height: self.height,
            stride: self.width * 4,
            pixel_format: PixelFormat::Bgra8,
            capture_timestamp_us: now_unix_us(),
            dirty_rects: Vec::new(),
            data: frame,
            cursor: None,
        }))
    }
}

struct BgraCanvas<'a> {
    buf: &'a mut [u8],
    w: u32,
    h: u32,
}

impl<'a> BgraCanvas<'a> {
    fn new(buf: &'a mut [u8], w: u32, h: u32) -> Self {
        Self { buf, w, h }
    }

    fn put_px(&mut self, x: u32, y: u32, bgra: [u8; 4]) {
        if x < self.w && y < self.h {
            let idx = ((y * self.w + x) * 4) as usize;
            self.buf[idx..idx + 4].copy_from_slice(&bgra);
        }
    }

    fn fill_rect(&mut self, x: u32, y: u32, rw: u32, rh: u32, bgra: [u8; 4]) {
        let x1 = x.saturating_add(rw).min(self.w);
        let y1 = y.saturating_add(rh).min(self.h);
        for py in y.min(self.h)..y1 {
            for px in x.min(self.w)..x1 {
                self.put_px(px, py, bgra);
            }
        }
    }

    fn draw_window_card(&mut self, x: u32, y: u32, cw: u32, ch: u32, body_bgra: [u8; 4]) {
        self.fill_rect(x, y, cw, ch, body_bgra);
        self.fill_rect(x, y, cw, 34, [44, 38, 33, 255]);
        self.fill_rect(x, y, cw, 1, [82, 72, 64, 255]);
        self.fill_rect(x, y + ch - 1, cw, 1, [82, 72, 64, 255]);
        self.fill_rect(x, y, 1, ch, [82, 72, 64, 255]);
        self.fill_rect(x + cw - 1, y, 1, ch, [82, 72, 64, 255]);
        self.fill_rect(x + 14, y + 12, 10, 10, [92, 95, 240, 255]);
        self.fill_rect(x + 32, y + 12, 10, 10, [74, 188, 245, 255]);
        self.fill_rect(x + 50, y + 12, 10, 10, [118, 206, 82, 255]);
    }

    fn draw_text_5x7(&mut self, x: u32, y: u32, scale: u32, text: &str, bgra: [u8; 4]) {
        for (idx, ch) in text.chars().enumerate() {
            let glyph = glyph_5x7(ch);
            let gx = x.saturating_add(idx as u32 * 6 * scale);
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5u32 {
                    if (bits >> (4 - col)) & 1 == 1 {
                        self.fill_rect(
                            gx + col * scale,
                            y + row as u32 * scale,
                            scale,
                            scale,
                            bgra,
                        );
                    }
                }
            }
        }
    }
}

fn render_static_desktop(canvas: &mut BgraCanvas<'_>) {
    let w = canvas.w;
    let h = canvas.h;
    let cx = w as f32 * 0.52;
    let cy = h as f32 * 0.44;
    let max_r = (w as f32 * 0.62).max(1.0);
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let glow = (1.0 - ((dx * dx + dy * dy).sqrt() / max_r)).clamp(0.0, 1.0);
            let glow2 = glow * glow;
            let r = (12.0 + fx * 12.0 + glow2 * 22.0).min(255.0) as u8;
            let g = (17.0 + fy * 14.0 + glow2 * 44.0).min(255.0) as u8;
            let b = (30.0 + (1.0 - fy) * 20.0 + glow2 * 82.0).min(255.0) as u8;
            canvas.put_px(x, y, [b, g, r, 255]);
        }
    }

    canvas.draw_window_card(84, 68, 700, 488, [34, 29, 25, 255]);
    canvas.fill_rect(85, 102, 148, 453, [29, 24, 20, 255]);
    for i in 0..10u32 {
        let bar_w = 72 + ((i * 29) % 52);
        let color = if i == 2 {
            [240, 145, 72, 255]
        } else {
            [72, 62, 54, 255]
        };
        canvas.fill_rect(104, 126 + i * 28, bar_w, 9, color);
    }
    let syntax_colors = [
        [242, 166, 98, 255],
        [156, 214, 122, 255],
        [218, 198, 178, 255],
        [136, 196, 244, 255],
    ];
    for row in 0..14u32 {
        let indent = ((row * 3) % 4) * 22;
        let seg1 = 68 + ((row * 37) % 130);
        let seg2 = 54 + ((row * 53) % 160);
        let y = 128 + row * 26;
        let col1 = syntax_colors[(row as usize) % syntax_colors.len()];
        let col2 = syntax_colors[((row + 2) as usize) % syntax_colors.len()];
        canvas.fill_rect(258 + indent, y, seg1, 8, col1);
        canvas.fill_rect(270 + indent + seg1, y, seg2, 8, col2);
    }

    canvas.draw_window_card(822, 124, 376, 412, [30, 25, 22, 255]);
    canvas.draw_text_5x7(844, 176, 2, "GHOSTDESK LOOPBACK", [248, 232, 216, 255]);
    canvas.draw_text_5x7(844, 204, 2, "1280X720 60FPS", [170, 226, 134, 255]);

    let taskbar_y = h.saturating_sub(46);
    canvas.fill_rect(0, taskbar_y, w, 46, [36, 30, 26, 255]);
    canvas.fill_rect(0, taskbar_y, w, 1, [74, 64, 58, 255]);
    for i in 0..5u32 {
        let ix = w / 2 - 110 + i * 48;
        let color = if i == 0 {
            [246, 136, 56, 255]
        } else {
            [86, 74, 66, 255]
        };
        canvas.fill_rect(ix, taskbar_y + 11, 24, 24, color);
    }
}

fn render_dynamic_overlay(canvas: &mut BgraCanvas<'_>, frame_index: u64) {
    let time_text = Local::now().format("%H:%M:%S").to_string();
    let frame_text = format!("FRAME {:06}", frame_index % 1_000_000);
    canvas.draw_text_5x7(844, 242, 2, &time_text, [246, 188, 92, 255]);
    canvas.draw_text_5x7(844, 270, 2, &frame_text, [196, 210, 228, 255]);

    let chart_x = 844u32;
    let chart_y = 320u32;
    let chart_w = 332u32;
    let chart_h = 160u32;
    canvas.fill_rect(chart_x, chart_y, chart_w, chart_h, [22, 18, 16, 255]);
    for bar in 0..24u32 {
        let phase = (frame_index as f32 * 0.14) + (bar as f32 * 0.38);
        let ratio = 0.28 + 0.56 * (0.5 + 0.5 * phase.sin());
        let bh = (chart_h as f32 * ratio) as u32;
        let bx = chart_x + 10 + bar * 13;
        let by = chart_y + chart_h - bh - 6;
        let color = if bar % 4 == 0 {
            [244, 152, 68, 255]
        } else {
            [132, 214, 96, 255]
        };
        canvas.fill_rect(bx, by, 8, bh, color);
    }

    let w = canvas.w;
    let h = canvas.h;
    canvas.draw_text_5x7(
        w.saturating_sub(116),
        h.saturating_sub(30),
        2,
        &time_text,
        [232, 224, 216, 255],
    );
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        _ => [0x00; 7],
    }
}
