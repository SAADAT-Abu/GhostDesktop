//! @author kongweiguang

use std::sync::atomic::Ordering;

use ghostdesk_application::{KeyState, NormalizedCoord, ReliableInputEvent};
use gpui_kit::{
    AnyElement, Bounds, Context, Corners, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, canvas, div, point, prelude::*, px, size,
};

use super::{AppWindowInputEvent, CanvasPressOutcome, StandaloneAppWindowView};
use crate::{ScaleMode, ThemeTokens, ViewportGeometry, map_mouse_button};

fn geometry(bounds: Bounds<Pixels>, resolution: (u32, u32), scale: f32) -> ViewportGeometry {
    ViewportGeometry::new_with_scale_factor(
        bounds.size.width.into(),
        bounds.size.height.into(),
        resolution.0,
        resolution.1,
        ScaleMode::Fit,
        scale,
    )
}

impl StandaloneAppWindowView {
    fn map_position(&self, position: Point<Pixels>) -> Option<NormalizedCoord> {
        let (bounds, scale, _) = self.viewport?;
        geometry(bounds, self.frames.resolution(), scale).map_to_normalized(
            (position.x - bounds.origin.x).into(),
            (position.y - bounds.origin.y).into(),
        )
    }

    fn map(&self, position: Point<Pixels>) -> Option<NormalizedCoord> {
        self.interaction
            .accepts_input()
            .then(|| self.map_position(position))
            .flatten()
    }

    fn mouse_up(&mut self, event: &MouseUpEvent) {
        let Some(index) = self
            .pressed
            .iter()
            .position(|pressed| pressed.button == event.button)
        else {
            return;
        };
        let pressed = self.pressed.remove(index);
        let pos = self.map_position(event.position).unwrap_or(pressed.pos);
        self.interaction
            .send_paired_release(AppWindowInputEvent::Button {
                pos,
                button: map_mouse_button(event.button),
                state: KeyState::Released,
            });
    }
}

pub(super) fn render(
    view: &StandaloneAppWindowView,
    theme: ThemeTokens,
    cx: &mut Context<StandaloneAppWindowView>,
) -> AnyElement {
    let weak = cx.weak_entity();
    let paint_weak = cx.weak_entity();
    let previous = view.viewport;
    let resolution = view.frames.resolution();
    let frame = view
        .frames
        .current_image_with_flag()
        .zip(view.interaction.presentation());
    let drawing = canvas(
        move |bounds, window, app| {
            let viewport = (bounds, window.scale_factor(), window.is_maximized());
            if previous != Some(viewport) {
                app.defer(move |app| {
                    if let Some(entity) = weak.upgrade() {
                        entity.update(app, |view, cx| view.measure(viewport, cx));
                    }
                });
            }
        },
        move |bounds, (), window, app| {
            let Some(((image, painted), presentation)) = frame else {
                return;
            };
            let (left, top, width, height) =
                geometry(bounds, resolution, window.scale_factor()).image_bounds();
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let rect = Bounds::new(
                point(bounds.origin.x + px(left), bounds.origin.y + px(top)),
                size(px(width), px(height)),
            );
            match window.paint_image(bounds, rect, Corners::default(), image, 0, false) {
                Ok(()) => {
                    painted.store(true, Ordering::Release);
                    if !presentation.is_painted() {
                        app.defer(move |app| {
                            if let Some(entity) = paint_weak.upgrade() {
                                entity.update(app, |view, cx| {
                                    if view.interaction.presentation().is_some_and(|current| {
                                        current.same_generation(&presentation)
                                    }) {
                                        presentation.mark_painted();
                                        view.first_frame_timer = None;
                                        view.sync_capture_observer();
                                        cx.notify();
                                    }
                                });
                            }
                        });
                    }
                }
                Err(error) => tracing::warn!(%error, "Failed to render the app view"),
            }
        },
    )
    .absolute()
    .inset_0();
    let mut area = div()
        .id("standalone-canvas")
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(theme.hero_canvas_bg)
        .child(drawing)
        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, _| {
            if let Some(pos) = view.map(event.position) {
                for pressed in &mut view.pressed {
                    pressed.pos = pos;
                }
                view.interaction
                    .send_input(AppWindowInputEvent::Pointer { pos });
            }
        }))
        .on_scroll(cx.listener(|view, event: &ScrollEvent, _, cx| {
            if let Some(pos) = view.map(event.position) {
                let scale = view.interaction.bridge.wheel_system_scroll_scale();
                if let Some(ReliableInputEvent::MouseWheel {
                    delta_x,
                    delta_y,
                    high_resolution,
                }) = view.wheel_accumulator.push(event.delta, scale)
                {
                    view.interaction.send_input(AppWindowInputEvent::Wheel {
                        pos,
                        delta_x,
                        delta_y,
                        high_resolution,
                    });
                }
                cx.stop_propagation();
            }
        }));
    for button in MouseButton::all() {
        area = area
            .on_mouse_down(
                button,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    window.focus(&view.focus, cx);
                    let painted = view
                        .interaction
                        .presentation()
                        .is_some_and(|presentation| presentation.is_painted());
                    let pos = view.map_position(event.position);
                    match view.interaction.canvas_press(
                        pos,
                        map_mouse_button(event.button),
                        painted,
                        window.is_window_active(),
                    ) {
                        CanvasPressOutcome::Sent => {
                            if let Some(pos) = pos {
                                view.pressed.push(super::PressedMouse {
                                    button: event.button,
                                    pos,
                                });
                            }
                        }
                        CanvasPressOutcome::Activate => {
                            view.sync_activation_hint(cx);
                            cx.notify();
                        }
                        CanvasPressOutcome::Consumed => {}
                    }
                }),
            )
            .on_mouse_up(
                button,
                cx.listener(|view, event: &MouseUpEvent, _, _| view.mouse_up(event)),
            )
            .on_mouse_up_out(
                button,
                cx.listener(|view, event: &MouseUpEvent, _, _| view.mouse_up(event)),
            );
    }
    area.into_any_element()
}
