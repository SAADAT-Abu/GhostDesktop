//! @author kongweiguang

pub mod bridge;
mod canvas;
mod input;
mod menu;
mod overlays;
mod render;
mod resize;
pub mod state;
mod topbar;

use std::{rc::Rc, sync::Arc, time::Duration};

use ghostdesk_application::ports::media::DecodedFrame;
use gpui_kit::{
    Bounds, Context, FocusHandle, Pixels, RenderImage, ScrollHandle, Subscription, Task, Window,
};

use crate::{InputBridge, VideoFrameStore, WheelDeltaAccumulator};
pub use bridge::{AppWindowInputEvent, StandaloneAppWindowBridge};
pub use resize::ResizeSync;
pub use state::*;
pub use topbar::decode_app_icon_png;

#[derive(Clone, Copy)]
struct PressedMouse {
    button: gpui_kit::MouseButton,
    pos: ghostdesk_application::NormalizedCoord,
}

pub struct StandaloneAppWindowView {
    interaction: WindowInteraction,
    focus: FocusHandle,
    keyboard: InputBridge,
    wheel_accumulator: WheelDeltaAccumulator,
    pressed: Vec<PressedMouse>,
    frames: VideoFrameStore,
    icon: Option<Arc<RenderImage>>,
    selection: usize,
    scroll: ScrollHandle,
    viewport: Option<(Bounds<Pixels>, f32, bool)>,
    resize: ResizeSync,
    preview: Option<Task<()>>,
    commit: Option<Task<()>>,
    first_frame_timer: Option<Task<()>>,
    first_frame_timed_out: bool,
    activation_hint_visible: bool,
    activation_hint_timer: Option<Task<()>>,
    on_close: Option<Box<dyn FnOnce()>>,
    _subscriptions: Vec<Subscription>,
}

impl StandaloneAppWindowView {
    pub fn is_same_window_rebind(&self, next: &StandaloneAppWindowSnapshot) -> bool {
        self.interaction.snapshot.is_same_window_rebind(next)
    }

    pub fn new(
        snapshot: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let owner = window.window_handle();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, app| {
            if let Some(entity) = weak.upgrade() {
                entity.update(app, |view, _| view.close(window));
            }
            true
        });
        let subscriptions = vec![
            cx.on_focus(&focus, window, |view, window, _| {
                view.interaction.set_focused(window.is_window_active());
            }),
            cx.on_focus_out(&focus, window, |view, _event, _, cx| view.blur(cx)),
            cx.observe_window_activation(window, |view, window, cx| {
                if window.is_window_active() {
                    window.focus(&view.focus, cx);
                    let edge = !view.interaction.focused();
                    view.interaction.set_focused(true);
                    if edge && view.interaction.begin_activation() {
                        view.sync_activation_hint(cx);
                    }
                    cx.notify();
                } else {
                    view.blur(cx);
                }
            }),
            cx.observe_window_appearance(window, |_, _, cx| cx.notify()),
            cx.on_release(move |view, app| {
                view.interaction.close();
                if let Some(cleanup) = view.on_close.take() {
                    cleanup();
                }
                let mut images = view.frames.drain_all();
                images.extend(view.icon.take());
                if !images.is_empty() {
                    app.defer(move |app| {
                        if let Err(error) =
                            owner.update(app, |_, window, _| drop_images(window, images))
                        {
                            tracing::debug!(%error, "Window released; the atlas is reclaimed by the platform");
                        }
                    });
                }
            }),
        ];
        let icon = topbar::icon_image(snapshot.icon_png.as_deref());
        let mut interaction = WindowInteraction::new(snapshot, bridge);
        window.focus(&focus, cx);
        interaction.set_focused(window.is_window_active());
        let mut view = Self {
            interaction,
            focus,
            keyboard: InputBridge::new(),
            wheel_accumulator: WheelDeltaAccumulator::new(),
            pressed: Vec::new(),
            frames: VideoFrameStore::default(),
            icon,
            selection: 0,
            scroll: ScrollHandle::new(),
            viewport: None,
            resize: ResizeSync::default(),
            preview: None,
            commit: None,
            first_frame_timer: None,
            first_frame_timed_out: false,
            activation_hint_visible: false,
            activation_hint_timer: None,
            on_close: None,
            _subscriptions: subscriptions,
        };
        view.start_first_frame_timer(cx);
        if view.interaction.consume_auto_activation() {
            view.sync_activation_hint(cx);
        }
        view
    }

    fn start_first_frame_timer(&mut self, cx: &mut Context<Self>) {
        self.first_frame_timer = None;
        self.first_frame_timed_out = false;
        if !self.interaction.streaming() {
            return;
        }
        let binding = self.interaction.snapshot.binding();
        self.first_frame_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            if let Some(entity) = weak.upgrade() {
                entity.update(cx, |view, cx| {
                    if view.interaction.snapshot.binding() == binding && view.waiting_for_frame() {
                        view.first_frame_timed_out = true;
                        cx.notify();
                    }
                });
            }
        }));
    }

    fn sync_activation_hint(&mut self, cx: &mut Context<Self>) {
        if !self.interaction.activating() {
            self.activation_hint_timer = None;
            self.activation_hint_visible = false;
            return;
        }
        if self.activation_hint_visible || self.activation_hint_timer.is_some() {
            return;
        }
        let binding = self.interaction.snapshot.binding();
        self.activation_hint_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            if let Some(entity) = weak.upgrade() {
                entity.update(cx, |view, cx| {
                    view.activation_hint_timer = None;
                    if view.interaction.snapshot.binding() == binding
                        && view.interaction.activating()
                    {
                        view.activation_hint_visible = true;
                        cx.notify();
                    }
                });
            }
        }));
    }

    pub(super) fn soft_recovery_state(&self) -> Option<Option<AppWindowInputBlock>> {
        self.interaction
            .soft_recovery_block(self.waiting_for_frame(), self.activation_hint_visible)
    }

    pub(super) fn soft_recovery_blocked(&self) -> Option<AppWindowInputBlock> {
        match self.soft_recovery_state() {
            Some(Some(block)) => Some(block),
            _ => None,
        }
    }

    fn waiting_for_frame(&self) -> bool {
        self.interaction
            .presentation()
            .is_some_and(|frame| !frame.is_painted())
    }

    pub fn set_close_hook(&mut self, cleanup: impl FnOnce() + 'static) {
        self.on_close = Some(Box::new(cleanup));
    }

    pub fn set_capture_observer(&mut self, observer: impl Fn(bool) + 'static) {
        self.interaction.set_capture_observer(Rc::new(observer));
    }

    pub(super) fn sync_capture_observer(&self) {
        self.interaction.sync_capture_observer();
    }

    pub fn handle_local_action(
        &mut self,
        action: StandaloneAppLocalAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            StandaloneAppLocalAction::ToggleMenu => {
                if self.interaction.streaming() && !self.waiting_for_frame() {
                    self.toggle_menu(window, cx);
                }
            }
            StandaloneAppLocalAction::DetachWindow => {
                self.close(window);
                window.remove_window();
            }
            StandaloneAppLocalAction::ToggleFullscreen => {
                window.toggle_fullscreen();
                cx.notify();
            }
        }
    }

    fn apply_binding_inner(
        &mut self,
        next: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        window: &mut Window,
        cx: &mut Context<Self>,
        force_input_reset: bool,
        force_presentation_reset: bool,
    ) {
        if self.interaction.snapshot.icon_png != next.icon_png {
            drop_images(window, self.icon.take());
            self.icon = topbar::icon_image(next.icon_png.as_deref());
        }
        let transition = self.interaction.apply_binding_deferred(
            next,
            bridge,
            force_input_reset,
            force_presentation_reset,
        );
        if transition.input_reset {
            self.reset_input();
        }
        if transition.presentation_reset {
            self.selection = 0;
            self.scroll = ScrollHandle::new();
            self.cancel_resize();
            drop_images(window, self.frames.drain_all());
            self.first_frame_timer = None;
            self.first_frame_timed_out = false;
            self.activation_hint_timer = None;
            self.activation_hint_visible = false;
        }
        if self.waiting_for_frame() && self.first_frame_timer.is_none() {
            self.start_first_frame_timer(cx);
        }
        if transition.auto_activation {
            let _ = self.interaction.consume_auto_activation();
        }
        self.sync_activation_hint(cx);
        cx.notify();
    }

    pub fn apply_snapshot(
        &mut self,
        next: StandaloneAppWindowSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bridge = self.interaction.bridge.clone();
        self.apply_binding_inner(next, bridge, window, cx, false, false);
    }

    pub fn apply_binding(
        &mut self,
        next: StandaloneAppWindowSnapshot,
        bridge: Arc<dyn StandaloneAppWindowBridge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_binding_inner(next, bridge, window, cx, false, false);
    }

    pub fn push_decoded_frame_owned(
        &mut self,
        window_id: u64,
        stream_slot: u16,
        generation: u64,
        frame: DecodedFrame,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        if !self.interaction.streaming()
            || self.interaction.snapshot.binding() != (window_id, Some(stream_slot), generation)
        {
            return Ok(false);
        }
        self.frames.push_decoded_frame_owned(frame)?;
        cx.notify();
        Ok(true)
    }

    fn reset_input(&mut self) {
        self.keyboard = InputBridge::new();
        self.wheel_accumulator.reset();
        self.pressed.clear();
    }

    fn blur(&mut self, cx: &mut Context<Self>) {
        self.interaction.set_focused(false);
        self.reset_input();
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window) {
        self.cancel_resize();
        drop_images(window, self.frames.drain_all());
        drop_images(window, self.icon.take());
        self.interaction.close();
        if let Some(cleanup) = self.on_close.take() {
            cleanup();
        }
    }
}

fn drop_images(window: &mut Window, images: impl IntoIterator<Item = Arc<RenderImage>>) {
    for image in images {
        if let Err(error) = window.drop_image(image) {
            tracing::debug!(%error, "Failed to reclaim the app window texture");
        }
    }
}
