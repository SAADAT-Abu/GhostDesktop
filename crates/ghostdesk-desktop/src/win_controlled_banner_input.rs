//! @author kongweiguang

use ghostdesk_application::ports::media::GHOSTDESK_INJECTED_EXTRA_INFO;

pub(crate) const HT_CAPTION: u32 = 2;
pub(crate) const MA_NOACTIVATE: isize = 3;
pub(crate) const MA_NOACTIVATEANDEAT: isize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputOrigin {
    GhostDeskTagged,
    Untagged,
}

pub(crate) fn classify_pointer_origin(extra_info: usize) -> InputOrigin {
    if extra_info == GHOSTDESK_INJECTED_EXTRA_INFO {
        InputOrigin::GhostDeskTagged
    } else {
        InputOrigin::Untagged
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum BannerMouseButton {
    Left,
    Right,
    Middle,
    X(u16),
}

impl BannerMouseButton {
    pub(crate) fn is_xbutton(self) -> bool {
        matches!(self, Self::X(_))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BannerInputEvent {
    ClientDown {
        button: BannerMouseButton,
    },
    ClientDoubleClick {
        button: BannerMouseButton,
    },
    ClientUp {
        button: BannerMouseButton,
    },
    ClientMove,
    ClientWheelVertical,
    ClientWheelHorizontal,
    NonClientDown {
        button: BannerMouseButton,
        hit_test: u32,
    },
    NonClientDoubleClick {
        button: BannerMouseButton,
        hit_test: u32,
    },
    NonClientUp {
        button: BannerMouseButton,
    },
    NonClientMove,
    Keyboard,
    MouseActivate,
    CancelMode,
    CaptureChanged,
    Activate {
        active: bool,
    },
    KillFocus,
}

impl BannerInputEvent {
    pub(crate) fn is_xbutton(self) -> bool {
        match self {
            Self::ClientDown { button }
            | Self::ClientDoubleClick { button }
            | Self::ClientUp { button }
            | Self::NonClientDown { button, .. }
            | Self::NonClientDoubleClick { button, .. }
            | Self::NonClientUp { button } => button.is_xbutton(),
            _ => false,
        }
    }
}

pub(crate) fn fallback_outcome_for_missing_state(
    origin: InputOrigin,
    event: BannerInputEvent,
) -> Option<isize> {
    if event == BannerInputEvent::MouseActivate {
        return Some(match origin {
            InputOrigin::GhostDeskTagged => MA_NOACTIVATEANDEAT,
            InputOrigin::Untagged => MA_NOACTIVATE,
        });
    }
    (origin == InputOrigin::GhostDeskTagged).then(|| isize::from(event.is_xbutton()))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TaggedConsumptionSnapshot {
    pub mouse_activate: u64,
    pub mouse_button: u64,
    pub keyboard: u64,
    pub other: u64,
}

impl TaggedConsumptionSnapshot {
    pub fn total(&self) -> u64 {
        self.mouse_activate
            .saturating_add(self.mouse_button)
            .saturating_add(self.keyboard)
            .saturating_add(self.other)
    }

    fn record(&mut self, event: BannerInputEvent) {
        let counter = match event {
            BannerInputEvent::MouseActivate => &mut self.mouse_activate,
            BannerInputEvent::Keyboard => &mut self.keyboard,
            BannerInputEvent::ClientDown { .. }
            | BannerInputEvent::ClientDoubleClick { .. }
            | BannerInputEvent::ClientUp { .. }
            | BannerInputEvent::NonClientDown { .. }
            | BannerInputEvent::NonClientDoubleClick { .. }
            | BannerInputEvent::NonClientUp { .. } => &mut self.mouse_button,
            _ => &mut self.other,
        };
        *counter = counter.saturating_add(1);
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BannerInputContext {
    pub cursor_screen: (i32, i32),
    pub window_origin: (i32, i32),
    pub left_button_down: bool,
    pub has_capture: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BannerOutcome {
    pub consume: bool,
    pub return_value: isize,
    pub set_capture: bool,
    pub release_capture: bool,
    pub move_window_to: Option<(i32, i32)>,
    pub clear_up_dispatch_state_after_forward: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LocalPressCycle {
    button: BannerMouseButton,
    gesture_gen: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LocalActionGrant {
    window_id: isize,
    gesture_gen: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BannerDragSession {
    grab_offset_x: i32,
    grab_offset_y: i32,
}

#[derive(Debug)]
pub(crate) struct BannerInputState {
    window_id: isize,
    gesture_gen: u64,
    active_press: Option<LocalPressCycle>,
    action_authorization: Option<LocalActionGrant>,
    drag: Option<BannerDragSession>,
    tagged_consumption: TaggedConsumptionSnapshot,
    committed_capture_release_guard: bool,
}

impl BannerInputState {
    pub(crate) fn new(window_id: isize) -> Self {
        Self {
            window_id,
            gesture_gen: 0,
            active_press: None,
            action_authorization: None,
            drag: None,
            tagged_consumption: TaggedConsumptionSnapshot::default(),
            committed_capture_release_guard: false,
        }
    }

    pub(crate) fn tagged_consumed_count(&self) -> u64 {
        self.tagged_consumption.total()
    }

    pub(crate) fn tagged_consumption_snapshot(&self) -> TaggedConsumptionSnapshot {
        self.tagged_consumption
    }

    pub(crate) fn advance_gesture_gen(&mut self) {
        self.gesture_gen = self.gesture_gen.wrapping_add(1).max(1);
    }

    pub(crate) fn clear_drag(&mut self) {
        self.drag = None;
    }

    pub(crate) fn active_local_press_generation(&self, hwnd: isize) -> Option<u64> {
        (self.window_id == hwnd)
            .then(|| self.active_press.map(|press| press.gesture_gen))
            .flatten()
    }

    pub(crate) fn take_action_authorization_for_generation(
        &mut self,
        hwnd: isize,
        expected_generation: u64,
    ) -> bool {
        matches!(
            self.action_authorization.take(),
            Some(grant)
                if grant.window_id == hwnd
                    && grant.gesture_gen == self.gesture_gen
                    && grant.gesture_gen == expected_generation
        )
    }

    pub(crate) fn take_action_authorization(&mut self, hwnd: isize) -> bool {
        match self.action_authorization.take() {
            Some(grant) if grant.window_id == hwnd && grant.gesture_gen == self.gesture_gen => true,
            Some(_) | None => false,
        }
    }

    pub(crate) fn finish_forwarded_mouse_up(&mut self) {
        self.committed_capture_release_guard = false;
        self.action_authorization = None;
    }

    pub(crate) fn clear_all(&mut self) {
        self.active_press = None;
        self.action_authorization = None;
        self.drag = None;
        self.committed_capture_release_guard = false;
    }

    fn begin_local_press(&mut self, button: BannerMouseButton) {
        self.action_authorization = None;
        self.committed_capture_release_guard = false;
        if button == BannerMouseButton::Left {
            self.advance_gesture_gen();
            self.active_press = Some(LocalPressCycle {
                button,
                gesture_gen: self.gesture_gen,
            });
        } else {
            self.active_press = None;
        }
    }

    pub(crate) fn process(
        &mut self,
        origin: InputOrigin,
        event: BannerInputEvent,
        ctx: BannerInputContext,
    ) -> BannerOutcome {
        let mut outcome = BannerOutcome::default();
        let tagged = origin == InputOrigin::GhostDeskTagged;
        if tagged {
            self.tagged_consumption.record(event);
        }
        match event {
            BannerInputEvent::Keyboard => outcome.consume = tagged,
            BannerInputEvent::MouseActivate => {
                outcome.consume = true;
                outcome.return_value = if tagged {
                    MA_NOACTIVATEANDEAT
                } else {
                    MA_NOACTIVATE
                };
            }
            BannerInputEvent::ClientDown { button }
            | BannerInputEvent::ClientDoubleClick { button } => {
                if tagged {
                    outcome.consume = true;
                    outcome.return_value = isize::from(event.is_xbutton());
                    self.active_press = None;
                    self.action_authorization = None;
                } else {
                    self.drag = None;
                    self.begin_local_press(button);
                }
            }
            BannerInputEvent::ClientUp { button } => {
                if tagged {
                    outcome.consume = true;
                    outcome.return_value = isize::from(event.is_xbutton());
                    self.active_press = None;
                    self.action_authorization = None;
                } else if self.drag.is_some() {
                    if button == BannerMouseButton::Left {
                        self.drag = None;
                        outcome.consume = true;
                        outcome.release_capture = true;
                    }
                } else if button == BannerMouseButton::Left
                    && let Some(press) = self.active_press.take()
                    && press.button == BannerMouseButton::Left
                {
                    self.action_authorization = Some(LocalActionGrant {
                        window_id: self.window_id,
                        gesture_gen: press.gesture_gen,
                    });
                    self.committed_capture_release_guard = true;
                    outcome.clear_up_dispatch_state_after_forward = true;
                }
            }
            BannerInputEvent::ClientMove | BannerInputEvent::NonClientMove => {
                if tagged {
                    outcome.consume = true;
                } else if self.drag.is_some() && (!ctx.left_button_down || !ctx.has_capture) {
                    self.drag = None;
                    outcome.release_capture = ctx.has_capture;
                } else if let Some(drag) = self.drag {
                    outcome.consume = true;
                    outcome.move_window_to = Some((
                        ctx.cursor_screen.0 - drag.grab_offset_x,
                        ctx.cursor_screen.1 - drag.grab_offset_y,
                    ));
                }
            }
            BannerInputEvent::ClientWheelVertical | BannerInputEvent::ClientWheelHorizontal => {
                outcome.consume = tagged;
            }
            BannerInputEvent::NonClientDown { button, hit_test }
            | BannerInputEvent::NonClientDoubleClick { button, hit_test } => {
                if tagged {
                    outcome.consume = true;
                    outcome.return_value = isize::from(event.is_xbutton());
                    self.active_press = None;
                    self.action_authorization = None;
                } else {
                    self.drag = None;
                    if button == BannerMouseButton::Left && hit_test == HT_CAPTION {
                        self.action_authorization = None;
                        self.active_press = None;
                        self.committed_capture_release_guard = false;
                        self.drag = Some(BannerDragSession {
                            grab_offset_x: ctx.cursor_screen.0 - ctx.window_origin.0,
                            grab_offset_y: ctx.cursor_screen.1 - ctx.window_origin.1,
                        });
                        outcome.consume = true;
                        outcome.set_capture = true;
                    }
                }
            }
            BannerInputEvent::NonClientUp { button } => {
                if tagged {
                    outcome.consume = true;
                    outcome.return_value = isize::from(event.is_xbutton());
                    self.active_press = None;
                    self.action_authorization = None;
                } else if self.drag.is_some() && button == BannerMouseButton::Left {
                    self.drag = None;
                    outcome.consume = true;
                    outcome.release_capture = true;
                }
            }
            BannerInputEvent::CancelMode | BannerInputEvent::KillFocus => {
                let had_custom_drag = self.drag.is_some();
                self.clear_all();
                outcome.release_capture = had_custom_drag;
            }
            BannerInputEvent::CaptureChanged => {
                if self.committed_capture_release_guard {
                    self.committed_capture_release_guard = false;
                } else {
                    self.clear_all();
                }
            }
            BannerInputEvent::Activate { active } => {
                if !active {
                    let had_custom_drag = self.drag.is_some();
                    self.clear_all();
                    outcome.release_capture = had_custom_drag;
                }
            }
        }
        outcome
    }
}
