//! @author kongweiguang

use std::sync::atomic::Ordering;

use ghostdesk_application::{KeyState, NormalizedCoord};
use ghostdesk_domain::CursorOverlayPlacement;
use gpui_kit::{
    AnyElement, Bounds, Context, Corners, ExternalPaths, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, canvas, div,
    point, prelude::*, px, size,
};

#[path = "video_canvas_geometry.rs"]
mod geometry;
#[path = "video_canvas_store.rs"]
mod store;

pub use geometry::{
    ScaleMode, ViewportGeometry, WHEEL_MICRO_STEPS_PER_NOTCH, WHEEL_PIXELS_PER_NOTCH,
    compute_cursor_overlay_bounds, compute_cursor_overlay_bounds_at, map_scroll_delta_to_wheel,
};
pub use store::{CursorOverlayStore, VideoFrameStore};

use crate::{
    session::{
        RemoteSessionView,
        input_bridge::{
            REMOTE_CANVAS_CAPTURED_KEY_CONTEXT, REMOTE_CANVAS_KEY_CONTEXT, map_mouse_button,
        },
    },
    theme::ThemeTokens,
};

pub fn render(
    view: &mut RemoteSessionView,
    current_scale_factor: f32,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    view.sync_cursor_snapshot_from_bridge(cx);
    let current_frame = view.frame_store.current_image_with_flag();
    let decision = view.resolve_cursor_render_decision();
    view.last_cursor_decision = decision;
    let cursor_overlay = if decision.overlay.is_some() {
        view.cursor_overlay
            .current_image_with_flag()
            .map(|(img, flag)| (img, flag, view.cursor_overlay.metrics()))
    } else {
        None
    };
    let overlay_placement = decision.overlay;
    let pointer_local = view.local_pointer_canvas;
    let resolution = view.effective_resolution();
    let scale_mode = view.scale_mode;
    let native_scroll = view.native_scroll;
    let entity = cx.entity().clone();
    let measure_entity = entity.downgrade();

    let drawing = canvas(
        move |bounds, window, app| {
            let scale_factor = if current_scale_factor.is_finite() && current_scale_factor > 0.0 {
                current_scale_factor
            } else {
                window.scale_factor()
            };
            if let Some(entity) = measure_entity.upgrade() {
                let view_ref = entity.read(app);
                let bounds_changed = view_ref.canvas_bounds != Some(bounds);
                let scale_changed = (view_ref.window_scale_factor - scale_factor).abs() > 0.001;
                if bounds_changed || scale_changed {
                    app.defer(move |app| {
                        entity.update(app, |view, cx| {
                            view.update_canvas_bounds(bounds, scale_factor, cx);
                        });
                    });
                }
            }
        },
        move |bounds, (), window, _app| {
            let Some((image, painted_flag)) = current_frame else {
                return;
            };
            let scale_factor = if current_scale_factor.is_finite() && current_scale_factor > 0.0 {
                current_scale_factor
            } else {
                window.scale_factor()
            };
            let geometry = ViewportGeometry::new_with_scale_factor(
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                resolution.0,
                resolution.1,
                scale_mode,
                scale_factor,
            );
            let geometry = if scale_mode == ScaleMode::NativeOneToOne {
                geometry.with_native_scroll(native_scroll)
            } else {
                geometry
            };
            let (x, y, width, height) = geometry.image_bounds();
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let image_bounds = Bounds::new(
                point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                size(px(width), px(height)),
            );
            if window
                .paint_image(bounds, image_bounds, Corners::default(), image, 0, false)
                .is_ok()
            {
                painted_flag.store(true, Ordering::Release);
            }

            if let Some((cursor_image, cursor_painted, (cw, ch, hx, hy))) = cursor_overlay {
                let overlay_origin = match overlay_placement {
                    Some(CursorOverlayPlacement::RemoteNormalized { x_norm, y_norm }) => {
                        let (img_x, img_y, img_w, img_h) = geometry.image_bounds();
                        if img_w <= 0.0 || img_h <= 0.0 {
                            None
                        } else {
                            let rel_x = f32::from(x_norm) / 65535.0;
                            let rel_y = f32::from(y_norm) / 65535.0;
                            Some((img_x + rel_x * img_w, img_y + rel_y * img_h))
                        }
                    }
                    Some(CursorOverlayPlacement::LocalPointer) => pointer_local,
                    None => None,
                };
                if let Some((px_x, px_y)) = overlay_origin
                    && let Some((cx_px, cy_px, draw_w, draw_h)) =
                        compute_cursor_overlay_bounds_at(&geometry, (px_x, px_y), cw, ch, hx, hy)
                {
                    let cursor_bounds = Bounds::new(
                        point(bounds.origin.x + px(cx_px), bounds.origin.y + px(cy_px)),
                        size(px(draw_w), px(draw_h)),
                    );
                    if window
                        .paint_image(
                            bounds,
                            cursor_bounds,
                            Corners::default(),
                            cursor_image,
                            0,
                            false,
                        )
                        .is_ok()
                    {
                        cursor_painted.store(true, Ordering::Release);
                    }
                }
            }
        },
    )
    .absolute()
    .inset_0();

    let accent = theme.accent;
    let passthrough = view.can_control_remote() && !view.has_blocking_overlay();

    let mut area = div()
        .id("ghostdesk-session-canvas")
        .relative()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(theme.hero_canvas_bg)
        .track_focus(&view.focus_handle)
        .when(passthrough, |el| {
            el.key_context(if view.input_bridge.is_capturing() {
                REMOTE_CANVAS_CAPTURED_KEY_CONTEXT
            } else {
                REMOTE_CANVAS_KEY_CONTEXT
            })
        })
        .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_2().border_color(accent))
        .on_drop::<ExternalPaths>(cx.listener(|view, paths: &ExternalPaths, window, cx| {
            let raw_paths: Vec<String> = paths
                .paths()
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            if !raw_paths.is_empty() {
                let drop_target = map_window_point(view, window.mouse_position()).map(|coord| {
                    (
                        view.snapshot.active_display_id.unwrap_or(0),
                        coord.x,
                        coord.y,
                    )
                });
                view.handle_dropped_files_at(raw_paths, drop_target, cx);
            }
        }))
        .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
            view.handle_canvas_hover(*hovered, cx);
        }))
        .child(drawing)
        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
            view.handle_mouse_move(event.position, cx);
        }))
        .on_scroll(cx.listener(|view, event: &ScrollEvent, _, cx| {
            handle_scroll(view, event, cx);
        }))
        .on_pinch(cx.listener(|view, event: &PinchEvent, _, cx| {
            handle_pinch(view, event, cx);
        }))
        .on_key_down(
            cx.listener(|view, event: &gpui_kit::KeyDownEvent, window, cx| {
                view.handle_key_down(event, window, cx);
            }),
        )
        .on_key_up(
            cx.listener(|view, event: &gpui_kit::KeyUpEvent, window, cx| {
                view.handle_key_up(event, window, cx);
            }),
        )
        .on_modifiers_changed(cx.listener(
            |view, event: &gpui_kit::ModifiersChangedEvent, window, cx| {
                view.handle_modifiers_changed(event, window, cx);
            },
        ));

    for mouse_button in MouseButton::all() {
        area = area
            .on_mouse_down(
                mouse_button,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    if view.dismiss_open_menus_with_focus(window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if view.fullscreen_hud.dismiss_transient_reveal() {
                        cx.notify();
                    }
                    view.restore_canvas_capture_state(window, cx);
                    view.handle_mouse_button(event.button, KeyState::Pressed, event.position, cx);
                }),
            )
            .on_mouse_up(
                mouse_button,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    view.handle_mouse_button(event.button, KeyState::Released, event.position, cx);
                }),
            )
            .on_mouse_up_out(
                mouse_button,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    view.handle_mouse_button_out(event.button, event.position, cx);
                }),
            );
    }

    area.into_any_element()
}

fn handle_scroll(
    view: &mut RemoteSessionView,
    event: &ScrollEvent,
    cx: &mut Context<RemoteSessionView>,
) {
    if view.has_blocking_overlay() {
        return;
    }
    let resolution = view.effective_resolution();
    if view.scale_mode == ScaleMode::NativeOneToOne
        && event.modifiers.alt
        && let Some(bounds) = view.canvas_bounds
    {
        let (mut dx, mut dy) = match event.delta {
            ScrollDelta::Lines(delta) => (
                delta.x * WHEEL_PIXELS_PER_NOTCH,
                delta.y * WHEEL_PIXELS_PER_NOTCH,
            ),
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
        };
        if event.modifiers.shift && dx == 0.0 {
            dx = dy;
            dy = 0.0;
        }
        let next = ViewportGeometry::clamp_native_scroll_with_scale(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            resolution.0,
            resolution.1,
            view.window_scale_factor,
            (view.native_scroll.0 - dx, view.native_scroll.1 - dy),
        );
        if next != view.native_scroll {
            view.native_scroll = next;
            cx.notify();
        }
        cx.stop_propagation();
        return;
    }

    if !view.can_control_remote() {
        return;
    }
    let scale = view.bridge.wheel_system_scroll_scale();
    let events = view.input_bridge.on_scroll_with_scale(
        event.delta,
        event.modifiers,
        view.snapshot.access_mode,
        view.is_streaming(),
        scale,
    );
    for item in events {
        let _ = view.bridge.send_reliable_input(item);
    }
    cx.stop_propagation();
}

fn handle_pinch(
    view: &mut RemoteSessionView,
    event: &PinchEvent,
    cx: &mut Context<RemoteSessionView>,
) {
    if !view.can_control_remote() || view.has_blocking_overlay() {
        return;
    }
    if matches!(
        event.phase,
        gpui_kit::TouchPhase::Started | gpui_kit::TouchPhase::Moved
    ) && let Some(coord) = map_window_point(view, event.position)
        && let Some(allowed) = view
            .input_bridge
            .on_mouse_move(coord, view.snapshot.access_mode)
    {
        let display_id = view.snapshot.active_display_id.unwrap_or(0);
        let _ = view
            .bridge
            .send_mouse_move(display_id, allowed.x, allowed.y);
    }
    let events = view.input_bridge.on_pinch(
        event.delta,
        event.phase,
        view.snapshot.access_mode,
        view.is_streaming(),
    );
    if !events.is_empty() {
        for item in events {
            let _ = view.bridge.send_reliable_input(item);
        }
        cx.stop_propagation();
    }
}

pub fn map_window_point(
    view: &RemoteSessionView,
    position: Point<Pixels>,
) -> Option<NormalizedCoord> {
    let bounds = view.canvas_bounds?;
    let resolution = view.effective_resolution();
    let geometry = ViewportGeometry::new_with_scale_factor(
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
        resolution.0,
        resolution.1,
        view.scale_mode,
        view.window_scale_factor,
    );
    let geometry = if view.scale_mode == ScaleMode::NativeOneToOne {
        geometry.with_native_scroll(view.native_scroll)
    } else {
        geometry
    };
    geometry.map_to_normalized(
        f32::from(position.x - bounds.origin.x),
        f32::from(position.y - bounds.origin.y),
    )
}

pub fn protocol_mouse_button(button: MouseButton) -> ghostdesk_application::MouseButton {
    map_mouse_button(button)
}
