//! @author kongweiguang

use ghostdesk_ui::session::fullscreen_hud::{FULLSCREEN_HOVER_LEAVE_GRACE, HoverUpdate};
use ghostdesk_ui::{FULLSCREEN_INITIAL_REVEAL_DURATION, FullscreenHudState};

fn leave_token(update: HoverUpdate) -> (u64, u64) {
    let HoverUpdate::StartGrace {
        generation,
        leave_generation,
    } = update
    else {
        panic!("expected hover leave grace transition, got {update:?}");
    };
    (generation, leave_generation)
}

#[test]
fn full_width_edge_reveals_and_measured_toolbar_retains_hover() {
    use gpui_kit::{Bounds, point, px, size};
    let width = px(1536.5);
    let bar = Bounds::new(point(px(550.), px(0.)), size(px(436.5), px(36.)));
    let mut hud = FullscreenHudState::default();
    let generation = hud.set_active(true);
    hud.on_initial_reveal_timeout(generation);
    hud.set_hide_trigger_strip(true);
    assert_eq!(FULLSCREEN_HOVER_LEAVE_GRACE.as_millis(), 800);
    for x in [0., 768., 1536.25] {
        assert_eq!(
            hud.pointer_moved(point(px(x), px(3.9)), width, None, false),
            HoverUpdate::Reveal
        );
        let gap = point(px(if x < 768. { 220. } else { 1200. }), px(5.));
        let first = leave_token(hud.pointer_moved(gap, width, Some(bar), false));
        assert!(hud.is_revealed());
        assert_eq!(
            hud.pointer_moved(gap, width, Some(bar), false),
            HoverUpdate::Unchanged
        );
        assert_eq!(
            hud.pointer_moved(point(px(970.), px(25.)), width, Some(bar), false),
            HoverUpdate::Unchanged
        );
        assert!(!hud.on_hover_leave_timeout(first.0, first.1));
        assert!(hud.is_revealed());
        let second =
            leave_token(hud.pointer_moved(point(px(970.), px(36.)), width, Some(bar), false));
        assert!(!hud.on_hover_leave_timeout(first.0, first.1));
        assert!(hud.is_revealed());
        assert!(hud.on_hover_leave_timeout(second.0, second.1));
        assert!(!hud.is_revealed());
    }
    for (x, y) in [(-0.5, 0.), (1536.5, 1.), (550., -0.5), (550., 4.)] {
        assert_eq!(
            hud.pointer_moved(point(px(x), px(y)), width, None, false),
            HoverUpdate::Unchanged
        );
    }
    assert_eq!(
        hud.pointer_moved(point(px(700.), px(1.)), width, None, true),
        HoverUpdate::Unchanged
    );
    assert!(!hud.is_revealed());
}

#[test]
fn canvas_click_dismisses_only_transient_reveals() {
    use gpui_kit::{point, px};
    let mut hud = FullscreenHudState::default();
    let generation = hud.set_active(true);
    assert!(hud.dismiss_transient_reveal());
    assert!(!hud.is_revealed());
    assert!(!hud.on_initial_reveal_timeout(generation));
    hud.set_hovered(true);
    assert!(!hud.dismiss_transient_reveal());
    let leaving = leave_token(hud.pointer_moved(point(px(20.), px(100.)), px(1200.), None, false));
    assert!(hud.dismiss_transient_reveal());
    assert!(!hud.is_revealed());
    assert!(!hud.on_hover_leave_timeout(leaving.0, leaving.1));
    hud.toggle_pinned();
    assert!(!hud.dismiss_transient_reveal());
    assert!(hud.is_revealed());
    hud.toggle_pinned();
    hud.set_menu_open(true);
    assert!(!hud.dismiss_transient_reveal());
    assert!(hud.is_revealed());
}

#[test]
fn measured_bar_owns_cursor_only_while_pointer_is_on_visible_bar() {
    use gpui_kit::{Bounds, point, px, size};
    let mut hud = FullscreenHudState::default();
    let width = px(1920.);
    let button = point(px(1050.), px(16.));
    let edge = point(px(5.), px(1.));
    let bar = Some(Bounds::new(
        point(px(760.), px(0.)),
        size(px(400.), px(36.)),
    ));
    hud.set_active(true);
    hud.pointer_moved(button, width, bar, false);
    assert!(hud.is_pointer_over_bar());
    hud.pointer_moved(edge, width, bar, false);
    assert!(!hud.is_pointer_over_bar());
    hud.pointer_moved(button, width, bar, false);
    hud.set_hovered(false);
    assert!(!hud.is_pointer_over_bar());
    hud.pointer_moved(button, width, bar, false);
    assert!(hud.is_pointer_over_bar());
    hud.reset_interaction();
    hud.pointer_moved(button, width, bar, false);
    assert!(!hud.is_pointer_over_bar());
    hud.pointer_moved(edge, width, None, false);
    assert!(!hud.is_pointer_over_bar());
    hud.pointer_moved(button, width, bar, false);
    assert!(hud.is_pointer_over_bar());
    hud.set_active(false);
    assert!(!hud.is_pointer_over_bar());
}

#[test]
fn leaving_window_reset_and_exit_cancel_grace_immediately() {
    use gpui_kit::{Bounds, point, px, size};
    let mut hud = FullscreenHudState::default();
    let generation = hud.set_active(true);
    hud.on_initial_reveal_timeout(generation);
    let bar = Bounds::new(point(px(300.), px(0.)), size(px(400.), px(36.)));
    let clear_events: [fn(&mut FullscreenHudState); 3] = [
        FullscreenHudState::reset_interaction,
        |hud| {
            hud.set_hovered(false);
        },
        |hud| {
            hud.set_active(false);
        },
    ];
    for clear in clear_events {
        hud.pointer_moved(point(px(310.), px(1.)), px(1000.), Some(bar), false);
        let token =
            leave_token(hud.pointer_moved(point(px(310.), px(37.)), px(1000.), Some(bar), false));
        assert!(hud.is_revealed());
        clear(&mut hud);
        assert!(!hud.is_revealed());
        assert!(!hud.on_hover_leave_timeout(token.0, token.1));
    }
}

#[test]
fn reset_releases_menu_hover_and_pin_without_exiting_native_fullscreen() {
    let mut hud = FullscreenHudState::default();
    let generation = hud.set_active(true);
    hud.set_hide_trigger_strip(true);
    hud.set_hovered(true);
    hud.toggle_pinned();
    hud.set_menu_open(true);
    hud.reset_interaction();
    assert!(hud.is_active());
    assert!(hud.is_trigger_strip_hidden());
    assert!(!hud.is_revealed());
    assert!(!hud.on_initial_reveal_timeout(generation));
    assert!(hud.set_hovered(true));
}

#[test]
fn rapid_edge_to_button_move_survives_until_first_expanded_layout() {
    use gpui_kit::{Bounds, point, px, size};
    let mut hud = FullscreenHudState::default();
    let generation = hud.set_active(true);
    let bar = Bounds::new(point(px(300.), px(0.)), size(px(400.), px(36.)));
    let button = point(px(660.), px(19.));
    let width = px(1000.);
    hud.pointer_moved(button, width, Some(bar), false);
    hud.on_initial_reveal_timeout(generation);
    assert!(hud.is_revealed());
    let token = leave_token(hud.pointer_moved(point(px(800.), px(19.)), width, Some(bar), false));
    assert!(hud.on_hover_leave_timeout(token.0, token.1));
    assert_eq!(
        hud.pointer_moved(point(px(660.), px(0.)), width, None, false),
        HoverUpdate::Reveal
    );
    assert_eq!(
        hud.pointer_moved(button, width, None, false),
        HoverUpdate::Unchanged
    );
    assert!(hud.is_revealed());
    assert_eq!(
        hud.pointer_moved(button, width, Some(bar), false),
        HoverUpdate::Unchanged
    );
    let token = leave_token(hud.pointer_moved(point(px(660.), px(50.)), width, Some(bar), false));
    assert!(hud.on_hover_leave_timeout(token.0, token.1));
}

#[test]
fn pending_native_toggle_keeps_current_toolbar_until_confirmed() {
    let mut hud = FullscreenHudState::default();
    let now = std::time::Instant::now();
    hud.request_toggle(false, now);
    assert!(!hud.is_active());
}

#[test]
fn entering_fullscreen_reveals_then_hides_on_matching_generation_timeout() {
    assert_eq!(FULLSCREEN_INITIAL_REVEAL_DURATION.as_millis(), 2500);

    let mut hud = FullscreenHudState::default();
    assert!(!hud.is_active());
    assert!(!hud.is_revealed());

    let gen1 = hud.set_active(true);
    assert_eq!(gen1, 1);
    assert!(hud.is_active());
    assert!(hud.is_revealed());

    assert!(hud.on_initial_reveal_timeout(gen1));
    assert!(hud.is_active());
    assert!(!hud.is_revealed());

    assert!(!hud.on_initial_reveal_timeout(gen1));
}

#[test]
fn stale_generation_timeout_never_hides_newer_fullscreen_session() {
    let mut hud = FullscreenHudState::default();
    let gen1 = hud.set_active(true);
    let gen2 = hud.set_active(false);
    let gen3 = hud.set_active(true);

    assert!(gen1 < gen2 && gen2 < gen3);
    assert!(hud.is_revealed());

    assert!(!hud.on_initial_reveal_timeout(gen1));
    assert!(!hud.on_initial_reveal_timeout(gen2));
    assert!(hud.is_revealed());

    assert!(hud.on_initial_reveal_timeout(gen3));
    assert!(!hud.is_revealed());
}

#[test]
fn hover_pin_and_open_menu_each_keep_fullscreen_hud_revealed() {
    let mut hud = FullscreenHudState::default();
    let generation = hud.set_active(true);
    assert!(hud.on_initial_reveal_timeout(generation));
    assert!(!hud.is_revealed());

    assert!(hud.set_hovered(true));
    assert!(hud.is_revealed());
    assert!(hud.set_hovered(false));
    assert!(!hud.is_revealed());

    assert!(hud.toggle_pinned());
    assert!(hud.is_revealed());
    assert!(!hud.toggle_pinned());
    assert!(!hud.is_revealed());

    hud.set_menu_open(true);
    assert!(hud.is_revealed());
    hud.set_menu_open(false);
    assert!(!hud.is_revealed());
}

#[test]
fn sync_with_window_fullscreen_reconciles_external_os_transitions() {
    let mut hud = FullscreenHudState::default();

    assert_eq!(hud.sync_with_window_fullscreen(false), None);

    let gen_enter = hud
        .sync_with_window_fullscreen(true)
        .expect("entering fullscreen should return a new generation");
    assert!(hud.is_active());
    assert!(hud.is_revealed());
    assert_eq!(hud.sync_with_window_fullscreen(true), None);

    let gen_exit = hud
        .sync_with_window_fullscreen(false)
        .expect("exiting fullscreen should return a new generation");
    assert!(gen_exit > gen_enter);
    assert!(!hud.is_active());
    assert!(!hud.is_revealed());
    assert!(!hud.on_initial_reveal_timeout(gen_enter));
}

#[test]
fn hide_trigger_strip_hides_collapsed_bar_while_preserving_hover_reveal() {
    let mut hud = FullscreenHudState::default();
    assert!(!hud.is_trigger_strip_hidden());
    assert!(!hud.should_render_trigger_strip());

    let gen1 = hud.set_active(true);
    assert!(!hud.should_render_trigger_strip());
    assert!(hud.on_initial_reveal_timeout(gen1));
    assert!(hud.should_render_trigger_strip());

    assert!(hud.toggle_hide_trigger_strip());
    assert!(hud.is_trigger_strip_hidden());
    assert!(!hud.should_render_trigger_strip());

    assert!(hud.set_hovered(true));
    assert!(hud.is_revealed());
    assert!(!hud.should_render_trigger_strip());
    assert!(hud.set_hovered(false));
    assert!(!hud.is_revealed());
    assert!(!hud.should_render_trigger_strip());

    let _ = hud.set_active(false);
    let gen2 = hud.set_active(true);
    assert!(hud.is_trigger_strip_hidden());
    assert!(hud.on_initial_reveal_timeout(gen2));
    assert!(!hud.should_render_trigger_strip());

    hud.set_hide_trigger_strip(false);
    assert!(hud.should_render_trigger_strip());
}

#[test]
fn async_fullscreen_toggle_guard_prevents_stale_window_state_flicker() {
    use std::time::{Duration, Instant};

    use ghostdesk_ui::session::fullscreen_hud::FULLSCREEN_TRANSITION_GUARD_DURATION;

    let mut hud = FullscreenHudState::default();
    let t0 = Instant::now();
    assert!(hud.request_toggle(false, t0));
    assert!(!hud.request_toggle(false, t0 + Duration::from_millis(100)));
    assert_eq!(hud.sync_with_window_fullscreen(false), None);
    assert_eq!(hud.sync_with_window_fullscreen(true), Some(1));
    let t1 = t0 + Duration::from_millis(250);
    assert!(hud.request_toggle(true, t1));
    assert!(hud.is_revealed());
    assert!(!hud.request_toggle(true, t1 + Duration::from_millis(200)));
    assert!(hud.request_toggle(true, t1 + FULLSCREEN_TRANSITION_GUARD_DURATION));
    assert_eq!(hud.sync_with_window_fullscreen(false), Some(2));
    assert!(!hud.is_active());
}
