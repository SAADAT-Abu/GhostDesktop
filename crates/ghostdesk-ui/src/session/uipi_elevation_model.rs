//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_application::SystemControlKind;
use ghostdesk_domain::{AccessMode, SessionPhase};
use gpui_kit::{Context, Window};

use crate::{
    bridge::SystemControlAck,
    session::{
        RemoteSessionView,
        ack_tracker::{AckOutcome, BannerTone},
    },
};

pub const INPUT_ELEVATION_REQUEST_TIMEOUT: Duration = Duration::from_secs(95);

pub fn is_passive_uipi_block_probe(ack: &SystemControlAck) -> bool {
    if ack.action != SystemControlKind::InputElevationRequired || ack.accepted {
        return false;
    }
    let detail = ack
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match detail {
        None => true,
        Some(text) => {
            let lower = text.to_ascii_lowercase();
            !lower.contains("system service") && !lower.contains("view-only")
        }
    }
}

pub fn is_passive_uipi_recovery_probe(ack: &SystemControlAck) -> bool {
    ack.action == SystemControlKind::InputElevationRequired
        && ack.accepted
        && ack
            .detail
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputElevationRequestTracker {
    pending_since: Option<Instant>,
    generation: u64,
}

impl InputElevationRequestTracker {
    pub fn begin(&mut self, now: Instant) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.pending_since = Some(now);
        self.generation
    }

    pub const fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn reset(&mut self) {
        self.pending_since = None;
    }

    pub fn consume_ack(&mut self, ack: &SystemControlAck) -> AckOutcome {
        if is_passive_uipi_block_probe(ack) || is_passive_uipi_recovery_probe(ack) {
            return AckOutcome::simple(BannerTone::Info, "");
        }
        let was_requested = self.pending_since.take().is_some();
        evaluate_input_elevation_outcome(ack, was_requested)
    }

    pub fn expire_if_timed_out(&mut self, now: Instant) -> Option<AckOutcome> {
        let sent_at = self.pending_since?;
        if now.saturating_duration_since(sent_at) >= INPUT_ELEVATION_REQUEST_TIMEOUT {
            self.pending_since = None;
            Some(AckOutcome::simple(
                BannerTone::Info,
                "Timed out waiting for the host to confirm the elevated service. Click again to retry or enable it manually in “Settings → General” on the host",
            ))
        } else {
            None
        }
    }

    pub fn expire_generation(
        &mut self,
        expected_generation: u64,
        now: Instant,
    ) -> Option<AckOutcome> {
        if self.generation != expected_generation {
            return None;
        }
        self.expire_if_timed_out(now)
    }
}

pub fn evaluate_input_elevation_outcome(
    ack: &SystemControlAck,
    was_explicitly_requested: bool,
) -> AckOutcome {
    if is_passive_uipi_block_probe(ack) || is_passive_uipi_recovery_probe(ack) {
        return AckOutcome::simple(BannerTone::Info, "");
    }
    let _ = was_explicitly_requested;

    let custom_detail = ack
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if ack.action == SystemControlKind::HostServiceTakeover && ack.accepted {
        return AckOutcome::simple(
            BannerTone::Info,
            custom_detail.unwrap_or("The host's elevated system service is ready; switching to service hosting and reconnecting automatically…"),
        );
    }

    if ack.accepted {
        AckOutcome::simple(
            BannerTone::Success,
            custom_detail.unwrap_or("The host enabled elevated control through the system service"),
        )
    } else {
        let msg = match custom_detail {
            Some(detail)
                if {
                    let lower = detail.to_ascii_lowercase();
                        lower.contains("system service")
                            || lower.contains("elevat")
                            || lower.contains("platform")
                    } =>
            {
                detail.to_owned()
            }
            Some(detail) => format!("Could not enable elevated control: {detail}"),
            None => "Could not enable elevated control automatically. Please enable the “Background system service” manually in “Settings → General” on the host"
                .to_owned(),
        };
        AckOutcome::simple(BannerTone::Error, msg)
    }
}

pub const fn should_show_uac_warning_bar_for_phase(
    phase: SessionPhase,
    uac_secure_desktop_warning: bool,
    uac_warning_dismissed: bool,
) -> bool {
    matches!(phase, SessionPhase::Streaming) && uac_secure_desktop_warning && !uac_warning_dismissed
}

impl RemoteSessionView {
    pub fn set_uac_secure_desktop_warning(&mut self, active: bool, cx: &mut Context<Self>) {
        let was_active = self.uac_secure_desktop_warning;
        if !active {
            self.uac_warning_dismissed = false;
        }
        if was_active != active {
            self.uac_secure_desktop_warning = active;
            cx.notify();
        }
    }

    pub(crate) const fn should_show_uac_warning_bar(&self) -> bool {
        should_show_uac_warning_bar_for_phase(
            self.snapshot.phase,
            self.uac_secure_desktop_warning,
            self.uac_warning_dismissed,
        )
    }

    pub(crate) fn dismiss_uac_warning_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.uac_warning_dismissed = true;
        self.restore_canvas_capture_state(window, cx);
    }

    pub(crate) fn request_remote_input_elevation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_canvas_capture_state(window, cx);
        if self.snapshot.access_mode != AccessMode::FullControl {
            self.show_banner_with_tone(
                BannerTone::Info,
                "View-only mode is active. Switch to control mode before requesting elevated control",
                cx,
            );
            return;
        }
        if self.uipi_elevation.is_pending() {
            return;
        }
        match self.bridge.request_input_elevation() {
            Ok(()) => {
                let req_gen = self.uipi_elevation.begin(Instant::now());
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(INPUT_ELEVATION_REQUEST_TIMEOUT + Duration::from_millis(80))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        if let Some(outcome) = view
                            .uipi_elevation
                            .expire_generation(req_gen, Instant::now())
                        {
                            view.show_banner_with_tone(outcome.tone, outcome.message, cx);
                        }
                    });
                })
                .detach();
                self.show_banner_with_tone(
                    BannerTone::Info,
                    "Requested enabling the host system service. Please confirm the system elevation prompt on the remote…",
                    cx,
                );
            }
            Err(err) => {
                self.uipi_elevation.reset();
                self.show_error_banner(err, cx);
            }
        }
    }
}
