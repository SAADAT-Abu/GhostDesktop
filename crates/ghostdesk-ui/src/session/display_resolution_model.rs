//! @author kongweiguang

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use ghostdesk_application::{DisplayDescriptor, DisplayModeDescriptor};
use gpui_kit::Context;

use crate::session::{
    RemoteSessionView, capabilities::SYSTEM_CONTROL_ACK_TIMEOUT, topbar::resolve_display_labels,
    topbar_tabs::is_exclusive_in_topology,
};

pub const OTHER_RESOLUTIONS_FLYOUT_WIDTH_PX: f32 = 196.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ResolutionPreset {
    #[default]
    Auto,
    Native,
    P1080,
    P1440,
    P2160,
}

pub const VIRTUAL_DISPLAY_PRESET_MODES: [(u32, u32, u16); 13] = [
    (3840, 2160, 60),
    (3440, 1440, 60),
    (2560, 1600, 60),
    (2560, 1440, 60),
    (2560, 1080, 60),
    (1920, 1200, 60),
    (1920, 1080, 60),
    (1680, 1050, 60),
    (1600, 900, 60),
    (1440, 900, 60),
    (1366, 768, 60),
    (1280, 800, 60),
    (1280, 720, 60),
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DisplayResolutionMode {
    #[default]
    FollowRemote,
    FollowLocal,
    AdaptiveWindow,
    Custom {
        width: u32,
        height: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolutionMenuSelectionState {
    pub follow_local_checked: bool,
    pub follow_remote_checked: bool,
    pub adaptive_window_checked: bool,
    pub custom_selected: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingResolutionTransition {
    pub origin_display_id: u16,
    pub target_mode: DisplayResolutionMode,
    pub previous_adaptive: bool,
    pub previous_last_adaptive_target: Option<(u32, u32)>,
    pub previous_explicit_mode: Option<DisplayResolutionMode>,
    pub sent_at: Instant,
}

pub fn begin_resolution_transition(
    explicit_modes: &mut HashMap<u16, DisplayResolutionMode>,
    adaptive_window_resolution: &mut bool,
    last_adaptive_target: &mut Option<(u32, u32)>,
    pending: &mut Option<PendingResolutionTransition>,
    display_id: u16,
    target_mode: DisplayResolutionMode,
    now: Instant,
) {
    let (previous_adaptive, previous_last_adaptive_target, previous_explicit_mode) = match *pending
    {
        Some(existing) if existing.origin_display_id == display_id => (
            existing.previous_adaptive,
            existing.previous_last_adaptive_target,
            existing.previous_explicit_mode,
        ),
        Some(existing) => {
            restore_single_explicit_mode(
                explicit_modes,
                existing.origin_display_id,
                existing.previous_explicit_mode,
            );
            (
                existing.previous_adaptive,
                existing.previous_last_adaptive_target,
                explicit_modes.get(&display_id).copied(),
            )
        }
        None => (
            *adaptive_window_resolution,
            *last_adaptive_target,
            explicit_modes.get(&display_id).copied(),
        ),
    };

    *adaptive_window_resolution = target_mode == DisplayResolutionMode::AdaptiveWindow;
    if target_mode != DisplayResolutionMode::AdaptiveWindow {
        *last_adaptive_target = None;
    }
    explicit_modes.insert(display_id, target_mode);
    *pending = Some(PendingResolutionTransition {
        origin_display_id: display_id,
        target_mode,
        previous_adaptive,
        previous_last_adaptive_target,
        previous_explicit_mode,
        sent_at: now,
    });
}

pub fn commit_resolution_transition(
    explicit_modes: &mut HashMap<u16, DisplayResolutionMode>,
    pending: &mut Option<PendingResolutionTransition>,
    current_active_display_id: u16,
) {
    if let Some(done) = pending.take() {
        if current_active_display_id != done.origin_display_id {
            restore_single_explicit_mode(
                explicit_modes,
                done.origin_display_id,
                done.previous_explicit_mode,
            );
        }
        explicit_modes.insert(current_active_display_id, done.target_mode);
    }
}

pub fn rollback_resolution_transition(
    explicit_modes: &mut HashMap<u16, DisplayResolutionMode>,
    adaptive_window_resolution: &mut bool,
    last_adaptive_target: &mut Option<(u32, u32)>,
    pending: &mut Option<PendingResolutionTransition>,
) -> bool {
    let Some(aborted) = pending.take() else {
        return false;
    };
    *adaptive_window_resolution = aborted.previous_adaptive;
    *last_adaptive_target = aborted.previous_last_adaptive_target;
    restore_single_explicit_mode(
        explicit_modes,
        aborted.origin_display_id,
        aborted.previous_explicit_mode,
    );
    true
}

pub fn rollback_resolution_transition_if_expired(
    explicit_modes: &mut HashMap<u16, DisplayResolutionMode>,
    adaptive_window_resolution: &mut bool,
    last_adaptive_target: &mut Option<(u32, u32)>,
    pending: &mut Option<PendingResolutionTransition>,
    now: Instant,
    timeout: Duration,
) -> bool {
    if pending.is_some_and(|p| now.saturating_duration_since(p.sent_at) >= timeout) {
        rollback_resolution_transition(
            explicit_modes,
            adaptive_window_resolution,
            last_adaptive_target,
            pending,
        )
    } else {
        false
    }
}

fn restore_single_explicit_mode(
    explicit_modes: &mut HashMap<u16, DisplayResolutionMode>,
    display_id: u16,
    previous: Option<DisplayResolutionMode>,
) {
    match previous {
        Some(mode) => {
            explicit_modes.insert(display_id, mode);
        }
        None => {
            explicit_modes.remove(&display_id);
        }
    }
}

pub fn derive_effective_display_resolution_mode(
    explicit_mode: Option<DisplayResolutionMode>,
    adaptive_window_resolution: bool,
    is_virtual_display: bool,
    current_res: (u32, u32),
    baseline_res: (u32, u32),
    local_res: (u32, u32),
) -> DisplayResolutionMode {
    if adaptive_window_resolution {
        return DisplayResolutionMode::AdaptiveWindow;
    }
    if let Some(mode) = explicit_mode
        && !(is_virtual_display && mode == DisplayResolutionMode::FollowRemote)
    {
        return mode;
    }
    if is_virtual_display {
        if current_res == local_res && local_res.0 > 0 && local_res.1 > 0 {
            DisplayResolutionMode::FollowLocal
        } else {
            DisplayResolutionMode::Custom {
                width: current_res.0,
                height: current_res.1,
            }
        }
    } else if current_res.0 > 0
        && current_res.1 > 0
        && baseline_res.0 > 0
        && baseline_res.1 > 0
        && current_res != baseline_res
    {
        DisplayResolutionMode::Custom {
            width: current_res.0,
            height: current_res.1,
        }
    } else {
        DisplayResolutionMode::FollowRemote
    }
}

pub const fn resolve_resolution_menu_selection(
    mode: DisplayResolutionMode,
) -> ResolutionMenuSelectionState {
    match mode {
        DisplayResolutionMode::FollowLocal => ResolutionMenuSelectionState {
            follow_local_checked: true,
            follow_remote_checked: false,
            adaptive_window_checked: false,
            custom_selected: None,
        },
        DisplayResolutionMode::FollowRemote => ResolutionMenuSelectionState {
            follow_local_checked: false,
            follow_remote_checked: true,
            adaptive_window_checked: false,
            custom_selected: None,
        },
        DisplayResolutionMode::AdaptiveWindow => ResolutionMenuSelectionState {
            follow_local_checked: false,
            follow_remote_checked: false,
            adaptive_window_checked: true,
            custom_selected: None,
        },
        DisplayResolutionMode::Custom { width, height } => ResolutionMenuSelectionState {
            follow_local_checked: false,
            follow_remote_checked: false,
            adaptive_window_checked: false,
            custom_selected: Some((width, height)),
        },
    }
}

pub fn sync_baseline_display_resolutions(
    baselines: &mut HashMap<u16, (u32, u32)>,
    displays: &[DisplayDescriptor],
    force_refresh_physical: bool,
) -> bool {
    let mut saw_valid_physical = false;
    let mut active_physical_ids = Vec::new();
    for display in displays {
        if display.is_virtual || display.width == 0 || display.height == 0 {
            continue;
        }
        saw_valid_physical = true;
        active_physical_ids.push(display.id);
        if force_refresh_physical || !baselines.contains_key(&display.id) {
            baselines.insert(display.id, (display.width, display.height));
        }
    }
    if saw_valid_physical {
        baselines.retain(|id, _| active_physical_ids.contains(id));
    }
    saw_valid_physical
}

pub fn resolve_baseline_resolution(
    baselines: &HashMap<u16, (u32, u32)>,
    displays: &[DisplayDescriptor],
    active_display_id: u16,
    fallback_res: (u32, u32),
) -> (u32, u32) {
    if let Some(&res) = baselines.get(&active_display_id) {
        return res;
    }
    if let Some(primary_phys) = displays
        .iter()
        .find(|d| !d.is_virtual && d.is_primary)
        .and_then(|d| baselines.get(&d.id).copied())
    {
        return primary_phys;
    }
    if let Some((_id, &res)) = baselines.iter().min_by_key(|(id, _)| **id) {
        return res;
    }
    displays
        .iter()
        .find(|d| !d.is_virtual && d.width > 0 && d.height > 0)
        .map(|d| (d.width, d.height))
        .unwrap_or(fallback_res)
}

pub fn format_clean_resolution_label(width: u32, height: u32) -> String {
    format!("{width} × {height}")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VirtualDisplayFooterActions {
    pub in_super_screen: bool,
    pub show_close_extend_virtual: bool,
}

pub fn build_display_switcher_labels(displays: &[DisplayDescriptor]) -> Vec<(u16, String)> {
    resolve_display_labels(displays)
        .into_iter()
        .zip(displays.iter())
        .map(|(resolved, disp)| {
            (
                resolved.display_id,
                format!("{} ({} × {})", resolved.title, disp.width, disp.height),
            )
        })
        .collect()
}

pub fn resolve_virtual_display_footer_actions(
    displays: &[DisplayDescriptor],
) -> VirtualDisplayFooterActions {
    let has_super_screen = displays
        .iter()
        .any(|display| is_exclusive_in_topology(display, displays));
    let has_virtual = displays.iter().any(|d| d.is_virtual);
    VirtualDisplayFooterActions {
        in_super_screen: has_super_screen,
        show_close_extend_virtual: !has_super_screen && has_virtual,
    }
}

pub fn build_clean_resolution_candidates(
    reported: &[DisplayModeDescriptor],
    is_virtual_display: bool,
    fallback_resolutions: &[(u32, u32, u16)],
) -> Vec<DisplayModeDescriptor> {
    let mut candidates: Vec<DisplayModeDescriptor> = reported
        .iter()
        .copied()
        .filter(|m| m.width > 0 && m.height > 0)
        .collect();

    if is_virtual_display {
        for (width, height, refresh_hz) in VIRTUAL_DISPLAY_PRESET_MODES {
            candidates.push(DisplayModeDescriptor {
                width,
                height,
                refresh_hz,
            });
        }
        for &(width, height, refresh_hz) in fallback_resolutions {
            if width > 0 && height > 0 {
                candidates.push(DisplayModeDescriptor {
                    width,
                    height,
                    refresh_hz,
                });
            }
        }
    } else if candidates.is_empty() {
        for &(width, height, refresh_hz) in fallback_resolutions {
            if width > 0 && height > 0 {
                candidates.push(DisplayModeDescriptor {
                    width,
                    height,
                    refresh_hz,
                });
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.width
            .cmp(&a.width)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.refresh_hz.cmp(&a.refresh_hz))
    });
    candidates.dedup_by(|a, b| a.width == b.width && a.height == b.height);
    candidates
}

impl RemoteSessionView {
    pub(crate) fn record_pending_resolution_mode(
        &mut self,
        display_id: u16,
        target_mode: DisplayResolutionMode,
        cx: &mut Context<Self>,
    ) {
        begin_resolution_transition(
            &mut self.display_resolution_modes,
            &mut self.adaptive_window_resolution,
            &mut self.last_adaptive_target,
            &mut self.pending_resolution_transition,
            display_id,
            target_mode,
            Instant::now(),
        );
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SYSTEM_CONTROL_ACK_TIMEOUT + Duration::from_millis(60))
                .await;
            let _ = this.update(cx, |view, cx| {
                if rollback_resolution_transition_if_expired(
                    &mut view.display_resolution_modes,
                    &mut view.adaptive_window_resolution,
                    &mut view.last_adaptive_target,
                    &mut view.pending_resolution_transition,
                    Instant::now(),
                    SYSTEM_CONTROL_ACK_TIMEOUT,
                ) {
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
