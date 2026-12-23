//! @author kongweiguang

use crate::{
    console::{MainConsoleView, quick_assist_lan_connect::lan_peer_os_label},
    theme::{
        ThemeTokens,
        ui_surface::{empty_state, os_badge, panel_card, soft_tag, status_dot},
    },
};
use gpui_kit::{
    AnyElement, Context, FontWeight, SharedString,
    assets::IconName,
    component::{Sizable as _, button::Button},
    div,
    prelude::*,
    px,
};

pub fn render_lan_discovery_card(
    view: &MainConsoleView,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let peer_count = view.lan_peers.len();
    let mut card = panel_card(theme).flex_1().min_w(px(330.0)).child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(theme.text_body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("Nearby devices"),
                    )
                    .when(peer_count > 0, |row| {
                        row.child(soft_tag(theme, format!("{peer_count} online")))
                    }),
            )
            .child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.subtle)
                    .min_w_0()
                    .child("On your local network"),
            ),
    );

    if view.lan_peers.is_empty() {
        card = card.child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .py(px(16.0))
                .child(empty_state(
                    theme,
                    IconName::Wifi,
                    "No other devices found on the LAN yet",
                    Some(SharedString::from(
                        "GhostDesk devices on the same subnet with mDNS enabled appear here automatically for zero-latency direct connections",
                    )),
                )),
        );
    } else {
        let mut list = div().flex().flex_col();
        for (idx, peer) in view.lan_peers.iter().enumerate() {
            let is_last = idx + 1 == view.lan_peers.len();
            let addr_summary = preferred_lan_address_label(&peer.addresses);
            let peer = (*peer).clone();
            let peer_address_label = addr_summary.clone();
            let stable_id = SharedString::from(format!("lan-peer-{}", peer.endpoint_id));

            list =
                list.child(
                    div()
                        .id(stable_id)
                        .px(px(8.0))
                        .py(px(9.0))
                        .rounded(theme.radius_ctrl)
                        .hover(move |style| style.bg(theme.hover))
                        .when(!is_last, |row| row.border_b_1().border_color(theme.border))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(px(9.0))
                                .child(status_dot(theme, true))
                                .child(os_badge(theme, peer.os, true))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_size(theme.text_sm)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .truncate()
                                                .child(peer.device_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(theme.text_xs)
                                                .text_color(theme.muted)
                                                .truncate()
                                                .child(format!(
                                                    "{} · {}",
                                                    lan_peer_os_label(peer.os),
                                                    peer_address_label
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .gap(px(6.0))
                                .child(soft_tag(theme, "LAN direct"))
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "lan-connect-{}",
                                        peer.endpoint_id
                                    )))
                                    .xsmall()
                                    .label("Connect")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.open_lan_connect_modal(
                                            &peer,
                                            &peer_address_label,
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        ),
                );
        }
        card = card.child(list);
    }

    card.into_any_element()
}

/// PIN label used in a copied invite; the parser relies on the same text.
pub(super) const INVITE_PIN_LABEL: &str = "PIN";

pub fn parse_assist_share_input(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }

    let prefix = ghostdesk_application::directory::device_service::SHARE_TICKET_PREFIX;
    if let Some(start) = trimmed.find(prefix) {
        let rest = &trimmed[start..];
        let payload = &rest[prefix.len()..];
        let payload_len = payload
            .find(|ch: char| !is_ticket_char(ch))
            .unwrap_or(payload.len());
        // Single-line inputs drop line breaks on paste, so the invite's "PIN:" label can end up
        // glued to the ticket. A colon never occurs in the payload, so it marks that label.
        let payload_len = if payload[payload_len..].starts_with(':') {
            payload[..payload_len]
                .strip_suffix(INVITE_PIN_LABEL)
                .map_or(payload_len, str::len)
        } else {
            payload_len
        };
        let ticket_len = prefix.len() + payload_len;
        if ticket_len > prefix.len() {
            let ticket = rest[..ticket_len].to_owned();
            let surrounding = format!("{} {}", &trimmed[..start], &rest[ticket_len..]);
            let pin = extract_pin_from_text(&surrounding);
            return (ticket, pin);
        }
    }

    if let Some(pin_code) = extract_pin_from_text(trimmed)
        && let Some(target) = extract_target_without_pin(trimmed)
    {
        return (target, Some(pin_code));
    }

    (trimmed.to_owned(), None)
}

fn is_ticket_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+' | '/' | '=')
}

fn extract_pin_from_text(text: &str) -> Option<String> {
    for label in ["PIN", "pin", "Pin", "Passphrase", "Password"] {
        if let Some(pos) = text.find(label) {
            let tail = &text[pos + label.len()..];
            let mut digits = String::with_capacity(6);
            let mut started = false;
            for ch in tail.chars() {
                if ch.is_ascii_digit() {
                    started = true;
                    digits.push(ch);
                    if digits.len() == 6 {
                        return Some(digits);
                    }
                } else if (!started && (ch.is_whitespace() || matches!(ch, ':' | '=' | '-')))
                    || (started && (ch == ' ' || ch == '-'))
                {
                    continue;
                } else {
                    break;
                }
            }
        }
    }

    let tokens: Vec<&str> = text
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ':' | ',' | ';' | '(' | ')'))
        .filter(|tok| !tok.is_empty())
        .collect();

    for pair in tokens.windows(2) {
        if pair[0].len() == 3
            && pair[1].len() == 3
            && pair[0].chars().all(|ch| ch.is_ascii_digit())
            && pair[1].chars().all(|ch| ch.is_ascii_digit())
        {
            return Some(format!("{}{}", pair[0], pair[1]));
        }
    }

    tokens
        .into_iter()
        .find(|tok| tok.len() == 6 && tok.chars().all(|ch| ch.is_ascii_digit()))
        .map(str::to_owned)
}

fn extract_target_without_pin(text: &str) -> Option<String> {
    text.split(|ch: char| ch.is_whitespace() || matches!(ch, ':' | ',' | ';' | '(' | ')'))
        .find(|tok| {
            tok.len() >= 10
                && tok
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
                && tok.chars().any(|ch| ch.is_ascii_digit())
        })
        .map(str::to_owned)
}

pub fn format_pin(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    if chars.len() == 6 {
        let left: String = chars[..3].iter().collect();
        let right: String = chars[3..].iter().collect();
        format!("{left} {right}")
    } else {
        chars.into_iter().collect()
    }
}

pub fn preferred_lan_address_label(addresses: &[String]) -> String {
    fn strip_port(raw: &str) -> &str {
        if let Some(rest) = raw.strip_prefix('[')
            && let Some((host, _)) = rest.split_once(']')
        {
            return host;
        }
        raw.rsplit_once(':')
            .and_then(|(host, port)| {
                (!host.contains(':') && port.chars().all(|c| c.is_ascii_digit())).then_some(host)
            })
            .unwrap_or(raw)
    }
    let is_private_lan = |addr: &str| -> bool {
        let host = strip_port(addr.trim());
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return match ip {
                std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
                std::net::IpAddr::V6(v6) => {
                    let seg0 = v6.segments()[0];
                    (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
                }
            };
        }
        false
    };
    addresses
        .iter()
        .find(|addr| is_private_lan(addr))
        .map(|addr| strip_port(addr.trim()).to_owned())
        .unwrap_or_else(|| "Same-subnet direct connection".to_owned())
}

pub fn compact_ticket(ticket: &str) -> String {
    let chars: Vec<char> = ticket.chars().collect();
    if chars.len() <= 24 {
        ticket.to_owned()
    } else {
        let head: String = chars[..12].iter().collect();
        let tail: String = chars[chars.len() - 6..].iter().collect();
        format!("{head}…{tail}")
    }
}
