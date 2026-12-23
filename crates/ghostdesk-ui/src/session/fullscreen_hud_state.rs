//! @author kongweiguang

use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Pixels, Point, px};

pub const FULLSCREEN_INITIAL_REVEAL_DURATION: Duration = Duration::from_millis(2500);

pub const FULLSCREEN_TRANSITION_GUARD_DURATION: Duration = Duration::from_millis(600);

pub const FULLSCREEN_HOVER_LEAVE_GRACE: Duration = Duration::from_millis(800);
const EDGE_HEIGHT: f32 = 4.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HoverState {
    #[default]
    Outside,
    Inside,
    Leaving,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HoverUpdate {
    Unchanged,
    Reveal,
    StartGrace {
        generation: u64,
        leave_generation: u64,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FullscreenHudState {
    active: bool,
    initial_reveal: bool,
    generation: u64,
    hover: HoverState,
    pointer_over_bar: bool,
    leave_generation: u64,
    pub(super) awaiting_bar_layout: bool,
    pinned: bool,
    menu_open: bool,
    hide_trigger_strip: bool,
    pending_transition: Option<(bool, Instant)>,
}

impl FullscreenHudState {
    pub fn request_toggle(&mut self, native: bool, now: Instant) -> bool {
        if self.pending_transition.is_some_and(|(target, started)| {
            target != native
                && now.saturating_duration_since(started) < FULLSCREEN_TRANSITION_GUARD_DURATION
        }) {
            return false;
        }
        self.pending_transition = Some((!native, now));
        true
    }

    pub fn reset_interaction(&mut self) {
        self.initial_reveal = false;
        self.hover = HoverState::Outside;
        self.pointer_over_bar = false;
        self.awaiting_bar_layout = false;
        self.pinned = false;
        self.menu_open = false;
    }

    pub fn pointer_moved(
        &mut self,
        position: Point<Pixels>,
        width: Pixels,
        bar: Option<Bounds<Pixels>>,
        dragging: bool,
    ) -> HoverUpdate {
        self.pointer_over_bar =
            self.is_revealed() && bar.is_some_and(|bounds| bounds.contains(&position));
        if bar.is_some() {
            self.awaiting_bar_layout = false;
        } else if self.awaiting_bar_layout && self.hover == HoverState::Inside {
            return HoverUpdate::Unchanged;
        }
        let edge = position.x >= px(0.)
            && position.x < width
            && position.y >= px(0.)
            && position.y < px(EDGE_HEIGHT);
        if self.pointer_over_bar
            || (self.active && edge && (!dragging || self.hover == HoverState::Inside))
        {
            if self.set_hovered(true) {
                self.awaiting_bar_layout = bar.is_none();
                return HoverUpdate::Reveal;
            }
        } else if self.hover == HoverState::Inside {
            self.hover = HoverState::Leaving;
            self.leave_generation = self.leave_generation.wrapping_add(1);
            return HoverUpdate::StartGrace {
                generation: self.generation,
                leave_generation: self.leave_generation,
            };
        }
        HoverUpdate::Unchanged
    }

    pub const fn is_pointer_over_bar(&self) -> bool {
        self.pointer_over_bar && self.is_revealed()
    }

    pub fn dismiss_transient_reveal(&mut self) -> bool {
        let before = self.is_revealed();
        self.initial_reveal = false;
        if self.hover == HoverState::Leaving {
            self.hover = HoverState::Outside;
        }
        if !self.is_revealed() {
            self.awaiting_bar_layout = false;
            self.pointer_over_bar = false;
        }
        before != self.is_revealed()
    }

    pub fn on_hover_leave_timeout(&mut self, generation: u64, leave_generation: u64) -> bool {
        self.hover == HoverState::Leaving
            && self.generation == generation
            && self.leave_generation == leave_generation
            && self.set_hovered(false)
    }

    pub fn set_active(&mut self, active: bool) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.reset_interaction();
        self.active = active;
        self.initial_reveal = active;
        self.awaiting_bar_layout = active;
        self.generation
    }

    pub fn sync_with_window_fullscreen(&mut self, window_fullscreen: bool) -> Option<u64> {
        if self
            .pending_transition
            .is_some_and(|(target, _)| target == window_fullscreen)
        {
            self.pending_transition = None;
        }
        if self.active == window_fullscreen {
            return None;
        }
        Some(self.set_active(window_fullscreen))
    }

    pub fn on_initial_reveal_timeout(&mut self, generation: u64) -> bool {
        if self.active && self.generation == generation && self.initial_reveal {
            self.initial_reveal = false;
            return true;
        }
        false
    }

    pub fn set_hovered(&mut self, hovered: bool) -> bool {
        let before = self.is_revealed();
        self.hover = if hovered {
            HoverState::Inside
        } else {
            self.awaiting_bar_layout = false;
            self.pointer_over_bar = false;
            HoverState::Outside
        };
        self.is_revealed() != before
    }

    pub fn toggle_pinned(&mut self) -> bool {
        self.pinned = !self.pinned;
        self.pinned
    }

    pub fn set_menu_open(&mut self, open: bool) {
        if open && self.active && !self.is_revealed() {
            self.awaiting_bar_layout = true;
        }
        self.menu_open = open;
    }

    pub fn set_hide_trigger_strip(&mut self, hide: bool) {
        self.hide_trigger_strip = hide;
    }

    pub fn toggle_hide_trigger_strip(&mut self) -> bool {
        self.hide_trigger_strip = !self.hide_trigger_strip;
        self.hide_trigger_strip
    }

    pub const fn is_trigger_strip_hidden(&self) -> bool {
        self.hide_trigger_strip
    }

    pub const fn should_render_trigger_strip(&self) -> bool {
        self.active && !self.is_revealed() && !self.hide_trigger_strip
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub const fn is_revealed(&self) -> bool {
        self.active
            && (self.initial_reveal
                || !matches!(self.hover, HoverState::Outside)
                || self.pinned
                || self.menu_open)
    }
}
