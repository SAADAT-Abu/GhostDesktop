//! @author kongweiguang

use std::{collections::HashMap, rc::Rc};

use gpui_kit::{
    AnyElement, App, Decorations, Global, Pixels, Subscription, Window, WindowControls, WindowId,
    div, prelude::*,
};
#[cfg(not(target_os = "macos"))]
use gpui_kit::{
    Hsla, MouseButton, Role, TestSupportExt, WindowControlArea,
    assets::IconName,
    component::{Icon, Sizable as _},
};

use ghostdesk_domain::DeviceOs;

use crate::theme::ThemeTokens;
#[cfg(not(target_os = "macos"))]
use crate::{session::input_bridge::current_local_os, window_drag::TitlebarInteractiveExt};

type WindowCloseHandler = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

pub struct WindowCloseRegistry {
    handlers: HashMap<WindowId, WindowCloseHandler>,
    _window_closed: Subscription,
}

impl Global for WindowCloseRegistry {}

impl WindowCloseRegistry {
    fn new(cx: &mut App) -> Self {
        let subscription = cx.on_window_closed(|cx, window_id| {
            if cx.has_global::<WindowCloseRegistry>() {
                cx.update_global::<WindowCloseRegistry, _>(|registry, _| {
                    registry.handlers.remove(&window_id);
                });
            }
        });
        Self {
            handlers: HashMap::new(),
            _window_closed: subscription,
        }
    }

    pub fn contains_window(&self, window_id: WindowId) -> bool {
        self.handlers.contains_key(&window_id)
    }
}

fn ensure_window_close_registry(cx: &mut App) {
    if !cx.has_global::<WindowCloseRegistry>() {
        let registry = WindowCloseRegistry::new(cx);
        cx.set_global(registry);
    }
}

pub fn register_window_should_close(
    window: &mut Window,
    cx: &mut App,
    handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
) {
    let window_id = window.window_handle().window_id();
    let handler: WindowCloseHandler = Rc::new(handler);
    ensure_window_close_registry(cx);
    cx.update_global::<WindowCloseRegistry, _>(|registry, _| {
        registry.handlers.insert(window_id, Rc::clone(&handler));
    });
    let handler_for_os_close = Rc::clone(&handler);
    window.on_window_should_close(cx, move |window, cx| {
        let allow_close = handler_for_os_close(window, cx);
        if allow_close && cx.has_global::<WindowCloseRegistry>() {
            cx.update_global::<WindowCloseRegistry, _>(|registry, _| {
                registry.handlers.remove(&window_id);
            });
        }
        allow_close
    });
}

pub fn request_window_close(window: &mut Window, cx: &mut App) {
    let window_id = window.window_handle().window_id();
    let handler = cx
        .try_global::<WindowCloseRegistry>()
        .and_then(|registry| registry.handlers.get(&window_id).cloned());
    let allow_close = match handler {
        Some(handler) => handler(window, cx),
        None => true,
    };
    if allow_close {
        if cx.has_global::<WindowCloseRegistry>() {
            cx.update_global::<WindowCloseRegistry, _>(|registry, _| {
                registry.handlers.remove(&window_id);
            });
        }
        window.remove_window();
    }
}

pub const fn renders_native_window_controls(platform: DeviceOs, decorations: Decorations) -> bool {
    match platform {
        DeviceOs::MacOs => false,
        DeviceOs::Linux => matches!(decorations, Decorations::Client { .. }),
        DeviceOs::Windows | DeviceOs::Unknown => true,
    }
}

pub const fn uses_explicit_window_controls(platform: DeviceOs, is_fullscreen: bool) -> bool {
    match platform {
        DeviceOs::MacOs => false,
        DeviceOs::Linux => true,
        DeviceOs::Windows | DeviceOs::Unknown => is_fullscreen,
    }
}

pub const fn visible_window_control_count_for(
    platform: DeviceOs,
    decorations: Decorations,
    controls: WindowControls,
) -> usize {
    if !renders_native_window_controls(platform, decorations) {
        return 0;
    }
    let minimize = if controls.minimize { 1 } else { 0 };
    let maximize = if controls.maximize { 1 } else { 0 };
    1 + minimize + maximize
}

pub fn native_window_controls(
    id_prefix: &'static str,
    height: Pixels,
    window: &Window,
    theme: ThemeTokens,
) -> AnyElement {
    #[cfg(target_os = "macos")]
    {
        let _ = (id_prefix, height, window, theme);
        div().into_any_element()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let platform = current_local_os();
        if !renders_native_window_controls(platform, window.window_decorations()) {
            return div().into_any_element();
        }
        let supported = window.window_controls();
        let is_fullscreen = window.is_fullscreen();
        let explicit_actions = uses_explicit_window_controls(platform, is_fullscreen);
        let mut controls = div()
            .id((id_prefix, 0u32))
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .h(height);

        if supported.minimize {
            controls = controls.child(window_control_button(
                (id_prefix, 1u32),
                WindowControlArea::Min,
                IconName::WindowMinimize,
                "Minimize window",
                height,
                explicit_actions,
                theme,
            ));
        }

        if supported.maximize {
            let (icon, label) = if is_fullscreen {
                (IconName::WindowRestore, "Exit full screen")
            } else if window.is_maximized() {
                (IconName::WindowRestore, "Restore window")
            } else {
                (IconName::WindowMaximize, "Maximize window")
            };
            controls = controls.child(window_control_button(
                (id_prefix, 2u32),
                WindowControlArea::Max,
                icon,
                label,
                height,
                explicit_actions,
                theme,
            ));
        }

        controls
            .child(window_control_button(
                (id_prefix, 3u32),
                WindowControlArea::Close,
                IconName::WindowClose,
                "Close window",
                height,
                explicit_actions,
                theme,
            ))
            .into_any_element()
    }
}

#[cfg(not(target_os = "macos"))]
fn window_control_button(
    id: (&'static str, u32),
    area: WindowControlArea,
    icon: IconName,
    aria_label: &'static str,
    height: Pixels,
    explicit_actions: bool,
    theme: ThemeTokens,
) -> AnyElement {
    let is_close = matches!(area, WindowControlArea::Close);
    let hover_bg: Hsla = if is_close {
        theme.window_close_hover
    } else {
        theme.hover
    };
    let active_bg: Hsla = if is_close {
        theme.window_close_hover.opacity(0.85)
    } else {
        theme.selected
    };
    let hover_fg: Hsla = if is_close {
        theme.primary_foreground
    } else {
        theme.foreground
    };

    div()
        .id(id)
        .titlebar_occlude()
        .w(theme.metrics.window_control_width)
        .h(height)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .text_color(theme.muted)
        .role(Role::Button)
        .aria_label(aria_label)
        .window_control_area(area)
        .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
        .active(move |style| style.bg(active_bg).text_color(hover_fg))
        .when(explicit_actions, |button| {
            button
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    dispatch_window_control_action(area, window, cx);
                })
        })
        .child(Icon::new(icon).small())
        .test_support()
        .into_any_element()
}

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WindowControlAction {
    Minimize,
    Zoom,
    Close,
}

#[cfg(not(target_os = "macos"))]
pub(crate) const fn window_control_action(area: WindowControlArea) -> Option<WindowControlAction> {
    match area {
        WindowControlArea::Min => Some(WindowControlAction::Minimize),
        WindowControlArea::Max => Some(WindowControlAction::Zoom),
        WindowControlArea::Close => Some(WindowControlAction::Close),
        WindowControlArea::Drag => None,
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) trait WindowControlTarget {
    fn minimize_window(&self);

    fn zoom_window(&self);

    fn close_window(&mut self, cx: &mut App);
}

#[cfg(not(target_os = "macos"))]
impl WindowControlTarget for Window {
    fn minimize_window(&self) {
        Window::minimize_window(self);
    }

    fn zoom_window(&self) {
        if self.is_fullscreen() {
            self.toggle_fullscreen();
        } else {
            Window::zoom_window(self);
        }
    }

    fn close_window(&mut self, cx: &mut App) {
        request_window_close(self, cx);
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn dispatch_window_control_action<T: WindowControlTarget>(
    area: WindowControlArea,
    target: &mut T,
    cx: &mut App,
) {
    match window_control_action(area) {
        Some(WindowControlAction::Minimize) => target.minimize_window(),
        Some(WindowControlAction::Zoom) => target.zoom_window(),
        Some(WindowControlAction::Close) => target.close_window(cx),
        None => {}
    }
}

#[cfg(test)]
#[path = "../../tests/suites/window_controls.rs"]
mod tests;
