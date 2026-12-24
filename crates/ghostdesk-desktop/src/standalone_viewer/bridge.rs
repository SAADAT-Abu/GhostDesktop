//! @author kongweiguang

use ghostdesk_domain::{QuickLaunchApp, SessionId};
use ghostdesk_protocol::RemoteAppWindowCommand;
use ghostdesk_ui::{AppWindowInputEvent, AppWindowQualityPreset, StandaloneAppWindowBridge};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct InputContinuity {
    pub connection_generation: u64,
    pub window_id: u64,
    pub input_epoch: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Ticket {
    pub connection_generation: u64,
    pub window_id: u64,
    pub generation: u64,
    pub stream_slot: Option<u16>,
    pub input_epoch: u64,
}

pub(crate) enum Intent {
    Launch(QuickLaunchApp),
    Input {
        shell: SessionId,
        ticket: Option<Ticket>,
        continuity: Option<InputContinuity>,
        event: AppWindowInputEvent,
        pre_paste: bool,
    },
    Command(SessionId, Option<Ticket>, RemoteAppWindowCommand),
    RequestIdr(SessionId, Option<Ticket>),
    Quality(SessionId, AppWindowQualityPreset),
    Clipboard(bool),
    Reconnect(SessionId),
    Relaunch(SessionId),
    Select(SessionId, Option<u64>, u64),
    Cancel(SessionId),
    Detach(SessionId),
}

pub(crate) struct Bridge {
    pub shell_id: SessionId,
    pub sender: UnboundedSender<Intent>,
    pub ticket: Option<Ticket>,
    pub continuity: Option<InputContinuity>,
    pub candidate_request: Option<u64>,
    pub wheel_system_scroll_scale: ghostdesk_ui::WheelSystemScrollScale,
}

impl Bridge {
    pub fn new(
        shell_id: SessionId,
        ticket: Option<Ticket>,
        continuity: Option<InputContinuity>,
        candidate_request: Option<u64>,
        sender: UnboundedSender<Intent>,
    ) -> Arc<Self> {
        let wheel_system_scroll_scale =
            crate::session_bridge::query_local_wheel_system_scroll_scale();
        Arc::new(Self {
            shell_id,
            ticket,
            continuity,
            candidate_request,
            sender,
            wheel_system_scroll_scale,
        })
    }

    pub fn rebind(
        &self,
        ticket: Option<Ticket>,
        continuity: Option<InputContinuity>,
        candidate_request: Option<u64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            shell_id: self.shell_id,
            ticket,
            continuity,
            candidate_request,
            sender: self.sender.clone(),
            wheel_system_scroll_scale: self.wheel_system_scroll_scale,
        })
    }
}

impl StandaloneAppWindowBridge for Bridge {
    fn send_input(&self, event: AppWindowInputEvent) {
        let _ = self.sender.send(Intent::Input {
            shell: self.shell_id,
            ticket: self.ticket,
            continuity: self.continuity,
            pre_paste: is_paste_input(&event),
            event,
        });
    }
    fn request_resize(&self, width: u32, height: u32, commit: bool) {
        let _ = self.sender.send(Intent::Command(
            self.shell_id,
            self.ticket,
            RemoteAppWindowCommand::Resize {
                width,
                height,
                commit,
            },
        ));
    }
    fn request_focus(&self) {
        let _ = self.sender.send(Intent::Command(
            self.shell_id,
            self.ticket,
            RemoteAppWindowCommand::Focus,
        ));
    }
    fn request_keyframe(&self) {
        let _ = self
            .sender
            .send(Intent::RequestIdr(self.shell_id, self.ticket));
    }
    fn request_restore_window(&self) {
        let _ = self.sender.send(Intent::Command(
            self.shell_id,
            self.ticket,
            RemoteAppWindowCommand::Restore,
        ));
    }
    fn request_restore_original_bounds(&self) {
        let _ = self.sender.send(Intent::Command(
            self.shell_id,
            self.ticket,
            RemoteAppWindowCommand::RestoreOriginalBounds,
        ));
    }
    fn set_quality_preset(&self, preset: AppWindowQualityPreset) {
        let _ = self.sender.send(Intent::Quality(self.shell_id, preset));
    }
    fn set_clipboard_enabled(&self, enabled: bool) {
        let _ = self.sender.send(Intent::Clipboard(enabled));
    }
    fn reconnect(&self) {
        let _ = self.sender.send(Intent::Reconnect(self.shell_id));
    }
    fn relaunch(&self) {
        let _ = self.sender.send(Intent::Relaunch(self.shell_id));
    }
    fn select_candidate(&self, window_id: u64) {
        let _ = self.sender.send(Intent::Select(
            self.shell_id,
            self.candidate_request,
            window_id,
        ));
    }
    fn cancel_launch(&self) {
        let _ = self.sender.send(Intent::Cancel(self.shell_id));
    }
    fn detach_and_close(&self) {
        let _ = self.sender.send(Intent::Detach(self.shell_id));
    }
    fn wheel_system_scroll_scale(&self) -> ghostdesk_ui::WheelSystemScrollScale {
        self.wheel_system_scroll_scale
    }
}

pub(crate) fn is_paste_input(event: &AppWindowInputEvent) -> bool {
    const HID_KEY_V: u16 = 0x19;
    matches!(
        event,
        AppWindowInputEvent::Key {
            hid_usage: Some(hid),
            state: ghostdesk_protocol::KeyState::Pressed,
            modifiers,
            ..
        } if *hid == HID_KEY_V
            && (modifiers.contains(ghostdesk_protocol::ModifierFlags::CTRL)
                || modifiers.contains(ghostdesk_protocol::ModifierFlags::META))
    )
}

pub(crate) fn wire_input(event: AppWindowInputEvent) -> ghostdesk_protocol::AppWindowInputEvent {
    use ghostdesk_protocol::AppWindowInputEvent as Wire;
    match event {
        AppWindowInputEvent::Pointer { pos } => Wire::Pointer { pos },
        AppWindowInputEvent::Button { pos, button, state } => Wire::Button { pos, button, state },
        AppWindowInputEvent::Wheel {
            pos,
            delta_x,
            delta_y,
            high_resolution,
        } => Wire::Wheel {
            pos,
            delta_x,
            delta_y,
            high_resolution,
        },
        AppWindowInputEvent::Key {
            scancode,
            hid_usage,
            state,
            modifiers,
        } => Wire::Key {
            scancode,
            hid_usage,
            state,
            modifiers,
        },
        AppWindowInputEvent::Text { text } => Wire::Text { text },
        AppWindowInputEvent::ReleaseAllModifiers => Wire::ReleaseAll,
    }
}
