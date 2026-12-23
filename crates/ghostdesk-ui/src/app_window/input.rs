//! @author kongweiguang

use ghostdesk_application::ReliableInputEvent;
use ghostdesk_domain::AccessMode;
use gpui_kit::{Context, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, Window};

use super::{AppWindowInputEvent, StandaloneAppLocalAction, StandaloneAppWindowView, menu::Action};
use crate::{InputBridge, KeyDispatchOutcome, LocalShortcutAction};

pub(super) fn keyboard_selection(
    key: &str,
    shift: bool,
    selection: usize,
    count: usize,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match key {
        "up" | "left" => Some((selection + count - 1) % count),
        "tab" if shift => Some((selection + count - 1) % count),
        "down" | "right" | "tab" => Some((selection + 1) % count),
        _ => None,
    }
}

pub(super) fn keyboard_activation(
    key: &str,
    held: bool,
    actions: &[(Action, String)],
    selection: usize,
) -> Option<Action> {
    if held || !matches!(key, "enter" | "space") || actions.is_empty() {
        return None;
    }
    Some(actions[selection % actions.len()].0)
}

impl StandaloneAppWindowView {
    fn send_key(&self, event: ReliableInputEvent) {
        let event = match event {
            ReliableInputEvent::Key {
                scancode,
                hid_usage,
                state,
                modifiers,
            } => AppWindowInputEvent::Key {
                scancode,
                hid_usage,
                state,
                modifiers,
            },
            ReliableInputEvent::UnicodeText { text } => AppWindowInputEvent::Text { text },
            ReliableInputEvent::ReleaseAllModifiers => {
                self.interaction.release();
                return;
            }
            _ => return,
        };
        if matches!(
            event,
            AppWindowInputEvent::Key {
                state: ghostdesk_application::KeyState::Released,
                ..
            }
        ) {
            self.interaction.send_paired_release(event);
        } else {
            self.interaction.send_input(event);
        }
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let mods = stroke.modifiers;
        cx.stop_propagation();
        if mods.alt && key == "f4" && !mods.control && !mods.shift && !mods.platform {
            if !event.is_held {
                self.handle_local_action(StandaloneAppLocalAction::DetachWindow, window, cx);
            }
        } else if let Some(action) = InputBridge::match_remote_app_local_shortcut(stroke) {
            if !event.is_held {
                let pre_events = self.keyboard.release_for_local_shortcut(
                    AccessMode::FullControl,
                    self.interaction.streaming(),
                );
                pre_events
                    .into_iter()
                    .for_each(|event| self.send_key(event));
                let local = match action {
                    LocalShortcutAction::ToggleControlCenter => {
                        StandaloneAppLocalAction::ToggleMenu
                    }
                    LocalShortcutAction::ToggleFullscreen => {
                        StandaloneAppLocalAction::ToggleFullscreen
                    }
                    _ => return,
                };
                self.handle_local_action(local, window, cx);
            }
        } else if self.interaction.menu_open
            || !self.interaction.streaming()
            || self.waiting_for_frame()
            || self.soft_recovery_blocked().is_some()
        {
            let actions = self.actions();
            if key == "escape" && self.interaction.menu_open {
                self.toggle_menu(window, cx);
            } else if !actions.is_empty() {
                let count = actions.len();
                if let Some(action) =
                    keyboard_activation(key, event.is_held, &actions, self.selection)
                {
                    self.activate(action, window, cx);
                    return;
                }
                if let Some(next) = keyboard_selection(key, mods.shift, self.selection, count) {
                    self.selection = next;
                    self.scroll.scroll_to_item(self.selection);
                    cx.notify();
                }
            }
        } else if self.interaction.accepts_input() {
            match self
                .keyboard
                .on_key_down_remote_app(stroke, AccessMode::FullControl, true, false)
            {
                KeyDispatchOutcome::RemoteEvents(events) => {
                    events.into_iter().for_each(|event| self.send_key(event))
                }
                KeyDispatchOutcome::LocalShortcut { pre_events, .. } => pre_events
                    .into_iter()
                    .for_each(|event| self.send_key(event)),
                KeyDispatchOutcome::Ignored => {}
            }
        }
    }

    pub(super) fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(event) = self
            .keyboard
            .on_key_up(&event.keystroke, AccessMode::FullControl)
        {
            self.send_key(event);
        }
        cx.stop_propagation();
    }

    pub(super) fn modifiers(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        let events = if self.interaction.accepts_input() {
            self.keyboard
                .on_modifiers_changed(event.modifiers, AccessMode::FullControl)
        } else {
            self.keyboard
                .on_modifiers_changed_release_only(event.modifiers, AccessMode::FullControl)
        };
        for event in events {
            self.send_key(event);
        }
    }
}
