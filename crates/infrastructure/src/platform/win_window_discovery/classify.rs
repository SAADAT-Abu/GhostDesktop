//! @author kongweiguang

use ghostdesk_application::{
    DiscoveredWindow as Window, DiscoveredWindowKind as Kind, DiscoveredWindowRect as Rect,
    NativeWindowHandle, WindowInstanceToken, WindowRelationFacts, WindowRelationRole,
    classify_window_relation,
};
use std::collections::HashMap;

#[derive(Clone, Copy, Default, Debug)]
pub struct WindowHints {
    pub owner: Option<NativeWindowHandle>,
    pub owner_disabled: bool,
    pub popup_style: bool,
    pub tool_or_no_activate: bool,
}

pub fn eligible(class: &str, visible: bool, cloaked: bool, rect: Rect) -> bool {
    visible
        && !cloaked
        && rect.width > 0
        && rect.height > 0
        && !class.is_empty()
        && ![
            "SysShadow",
            "SysDragImage",
            "IME",
            "MSCTFIME UI",
            "tooltips_class32",
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "DV2ControlHost",
            "CiceroUIWndFrame",
            "ApplicationManager_DesktopShellWindow",
        ]
        .iter()
        .any(|noise| class.eq_ignore_ascii_case(noise))
}

pub fn relation_role(class_name: &str, hints: WindowHints) -> WindowRelationRole {
    relation_role_with_visual_hint(class_name, hints, false)
}

pub fn relation_role_with_visual_hint(
    class_name: &str,
    hints: WindowHints,
    visual_overlay_hint: bool,
) -> WindowRelationRole {
    classify_window_relation(WindowRelationFacts {
        class_name,
        has_owner: hints.owner.is_some(),
        owner_disabled: hints.owner_disabled,
        popup_style: hints.popup_style,
        tool_or_no_activate: hints.tool_or_no_activate,
        visual_overlay_hint,
    })
}

pub fn classify(window: &Window, hints: WindowHints) -> Kind {
    let visual_overlay_hint = window.title.trim().is_empty()
        && window.rect.width <= 640
        && window.rect.height <= 480
        && (hints.popup_style || hints.owner.is_some() || hints.tool_or_no_activate);
    match relation_role_with_visual_hint(&window.token.class_name, hints, visual_overlay_hint) {
        WindowRelationRole::IndependentModal => Kind::ModalDialog,
        WindowRelationRole::VerifiedTransient => Kind::TransientPopup,
        WindowRelationRole::WeaklyAssociatedOverlay => Kind::WeaklyAssociatedOverlay,
        WindowRelationRole::UnrelatedSibling => Kind::Secondary,
    }
}

fn overlap(left: Rect, right: Rect) -> i64 {
    let span = |first: i32, size: i32, second: i32, length: i32| {
        let end = (i64::from(first) + i64::from(size)).min(i64::from(second) + i64::from(length));
        (end - i64::from(first.max(second))).max(0)
    };
    span(left.x, left.width, right.x, right.width)
        * span(left.y, left.height, right.y, right.height)
}

fn anchor(child: &Window, hints: WindowHints, windows: &[(Window, WindowHints)]) -> Option<u64> {
    let candidates = windows.iter().map(|(window, _)| window).filter(|parent| {
        parent.window_id != child.window_id
            && !matches!(
                parent.kind,
                Kind::TransientPopup | Kind::WeaklyAssociatedOverlay
            )
            && parent.app_id == child.app_id
            && (!matches!(
                child.kind,
                Kind::TransientPopup | Kind::WeaklyAssociatedOverlay
            ) || (parent.token.pid == child.token.pid
                && parent.token.process_create_time_100ns == child.token.process_create_time_100ns))
    });
    if let Some(owner) = hints.owner {
        return candidates
            .into_iter()
            .find(|parent| parent.token.handle == owner)
            .map(|parent| parent.window_id);
    }
    if child.kind != Kind::WeaklyAssociatedOverlay {
        return None;
    }
    candidates
        .filter(|parent| !parent.minimized)
        .map(|parent| {
            (
                overlap(child.rect, parent.rect),
                std::cmp::Reverse(parent.z_order),
                parent.window_id,
            )
        })
        .filter(|(area, _, _)| *area > 0)
        .max()
        .map(|(_, _, id)| id)
}

pub const WINDOW_ID_MISS_GRACE_SCANS: u32 = 8;

#[derive(Default)]
pub struct WindowIndex {
    next: u64,
    ids: HashMap<WindowInstanceToken, u64>,
    misses: HashMap<WindowInstanceToken, u32>,
    main: Option<u64>,
}

impl WindowIndex {
    pub fn reconcile(&mut self, windows: Vec<(Window, WindowHints)>, root_pid: u32) -> Vec<Window> {
        self.reconcile_with_grace(windows, root_pid, WINDOW_ID_MISS_GRACE_SCANS)
    }

    pub fn reconcile_with_grace(
        &mut self,
        mut windows: Vec<(Window, WindowHints)>,
        root_pid: u32,
        grace_scans: u32,
    ) -> Vec<Window> {
        let mut previous = std::mem::take(&mut self.ids);
        let mut previous_misses = std::mem::take(&mut self.misses);
        for (window, hints) in &mut windows {
            window.kind = classify(window, *hints);
            window.window_id = previous.remove(&window.token).unwrap_or_else(|| {
                self.next += 1;
                self.next
            });
            previous_misses.remove(&window.token);
            self.ids.insert(window.token.clone(), window.window_id);
        }
        for (token, id) in previous {
            let misses = previous_misses
                .remove(&token)
                .unwrap_or(0)
                .saturating_add(1);
            if misses <= grace_scans {
                self.ids.insert(token.clone(), id);
                self.misses.insert(token, misses);
            }
        }
        self.main = windows
            .iter()
            .map(|(window, _)| window)
            .filter(|window| window.kind == Kind::Secondary)
            .max_by_key(|window| {
                (
                    Some(window.window_id) == self.main,
                    window.token.pid == root_pid,
                    overlap(window.rect, window.rect),
                    std::cmp::Reverse(window.window_id),
                )
            })
            .map(|window| window.window_id);
        for index in 0..windows.len() {
            let (window, hints) = &windows[index];
            let parent = anchor(window, *hints, &windows);
            windows[index].0.parent_window_id = parent;
        }
        windows
            .into_iter()
            .map(|(mut window, _)| {
                if Some(window.window_id) == self.main {
                    window.kind = Kind::Main;
                }
                window
            })
            .collect()
    }
}
