//! @author kongweiguang

use std::sync::Mutex;

use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoalescedMouseEvent {
    Absolute {
        display_id: u16,
        x_norm: u16,
        y_norm: u16,
    },
    Relative {
        dx: i16,
        dy: i16,
    },
}

#[derive(Debug, Default)]
struct CoalescedMouseState {
    pending_absolute: Option<(u16, u16, u16)>,
    acc_dx: i32,
    acc_dy: i32,
    closed: bool,
}

impl CoalescedMouseState {
    fn pop_next(&mut self) -> Option<CoalescedMouseEvent> {
        if let Some((display_id, x_norm, y_norm)) = self.pending_absolute.take() {
            return Some(CoalescedMouseEvent::Absolute {
                display_id,
                x_norm,
                y_norm,
            });
        }
        if self.acc_dx != 0 || self.acc_dy != 0 {
            let chunk_dx = self.acc_dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            let chunk_dy = self.acc_dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            self.acc_dx -= i32::from(chunk_dx);
            self.acc_dy -= i32::from(chunk_dy);
            return Some(CoalescedMouseEvent::Relative {
                dx: chunk_dx,
                dy: chunk_dy,
            });
        }
        None
    }
}

pub struct MouseMoveCoalescer {
    state: Mutex<CoalescedMouseState>,
    notify: Notify,
}

impl Default for MouseMoveCoalescer {
    fn default() -> Self {
        Self::new()
    }
}

impl MouseMoveCoalescer {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(CoalescedMouseState::default()),
            notify: Notify::new(),
        }
    }

    pub fn push_absolute(&self, display_id: u16, x_norm: u16, y_norm: u16) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if guard.closed {
                return;
            }
            guard.pending_absolute = Some((display_id, x_norm, y_norm));
        }
        self.notify.notify_one();
    }

    pub fn push_relative(&self, dx: i16, dy: i16) {
        if dx == 0 && dy == 0 {
            return;
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if guard.closed {
                return;
            }
            guard.acc_dx = guard.acc_dx.saturating_add(i32::from(dx));
            guard.acc_dy = guard.acc_dy.saturating_add(i32::from(dy));
        }
        self.notify.notify_one();
    }

    pub fn clear_pending_absolute(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.pending_absolute = None;
    }

    pub fn clear_pending_relative(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.acc_dx = 0;
        guard.acc_dy = 0;
    }

    pub fn try_pop(&self) -> Option<CoalescedMouseEvent> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.pop_next()
    }

    pub async fn recv(&self) -> Option<CoalescedMouseEvent> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(event) = guard.pop_next() {
                    return Some(event);
                }
                if guard.closed {
                    return None;
                }
            }

            notified.await;
        }
    }

    pub fn close(&self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.closed = true;
            guard.pending_absolute = None;
            guard.acc_dx = 0;
            guard.acc_dy = 0;
        }
        self.notify.notify_waiters();
    }
}
