//! @author kongweiguang

use gpui_kit::{Hsla, Rgba, rgb};

#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub background: Hsla,
    pub sidebar: Hsla,
    pub surface: Hsla,
    pub surface_subtle: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub subtle: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_soft: Hsla,
    /// Cyan end of the brand gradient, taken from the GhostDesk icon.
    pub neon_cyan: Hsla,
    /// Violet end of the brand gradient, taken from the GhostDesk icon.
    pub neon_violet: Hsla,
    pub primary_foreground: Hsla,
    pub dark_foreground: Hsla,
    pub success: Hsla,
    pub success_text: Hsla,
    pub success_dot: Hsla,
    pub success_pill_bg: Hsla,
    pub success_pill_border: Hsla,
    pub warning: Hsla,
    pub warning_text: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub popup_surface: Hsla,
    pub popup_border: Hsla,
    pub scrim: Hsla,
    pub window_close_hover: Hsla,
    pub hero_canvas_bg: Hsla,
    pub hero_canvas_offline_bg: Hsla,
    pub hero_orb_outer: Hsla,
    pub hero_orb_fill: Hsla,
    pub hero_orb_inner: Hsla,
    pub hero_orb_border: Hsla,
    pub hero_orb_glow: Hsla,
    pub hero_cta_bg: Hsla,
    pub hero_cta_border: Hsla,
    pub hero_spec_bg: Hsla,
    pub hero_spec_border: Hsla,
    pub hud_surface: Hsla,
    pub hud_border: Hsla,
    pub hud_foreground: Hsla,
    pub hud_accent: Hsla,
    pub hud_warning: Hsla,
    pub hud_danger: Hsla,
    pub os_windows: Hsla,
    pub os_macos: Hsla,
    pub os_linux: Hsla,
    pub os_offline: Hsla,
    pub term_bg: Hsla,
    pub term_fg: Hsla,
    pub term_cursor: Hsla,
    pub term_selection: Hsla,
    pub term_ansi: [Hsla; 16],
}

pub fn resolve_palette(dark: bool) -> ThemePalette {
    if dark {
        dark_palette()
    } else {
        light_palette()
    }
}

fn light_palette() -> ThemePalette {
    let accent: Hsla = rgb(0x2563EB).into();
    let danger: Hsla = rgb(0xC81E1E).into();
    let slate_900: Hsla = rgb(0x0B132B).into();
    let white: Hsla = rgb(0xFFFFFF).into();
    let hud_base: Hsla = rgb(0x060914).into();
    let hero_orb: Hsla = rgb(0x38BDF8).into();
    let hero_blue: Hsla = rgb(0x2563EB).into();
    let hero_indigo: Hsla = rgb(0x818CF8).into();

    ThemePalette {
        background: rgb(0xF8FAFF).into(),
        sidebar: rgb(0xEFF4FF).into(),
        surface: white,
        surface_subtle: rgb(0xF3F6FE).into(),
        hover: rgb(0xE6EEFF).into(),
        selected: rgb(0xDBE7FF).into(),
        foreground: slate_900,
        muted: rgb(0x4A587D).into(),
        subtle: rgb(0x6E7DA3).into(),
        border: rgb(0xDDE5F7).into(),
        border_strong: rgb(0xC3D1F0).into(),
        accent,
        accent_hover: rgb(0x1D4ED8).into(),
        accent_soft: accent.opacity(0.10),
        neon_cyan: rgb(0x0EA5E9).into(),
        neon_violet: rgb(0x7C3AED).into(),
        primary_foreground: white,
        dark_foreground: rgb(0x0B0E14).into(),
        success: rgb(0x16A34A).into(),
        success_text: rgb(0x166534).into(),
        success_dot: rgb(0x22C55E).into(),
        success_pill_bg: rgb(0x0F172A).into(),
        success_pill_border: slate_900.opacity(0.18),
        warning: rgb(0xD97706).into(),
        warning_text: rgb(0x92400E).into(),
        danger,
        danger_hover: danger.opacity(0.08),
        popup_surface: white,
        popup_border: rgb(0xCBD7F0).into(),
        scrim: slate_900.opacity(0.28),
        window_close_hover: rgb(0xE81123).into(),
        hero_canvas_bg: rgb(0x060B1A).into(),
        hero_canvas_offline_bg: rgb(0x182032).into(),
        hero_orb_outer: hero_blue.opacity(0.14),
        hero_orb_fill: hero_orb.opacity(0.16),
        hero_orb_inner: hero_indigo.opacity(0.18),
        hero_orb_border: white.opacity(0.10),
        hero_orb_glow: hero_blue.opacity(0.32),
        hero_cta_bg: slate_900.opacity(0.58),
        hero_cta_border: white.opacity(0.28),
        hero_spec_bg: Hsla::from(rgb(0x000000)).opacity(0.42),
        hero_spec_border: white.opacity(0.12),
        hud_surface: hud_base.opacity(0.76),
        hud_border: white.opacity(0.14),
        hud_foreground: rgb(0xF8FAFC).into(),
        hud_accent: rgb(0x4ADE80).into(),
        hud_warning: rgb(0xFBBF24).into(),
        hud_danger: rgb(0xF87171).into(),
        os_windows: rgb(0x1D74F5).into(),
        os_macos: rgb(0x27272A).into(),
        os_linux: rgb(0xEA580C).into(),
        os_offline: rgb(0x9CA3AF).into(),
        term_bg: rgb(0xFAFBFC).into(),
        term_fg: rgb(0x1E293B).into(),
        term_cursor: rgb(0x2563EB).into(),
        term_selection: accent.opacity(0.18),
        term_ansi: [
            rgb(0x1E293B).into(),
            rgb(0xDC2626).into(),
            rgb(0x15803D).into(),
            rgb(0xB45309).into(),
            rgb(0x1D4ED8).into(),
            rgb(0x7E22CE).into(),
            rgb(0x0E7490).into(),
            rgb(0x475569).into(),
            rgb(0x64748B).into(),
            rgb(0xEF4444).into(),
            rgb(0x16A34A).into(),
            rgb(0xD97706).into(),
            rgb(0x2563EB).into(),
            rgb(0x9333EA).into(),
            rgb(0x0891B2).into(),
            rgb(0x0F172A).into(),
        ],
    }
}

fn dark_palette() -> ThemePalette {
    let accent: Hsla = rgb(0x2F76F6).into();
    let danger: Hsla = rgb(0xF87171).into();
    let popup_base: Hsla = rgb(0x0F1836).into();
    let white: Hsla = rgb(0xFFFFFF).into();
    let black: Hsla = rgb(0x000000).into();
    let hud_base: Hsla = rgb(0x060914).into();
    let hero_orb: Hsla = rgb(0x38BDF8).into();
    let hero_blue: Hsla = rgb(0x2F76F6).into();
    let hero_indigo: Hsla = rgb(0x8B5CF6).into();
    let slate_900: Hsla = rgb(0x0B132B).into();

    ThemePalette {
        background: rgb(0x060A18).into(),
        sidebar: rgb(0x040712).into(),
        surface: rgb(0x0C1329).into(),
        surface_subtle: rgb(0x090F22).into(),
        hover: rgb(0x162246).into(),
        selected: rgb(0x172B5E).into(),
        foreground: rgb(0xEEF4FF).into(),
        muted: rgb(0x9BAED6).into(),
        subtle: rgb(0x7487B4).into(),
        border: rgb(0x1A264A).into(),
        border_strong: rgb(0x2B3E70).into(),
        accent,
        accent_hover: rgb(0x4E91FF).into(),
        accent_soft: accent.opacity(0.18),
        neon_cyan: rgb(0x38BDF8).into(),
        neon_violet: rgb(0x8B5CF6).into(),
        primary_foreground: white,
        dark_foreground: rgb(0x0B0E14).into(),
        success: rgb(0x22C55E).into(),
        success_text: rgb(0x4ADE80).into(),
        success_dot: rgb(0x22C55E).into(),
        success_pill_bg: rgb(0x101F47).into(),
        success_pill_border: white.opacity(0.14),
        warning: rgb(0xF59E0B).into(),
        warning_text: rgb(0xFBBF24).into(),
        danger,
        danger_hover: danger.opacity(0.13),
        popup_surface: popup_base,
        popup_border: rgb(0x2B3E70).into(),
        scrim: black.opacity(0.52),
        window_close_hover: rgb(0xE81123).into(),
        hero_canvas_bg: rgb(0x060A18).into(),
        hero_canvas_offline_bg: rgb(0x0C1329).into(),
        hero_orb_outer: hero_blue.opacity(0.14),
        hero_orb_fill: hero_orb.opacity(0.16),
        hero_orb_inner: hero_indigo.opacity(0.16),
        hero_orb_border: white.opacity(0.10),
        hero_orb_glow: hero_blue.opacity(0.30),
        hero_cta_bg: slate_900.opacity(0.64),
        hero_cta_border: white.opacity(0.28),
        hero_spec_bg: black.opacity(0.46),
        hero_spec_border: white.opacity(0.12),
        hud_surface: hud_base.opacity(0.76),
        hud_border: white.opacity(0.14),
        hud_foreground: rgb(0xF8FAFC).into(),
        hud_accent: rgb(0x4ADE80).into(),
        hud_warning: rgb(0xFBBF24).into(),
        hud_danger: rgb(0xF87171).into(),
        os_windows: rgb(0x1D74F5).into(),
        os_macos: rgb(0x3F3F46).into(),
        os_linux: rgb(0xEA580C).into(),
        os_offline: rgb(0x6B7280).into(),
        term_bg: rgb(0x050816).into(),
        term_fg: rgb(0xE2E8F0).into(),
        term_cursor: rgb(0x46D9FF).into(),
        term_selection: accent.opacity(0.28),
        term_ansi: [
            rgb(0x1E2430).into(),
            rgb(0xF87171).into(),
            rgb(0x4ADE80).into(),
            rgb(0xFBBF24).into(),
            rgb(0x60A5FA).into(),
            rgb(0xC084FC).into(),
            rgb(0x22D3EE).into(),
            rgb(0xCBD5E1).into(),
            rgb(0x64748B).into(),
            rgb(0xFCA5A5).into(),
            rgb(0x86EFAC).into(),
            rgb(0xFDE047).into(),
            rgb(0x93C5FD).into(),
            rgb(0xD8B4FE).into(),
            rgb(0x67E8F9).into(),
            rgb(0xF8FAFC).into(),
        ],
    }
}

pub fn contrast_ratio(foreground: Hsla, background: Hsla) -> f32 {
    let bg = Rgba::from(background);
    let fg = bg.blend(Rgba::from(foreground));
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

pub fn relative_luminance(color: Rgba) -> f32 {
    let linear = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

pub fn contrasting_foreground(
    surface: Hsla,
    background: Hsla,
    dark_foreground: Hsla,
    light_foreground: Hsla,
) -> Hsla {
    let resolved_bg: Hsla = Rgba::from(surface).blend(Rgba::from(background)).into();
    let dark_ratio = contrast_ratio(dark_foreground, resolved_bg);
    let light_ratio = contrast_ratio(light_foreground, resolved_bg);
    if dark_ratio >= light_ratio {
        dark_foreground
    } else {
        light_foreground
    }
}

pub fn resolve_terminal_rgb(r: u8, g: u8, b: u8) -> Hsla {
    let hex = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    rgb(hex).into()
}

pub fn resolve_terminal_indexed_color(index: u8, ansi_palette: &[Hsla; 16]) -> Hsla {
    if index < 16 {
        return ansi_palette[usize::from(index)];
    }
    if index < 232 {
        let offset = index - 16;
        let r_idx = offset / 36;
        let g_idx = (offset % 36) / 6;
        let b_idx = offset % 6;
        let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        return resolve_terminal_rgb(level(r_idx), level(g_idx), level(b_idx));
    }
    let gray = 8u8.saturating_add((index - 232).saturating_mul(10));
    resolve_terminal_rgb(gray, gray, gray)
}
