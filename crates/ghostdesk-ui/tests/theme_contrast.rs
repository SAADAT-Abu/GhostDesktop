//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
};

use chrono::Utc;
use ghostdesk_application::{DisplayDescriptor, ports::storage::ThemePreference};
use ghostdesk_domain::{Device, DeviceOs, EndpointIdentity};
use ghostdesk_ui::{
    ThemeTokens, UI_TRANSITION_DURATION,
    console::device_grid::device_spec_summary,
    contrast_ratio,
    gpui_kit::{WindowAppearance, px},
    motion_allowed, resolve_is_dark,
    session::{
        control_center::{CONTROL_CENTER_PANEL_WIDTH_PX, compute_control_center_panel_geometry},
        topbar::display_tab_label,
    },
};

#[test]
fn light_and_dark_palettes_meet_wcag_aa_contrast_targets() {
    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, ghostdesk_ui::gpui_kit::px(16.0));
        let mode_label = if dark { "dark" } else { "light" };

        let body_on_bg = contrast_ratio(tokens.foreground, tokens.background);
        assert!(
            body_on_bg >= 10.0,
            "{mode_label}: foreground/background contrast too low ({body_on_bg:.2})"
        );

        let body_on_sidebar = contrast_ratio(tokens.foreground, tokens.sidebar);
        assert!(
            body_on_sidebar >= 10.0,
            "{mode_label}: foreground/sidebar contrast too low ({body_on_sidebar:.2})"
        );

        let body_on_surface = contrast_ratio(tokens.foreground, tokens.surface);
        assert!(
            body_on_surface >= 10.0,
            "{mode_label}: foreground/surface contrast too low ({body_on_surface:.2})"
        );

        let body_on_selected = contrast_ratio(tokens.foreground, tokens.selected);
        assert!(
            body_on_selected >= 7.0,
            "{mode_label}: foreground/selected contrast too low ({body_on_selected:.2})"
        );

        let muted_on_bg = contrast_ratio(tokens.muted, tokens.background);
        assert!(
            muted_on_bg >= 4.5,
            "{mode_label}: muted/background contrast too low ({muted_on_bg:.2})"
        );

        let muted_on_sidebar = contrast_ratio(tokens.muted, tokens.sidebar);
        assert!(
            muted_on_sidebar >= 4.5,
            "{mode_label}: muted/sidebar contrast too low ({muted_on_sidebar:.2})"
        );

        let primary_btn = contrast_ratio(tokens.primary_foreground, tokens.accent);
        assert!(
            primary_btn >= 3.5,
            "{mode_label}: primary_foreground/accent contrast too low ({primary_btn:.2})"
        );

        let (pill_bg, pill_fg) = tokens.status_pill_colors(true);
        let pill_ratio = contrast_ratio(pill_fg, pill_bg);
        assert!(
            pill_ratio >= 10.0,
            "{mode_label}: status_pill contrast too low ({pill_ratio:.2})"
        );

        let danger_on_popup = contrast_ratio(tokens.danger, tokens.popup_surface);
        assert!(
            danger_on_popup >= 4.0,
            "{mode_label}: danger/popup_surface contrast too low ({danger_on_popup:.2})"
        );

        let hud_ratio = contrast_ratio(tokens.hud_foreground, tokens.hud_surface);
        assert!(
            hud_ratio >= 10.0,
            "{mode_label}: hud_foreground/hud_surface contrast too low ({hud_ratio:.2})"
        );
        assert!(
            (0.65..=0.80).contains(&tokens.hud_surface.a),
            "{mode_label}: hud_surface opacity should be calm readable dark glass ({:.2})",
            tokens.hud_surface.a
        );
    }
}

#[test]
fn theme_preference_resolves_system_appearance_and_motion_gate() {
    assert!(!resolve_is_dark(
        ThemePreference::Light,
        WindowAppearance::Dark
    ));
    assert!(resolve_is_dark(
        ThemePreference::Dark,
        WindowAppearance::Light
    ));
    assert!(resolve_is_dark(
        ThemePreference::System,
        WindowAppearance::Dark
    ));
    assert!(resolve_is_dark(
        ThemePreference::System,
        WindowAppearance::VibrantDark
    ));
    assert!(!resolve_is_dark(
        ThemePreference::System,
        WindowAppearance::Light
    ));

    assert_eq!(UI_TRANSITION_DURATION.as_millis(), 140);
    assert!(motion_allowed(false, false));
    assert!(!motion_allowed(true, false));
    assert!(!motion_allowed(false, true));
    assert!(!motion_allowed(true, true));
}

#[test]
fn display_tab_label_hides_win32_device_paths_and_submenu_anchors_to_hovered_row() {
    let win_display_1 = DisplayDescriptor {
        id: 0,
        name: r"\\.\DISPLAY1".to_owned(),
        width: 2560,
        height: 1440,
        refresh_hz: 144,
        scale_percent: 150,
        ..DisplayDescriptor::default()
    };
    let win_display_2 = DisplayDescriptor {
        id: 1,
        name: r"\\.\DISPLAY2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        x: 2560,
        is_primary: false,
        ..DisplayDescriptor::default()
    };
    let virtual_display = DisplayDescriptor {
        id: 2,
        name: r"\\.\DISPLAY3".to_owned(),
        width: 2560,
        height: 1440,
        refresh_hz: 144,
        is_virtual: true,
        ..DisplayDescriptor::default()
    };

    assert_eq!(display_tab_label(&win_display_1), "Display 1");
    assert_eq!(display_tab_label(&win_display_2), "Display 2");
    assert_eq!(
        display_tab_label(&virtual_display),
        "Dedicated virtual display"
    );

    let theme = ThemeTokens::from_dark(true, px(16.0));
    let topbar_h = f32::from(theme.metrics.session_topbar_height);
    let regular = compute_control_center_panel_geometry(1280.0, 800.0, topbar_h, false);
    assert_eq!(regular.width_px, CONTROL_CENTER_PANEL_WIDTH_PX);
    assert!(regular.top_offset_px >= topbar_h);
    let mini = compute_control_center_panel_geometry(520.0, 340.0, topbar_h, false);
    assert!(mini.width_px <= 364.0 && mini.width_px >= 280.0);
    assert!(mini.max_height_px <= 340.0 - topbar_h);
}

#[test]
fn hero_device_spec_summary_shows_readable_os_spec_without_raw_endpoint_hash() {
    let endpoint = EndpointIdentity::parse("b87e34129900aabbccddfaae").expect("valid endpoint");
    let now = Utc::now();
    let mut device =
        Device::new("bwy-bjb", endpoint.clone(), DeviceOs::Windows, now).expect("valid device");
    device.mark_online(vec!["192.168.1.42".to_owned()], now);

    let spec = device_spec_summary(&device);
    assert!(spec.starts_with("Windows · "), "actual spec: {spec}");
    assert!(
        !spec.contains(&endpoint.short_label()),
        "Hero spec should not expose raw hex node hash: {spec}"
    );
}

#[test]
fn brand_logo_asset_and_assist_pin_formatting_meet_visual_contracts() {
    let png_bytes = ghostdesk_ui::theme::ui_surface::brand_logo_png_bytes();
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "embedded brand logo bytes must start with the PNG magic header"
    );
    let decoded = image::load_from_memory(png_bytes)
        .expect("brand logo PNG should decode losslessly")
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (256, 256));
    assert_eq!(
        decoded.get_pixel(0, 0).0[3],
        0,
        "brand logo corners should remain fully transparent"
    );
    assert_eq!(
        decoded.get_pixel(255, 255).0[3],
        0,
        "brand logo bottom-right corner should remain fully transparent"
    );
    let img_a = ghostdesk_ui::theme::ui_surface::brand_logo_image();
    let img_b = ghostdesk_ui::theme::ui_surface::brand_logo_image();
    assert!(
        std::sync::Arc::ptr_eq(&img_a, &img_b),
        "brand_logo_image should reuse the same global Arc<Image> cache instance"
    );

    assert_eq!(
        ghostdesk_ui::console::quick_assist::format_pin("847291"),
        "847 291"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::format_pin(" 847 291 "),
        "847 291"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::format_pin("café"),
        "café"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::format_pin("résumé"),
        "rés umé"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::compact_ticket("café-résumé-naïve-node"),
        "café-résumé-naïve-node"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::compact_ticket("café-résumé-naïve-über-host-café"),
        "café-résumé-…t-café"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::compact_ticket("gd1:0123456789abcdef0123456789abcdef"),
        "gd1:01234567…abcdef"
    );

    let (ticket, pin) = ghostdesk_ui::console::quick_assist::parse_assist_share_input(
        "GhostDesk Quick Connect\nTicket: gd1:0123456789abcdef\nPIN: 847 291",
    );
    assert_eq!(ticket, "gd1:0123456789abcdef");
    assert_eq!(pin.as_deref(), Some("847291"));

    // Single-line inputs drop line breaks on paste, which glues the ticket to the PIN label.
    for glued in [
        "GhostDesk quick connectTicket: gd1:0123456789abcdefPIN: 847 291",
        "GhostDesk quick connect Ticket: gd1:0123456789abcdef PIN: 847 291",
        "gd1:0123456789abcdefPIN:847291",
    ] {
        let (ticket, pin) = ghostdesk_ui::console::quick_assist::parse_assist_share_input(glued);
        assert_eq!(ticket, "gd1:0123456789abcdef", "pasted: {glued}");
        assert_eq!(pin.as_deref(), Some("847291"), "pasted: {glued}");
    }
    let (ticket_ending_in_label, pin_after_label) =
        ghostdesk_ui::console::quick_assist::parse_assist_share_input("gd1:0123456789PIN");
    assert_eq!(ticket_ending_in_label, "gd1:0123456789PIN");
    assert_eq!(pin_after_label, None);

    let (ticket_inline, pin_inline) =
        ghostdesk_ui::console::quick_assist::parse_assist_share_input("gd1:abc-def_123456 902314");
    assert_eq!(ticket_inline, "gd1:abc-def_123456");
    assert_eq!(pin_inline.as_deref(), Some("902314"));

    assert_eq!(
        ghostdesk_ui::console::quick_assist::preferred_lan_address_label(&[
            "61.183.115.202:51820".to_owned(),
            "192.168.1.42:51820".to_owned(),
        ]),
        "192.168.1.42"
    );
    assert_eq!(
        ghostdesk_ui::console::quick_assist::preferred_lan_address_label(&[
            "61.183.115.202:51820".to_owned(),
        ]),
        "Same-subnet direct connection"
    );

    let cc_no_hud =
        ghostdesk_ui::session::control_center::compute_control_center_panel_geometry_with_hud(
            1280.0, 760.0, 36.0, false, false,
        );
    let cc_with_hud =
        ghostdesk_ui::session::control_center::compute_control_center_panel_geometry_with_hud(
            1280.0, 760.0, 36.0, false, true,
        );
    assert!(cc_with_hud.max_height_px < cc_no_hud.max_height_px);
    assert!(
        cc_with_hud.top_offset_px + cc_with_hud.max_height_px <= 760.0 - 120.0,
        "control center bottom edge should stay above the bottom-right HUD"
    );

    let (ep_target, ep_pin) = ghostdesk_ui::console::quick_assist::parse_assist_share_input(
        "EndpointId: b87e34129900aabbccddfaae\nPIN: 314 159",
    );
    assert_eq!(ep_target, "b87e34129900aabbccddfaae");
    assert_eq!(ep_pin.as_deref(), Some("314159"));

    let (utf8_target, utf8_pin) =
        ghostdesk_ui::console::quick_assist::parse_assist_share_input("café-device-note");
    assert_eq!(utf8_target, "café-device-note");
    assert_eq!(utf8_pin, None);

    assert_eq!(ghostdesk_ui::application_title(), "GhostDesk");
}

#[test]
fn in_memory_bridge_tracks_active_sessions_recent_targets_and_account_lifecycle() {
    use ghostdesk_application::ports::storage::AppSettings;
    use ghostdesk_domain::{AccessMode, StreamProfile};
    use ghostdesk_ui::{InMemoryUiBridge, SessionLaunchRequest, UiAppBridge};

    let local_ep = EndpointIdentity::parse("b87e34129900aabbccddfaae").expect("valid endpoint");
    let peer_ep = EndpointIdentity::parse("c98f45238811bbccddee0011").expect("valid endpoint");
    let now = Utc::now();
    let device = Device::new("bwy-bjb", peer_ep.clone(), DeviceOs::Windows, now).expect("device");
    let device_id = device.id;

    let bridge = InMemoryUiBridge::new(local_ep, vec![device], Vec::new(), AppSettings::default());
    assert_eq!(bridge.active_session_count(&device_id), 0);
    assert!(bridge.focus_device_session(&device_id).is_err());

    bridge
        .open_session(SessionLaunchRequest {
            device_id: Some(device_id),
            target_input: peer_ep.as_str().to_owned(),
            credential: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            preferred_display_id: None,
        })
        .expect("open session");
    assert_eq!(bridge.active_session_count(&device_id), 1);
    assert!(bridge.focus_device_session(&device_id).is_ok());
    assert!(bridge.disconnect_device_sessions(&device_id).is_ok());
    assert_eq!(bridge.active_session_count(&device_id), 0);

    bridge
        .save_recent_assist_targets(vec!["gd1:recent-peer-01".to_owned()])
        .expect("save recent");
    assert_eq!(
        bridge.recent_assist_targets(),
        vec!["gd1:recent-peer-01".to_owned()]
    );

    assert!(!bridge.account_snapshot().signed_in);
    assert_eq!(bridge.account_snapshot().advertised_relay_url, None);
    assert_eq!(bridge.account_snapshot().relay_quic_port, None);
    let probe = bridge
        .test_server_connection("https://ghostdesk.example.com/")
        .expect("probe server");
    assert!(probe.latency_ms > 0);
    assert_eq!(
        probe.relay_url.as_deref(),
        Some("https://ghostdesk.example.com")
    );
    assert_eq!(probe.relay_quic_port, Some(7842));

    let logged = bridge
        .login_account("https://ghostdesk.example.com", "alice", "secret123")
        .expect("login");
    assert!(logged.signed_in);
    assert_eq!(logged.username.as_deref(), Some("alice"));
    assert_eq!(
        logged.advertised_relay_url.as_deref(),
        Some("https://ghostdesk.example.com")
    );
    assert_eq!(logged.relay_quic_port, Some(7842));

    let rev_before = bridge.settings().revision;
    assert!(!ghostdesk_ui::console::relay_policy_matches_url(
        &bridge.settings().relay_policy,
        "https://ghostdesk.example.com"
    ));
    let updated = bridge
        .apply_custom_relay("https://ghostdesk.example.com/")
        .expect("apply custom relay");
    assert_eq!(updated.revision, rev_before + 1);
    assert!(ghostdesk_ui::console::relay_policy_matches_url(
        &updated.relay_policy,
        "https://ghostdesk.example.com"
    ));
    assert!(bridge.apply_custom_relay("   ").is_err());

    assert_eq!(bridge.sync_account_devices().expect("sync"), 1);
    bridge.logout_account().expect("logout");
    assert!(!bridge.account_snapshot().signed_in);
    assert_eq!(bridge.account_snapshot().advertised_relay_url, None);

    assert!(bridge.port_forward_rules().is_empty());
    let created = bridge
        .add_port_forward_rule(device_id, 15432, "127.0.0.1".to_owned(), 5432)
        .expect("add port forward rule");
    assert!(created.rule.enabled);
    assert_eq!(
        created.active_local_addr.as_deref(),
        Some("127.0.0.1:15432")
    );
    assert_eq!(bridge.port_forward_rules().len(), 1);
    assert!(
        bridge
            .add_port_forward_rule(device_id, 15432, "127.0.0.1".to_owned(), 6379)
            .is_err(),
        "duplicate local listening port must be rejected as a conflict"
    );
    let stopped = bridge
        .toggle_port_forward_rule(device_id, created.rule.id, false)
        .expect("stop rule");
    assert!(!stopped.rule.enabled);
    assert!(stopped.active_local_addr.is_none());
    let restarted = bridge
        .toggle_port_forward_rule(device_id, created.rule.id, true)
        .expect("restart rule");
    assert!(restarted.rule.enabled);
    assert_eq!(
        restarted.active_local_addr.as_deref(),
        Some("127.0.0.1:15432")
    );
    bridge
        .remove_port_forward_rule(created.rule.id)
        .expect("remove rule");
    assert!(bridge.port_forward_rules().is_empty());

    let fav_on = bridge.toggle_favorite(device_id).expect("favorite on");
    assert!(fav_on.favorite);
    let fav_off = bridge.toggle_favorite(device_id).expect("favorite off");
    assert!(!fav_off.favorite);
}

#[test]
fn close_button_active_and_semantic_toast_contrast_are_legible_in_both_themes() {
    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, px(16.0));
        let mode = if dark { "dark" } else { "light" };
        let close_hover_ratio =
            contrast_ratio(tokens.primary_foreground, tokens.window_close_hover);
        assert!(
            close_hover_ratio >= 4.0,
            "{mode}: close button hover contrast too low ({close_hover_ratio:.2})"
        );
        assert!(
            contrast_ratio(tokens.foreground_on(tokens.danger), tokens.danger) >= 4.5,
            "{mode}: Error Toast contrast too low"
        );
        assert!(
            contrast_ratio(tokens.foreground, tokens.popup_surface) >= 10.0,
            "{mode}: Info Toast contrast too low"
        );
    }
}

#[test]
fn semantic_text_tokens_meet_wcag_aa_on_surfaces_and_tinted_pills() {
    use gpui_kit::Rgba;

    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, px(16.0));
        let mode = if dark { "dark" } else { "light" };
        for (label, fg) in [
            ("success_text", tokens.success_text),
            ("warning_text", tokens.warning_text),
            ("danger", tokens.danger),
            ("muted", tokens.muted),
        ] {
            for (bg_label, bg) in [
                ("background", tokens.background),
                ("surface", tokens.surface),
                ("surface_subtle", tokens.surface_subtle),
            ] {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{mode}: {label} on {bg_label} contrast {ratio:.2} < 4.5"
                );
            }
        }
        let warn_pill_bg: gpui_kit::Hsla = Rgba::from(tokens.surface)
            .blend(Rgba::from(tokens.warning.opacity(if dark {
                0.18
            } else {
                0.12
            })))
            .into();
        let warn_pill_ratio = contrast_ratio(tokens.warning_text, warn_pill_bg);
        assert!(
            warn_pill_ratio >= 4.5,
            "{mode}: warning_text on warning pill contrast {warn_pill_ratio:.2} < 4.5"
        );
        let ok_pill_bg: gpui_kit::Hsla = Rgba::from(tokens.surface)
            .blend(Rgba::from(tokens.success.opacity(if dark {
                0.16
            } else {
                0.10
            })))
            .into();
        let ok_pill_ratio = contrast_ratio(tokens.success_text, ok_pill_bg);
        assert!(
            ok_pill_ratio >= 4.5,
            "{mode}: success_text on success pill contrast {ok_pill_ratio:.2} < 4.5"
        );
    }
}

#[test]
fn rendered_semantic_role_text_pairs_meet_wcag_aa_in_both_themes() {
    use gpui_kit::Rgba;

    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, px(16.0));
        let mode = if dark { "dark" } else { "light" };

        for (bg_label, bg) in [
            ("surface", tokens.surface),
            ("surface_subtle", tokens.surface_subtle),
        ] {
            let ratio = contrast_ratio(tokens.success_text, bg);
            assert!(
                ratio >= 4.5,
                "{mode}: success_text on {bg_label} contrast {ratio:.2} < 4.5"
            );
        }

        let warning_on_popup = contrast_ratio(tokens.warning_text, tokens.popup_surface);
        assert!(
            warning_on_popup >= 4.5,
            "{mode}: warning_text on popup_surface contrast {warning_on_popup:.2} < 4.5"
        );
        let warning_tint = if dark { 0.18 } else { 0.12 };
        let tinted_popup: gpui_kit::Hsla = Rgba::from(tokens.popup_surface)
            .blend(Rgba::from(tokens.warning.opacity(warning_tint)))
            .into();
        let warning_on_tinted = contrast_ratio(tokens.warning_text, tinted_popup);
        assert!(
            warning_on_tinted >= 4.5,
            "{mode}: warning_text on tinted warning background contrast {warning_on_tinted:.2} < 4.5"
        );
    }
}

#[test]
fn driver_and_transfer_status_text_pairs_meet_wcag_aa_in_both_themes() {
    for dark in [false, true] {
        let tokens = ThemeTokens::from_dark(dark, px(16.0));
        let mode = if dark { "dark" } else { "light" };
        for (label, fg, bg_label, bg) in [
            (
                "driver ready success_text",
                tokens.success_text,
                "surface_subtle",
                tokens.surface_subtle,
            ),
            (
                "driver pending muted",
                tokens.muted,
                "surface_subtle",
                tokens.surface_subtle,
            ),
            (
                "transfer completed success_text",
                tokens.success_text,
                "surface",
                tokens.surface,
            ),
            (
                "transfer cancelled muted",
                tokens.muted,
                "surface",
                tokens.surface,
            ),
        ] {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{mode}: {label} on {bg_label} contrast {ratio:.2} < 4.5"
            );
        }
    }
}

fn collect_rs_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

fn text_color_calls(source: &str) -> Vec<String> {
    const PREFIX: &str = ".text_color(";
    let mut calls = Vec::new();
    let mut search_from = 0;
    while let Some(relative_start) = source[search_from..].find(PREFIX) {
        let start = search_from + relative_start;
        let mut depth = 0_usize;
        let mut end = None;
        for (offset, ch) in source[start + PREFIX.len()..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' if depth == 0 => {
                    end = Some(start + PREFIX.len() + offset + 1);
                    break;
                }
                ')' => depth -= 1,
                _ => {}
            }
        }
        let Some(end) = end else {
            break;
        };
        calls.push(source[start..end].to_owned());
        search_from = end;
    }
    calls
}

fn uses_bare_semantic_decorative_token(call: &str) -> bool {
    ["theme.success", "theme.warning"].iter().any(|token| {
        call.match_indices(token).any(|(index, _)| {
            let next = call[index + token.len()..].chars().next();
            !next.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        })
    })
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn semantic_decorative_tokens_are_not_used_as_text_foregrounds_in_views() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);

    let decorative_allowlist = [
        (
            "console/settings_update_progress.rs",
            ".text_color(theme.success)",
        ),
        ("session/overlays.rs", ".text_color(theme.warning)"),
    ];

    let mut violations = Vec::new();
    for file in files {
        let Ok(source) = fs::read_to_string(&file) else {
            continue;
        };
        let relative = file
            .strip_prefix(&src_root)
            .expect("source file under src root")
            .to_string_lossy()
            .replace('\\', "/");
        for call in text_color_calls(&source) {
            if !uses_bare_semantic_decorative_token(&call) {
                continue;
            }
            let normalized = normalize_whitespace(&call);
            let allowed = decorative_allowlist
                .iter()
                .any(|(path, expected)| relative == *path && normalized == *expected);
            if !allowed {
                violations.push(format!("{relative}: {normalized}"));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "unmigrated semantic text foreground calls found; use success_text/warning_text instead:\n{}",
        violations.join("\n")
    );
}
