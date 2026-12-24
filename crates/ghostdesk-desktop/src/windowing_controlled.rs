//! @author kongweiguang

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use ghostdesk_ui::controlled_banner::HostBannerLocalActionGuard;
use ghostdesk_ui::{
    ActiveThemePreferences, BANNER_EDGE_MARGIN_DIP, HostControlledBannerOptions,
    HostControlledBannerView, banner_logical_size_dip,
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Pixels, TitlebarOptions, WeakEntity,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions, px, size,
};
use tracing::warn;

use super::WindowRegistry;
#[cfg(any(windows, target_os = "macos"))]
use crate::win_window_ops::position_host_controlled_banner_window_initial;
#[cfg(windows)]
use crate::win_window_ops::{
    active_host_controlled_banner_local_press_generation,
    apply_host_controlled_banner_window_layout, controlled_banner_window_hwnd,
    reset_host_controlled_banner_window_avoidance,
    set_host_controlled_banner_window_anchor_callback,
    show_host_controlled_banner_window_no_activate,
    take_host_controlled_banner_action_authorization_for_generation,
};
use crate::{
    runtime::{DesktopRuntime, WindowCommand},
    win_window_ops::configure_host_controlled_banner_window,
};

/// Space the toolkit reserves on each side of a self-decorated Linux window: a 20px shadow
/// plus a 1px border. Without adding it back, the banner shrinks to a thin line.
const BANNER_FRAME_INSET: f32 = if cfg!(target_os = "linux") { 21.0 } else { 0.0 };

/// Outer window size, including the frame that Linux draws inside the window.
fn banner_window_size(collapsed: bool) -> (f32, f32) {
    let (width, height) = banner_logical_size_dip(collapsed);
    (
        width as f32 + 2.0 * BANNER_FRAME_INSET,
        height as f32 + 2.0 * BANNER_FRAME_INSET,
    )
}

#[cfg(target_os = "macos")]
const BANNER_TOP_MARGIN: f32 = 48.0;
#[cfg(not(target_os = "macos"))]
const BANNER_TOP_MARGIN: f32 = 18.0;
const BANNER_RIGHT_BIAS: f32 = 120.0;

#[cfg(windows)]
struct WindowsBannerLocalActionGuard {
    hwnd: Option<isize>,
}

#[cfg(windows)]
impl HostBannerLocalActionGuard for WindowsBannerLocalActionGuard {
    fn active_local_press_generation(&self) -> Option<u64> {
        self.hwnd
            .and_then(active_host_controlled_banner_local_press_generation)
    }

    fn take_action_authorization(&self, expected_generation: u64) -> bool {
        self.hwnd.is_some_and(|hwnd| {
            take_host_controlled_banner_action_authorization_for_generation(
                hwnd,
                expected_generation,
            )
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExistingBannerOutcome {
    Keep,
    Rebuild,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BannerClearOutcome {
    Cleared,
    Missing,
    Replaced,
}

pub(super) trait ControlledBannerSlot {
    type Handle: Clone + PartialEq;
    type Banner: Clone;

    fn banner_slot(&self) -> &Option<(Self::Handle, Self::Banner)>;

    fn banner_slot_mut(&mut self) -> &mut Option<(Self::Handle, Self::Banner)>;
}

impl ControlledBannerSlot for WindowRegistry {
    type Handle = AnyWindowHandle;
    type Banner = WeakEntity<HostControlledBannerView>;

    fn banner_slot(&self) -> &Option<(Self::Handle, Self::Banner)> {
        &self.controlled_banner
    }

    fn banner_slot_mut(&mut self) -> &mut Option<(Self::Handle, Self::Banner)> {
        &mut self.controlled_banner
    }
}

fn clear_option_if_matching<H: PartialEq, B>(
    slot: &mut Option<(H, B)>,
    expected: &H,
) -> BannerClearOutcome {
    if slot
        .as_ref()
        .is_some_and(|(current, _)| current == expected)
    {
        *slot = None;
        BannerClearOutcome::Cleared
    } else if slot.is_some() {
        BannerClearOutcome::Replaced
    } else {
        BannerClearOutcome::Missing
    }
}

pub(super) fn clear_banner_if_matching<S: ControlledBannerSlot>(
    registry: &RefCell<S>,
    expected: &S::Handle,
) -> BannerClearOutcome {
    let mut guard = registry.borrow_mut();
    clear_option_if_matching(guard.banner_slot_mut(), expected)
}

pub(super) fn sync_existing_banner_slot<S: ControlledBannerSlot>(
    registry: &RefCell<S>,
    refresh: impl FnOnce(&S::Handle, &S::Banner) -> bool,
) -> ExistingBannerOutcome {
    let existing = registry.borrow().banner_slot().clone();
    let Some((handle, banner)) = existing else {
        return ExistingBannerOutcome::Rebuild;
    };
    if refresh(&handle, &banner) {
        return ExistingBannerOutcome::Keep;
    }
    match clear_banner_if_matching(registry, &handle) {
        BannerClearOutcome::Cleared | BannerClearOutcome::Missing => ExistingBannerOutcome::Rebuild,
        BannerClearOutcome::Replaced => ExistingBannerOutcome::Keep,
    }
}

pub(super) fn set_controlled_banner_collapsed(
    desktop_runtime: Arc<DesktopRuntime>,
    registry: &Rc<RefCell<WindowRegistry>>,
    collapsed: bool,
    cx: &mut App,
) {
    let existing = registry.borrow().controlled_banner.clone();
    let Some((handle, weak_banner)) = existing else {
        desktop_runtime.save_controlled_banner_collapsed_async(collapsed);
        return;
    };
    #[cfg(windows)]
    let anchor = desktop_runtime.banner_prefs.snapshot().anchor;
    let applied = handle
        .update(cx, |_, window, cx| {
            #[cfg(windows)]
            let ok = {
                let ok = apply_host_controlled_banner_window_layout(window, collapsed, anchor);
                if ok {
                    window.bounds_changed(cx);
                }
                ok
            };
            #[cfg(not(windows))]
            let ok = {
                let (width, height) = banner_window_size(collapsed);
                window.resize(size(px(width), px(height)));
                true
            };
            let _ = weak_banner.update(cx, |view, cx| {
                let target = if ok { collapsed } else { !collapsed };
                view.set_collapsed(target, cx);
            });
            ok
        })
        .unwrap_or(false);
    if applied {
        desktop_runtime.save_controlled_banner_collapsed_async(collapsed);
    } else {
        warn!("Could not apply the capsule's compact or full layout; restored the previous state");
    }
}

pub(super) fn sync_incoming_host_banner(
    desktop_runtime: Arc<DesktopRuntime>,
    registry: &Rc<RefCell<WindowRegistry>>,
    cx: &mut App,
) {
    if let Some((console_handle, weak_console)) = registry.borrow().console.clone() {
        let _ = console_handle.update(cx, |_, _, cx| {
            let _ = weak_console.update(cx, |view, cx| view.refresh_snapshots(cx));
        });
    }

    let controllers = desktop_runtime.incoming_controller_snapshots();
    if controllers.is_empty() {
        let existing = registry.borrow_mut().controlled_banner.take();
        if let Some((handle, _)) = existing {
            let _ = handle.update(cx, |_, window, _| {
                #[cfg(windows)]
                reset_host_controlled_banner_window_avoidance(window);
                window.remove_window();
            });
        }
        return;
    }

    let existing_outcome = sync_existing_banner_slot(registry, |handle, weak_banner| {
        handle
            .update(cx, |_, window, cx| {
                if !configure_host_controlled_banner_window(window) {
                    warn!("Failed to refresh the banner's native properties; removing the old window and rebuilding");
                    window.remove_window();
                    return false;
                }
                let refreshed = weak_banner.update(cx, |view, cx| view.refresh(cx)).is_ok();
                if !refreshed {
                    warn!("Failed to refresh the banner view; removing the old window and rebuilding");
                    window.remove_window();
                }
                refreshed
            })
            .unwrap_or(false)
    });
    if existing_outcome == ExistingBannerOutcome::Keep {
        return;
    }

    let banner_prefs = desktop_runtime.banner_prefs.snapshot();
    let initial_collapsed = banner_prefs.collapsed;
    #[cfg(any(windows, target_os = "macos"))]
    let initial_anchor = banner_prefs.anchor;
    let bounds = compute_banner_bounds(cx, initial_collapsed);
    let settings = desktop_runtime.cached_settings();
    let theme_prefs = ActiveThemePreferences {
        preference: settings.theme,
        reduce_motion: settings.reduce_motion,
    };
    let bridge = desktop_runtime.ui_bridge();
    let expand_tx = desktop_runtime.window_command_sender();
    let on_expand_tx = expand_tx.clone();
    let on_expand: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = on_expand_tx.send(WindowCommand::OpenBeingControlledConsole);
    });
    let toggle_tx = expand_tx.clone();
    let on_toggle_collapse: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |collapsed| {
        let _ = toggle_tx.send(WindowCommand::SetControlledBannerCollapsed { collapsed });
    });
    let failure_tx = expand_tx.clone();

    let (min_width, min_height) = banner_window_size(true);
    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: (!cfg!(target_os = "macos")).then(|| TitlebarOptions {
            title: Some("GhostDesk · being controlled".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        focus: false,
        show: !cfg!(windows),
        kind: if cfg!(target_os = "linux") {
            WindowKind::Floating
        } else {
            WindowKind::PopUp
        },
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_min_size: Some(size(px(min_width), px(min_height))),
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some(super::LINUX_APP_ID.to_owned()),
        app_owns_titlebar_drag: cfg!(target_os = "macos"),
        ..WindowOptions::default()
    };

    let rt_tick = Arc::clone(&desktop_runtime);
    #[cfg(windows)]
    let rt_anchor = Arc::clone(&desktop_runtime);
    let reg_tick = Rc::clone(registry);
    let reg_release = Rc::clone(registry);

    match gpui_kit::open_window(window_options, cx, move |window, cx| {
        let target_handle = window.window_handle();
        let configured = configure_host_controlled_banner_window(window);
        #[cfg(any(windows, target_os = "macos"))]
        let positioned = configured
            && position_host_controlled_banner_window_initial(
                window,
                initial_collapsed,
                initial_anchor,
            );
        #[cfg(not(any(windows, target_os = "macos")))]
        let positioned = true;
        let ready = configured && positioned;
        #[cfg(windows)]
        if ready {
            window.bounds_changed(cx);
            set_host_controlled_banner_window_anchor_callback(
                window,
                Some(Arc::new(move |anchor| {
                    rt_anchor.save_controlled_banner_anchor_async(anchor);
                })),
            );
        }
        #[cfg(windows)]
        let local_action_guard: Option<Arc<dyn HostBannerLocalActionGuard>> =
            Some(Arc::new(WindowsBannerLocalActionGuard {
                hwnd: controlled_banner_window_hwnd(window),
            }));
        #[cfg(not(windows))]
        let local_action_guard: Option<Arc<dyn HostBannerLocalActionGuard>> = None;

        let entity = cx.new(|cx| {
            HostControlledBannerView::new(
                bridge,
                HostControlledBannerOptions {
                    on_expand_console: on_expand,
                    on_toggle_collapse,
                    initial_collapsed,
                    theme_prefs,
                    local_action_guard,
                },
                window,
                cx,
            )
        });
        let weak_banner = entity.downgrade();

        cx.observe_release(&entity, move |_view, _cx| {
            let mut guard = reg_release.borrow_mut();
            if guard
                .controlled_banner
                .as_ref()
                .is_some_and(|(h, _)| *h == target_handle)
            {
                guard.controlled_banner = None;
            }
        })
        .detach();

        cx.spawn(async move |app| {
            loop {
                app.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                if rt_tick.incoming_controller_snapshots().is_empty() {
                    let rt_close = Arc::clone(&rt_tick);
                    let reg_close = Rc::clone(&reg_tick);
                    app.update(|cx| sync_incoming_host_banner(rt_close, &reg_close, cx));
                    break;
                }
                let alive = weak_banner.update(app, |view, cx| view.refresh(cx)).is_ok();
                if !alive {
                    break;
                }
                let reg_console = Rc::clone(&reg_tick);
                app.update(|cx| {
                    if let Some((console_h, weak_c)) = reg_console.borrow().console.clone() {
                        let _ = console_h.update(cx, |_, _, cx| {
                            let _ = weak_c.update(cx, |view, cx| view.refresh_snapshots(cx));
                        });
                    }
                });
            }
        })
        .detach();

        window.defer(cx, move |window, _cx| {
            if !ready {
                warn!("Failed to configure or place the banner; removing it and using the console's disconnect button");
                window.remove_window();
                let _ = failure_tx.send(WindowCommand::OpenBeingControlledConsole);
            } else {
                #[cfg(windows)]
                {
                    window.bounds_changed(_cx);
                    if !show_host_controlled_banner_window_no_activate(window) {
                        warn!("Failed to show the banner; removing it and using the console's disconnect button");
                        window.remove_window();
                        let _ = failure_tx.send(WindowCommand::OpenBeingControlledConsole);
                    }
                }
            }
        });

        entity
    }) {
        Ok((any_handle, entity)) => {
            registry.borrow_mut().controlled_banner = Some((any_handle, entity.downgrade()));
        }
        Err(err) => {
            warn!(
                "Failed to open the being-controlled banner: {err}; using the console's disconnect button"
            );
            let _ = expand_tx.send(WindowCommand::OpenBeingControlledConsole);
        }
    }
}

fn compute_banner_bounds(cx: &App, collapsed: bool) -> Bounds<Pixels> {
    let (width, height) = banner_window_size(collapsed);
    let edge = BANNER_EDGE_MARGIN_DIP as f32;
    let mut bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    if let Some(display) = cx.primary_display() {
        let db = display.bounds();
        bounds.origin.y = db.origin.y + px(BANNER_TOP_MARGIN);
        let min_x = db.origin.x + px(edge);
        let max_x = (db.origin.x + db.size.width - px(width + edge)).max(min_x);
        bounds.origin.x = (bounds.origin.x + px(BANNER_RIGHT_BIAS)).clamp(min_x, max_x);
    } else {
        bounds.origin.y = px(BANNER_TOP_MARGIN);
    }
    bounds
}

#[cfg(test)]
#[path = "../tests/suites/windowing_controlled.rs"]
mod tests;
