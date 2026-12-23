//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_application::DisplayDescriptor;
use ghostdesk_domain::PrivacyScreenMode;

#[path = "ack_tracker_apply.rs"]
mod apply;

#[cfg(test)]
#[path = "../../tests/session/virtual_attach.rs"]
mod tests;

pub const SYSTEM_CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(8);

const WAITING_FOR_VIRTUAL_TOPOLOGY: &str =
    "Request confirmed, waiting for the new virtual display…";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BannerTone {
    #[default]
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AckOutcome {
    pub tone: BannerTone,
    pub message: String,
    pub virtual_display_accepted: bool,
    pub displays_restored: bool,
}

impl AckOutcome {
    pub(super) fn simple(tone: BannerTone, message: impl Into<String>) -> Self {
        Self {
            tone,
            message: message.into(),
            virtual_display_accepted: false,
            displays_restored: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingControlOp<T: Copy = bool> {
    pub target: T,
    pub sent_at: Instant,
    pub request_seq: u64,
    pub tracked: bool,
    pub legacy_uncertain_retry: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackedSystemControlAck {
    pub action: ghostdesk_application::SystemControlKind,
    pub request_seq: u64,
    pub accepted: bool,
    pub effective_privacy_mode: PrivacyScreenMode,
    pub input_locked: bool,
    pub recovery_pending: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingVirtualAttach {
    pub(super) slot: u8,
    pub(super) existing: Vec<(u16, String)>,
    pub(super) accepted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemControlAckTracker {
    pub privacy_screen_enabled: bool,
    pub privacy_mode: PrivacyScreenMode,
    pub pending_privacy_screen: Option<PendingControlOp<PrivacyScreenMode>>,
    pub tracked_protocol: bool,
    pub legacy_privacy_uncertain: bool,
    pub privacy_outcome_unknown: bool,
    pub privacy_reconcile_seq: Option<u64>,
    pub privacy_recovery_pending: bool,
    pub remote_input_locked: bool,
    pub pending_remote_input_lock: Option<PendingControlOp<bool>>,
    pub legacy_input_lock_uncertain: bool,
    pub input_lock_outcome_unknown: bool,
    pub input_lock_reconcile_seq: Option<u64>,
    pub input_lock_recovery_pending: bool,
    pub host_muted: bool,
    pub pending_host_mute: Option<PendingControlOp<bool>>,
    pub mic_passthrough_enabled: bool,
    pub pending_mic_passthrough: Option<PendingControlOp<bool>>,
    pub voice_intercom_enabled: bool,
    pub pending_voice_intercom: Option<PendingControlOp<bool>>,
    pub restore_host_audio: bool,
    pub hardware_codec_enabled: bool,
    pub pending_hardware_codec: Option<PendingControlOp<bool>>,
    pub pending_virtual_display: Option<Instant>,
    pub(super) pending_attach: Option<PendingVirtualAttach>,
    pub pending_restore_displays: Option<Instant>,
    pub pending_display_mode: Option<Instant>,
    pub pending_display_scale: Option<Instant>,
    pub next_request_seq: u64,
}

impl Default for SystemControlAckTracker {
    fn default() -> Self {
        Self {
            privacy_screen_enabled: false,
            privacy_mode: PrivacyScreenMode::Off,
            pending_privacy_screen: None,
            tracked_protocol: false,
            legacy_privacy_uncertain: false,
            privacy_outcome_unknown: false,
            privacy_reconcile_seq: None,
            privacy_recovery_pending: false,
            remote_input_locked: false,
            pending_remote_input_lock: None,
            legacy_input_lock_uncertain: false,
            input_lock_outcome_unknown: false,
            input_lock_reconcile_seq: None,
            input_lock_recovery_pending: false,
            host_muted: false,
            pending_host_mute: None,
            mic_passthrough_enabled: false,
            pending_mic_passthrough: None,
            voice_intercom_enabled: false,
            pending_voice_intercom: None,
            restore_host_audio: true,
            hardware_codec_enabled: true,
            pending_hardware_codec: None,
            pending_virtual_display: None,
            pending_attach: None,
            pending_restore_displays: None,
            pending_display_mode: None,
            pending_display_scale: None,
            next_request_seq: 0,
        }
    }
}

impl SystemControlAckTracker {
    pub fn begin_privacy_screen(&mut self, target: bool) -> &'static str {
        let mode = if target {
            PrivacyScreenMode::BlackoutCurtain
        } else {
            PrivacyScreenMode::Off
        };
        self.begin_privacy_mode_at(mode, Instant::now())
    }

    pub fn begin_privacy_mode(&mut self, target: PrivacyScreenMode) -> &'static str {
        self.begin_privacy_mode_at(target, Instant::now())
    }

    pub fn begin_privacy_mode_at(
        &mut self,
        target: PrivacyScreenMode,
        now: Instant,
    ) -> &'static str {
        let request_seq = self.allocate_request_seq();
        let tracked = self.tracked_protocol;
        let legacy_uncertain_retry = !tracked && self.legacy_privacy_uncertain;
        self.pending_privacy_screen = Some(PendingControlOp {
            target,
            sent_at: now,
            request_seq,
            tracked,
            legacy_uncertain_retry,
        });
        match target {
            PrivacyScreenMode::Off => "Requesting to turn off privacy mode…",
            PrivacyScreenMode::BlackoutCurtain => "Requesting to turn on the privacy black screen…",
            PrivacyScreenMode::MonitorPowerOff => "Requesting to turn off the physical screen…",
        }
    }

    pub fn begin_lock_remote_input(&mut self, target: bool) -> &'static str {
        self.begin_lock_remote_input_at(target, Instant::now())
    }

    pub fn begin_lock_remote_input_at(&mut self, target: bool, now: Instant) -> &'static str {
        let request_seq = self.allocate_request_seq();
        let tracked = self.tracked_protocol;
        let legacy_uncertain_retry = !tracked && self.legacy_input_lock_uncertain;
        self.pending_remote_input_lock = Some(PendingControlOp {
            target,
            sent_at: now,
            request_seq,
            tracked,
            legacy_uncertain_retry,
        });
        if target {
            "Requesting to lock the remote keyboard & mouse…"
        } else {
            "Requesting to unlock the remote keyboard & mouse…"
        }
    }

    pub fn begin_host_mute(&mut self, target: bool) -> &'static str {
        self.begin_host_mute_at(target, Instant::now())
    }

    pub fn begin_host_mute_at(&mut self, target: bool, now: Instant) -> &'static str {
        self.pending_host_mute = Some(PendingControlOp {
            target,
            sent_at: now,
            request_seq: 0,
            tracked: false,
            legacy_uncertain_retry: false,
        });
        if target {
            "Requesting to mute the host speakers…"
        } else {
            "Requesting to unmute the host…"
        }
    }

    pub fn begin_mic_passthrough(&mut self, target: bool) -> &'static str {
        self.begin_mic_passthrough_at(target, Instant::now())
    }

    pub fn begin_mic_passthrough_at(&mut self, target: bool, now: Instant) -> &'static str {
        if target {
            self.pending_voice_intercom = None;
        }
        self.pending_mic_passthrough = Some(PendingControlOp {
            target,
            sent_at: now,
            request_seq: 0,
            tracked: false,
            legacy_uncertain_retry: false,
        });
        if target {
            "Requesting to turn on the virtual microphone…"
        } else {
            "Requesting to turn off the virtual microphone…"
        }
    }

    pub fn begin_voice_intercom(&mut self, target: bool) -> &'static str {
        self.begin_voice_intercom_at(target, Instant::now())
    }

    pub fn begin_voice_intercom_at(&mut self, target: bool, now: Instant) -> &'static str {
        if target {
            self.pending_mic_passthrough = None;
        }
        self.pending_voice_intercom = Some(PendingControlOp {
            target,
            sent_at: now,
            request_seq: 0,
            tracked: false,
            legacy_uncertain_retry: false,
        });
        if target {
            "Requesting to turn on voice chat…"
        } else {
            "Requesting to turn off voice chat…"
        }
    }

    pub fn begin_hardware_codec(&mut self, target: bool) -> &'static str {
        self.begin_hardware_codec_at(target, Instant::now())
    }

    pub fn begin_hardware_codec_at(&mut self, target: bool, now: Instant) -> &'static str {
        self.pending_hardware_codec = Some(PendingControlOp {
            target,
            sent_at: now,
            request_seq: 0,
            tracked: false,
            legacy_uncertain_retry: false,
        });
        if target {
            "Requesting to enable hardware encoding…"
        } else {
            "Requesting to switch to software encoding…"
        }
    }

    fn allocate_request_seq(&mut self) -> u64 {
        self.next_request_seq = self.next_request_seq.saturating_add(1);
        self.next_request_seq
    }

    pub fn set_tracked_protocol(&mut self, tracked: bool) {
        self.tracked_protocol = tracked;
    }

    pub fn withdraw_pending_privacy_request(&mut self, request_seq: Option<u64>) -> bool {
        let matches = self
            .pending_privacy_screen
            .as_ref()
            .is_some_and(|op| match request_seq {
                Some(seq) => op.tracked && op.request_seq == seq,
                None => !op.tracked,
            });
        if matches {
            self.pending_privacy_screen = None;
        }
        matches
    }

    pub fn withdraw_pending_input_lock_request(&mut self, request_seq: Option<u64>) -> bool {
        let matches = self
            .pending_remote_input_lock
            .as_ref()
            .is_some_and(|op| match request_seq {
                Some(seq) => op.tracked && op.request_seq == seq,
                None => !op.tracked,
            });
        if matches {
            self.pending_remote_input_lock = None;
        }
        matches
    }

    pub fn pending_privacy_request_seq(&self) -> Option<u64> {
        self.pending_privacy_screen.map(|op| op.request_seq)
    }

    pub fn pending_input_lock_request_seq(&self) -> Option<u64> {
        self.pending_remote_input_lock.map(|op| op.request_seq)
    }

    pub const fn privacy_reconcile_required(&self) -> bool {
        self.legacy_privacy_uncertain || self.privacy_outcome_unknown
    }

    pub const fn input_lock_reconcile_required(&self) -> bool {
        self.legacy_input_lock_uncertain || self.input_lock_outcome_unknown
    }

    pub fn begin_virtual_display(&mut self) {
        self.pending_virtual_display = Some(Instant::now());
    }

    pub fn begin_virtual_display_at(&mut self, now: Instant) {
        self.pending_virtual_display = Some(now);
    }

    pub(super) fn begin_virtual_attach_at(
        &mut self,
        slot: u8,
        displays: &[DisplayDescriptor],
        now: Instant,
    ) {
        self.begin_virtual_display_at(now);
        self.pending_attach = Some(PendingVirtualAttach {
            slot,
            existing: displays
                .iter()
                .filter(|display| display.is_virtual)
                .map(|display| (display.id, display.name.trim().to_owned()))
                .collect(),
            accepted: false,
        });
    }

    pub(super) fn virtual_display_wait_message(&self) -> Option<&'static str> {
        if self.pending_restore_displays.is_some() {
            Some("Restoring displays, please wait…")
        } else if self.pending_attach.as_ref().is_some_and(|op| op.accepted) {
            Some(WAITING_FOR_VIRTUAL_TOPOLOGY)
        } else {
            self.pending_virtual_display
                .map(|_| "Waiting for the virtual display operation to be confirmed…")
        }
    }

    pub(super) fn clear_virtual_display(&mut self) {
        self.pending_virtual_display = None;
        self.pending_attach = None;
    }

    pub fn begin_restore_displays(&mut self) {
        self.begin_restore_displays_at(Instant::now());
    }

    pub fn begin_restore_displays_at(&mut self, now: Instant) {
        if self.pending_restore_displays.is_some() {
            return;
        }
        self.clear_virtual_display();
        self.pending_restore_displays = Some(now);
    }

    pub fn begin_display_mode(&mut self) {
        self.pending_display_mode = Some(Instant::now());
    }

    pub fn begin_display_mode_at(&mut self, now: Instant) {
        self.pending_display_mode = Some(now);
    }

    pub fn begin_display_scale(&mut self) {
        self.pending_display_scale = Some(Instant::now());
    }

    pub fn begin_display_scale_at(&mut self, now: Instant) {
        self.pending_display_scale = Some(now);
    }

    pub const fn has_any_pending(&self) -> bool {
        self.pending_privacy_screen.is_some()
            || self.pending_remote_input_lock.is_some()
            || self.pending_host_mute.is_some()
            || self.pending_mic_passthrough.is_some()
            || self.pending_voice_intercom.is_some()
            || self.pending_hardware_codec.is_some()
            || self.pending_virtual_display.is_some()
            || self.pending_restore_displays.is_some()
            || self.pending_display_mode.is_some()
            || self.pending_display_scale.is_some()
    }

    pub fn expire_stale_pending(&mut self, now: Instant) -> Vec<AckOutcome> {
        let mut outcomes = Vec::new();
        let is_expired =
            |sent_at: Instant| now.saturating_duration_since(sent_at) >= SYSTEM_CONTROL_ACK_TIMEOUT;

        if let Some(op) = self.pending_privacy_screen
            && is_expired(op.sent_at)
        {
            self.pending_privacy_screen = None;
            self.privacy_outcome_unknown = true;
            self.privacy_reconcile_seq = op.tracked.then_some(op.request_seq);
            if op.tracked {
                outcomes.push(AckOutcome::simple(
                    BannerTone::Error,
                    "The host's privacy mode confirmation timed out and the state needs reconciling; an explicit turn off (Off) is still allowed to recover",
                ));
            } else {
                self.legacy_privacy_uncertain = true;
                outcomes.push(AckOutcome::simple(
                    BannerTone::Error,
                    "The host's privacy mode confirmation timed out and the older host sent no sequenced receipt, so the actual state is uncertain; an explicit turn off (Off) or reconnecting to reconcile is still allowed",
                ));
            }
        }
        if let Some(op) = self.pending_remote_input_lock
            && is_expired(op.sent_at)
        {
            self.pending_remote_input_lock = None;
            self.input_lock_outcome_unknown = true;
            self.input_lock_reconcile_seq = op.tracked.then_some(op.request_seq);
            if op.tracked {
                outcomes.push(AckOutcome::simple(
                    BannerTone::Error,
                    "The remote keyboard & mouse lock confirmation timed out and the state needs reconciling; an explicit unlock (false) is still allowed to recover",
                ));
            } else {
                self.legacy_input_lock_uncertain = true;
                outcomes.push(AckOutcome::simple(
                    BannerTone::Error,
                    "The remote keyboard & mouse lock confirmation timed out and the older host sent no sequenced receipt, so the actual state is uncertain; an explicit unlock (false) or reconnecting to reconcile is still allowed",
                ));
            }
        }
        if let Some(op) = self.pending_host_mute
            && is_expired(op.sent_at)
        {
            self.pending_host_mute = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The host mute confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }
        if let Some(op) = self.pending_mic_passthrough
            && is_expired(op.sent_at)
        {
            self.pending_mic_passthrough = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The virtual microphone confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }
        if let Some(op) = self.pending_voice_intercom
            && is_expired(op.sent_at)
        {
            self.pending_voice_intercom = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The voice chat confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }
        if let Some(op) = self.pending_hardware_codec
            && is_expired(op.sent_at)
        {
            self.pending_hardware_codec = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The hardware encoding switch confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }
        if let Some(sent_at) = self.pending_virtual_display
            && is_expired(sent_at)
        {
            let message = match &self.pending_attach {
                Some(attach) if attach.accepted => {
                    "Timed out waiting for the new virtual display. Please retry"
                }
                Some(_) => "The new virtual display confirmation timed out. Please retry",
                None => "The virtual display operation confirmation timed out. Please retry",
            };
            self.clear_virtual_display();
            outcomes.push(AckOutcome::simple(BannerTone::Error, message));
        }
        if let Some(sent_at) = self.pending_restore_displays
            && is_expired(sent_at)
        {
            self.pending_restore_displays = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The physical display restore confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }
        if let Some(sent_at) = self.pending_display_mode
            && is_expired(sent_at)
        {
            self.pending_display_mode = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The remote resolution switch confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }
        if let Some(sent_at) = self.pending_display_scale
            && is_expired(sent_at)
        {
            self.pending_display_scale = None;
            outcomes.push(AckOutcome::simple(
                BannerTone::Error,
                "The remote scaling change confirmation timed out (no response for more than 8 seconds). Please retry",
            ));
        }

        outcomes
    }

    pub fn reset_pending(&mut self) {
        self.pending_privacy_screen = None;
        self.pending_remote_input_lock = None;
        self.pending_host_mute = None;
        self.pending_mic_passthrough = None;
        self.pending_voice_intercom = None;
        self.pending_hardware_codec = None;
        self.clear_virtual_display();
        self.pending_restore_displays = None;
        self.pending_display_mode = None;
        self.pending_display_scale = None;
    }

    pub(crate) fn commit_privacy_mode(&mut self, mode: PrivacyScreenMode) {
        self.privacy_mode = mode;
        self.privacy_screen_enabled = mode != PrivacyScreenMode::Off;
    }

    pub const fn next_privacy_toggle_target(&self) -> PrivacyScreenMode {
        if self.privacy_screen_enabled {
            PrivacyScreenMode::Off
        } else {
            PrivacyScreenMode::BlackoutCurtain
        }
    }

    pub fn should_send_privacy_mode(&self, target: PrivacyScreenMode) -> bool {
        target == PrivacyScreenMode::Off || self.privacy_mode != target
    }

    pub fn reset_for_new_session(&mut self) {
        self.commit_privacy_mode(PrivacyScreenMode::Off);
        self.legacy_privacy_uncertain = false;
        self.privacy_outcome_unknown = false;
        self.privacy_reconcile_seq = None;
        self.privacy_recovery_pending = false;
        self.host_muted = false;
        self.remote_input_locked = false;
        self.legacy_input_lock_uncertain = false;
        self.input_lock_outcome_unknown = false;
        self.input_lock_reconcile_seq = None;
        self.input_lock_recovery_pending = false;
        self.mic_passthrough_enabled = false;
        self.voice_intercom_enabled = false;
        self.hardware_codec_enabled = true;
        self.restore_host_audio = true;
        self.reset_pending();
    }
}
