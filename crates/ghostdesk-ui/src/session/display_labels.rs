//! @author kongweiguang

use std::collections::HashMap;

use ghostdesk_application::DisplayDescriptor;

use crate::session::ack_tracker::SystemControlAckTracker;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedDisplayLabel {
    pub display_id: u16,
    pub title: String,
    pub is_virtual: bool,
    pub is_exclusive_virtual: bool,
    pub physical_ordinal: Option<usize>,
    pub virtual_ordinal: Option<usize>,
}

pub fn effective_display_tabs(displays: &[DisplayDescriptor]) -> Vec<DisplayDescriptor> {
    if !displays.is_empty() {
        return displays.to_vec();
    }
    vec![DisplayDescriptor::default()]
}

pub fn is_exclusive_virtual_display(display: &DisplayDescriptor, physical_count: usize) -> bool {
    display.is_virtual
        && (physical_count == 0 || {
            let lower = display.name.to_ascii_lowercase();
            lower.contains("dedicated virtual display") || lower.contains("super display")
        })
}

pub(in crate::session) fn is_exclusive_in_topology(
    display: &DisplayDescriptor,
    displays: &[DisplayDescriptor],
) -> bool {
    let physical_count = displays.iter().filter(|item| !item.is_virtual).count();
    (physical_count > 0 || displays.len() == 1)
        && is_exclusive_virtual_display(display, physical_count)
}

pub fn resolve_display_labels(displays: &[DisplayDescriptor]) -> Vec<ResolvedDisplayLabel> {
    let mut physical_ordinal = 0usize;
    let mut virtual_ordinal = 0usize;

    displays
        .iter()
        .map(|display| {
            let (phys_ord, virt_ord, list_index) = if display.is_virtual {
                virtual_ordinal += 1;
                (None, Some(virtual_ordinal), 0)
            } else {
                let idx = physical_ordinal;
                physical_ordinal += 1;
                (Some(idx + 1), None, idx)
            };
            let is_exclusive = is_exclusive_in_topology(display, displays);
            let title =
                format_display_tab_title(display, list_index, virt_ord.unwrap_or(0), is_exclusive);
            ResolvedDisplayLabel {
                display_id: display.id,
                title,
                is_virtual: display.is_virtual,
                is_exclusive_virtual: is_exclusive,
                physical_ordinal: phys_ord,
                virtual_ordinal: virt_ord,
            }
        })
        .collect()
}

pub fn format_display_tab_title(
    display: &DisplayDescriptor,
    list_index: usize,
    virtual_ordinal: usize,
    is_exclusive_virtual: bool,
) -> String {
    if is_exclusive_virtual {
        return "Dedicated virtual display".to_owned();
    }
    if display.is_virtual {
        return format!("Virtual display {}", virtual_ordinal.max(1));
    }
    let base = display_tab_label(display);
    if base.starts_with("Display ") {
        return base;
    }
    let num = list_index.saturating_add(1);
    format!("Display {num} ({base})")
}

pub fn display_tab_label(display: &DisplayDescriptor) -> String {
    if display.is_virtual {
        let name = display.name.trim();
        if let Some(rest) = name.strip_prefix("Virtual display") {
            let suffix = rest.trim();
            if !suffix.is_empty() {
                return format!("Virtual display {suffix}");
            }
        }
        return "Dedicated virtual display".to_owned();
    }
    let edid_model = display
        .model_name
        .as_deref()
        .and_then(extract_clean_model_suffix);
    let trimmed = display.name.trim();
    if let Some((num, tail)) = parse_generic_display_name(trimmed, display.id) {
        if let Some(model) = edid_model.or_else(|| extract_clean_model_suffix(tail)) {
            return format!("Display {num} ({model})");
        }
        return format!("Display {num}");
    }
    edid_model.unwrap_or(trimmed).to_owned()
}

fn parse_generic_display_name(trimmed: &str, fallback_id: u16) -> Option<(String, &str)> {
    let fallback_num = || fallback_id.saturating_add(1).to_string();
    if trimmed.is_empty() || is_generic_pnp_placeholder(trimmed) {
        return Some((fallback_num(), ""));
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(prefix_len) = lower
        .strip_prefix(r"\\.\display")
        .map(|r| trimmed.len() - r.len())
        .or_else(|| {
            lower
                .strip_prefix(r"\\?\display")
                .map(|r| trimmed.len() - r.len())
        })
    {
        let after = trimmed[prefix_len..].trim_start();
        let digits: String = after.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        let num = if digits.is_empty() {
            fallback_num()
        } else {
            digits.clone()
        };
        let tail = after[digits.len()..].trim();
        let clean_tail = if tail.starts_with('\\') { "" } else { tail };
        return Some((num, clean_tail));
    }

    if let Some(rest) = trimmed.strip_prefix("Display") {
        return parse_placeholder_ordinal_and_tail(rest, fallback_id);
    }

    for ascii_prefix in ["display", "monitor"] {
        if trimmed.len() >= ascii_prefix.len()
            && trimmed.is_char_boundary(ascii_prefix.len())
            && trimmed[..ascii_prefix.len()].eq_ignore_ascii_case(ascii_prefix)
        {
            return parse_placeholder_ordinal_and_tail(&trimmed[ascii_prefix.len()..], fallback_id);
        }
    }

    None
}

fn parse_placeholder_ordinal_and_tail(rest: &str, fallback_id: u16) -> Option<(String, &str)> {
    if !rest.is_empty()
        && !rest.starts_with(|c: char| {
            c.is_whitespace() || c.is_ascii_digit() || matches!(c, '#' | '-' | '_' | '(')
        })
    {
        return None;
    }
    let after_sep =
        rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '#' | '-' | '_'));
    let digits: String = after_sep
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    let tail = after_sep[digits.len()..].trim();
    if !tail.is_empty() && !tail.starts_with(['(', '-', '·', ':']) {
        return None;
    }
    let num = if digits.is_empty() {
        fallback_id.saturating_add(1).to_string()
    } else {
        digits
    };
    Some((num, tail))
}

fn is_generic_pnp_placeholder(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("generic pnp monitor")
        || raw.eq_ignore_ascii_case("generic non-pnp monitor")
        || raw.eq_ignore_ascii_case("default monitor")
}

fn extract_clean_model_suffix(raw: &str) -> Option<&str> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['-', '·', ':'])
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    if trimmed.is_empty()
        || is_generic_pnp_placeholder(trimmed)
        || parse_generic_display_name(trimmed, 0).is_some_and(|(_, tail)| tail.is_empty())
    {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_virtual_slot_from_name(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let suffix = if lower.starts_with("virtual") {
        &trimmed["virtual".len()..]
    } else {
        return None;
    }
    .trim_start_matches(|c: char| !c.is_ascii_digit());
    let digits: String = suffix.chars().take_while(|c| c.is_ascii_digit()).collect();
    let one_based = digits.parse::<usize>().ok()?;
    one_based.checked_sub(1).and_then(|s| u8::try_from(s).ok())
}

pub fn find_next_available_virtual_slot(
    displays: &[DisplayDescriptor],
    tracked_slots: &[u8],
    max_virtual_displays: usize,
) -> Option<u8> {
    let active_virtual_count = displays.iter().filter(|d| d.is_virtual).count();
    if active_virtual_count >= max_virtual_displays {
        return None;
    }
    let mut used = vec![false; max_virtual_displays];
    for &slot in tracked_slots {
        if let Some(occupied) = used.get_mut(usize::from(slot)) {
            *occupied = true;
        }
    }
    for disp in displays.iter().filter(|d| d.is_virtual) {
        if let Some(slot) = parse_virtual_slot_from_name(&disp.name)
            && let Some(occupied) = used.get_mut(usize::from(slot))
        {
            *occupied = true;
        }
    }
    used.iter()
        .position(|&occupied| !occupied)
        .and_then(|idx| u8::try_from(idx).ok())
}

pub fn reconcile_virtual_display_slots(
    displays: &[DisplayDescriptor],
    virtual_display_slots: &mut HashMap<u16, u8>,
    pending_attach_virtual_slot: &mut Option<u8>,
) {
    virtual_display_slots.retain(|id, _| {
        displays
            .iter()
            .any(|display| display.is_virtual && display.id == *id)
    });
    let Some(slot) = *pending_attach_virtual_slot else {
        return;
    };
    let mut candidates = displays
        .iter()
        .filter(|display| display.is_virtual && !virtual_display_slots.contains_key(&display.id));
    if let (Some(display), None) = (candidates.next(), candidates.next()) {
        virtual_display_slots.insert(display.id, slot);
        *pending_attach_virtual_slot = None;
    }
}

pub(in crate::session) fn reconcile_snapshot_slots(
    previous: &[DisplayDescriptor],
    displays: &[DisplayDescriptor],
    slots: &mut HashMap<u16, u8>,
    tracker: &mut SystemControlAckTracker,
) -> bool {
    if tracker.pending_restore_displays.is_some() || previous == displays {
        return false;
    }
    if tracker.pending_attach.is_some() {
        return reconcile_session_slots(displays, slots, tracker);
    }
    if !slots.is_empty() {
        let mut remapped = HashMap::new();
        for display in displays.iter().filter(|display| display.is_virtual) {
            let name = display.name.trim();
            if let Some(old_id) = existing_display_id(previous, display.id, name)
                && let Some(slot) = slots.get(&old_id)
                && existing_display_id(displays, old_id, name) == Some(display.id)
            {
                remapped.insert(display.id, *slot);
            }
        }
        *slots = remapped;
    }
    false
}

pub(in crate::session) fn reconcile_session_slots(
    displays: &[DisplayDescriptor],
    slots: &mut HashMap<u16, u8>,
    tracker: &mut SystemControlAckTracker,
) -> bool {
    let Some(attach) = &mut tracker.pending_attach else {
        return false;
    };
    let mut candidates = Vec::new();
    for display in displays.iter().filter(|display| display.is_virtual) {
        if candidates.contains(&display.id) {
            return false;
        }
        candidates.push(display.id);
    }
    let mut matched = Vec::with_capacity(attach.existing.len());
    for (id, name) in &attach.existing {
        let Some(previous) = existing_display_id(displays, *id, name) else {
            return false;
        };
        let Some(index) = candidates
            .iter()
            .position(|candidate| *candidate == previous)
        else {
            return false;
        };
        matched.push(candidates.swap_remove(index));
    }
    let mut remapped = HashMap::new();
    for ((id, _), current_id) in attach.existing.iter_mut().zip(matched) {
        if let Some(slot) = slots.get(id) {
            remapped.insert(current_id, *slot);
        }
        *id = current_id;
    }
    *slots = remapped;
    if !attach.accepted {
        return false;
    }
    let [new_id] = candidates.as_slice() else {
        return false;
    };
    slots.insert(*new_id, attach.slot);
    tracker.clear_virtual_display();
    true
}

fn existing_display_id(displays: &[DisplayDescriptor], id: u16, name: &str) -> Option<u16> {
    let mut matches = displays
        .iter()
        .filter(|display| display.is_virtual && display.name.trim().eq_ignore_ascii_case(name));
    if !name.is_empty() {
        let mut named = matches.clone();
        if let (Some(display), None) = (named.next(), named.next()) {
            return Some(display.id);
        }
    }
    matches.any(|display| display.id == id).then_some(id)
}
