//! @author kongweiguang

use std::time::Duration;

use ghostdesk_application::IdrReason;
use ghostdesk_domain::SessionPhase;
use gpui_kit::{
    AnyElement, Context, FontWeight, Keystroke,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        spinner::Spinner,
    },
    div,
    prelude::*,
    px,
};

use crate::{
    bridge::SessionCommandBridge,
    session::{
        RemoteSessionView, capture_policy::is_waiting_first_frame_blocking_input,
        overlays::UIPI_ELEVATION_ACTION_LABEL,
    },
    theme::ThemeTokens,
};

pub const WAITING_FIRST_FRAME_DELAYED_AFTER: Duration = Duration::from_secs(8);

pub const WAITING_REFRESH_COOLDOWN: Duration = Duration::from_secs(3);

pub const WAITING_FIRST_FRAME_CALM_COPY: &str = "Waiting for the remote video…";

pub const WAITING_FIRST_FRAME_GUIDANCE: [&str; 2] = [
    "When the remote is locked, screen-off or on the secure desktop, video appears automatically after unlocking",
    "Windows lock screen control requires enabling the “Background system service” in “Settings → General” on the host",
];

pub const WAITING_FIRST_FRAME_COPY: &str = "When the remote is locked, screen-off or on the secure desktop, video appears automatically after unlocking; Windows lock screen control requires enabling the “Background system service” in “Settings → General” on the host.";

pub const WAITING_REQUEST_FRAME_LABEL: &str = "Request video again";

pub const WAITING_REQUEST_FRAME_PENDING_LABEL: &str = "Requesting video…";

pub const WAITING_RECONNECT_LABEL: &str = "Reconnect";

pub const WAITING_RECONNECT_PENDING_LABEL: &str = "Reconnecting…";

pub const WAITING_REQUEST_ELEVATION_PENDING_LABEL: &str = "Requesting…";

pub const WAITING_FIRST_FRAME_DISCONNECT_REASON: &str =
    "User disconnected while waiting for the first frame";

pub const fn should_reset_waiting_refresh_cooldown(
    generation_matches: bool,
    in_flight: bool,
) -> bool {
    generation_matches && in_flight
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingFrameStage {
    Hidden,
    Calm,
    Delayed,
}

impl WaitingFrameStage {
    pub fn resolve(phase: SessionPhase, has_first_frame: bool, waited: Duration) -> Self {
        if phase != SessionPhase::Streaming || has_first_frame {
            Self::Hidden
        } else if waited >= WAITING_FIRST_FRAME_DELAYED_AFTER {
            Self::Delayed
        } else {
            Self::Calm
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingFrameOverlayModel {
    pub stage: WaitingFrameStage,
}

impl WaitingFrameOverlayModel {
    pub fn resolve(phase: SessionPhase, has_first_frame: bool, waited: Duration) -> Self {
        Self {
            stage: WaitingFrameStage::resolve(phase, has_first_frame, waited),
        }
    }

    pub const fn is_delayed(&self) -> bool {
        matches!(self.stage, WaitingFrameStage::Delayed)
    }

    pub const fn is_visible(&self) -> bool {
        !matches!(self.stage, WaitingFrameStage::Hidden)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingOverlayKeyAction {
    Disconnect,
    RequestFrame,
    AllowFocusTraversal,
    BlockRemote,
}

pub fn resolve_waiting_overlay_key_action(
    stage: WaitingFrameStage,
    keystroke: &Keystroke,
    is_held: bool,
) -> WaitingOverlayKeyAction {
    let key = keystroke.key.to_ascii_lowercase();
    let modifiers = keystroke.modifiers;
    let plain_modifiers =
        !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function;
    if plain_modifiers && !is_held && matches!(key.as_str(), "escape" | "esc") {
        return WaitingOverlayKeyAction::Disconnect;
    }
    if plain_modifiers
        && !is_held
        && matches!(key.as_str(), "enter" | "return")
        && stage == WaitingFrameStage::Delayed
    {
        return WaitingOverlayKeyAction::RequestFrame;
    }
    if plain_modifiers && key == "tab" {
        return WaitingOverlayKeyAction::AllowFocusTraversal;
    }
    WaitingOverlayKeyAction::BlockRemote
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingFrameRecoveryAction {
    RequestFrame,
    Reconnect,
    RequestElevation,
    Disconnect,
}

pub fn dispatch_waiting_frame_recovery_action(
    action: WaitingFrameRecoveryAction,
    bridge: &dyn SessionCommandBridge,
) -> Result<(), String> {
    match action {
        WaitingFrameRecoveryAction::RequestFrame => bridge.request_idr(IdrReason::ManualRefresh),
        WaitingFrameRecoveryAction::Reconnect => bridge.reconnect(),
        WaitingFrameRecoveryAction::RequestElevation => bridge.request_input_elevation(),
        WaitingFrameRecoveryAction::Disconnect => {
            bridge.disconnect(WAITING_FIRST_FRAME_DISCONNECT_REASON)
        }
    }
}

pub const fn should_show_waiting_frame_elevation_button(
    remote_os: Option<ghostdesk_domain::DeviceOs>,
    access_mode: ghostdesk_domain::AccessMode,
    _elevation_pending: bool,
) -> bool {
    matches!(remote_os, Some(ghostdesk_domain::DeviceOs::Windows))
        && matches!(access_mode, ghostdesk_domain::AccessMode::FullControl)
}

impl RemoteSessionView {
    pub(crate) fn is_waiting_first_frame_overlay_visible(&self) -> bool {
        is_waiting_first_frame_blocking_input(
            self.snapshot.phase == SessionPhase::Streaming,
            self.frame_store.current_image().is_some(),
        )
    }

    pub(crate) fn waiting_frame_overlay_model(&self) -> WaitingFrameOverlayModel {
        let waited = if self.waiting_frame_delayed {
            WAITING_FIRST_FRAME_DELAYED_AFTER
        } else {
            self.waiting_frame_started_at
                .map_or(Duration::ZERO, |started| started.elapsed())
        };
        WaitingFrameOverlayModel::resolve(
            self.snapshot.phase,
            self.frame_store.current_image().is_some(),
            waited,
        )
    }

    pub(crate) fn clear_waiting_frame_overlay_state(&mut self) {
        self.waiting_frame_timer = None;
        self.waiting_refresh_timer = None;
        self.waiting_frame_started_at = None;
        self.waiting_frame_delayed = false;
        self.waiting_refresh_in_flight = false;
    }

    pub(crate) fn sync_waiting_first_frame_timer(&mut self, cx: &mut Context<Self>) -> bool {
        let waiting = self.is_waiting_first_frame_overlay_visible();
        if !waiting {
            let changed = self.waiting_frame_timer.is_some()
                || self.waiting_frame_started_at.is_some()
                || self.waiting_frame_delayed
                || self.waiting_refresh_in_flight
                || self.waiting_refresh_timer.is_some();
            self.clear_waiting_frame_overlay_state();
            return changed;
        }
        let mut changed = false;
        if self.waiting_frame_started_at.is_none() {
            self.waiting_frame_started_at = Some(std::time::Instant::now());
            changed = true;
        }
        if !self.waiting_frame_delayed && self.waiting_frame_timer.is_none() {
            let started = self
                .waiting_frame_started_at
                .unwrap_or_else(std::time::Instant::now);
            let remaining = WAITING_FIRST_FRAME_DELAYED_AFTER.saturating_sub(started.elapsed());
            let generation = self.snapshot.generation;
            self.waiting_frame_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(remaining).await;
                let _ = this.update(cx, |view, cx| {
                    if view.snapshot.generation != generation {
                        return;
                    }
                    view.waiting_frame_timer = None;
                    if view.is_waiting_first_frame_overlay_visible() && !view.waiting_frame_delayed
                    {
                        view.waiting_frame_delayed = true;
                        cx.notify();
                    }
                });
            }));
            changed = true;
        }
        changed
    }

    pub(crate) fn request_waiting_frame_refresh(&mut self, cx: &mut Context<Self>) {
        if self.waiting_refresh_in_flight {
            return;
        }
        match dispatch_waiting_frame_recovery_action(
            WaitingFrameRecoveryAction::RequestFrame,
            self.bridge.as_ref(),
        ) {
            Ok(()) => {
                self.waiting_refresh_in_flight = true;
                self.waiting_refresh_timer = None;
                let generation = self.snapshot.generation;
                self.waiting_refresh_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(WAITING_REFRESH_COOLDOWN)
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        if view.snapshot.generation != generation {
                            return;
                        }
                        view.waiting_refresh_timer = None;
                        if should_reset_waiting_refresh_cooldown(
                            true,
                            view.waiting_refresh_in_flight,
                        ) {
                            view.waiting_refresh_in_flight = false;
                            cx.notify();
                        }
                    });
                }));
                cx.notify();
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }
}

pub(super) fn render_waiting_first_frame_card(
    view: &RemoteSessionView,
    theme: ThemeTokens,
    cx: &mut Context<RemoteSessionView>,
) -> AnyElement {
    let model = view.waiting_frame_overlay_model();
    let delayed = model.is_delayed();
    let elevation_pending = view.uipi_elevation.is_pending();
    let show_elevation_btn = delayed
        && should_show_waiting_frame_elevation_button(
            view.snapshot.remote_os,
            view.snapshot.access_mode,
            elevation_pending,
        );
    let spinner_bg = if delayed {
        theme
            .warning
            .opacity(if theme.is_dark() { 0.16 } else { 0.10 })
    } else {
        theme.surface_subtle
    };
    let spinner_color = if delayed { theme.warning } else { theme.muted };

    let mut content = div().flex().flex_col().gap_3().p_5().child(
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2p5()
            .child(
                div()
                    .size_8()
                    .flex_shrink_0()
                    .rounded(theme.radius_ctrl)
                    .bg(spinner_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new().xsmall().color(spinner_color)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(theme.text_heading)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(WAITING_FIRST_FRAME_CALM_COPY),
                    )
                    .child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .truncate()
                            .child(format!("Target host: {}", view.device_name)),
                    ),
            ),
    );

    if delayed {
        content = content
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(theme.radius_ctrl)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface_subtle)
                    .px_3()
                    .py_2p5()
                    .children(WAITING_FIRST_FRAME_GUIDANCE.into_iter().map(|line| {
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .mt_1p5()
                                    .size_1()
                                    .rounded_full()
                                    .bg(theme.muted),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .child(line),
                            )
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("session-waiting-refresh")
                            .small()
                            .primary()
                            .disabled(view.waiting_refresh_in_flight)
                            .loading(view.waiting_refresh_in_flight)
                            .label(if view.waiting_refresh_in_flight {
                                WAITING_REQUEST_FRAME_PENDING_LABEL
                            } else {
                                WAITING_REQUEST_FRAME_LABEL
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.request_waiting_frame_refresh(cx);
                            })),
                    )
                    .child(
                        Button::new("session-waiting-reconnect")
                            .small()
                            .disabled(view.reconnect_in_flight)
                            .loading(view.reconnect_in_flight)
                            .label(if view.reconnect_in_flight {
                                WAITING_RECONNECT_PENDING_LABEL
                            } else {
                                WAITING_RECONNECT_LABEL
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.trigger_reconnect_from_overlay(cx);
                            })),
                    ),
            );
    }

    content = content.child(
        div()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .pt_1()
            .child(div().flex().flex_wrap().items_center().gap_2().when(
                show_elevation_btn,
                |row| {
                    row.child(
                        Button::new("session-waiting-request-elevation")
                            .small()
                            .ghost()
                            .icon(IconName::Shield)
                            .disabled(elevation_pending)
                            .loading(elevation_pending)
                            .label(if elevation_pending {
                                WAITING_REQUEST_ELEVATION_PENDING_LABEL
                            } else {
                                UIPI_ELEVATION_ACTION_LABEL
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.request_remote_input_elevation(window, cx);
                            })),
                    )
                },
            ))
            .child(
                div().flex().items_center().gap_2().child(
                    Button::new("session-waiting-disconnect")
                        .small()
                        .ghost()
                        .label("Disconnect")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.disconnect_session(WAITING_FIRST_FRAME_DISCONNECT_REASON, cx);
                        })),
                ),
            ),
    );

    div()
        .id("session-waiting-first-frame-overlay")
        .occlude()
        .absolute()
        .inset_0()
        .p_4()
        .bg(theme.scrim)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("session-waiting-card")
                .w(px(408.0))
                .max_w_full()
                .max_h_full()
                .rounded(theme.radius_panel)
                .border_1()
                .border_color(theme.popup_border)
                .bg(theme.popup_surface)
                .shadow_lg()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("session-waiting-card-scroll")
                        .min_h_0()
                        .max_h_full()
                        .overflow_y_scroll()
                        .rounded(theme.radius_panel)
                        .child(content),
                ),
        )
        .into_any_element()
}
