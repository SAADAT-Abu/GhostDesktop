//! @author kongweiguang

use crate::session::input_bridge::current_local_os;
use ghostdesk_domain::DeviceOs;
use gpui_kit::base::{GlobalState, InteractiveElementExt as _, StyledExt as _, TextSelection};
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, DispatchPhase, ElementId, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, RenderOnce, StyleRefinement, Styled, Subscription, ViewElement, Window,
    WindowControlArea, canvas, div, prelude::*,
};

const DRAG_THRESHOLD_PX: f32 = 2.0;

pub(crate) const fn uses_explicit_drag(os: DeviceOs) -> bool {
    matches!(os, DeviceOs::MacOs | DeviceOs::Linux)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TitlebarDoubleClickAction {
    None,
    PlatformTitlebarDoubleClick,
    ZoomWindow,
}

pub(crate) const fn titlebar_double_click_action(os: DeviceOs) -> TitlebarDoubleClickAction {
    match os {
        DeviceOs::MacOs => TitlebarDoubleClickAction::PlatformTitlebarDoubleClick,
        DeviceOs::Linux => TitlebarDoubleClickAction::ZoomWindow,
        DeviceOs::Windows | DeviceOs::Unknown => TitlebarDoubleClickAction::None,
    }
}

fn apply_titlebar_double_click(action: TitlebarDoubleClickAction, window: &mut Window) {
    match action {
        TitlebarDoubleClickAction::PlatformTitlebarDoubleClick => window.titlebar_double_click(),
        TitlebarDoubleClickAction::ZoomWindow => window.zoom_window(),
        TitlebarDoubleClickAction::None => {}
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum DragPhase {
    #[default]
    Idle,
    Pressed {
        origin: Point<Pixels>,
    },
    Moving,
    ReleasedForClick,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DragAction {
    #[default]
    None,
    StartMove,
    TitlebarDoubleClick,
}

pub(crate) struct WindowDragState {
    phase: DragPhase,
    last_active: bool,
    _lifecycle: Vec<Subscription>,
}

impl Default for WindowDragState {
    fn default() -> Self {
        Self {
            phase: DragPhase::Idle,
            last_active: false,
            _lifecycle: Vec::new(),
        }
    }
}

impl std::fmt::Debug for WindowDragState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WindowDragState")
            .field("phase", &self.phase)
            .finish()
    }
}

impl WindowDragState {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let last_active = window.is_window_active();
        let activation = cx.observe_window_activation(window, |state, window, _| {
            let active = window.is_window_active();
            state.observe_window_activation(active);
        });
        let release = cx.on_release(|state, _| state.cancel());
        Self {
            phase: DragPhase::Idle,
            last_active,
            _lifecycle: vec![activation, release],
        }
    }

    pub(crate) fn observe_window_activation(&mut self, active: bool) {
        let was_active = self.last_active;
        self.last_active = active;
        if was_active && !active {
            self.cancel();
        }
    }

    pub(crate) fn cancel_if_blocked(&mut self, blocked: bool) {
        if blocked {
            self.cancel();
        }
    }

    pub(crate) fn native_move_taken_over(&mut self) {
        self.cancel();
    }

    pub(crate) fn press(
        &mut self,
        origin: Point<Pixels>,
        default_prevented: bool,
        blocked: bool,
    ) -> bool {
        if default_prevented || blocked {
            self.phase = DragPhase::Idle;
            false
        } else {
            self.phase = DragPhase::Pressed { origin };
            true
        }
    }
    pub(crate) fn capture_press(&mut self, _button: MouseButton, _inside: bool) {
        self.phase = DragPhase::Idle;
    }
    pub(crate) fn capture_move(
        &mut self,
        position: Point<Pixels>,
        pressed_button: Option<MouseButton>,
        inside: bool,
        blocked: bool,
    ) -> (DragAction, bool) {
        let DragPhase::Pressed { origin } = self.phase else {
            if self.phase == DragPhase::Moving
                && (blocked || pressed_button != Some(MouseButton::Left))
            {
                self.phase = DragPhase::Idle;
            }
            return (DragAction::None, false);
        };
        if blocked || pressed_button != Some(MouseButton::Left) {
            self.phase = DragPhase::Idle;
            return (DragAction::None, false);
        }
        if (position - origin).magnitude() > f64::from(DRAG_THRESHOLD_PX) {
            self.phase = DragPhase::Moving;
            return (DragAction::StartMove, true);
        }
        (DragAction::None, !inside)
    }
    pub(crate) fn capture_release(&mut self, button: MouseButton, inside: bool, blocked: bool) {
        self.phase = match self.phase {
            DragPhase::Pressed { .. } if button == MouseButton::Left && inside && !blocked => {
                DragPhase::ReleasedForClick
            }
            _ => DragPhase::Idle,
        };
    }
    pub(crate) fn double_click(&mut self, blocked: bool) -> DragAction {
        if blocked {
            self.phase = DragPhase::Idle;
            return DragAction::None;
        }
        if self.phase == DragPhase::ReleasedForClick {
            self.phase = DragPhase::Idle;
            DragAction::TitlebarDoubleClick
        } else {
            DragAction::None
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.phase = DragPhase::Idle;
    }
}

type DragPressHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

pub(crate) trait TitlebarInteractiveExt: Sized {
    fn titlebar_occlude(self) -> Self;
    fn titlebar_interactive(self) -> Self;
}

impl<E> TitlebarInteractiveExt for E
where
    E: InteractiveElement + Sized,
{
    fn titlebar_occlude(mut self) -> Self {
        self.interactivity().occlude_mouse();
        self
    }

    fn titlebar_interactive(mut self) -> Self {
        self.interactivity().occlude_mouse();
        self.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }
}

fn handle_explicit_drag_press(
    state: &mut WindowDragState,
    origin: Point<Pixels>,
    event: &MouseDownEvent,
    overlay_blocked: bool,
    window: &mut Window,
    cx: &mut App,
    on_press: Option<&DragPressHandler>,
) {
    if !window.default_prevented()
        && !overlay_blocked
        && let Some(on_press) = on_press
    {
        on_press(event, window, cx);
    }
    let default_prevented = window.default_prevented();
    let blocked = overlay_blocked || window.is_fullscreen();
    if state.press(origin, default_prevented, blocked) {
        GlobalState::suppress_text_selection(cx);
    }
}

pub struct WindowDragRegion {
    id: ElementId,
    style: StyleRefinement,
    children: Vec<AnyElement>,
    allow_double_click: bool,
    overlay_blocked: bool,
    on_press: Option<DragPressHandler>,
}

impl WindowDragRegion {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            children: Vec::new(),
            allow_double_click: true,
            overlay_blocked: false,
            on_press: None,
        }
    }

    pub fn allow_double_click(mut self, allow: bool) -> Self {
        self.allow_double_click = allow;
        self
    }
    pub fn overlay_blocked(mut self, blocked: bool) -> Self {
        self.overlay_blocked = blocked;
        self
    }
    pub fn on_press(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_press = Some(Box::new(handler));
        self
    }
}

impl Styled for WindowDragRegion {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for WindowDragRegion {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl IntoElement for WindowDragRegion {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

impl RenderOnce for WindowDragRegion {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            style,
            children,
            allow_double_click,
            overlay_blocked,
            on_press,
        } = self;
        let os = current_local_os();
        if !uses_explicit_drag(os) {
            let render_blocked = overlay_blocked || window.is_fullscreen();
            return div()
                .id(id)
                .when(!render_blocked, |region| {
                    region.window_control_area(WindowControlArea::Drag)
                })
                .children(children)
                .refine_style(&style)
                .when_some(on_press, |region, on_press| {
                    region.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        if !window.default_prevented() && !overlay_blocked {
                            on_press(event, window, cx);
                        }
                    })
                });
        }

        let state = window.use_keyed_state(id.clone(), cx, WindowDragState::new);
        let render_blocked = overlay_blocked || window.is_fullscreen();
        state.update(cx, |state, _| state.cancel_if_blocked(render_blocked));
        let down_state = state.clone();
        let move_state = state.clone();
        let up_state = state.clone();

        div()
            .id(id)
            .when(!render_blocked, |region| {
                region.window_control_area(WindowControlArea::Drag)
            })
            .children(children)
            .relative()
            .refine_style(&style)
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&state, move |state, event: &MouseDownEvent, window, cx| {
                    handle_explicit_drag_press(
                        state,
                        event.position,
                        event,
                        overlay_blocked,
                        window,
                        cx,
                        on_press.as_ref(),
                    );
                }),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _cx| {
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, _window, cx| {
                            if phase == DispatchPhase::Capture {
                                down_state.update(cx, |state, _| {
                                    state.capture_press(
                                        event.button,
                                        bounds.contains(&event.position),
                                    );
                                });
                            }
                        });
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let blocked = overlay_blocked || window.is_fullscreen();
                            let (action, consume) = move_state.update(cx, |state, _| {
                                state.capture_move(
                                    event.position,
                                    event.pressed_button,
                                    bounds.contains(&event.position),
                                    blocked,
                                )
                            });
                            if consume {
                                cx.stop_propagation();
                            }
                            if action == DragAction::StartMove {
                                TextSelection::end(window, cx);
                                cx.stop_active_drag(window);
                                window.start_window_move();
                                move_state.update(cx, |state, _| state.native_move_taken_over());
                            }
                        });
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                let blocked = overlay_blocked || window.is_fullscreen();
                                up_state.update(cx, |state, _| {
                                    state.capture_release(
                                        event.button,
                                        bounds.contains(&event.position),
                                        blocked,
                                    );
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .when(allow_double_click, |region| {
                region.on_double_click(window.listener_for(
                    &state,
                    move |state, _event: &ClickEvent, window, _cx| {
                        let blocked = overlay_blocked || window.is_fullscreen();
                        if state.double_click(blocked) == DragAction::TitlebarDoubleClick {
                            apply_titlebar_double_click(titlebar_double_click_action(os), window);
                        }
                    },
                ))
            })
    }
}

#[cfg(test)]
#[path = "../tests/suites/window_drag_dispatch.rs"]
mod dispatch_tests;
#[cfg(test)]
#[path = "../tests/suites/window_drag_lifecycle.rs"]
mod lifecycle_tests;
#[cfg(test)]
#[path = "../tests/suites/window_drag.rs"]
mod tests;
