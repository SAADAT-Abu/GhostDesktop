//! @author kongweiguang

#[path = "fullscreen_hud_state.rs"]
mod state;
pub use state::{
    FULLSCREEN_HOVER_LEAVE_GRACE, FULLSCREEN_INITIAL_REVEAL_DURATION,
    FULLSCREEN_TRANSITION_GUARD_DURATION, FullscreenHudState, HoverUpdate,
};

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Bounds, Context, DispatchPhase, FontWeight,
    MouseExitEvent, MouseMoveEvent, Pixels, Point,
    assets::IconName,
    canvas,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

use crate::{
    session::RemoteSessionView,
    theme::{ThemeTokens, UI_TRANSITION_DURATION, is_motion_allowed, ui_surface::status_dot},
};

fn sample_pointer(
    view: &mut RemoteSessionView,
    position: Point<Pixels>,
    width: Pixels,
    bar: Option<Bounds<Pixels>>,
    dragging: bool,
    cx: &mut Context<RemoteSessionView>,
) {
    let was_over = view.fullscreen_hud.is_pointer_over_bar();
    let update = view
        .fullscreen_hud
        .pointer_moved(position, width, bar, dragging);
    if was_over != view.fullscreen_hud.is_pointer_over_bar() {
        if view.fullscreen_hud.is_pointer_over_bar() {
            view.local_pointer_canvas = None;
        }
        view.sync_local_cursor_visibility();
        cx.notify();
    }
    match update {
        HoverUpdate::Unchanged => {}
        HoverUpdate::Reveal => cx.notify(),
        HoverUpdate::StartGrace {
            generation,
            leave_generation,
        } => {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(FULLSCREEN_HOVER_LEAVE_GRACE)
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view
                        .fullscreen_hud
                        .on_hover_leave_timeout(generation, leave_generation)
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

pub fn render(
    view: &RemoteSessionView,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let revealed = view.fullscreen_hud.is_revealed();
    let pinned = view.fullscreen_hud.is_pinned();
    let online = view.is_streaming();
    let timer_text = view.formatted_elapsed();
    let allow_motion = is_motion_allowed(cx);

    let track_pointer = cx.listener(|view, (position, bar, dragging), window, cx| {
        if window.is_window_active() && window.is_window_hovered() && !view.has_modal_dialog() {
            sample_pointer(
                view,
                *position,
                window.viewport_size().width,
                *bar,
                *dragging,
                cx,
            );
        }
    });
    let leave_window = cx.listener(|view, _: &MouseExitEvent, _, cx| {
        let was_over = view.fullscreen_hud.is_pointer_over_bar();
        let changed = view.fullscreen_hud.set_hovered(false);
        if was_over {
            view.sync_local_cursor_visibility();
        }
        if changed || was_over {
            cx.notify();
        }
    });
    let awaiting_layout = revealed && view.fullscreen_hud.awaiting_bar_layout;
    let measure_bar = cx.listener(|view, bounds, window, cx| {
        if !view.fullscreen_hud.awaiting_bar_layout {
            return;
        }
        view.fullscreen_hud.awaiting_bar_layout = false;
        if window.is_window_active() && window.is_window_hovered() && !view.has_modal_dialog() {
            sample_pointer(
                view,
                window.mouse_position(),
                window.viewport_size().width,
                Some(*bounds),
                cx.has_active_drag() || !view.input_bridge.pressed_mouse_buttons.is_empty(),
                cx,
            );
        }
    });
    let sensor = canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            if awaiting_layout {
                window.defer(cx, move |window, cx| measure_bar(&bounds, window, cx));
            }
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    track_pointer(
                        &(
                            event.position,
                            revealed.then_some(bounds),
                            event.pressed_button.is_some() || cx.has_active_drag(),
                        ),
                        window,
                        cx,
                    );
                }
            });
            window.on_mouse_event(move |event: &MouseExitEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    leave_window(event, window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full();
    let mut hud = div()
        .id("ghostdesk-fullscreen-hud")
        .relative()
        .flex()
        .items_center()
        .justify_center();

    if revealed {
        let bar = div()
            .id("ghostdesk-fullscreen-bar")
            .occlude()
            .h(px(36.0))
            .px(px(12.0))
            .gap(px(10.0))
            .rounded_b(theme.radius_panel)
            .border_1()
            .border_t_0()
            .border_color(theme.popup_border)
            .bg(theme.popup_surface)
            .text_color(theme.foreground)
            .shadow_lg()
            .flex()
            .items_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(status_dot(theme, online))
                    .child(
                        div()
                            .text_size(theme.text_xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(view.device_name.clone()),
                    )
                    .child(
                        div()
                            .font_family(ThemeTokens::mono_font_family())
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(timer_text),
                    ),
            )
            .child(
                div()
                    .w(px(1.0))
                    .h(px(14.0))
                    .flex_shrink_0()
                    .bg(theme.popup_border),
            )
            .child(
                Button::new("fs-hud-control-center")
                    .ghost()
                    .xsmall()
                    .icon(IconName::SlidersHorizontal)
                    .label("Control center")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_control_center(Some(window), cx);
                    })),
            )
            .child(
                Button::new("fs-hud-pin")
                    .ghost()
                    .xsmall()
                    .icon(if pinned {
                        IconName::PinOff
                    } else {
                        IconName::Pin
                    })
                    .tooltip(if pinned { "Unpin" } else { "Pin toolbar" })
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.fullscreen_hud.toggle_pinned();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("fs-hud-exit-fullscreen")
                    .secondary()
                    .xsmall()
                    .icon(IconName::Minimize2)
                    .label("Exit full screen")
                    .tooltip(format!(
                        "Exit full screen ({} / F11)",
                        crate::session::input_bridge::format_local_shortcut(
                            crate::session::input_bridge::LocalShortcutAction::ToggleFullscreen,
                        )
                    ))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_fullscreen(window, cx);
                    })),
            );

        if allow_motion {
            hud = hud.child(bar.with_animation(
                "ghostdesk-fullscreen-reveal",
                Animation::new(UI_TRANSITION_DURATION),
                |bar, progress| bar.opacity(progress),
            ));
        } else {
            hud = hud.child(bar);
        }
    } else {
        let show_strip = view.fullscreen_hud.should_render_trigger_strip();
        hud = hud.w_full().h(px(5.0)).when(show_strip, |strip_host| {
            strip_host.child(
                div()
                    .w(px(64.0))
                    .h(px(5.0))
                    .rounded_b(px(2.5))
                    .bg(theme.popup_surface.opacity(0.88))
                    .border_1()
                    .border_t_0()
                    .border_color(theme.border_strong)
                    .shadow_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().w(px(24.0)).h(px(2.0)).rounded_full().bg(theme.muted)),
            )
        });
    }

    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .flex()
        .justify_center()
        .child(hud.child(sensor))
        .into_any_element()
}
