//! @author kongweiguang

use ghostdesk_application::{RemotePowerAction, SystemControlKind};
use ghostdesk_domain::PrivacyScreenMode;

use crate::{
    bridge::SystemControlAck,
    session::ack_tracker::{
        AckOutcome, BannerTone, SystemControlAckTracker, TrackedSystemControlAck,
    },
};

fn privacy_mode_label(mode: PrivacyScreenMode) -> &'static str {
    match mode {
        PrivacyScreenMode::Off => "Privacy mode turned off",
        PrivacyScreenMode::BlackoutCurtain => "Privacy black screen",
        PrivacyScreenMode::MonitorPowerOff => "Turn off remote physical screen",
    }
}

impl SystemControlAckTracker {
    pub fn apply_local_tracked_send_failure(
        &mut self,
        action: SystemControlKind,
        request_seq: u64,
        detail: &str,
    ) -> AckOutcome {
        let withdrawn = match action {
            SystemControlKind::PrivacyScreen => {
                self.withdraw_pending_privacy_request(Some(request_seq))
            }
            SystemControlKind::LockRemoteInput => {
                self.withdraw_pending_input_lock_request(Some(request_seq))
            }
            _ => false,
        };
        if !withdrawn {
            return AckOutcome::simple(BannerTone::Info, "");
        }
        let label = match action {
            SystemControlKind::PrivacyScreen => "Privacy mode",
            SystemControlKind::LockRemoteInput => "Remote keyboard & mouse lock",
            _ => "System control",
        };
        AckOutcome::simple(
            BannerTone::Error,
            format!("Failed to send the {label} command: {detail}"),
        )
    }

    pub fn apply_ack(&mut self, ack: &SystemControlAck) -> AckOutcome {
        let custom_detail = ack
            .detail
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        match ack.action {
            SystemControlKind::PrivacyScreen => {
                let Some(op) = self.pending_privacy_screen else {
                    return AckOutcome::simple(BannerTone::Info, "");
                };
                if op.tracked {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                self.pending_privacy_screen = None;
                self.privacy_outcome_unknown = false;
                self.privacy_reconcile_seq = None;
                if op.legacy_uncertain_retry {
                    return AckOutcome::simple(
                        BannerTone::Error,
                        "The previous privacy request to an older host timed out and the actual state is uncertain; the late receipt was ignored. Please reconnect to reconcile",
                    );
                }
                if ack.accepted {
                    self.commit_privacy_mode(op.target);
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        match op.target {
                            PrivacyScreenMode::Off => "Privacy mode turned off",
                            PrivacyScreenMode::BlackoutCurtain => "Privacy black screen turned on",
                            PrivacyScreenMode::MonitorPowerOff => "Remote physical screen turned off",
                        }
                        .to_owned()
                    });
                    AckOutcome::simple(BannerTone::Success, msg)
                } else {
                    let msg = custom_detail
                        .map(|d| format!("The host's privacy mode operation failed: {d}"))
                        .unwrap_or_else(|| "The host refused to switch privacy mode".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::LockRemoteInput => {
                let Some(op) = self.pending_remote_input_lock else {
                    return AckOutcome::simple(BannerTone::Info, "");
                };
                if op.tracked {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                self.pending_remote_input_lock = None;
                self.input_lock_outcome_unknown = false;
                self.input_lock_reconcile_seq = None;
                if op.legacy_uncertain_retry {
                    return AckOutcome::simple(
                        BannerTone::Error,
                        "The previous keyboard & mouse lock request to an older host timed out and the actual state is uncertain; the late receipt was ignored. Please reconnect to reconcile",
                    );
                }
                if ack.accepted {
                    self.remote_input_locked = op.target;
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        if op.target {
                            "Remote keyboard & mouse locked".to_owned()
                        } else {
                            "Remote keyboard & mouse unlocked".to_owned()
                        }
                    });
                    AckOutcome::simple(BannerTone::Success, msg)
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to lock the remote keyboard & mouse: {d}"))
                        .unwrap_or_else(|| "The host refused to switch the keyboard & mouse lock".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::MuteHostAudio => {
                let target = self.pending_host_mute.take().map(|op| op.target);
                let Some(committed) = target else {
                    return AckOutcome::simple(BannerTone::Info, "");
                };
                if ack.accepted {
                    self.host_muted = committed;
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        if committed {
                            "Remote speakers muted".to_owned()
                        } else {
                            "Remote speakers restored".to_owned()
                        }
                    });
                    AckOutcome::simple(BannerTone::Success, msg)
                } else {
                    let msg = custom_detail
                        .map(|d| format!("The host's mute toggle failed: {d}"))
                        .unwrap_or_else(|| "The host refused to switch the mute state".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::MicPassthrough => {
                let target = self.pending_mic_passthrough.take().map(|op| op.target);
                if ack.accepted {
                    if let Some(committed) = target {
                        self.mic_passthrough_enabled = committed;
                        if committed {
                            self.voice_intercom_enabled = false;
                            self.pending_voice_intercom = None;
                        }
                        let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                            if committed {
                                "Virtual microphone turned on".to_owned()
                            } else {
                                "Virtual microphone turned off".to_owned()
                            }
                        });
                        AckOutcome::simple(BannerTone::Success, msg)
                    } else {
                        let msg = custom_detail.map(str::to_owned).unwrap_or_default();
                        AckOutcome::simple(BannerTone::Info, msg)
                    }
                } else if target.is_none() {
                    self.mic_passthrough_enabled = false;
                    let msg = custom_detail
                        .map(|d| {
                            if d.to_ascii_lowercase().contains("virtual microphone") {
                                d.to_owned()
                            } else {
                                format!("Virtual microphone interrupted: {d}")
                            }
                        })
                        .unwrap_or_else(|| "The virtual microphone was interrupted and turned off automatically".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to toggle the virtual microphone: {d}"))
                        .unwrap_or_else(|| "The host has no virtual sound card configured or refused to turn on the virtual microphone".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::VoiceIntercom => {
                let target = self.pending_voice_intercom.take().map(|op| op.target);
                if ack.accepted {
                    if let Some(committed) = target {
                        self.voice_intercom_enabled = committed;
                        if committed {
                            self.mic_passthrough_enabled = false;
                            self.pending_mic_passthrough = None;
                        }
                        let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                            if committed {
                                "Voice chat turned on".to_owned()
                            } else {
                                "Voice chat turned off".to_owned()
                            }
                        });
                        AckOutcome::simple(BannerTone::Success, msg)
                    } else {
                        let msg = custom_detail.map(str::to_owned).unwrap_or_default();
                        AckOutcome::simple(BannerTone::Info, msg)
                    }
                } else if target.is_none() {
                    self.voice_intercom_enabled = false;
                    let msg = custom_detail
                        .map(|d| {
                            if d.to_ascii_lowercase().contains("voice chat") {
                                d.to_owned()
                            } else {
                                format!("Voice chat interrupted: {d}")
                            }
                        })
                        .unwrap_or_else(|| "Voice chat was interrupted and turned off automatically".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to toggle voice chat: {d}"))
                        .unwrap_or_else(|| "The host does not support or refused to turn on voice chat".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::HardwareCodec => {
                let target = self.pending_hardware_codec.take().map(|op| op.target);
                let Some(committed) = target else {
                    return AckOutcome::simple(BannerTone::Info, "");
                };
                if ack.accepted {
                    self.hardware_codec_enabled = committed;
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        if committed {
                            "Hardware encoding enabled for this session".to_owned()
                        } else {
                            "Switched to software encoding for this session".to_owned()
                        }
                    });
                    AckOutcome::simple(BannerTone::Success, msg)
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to switch hardware encoding: {d}"))
                        .unwrap_or_else(|| "The host does not support switching hardware encoding".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::VirtualDisplay | SystemControlKind::AttachVirtualDisplay => {
                if self.pending_virtual_display.is_none()
                    || self.pending_attach.as_ref().is_some_and(|op| op.accepted)
                {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                if ack.accepted
                    && let Some(attach) = &mut self.pending_attach
                {
                    attach.accepted = true;
                    return AckOutcome {
                        tone: BannerTone::Info,
                        message: super::WAITING_FOR_VIRTUAL_TOPOLOGY.to_owned(),
                        virtual_display_accepted: true,
                        displays_restored: false,
                    };
                }
                self.clear_virtual_display();
                if ack.accepted {
                    AckOutcome {
                        tone: BannerTone::Success,
                        message: custom_detail.unwrap_or("Virtual display enabled").to_owned(),
                        virtual_display_accepted: true,
                        displays_restored: false,
                    }
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to enable the virtual display: {d}"))
                        .unwrap_or_else(|| "The host does not support or refused to create a virtual display".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::DetachVirtualDisplay => {
                if self.pending_attach.is_some() || self.pending_virtual_display.is_none() {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                self.pending_virtual_display = None;
                if ack.accepted {
                    AckOutcome::simple(
                        BannerTone::Success,
                        custom_detail.unwrap_or("Removed the selected virtual display"),
                    )
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to remove the virtual display: {d}"))
                        .unwrap_or_else(|| "The host failed to remove the target virtual display".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::RestoreDisplays => {
                if self.pending_restore_displays.take().is_none() {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                if ack.accepted {
                    AckOutcome {
                        tone: BannerTone::Success,
                        message: custom_detail.unwrap_or("Physical display topology restored").to_owned(),
                        virtual_display_accepted: false,
                        displays_restored: true,
                    }
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to restore physical displays: {d}"))
                        .unwrap_or_else(|| "The host failed to restore the physical display topology".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::SubscribeDisplay => AckOutcome::simple(
                if ack.accepted {
                    BannerTone::Success
                } else {
                    BannerTone::Error
                },
                custom_detail.unwrap_or(if ack.accepted {
                    "Subscribed to the separate secondary display stream"
                } else {
                    "Failed to subscribe to the secondary display stream"
                }),
            ),
            SystemControlKind::UnsubscribeDisplay => AckOutcome::simple(
                if ack.accepted {
                    BannerTone::Info
                } else {
                    BannerTone::Error
                },
                custom_detail.unwrap_or(if ack.accepted {
                    "Secondary display merged back into the main window"
                } else {
                    "Failed to unsubscribe from the secondary display"
                }),
            ),
            SystemControlKind::DisplayMode => {
                self.pending_display_mode = None;
                if ack.accepted {
                    AckOutcome::simple(
                        BannerTone::Success,
                        custom_detail.unwrap_or("Remote display resolution changed"),
                    )
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to change the remote resolution: {d}"))
                        .unwrap_or_else(|| "The host does not support or refused to switch to the target resolution".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::DisplayScale => {
                self.pending_display_scale = None;
                if ack.accepted {
                    AckOutcome::simple(
                        BannerTone::Success,
                        custom_detail.unwrap_or("Remote display scaling applied"),
                    )
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to change the remote scaling: {d}"))
                        .unwrap_or_else(|| "The host does not support or refused to change the scaling".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::ForceRelay => AckOutcome::simple(
                if ack.accepted {
                    BannerTone::Success
                } else {
                    BannerTone::Error
                },
                custom_detail.unwrap_or(if ack.accepted {
                    "Encrypted relay policy applied"
                } else {
                    "Failed to switch the encrypted relay"
                }),
            ),
            SystemControlKind::SelectAudioOutputDevice => AckOutcome::simple(
                if ack.accepted {
                    BannerTone::Success
                } else {
                    BannerTone::Error
                },
                custom_detail.unwrap_or(if ack.accepted {
                    "Audio output device switched"
                } else {
                    "Failed to switch the audio output device"
                }),
            ),
            SystemControlKind::SelectAudioInputDevice => AckOutcome::simple(
                if ack.accepted {
                    BannerTone::Success
                } else {
                    BannerTone::Error
                },
                custom_detail.unwrap_or(if ack.accepted {
                    "Microphone input device switched"
                } else {
                    "Failed to switch the microphone input device"
                }),
            ),
            SystemControlKind::ColorFormatMutualExclusion => AckOutcome::simple(
                BannerTone::Info,
                custom_detail.unwrap_or("Sharp 4:4:4 and 10-bit HDR are mutually exclusive in hardware; the color bit depth was adjusted automatically"),
            ),
            SystemControlKind::LaunchApp => {
                if ack.accepted {
                    AckOutcome::simple(
                        BannerTone::Success,
                        custom_detail.unwrap_or("App launched on the remote"),
                    )
                } else {
                    let msg = custom_detail
                        .map(|d| format!("Failed to launch the app on the remote: {d}"))
                        .unwrap_or_else(|| "The host refused to launch the given app".to_owned());
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
            SystemControlKind::InputElevationRequired
            | SystemControlKind::EnableHostService
            | SystemControlKind::HostServiceTakeover => self.apply_input_elevation_ack(ack, false),
            SystemControlKind::PowerAction(power) => {
                let action_label = match power {
                    RemotePowerAction::LockScreen => "Lock remote screen",
                    RemotePowerAction::SignOut => "Sign out remote session",
                    RemotePowerAction::Restart => "Restart remote device",
                    RemotePowerAction::Shutdown => "Shut down remote device",
                    RemotePowerAction::SendCtrlAltDel => "Send Ctrl+Alt+Del",
                };
                if ack.accepted {
                    AckOutcome::simple(
                        BannerTone::Success,
                        custom_detail
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("The host executed: {action_label}")),
                    )
                } else {
                    let msg = custom_detail
                        .map(|d| format!("{action_label} failed: {d}"))
                        .unwrap_or_else(|| format!("The host refused to execute: {action_label}"));
                    AckOutcome::simple(BannerTone::Error, msg)
                }
            }
        }
    }

    pub fn apply_tracked_ack(&mut self, ack: &TrackedSystemControlAck) -> AckOutcome {
        let custom_detail = ack
            .detail
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match ack.action {
            SystemControlKind::PrivacyScreen => {
                if ack.request_seq == 0 {
                    self.commit_privacy_mode(ack.effective_privacy_mode);
                    self.privacy_recovery_pending = ack.recovery_pending;
                    self.legacy_privacy_uncertain = false;
                    self.privacy_outcome_unknown = false;
                    self.privacy_reconcile_seq = None;
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        format!(
                            "Host state synced: {}",
                            privacy_mode_label(ack.effective_privacy_mode)
                        )
                    });
                    return AckOutcome::simple(BannerTone::Info, msg);
                }
                let Some(op) = self.pending_privacy_screen else {
                    if self.privacy_reconcile_seq == Some(ack.request_seq) {
                        self.commit_privacy_mode(ack.effective_privacy_mode);
                        self.privacy_recovery_pending = ack.recovery_pending;
                        self.legacy_privacy_uncertain = false;
                        self.privacy_outcome_unknown = false;
                        self.privacy_reconcile_seq = None;
                        let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                            format!(
                                "Privacy state reconciled: {}",
                                privacy_mode_label(ack.effective_privacy_mode)
                            )
                        });
                        return AckOutcome::simple(BannerTone::Info, msg);
                    }
                    return AckOutcome::simple(BannerTone::Info, "");
                };
                if !op.tracked || op.request_seq != ack.request_seq {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                self.pending_privacy_screen = None;
                self.legacy_privacy_uncertain = false;
                self.privacy_outcome_unknown = false;
                self.privacy_reconcile_seq = None;
                self.commit_privacy_mode(ack.effective_privacy_mode);
                self.privacy_recovery_pending = ack.recovery_pending;
                if !ack.accepted {
                    let msg = custom_detail
                        .map(|d| format!("The host's privacy mode operation failed: {d}"))
                        .unwrap_or_else(|| "The host refused to switch privacy mode".to_owned());
                    return AckOutcome::simple(BannerTone::Error, msg);
                }
                if ack.recovery_pending {
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        format!(
                            "The host switched to {}, but a restore responsibility is still unfinished. Please confirm the resources were reclaimed",
                            privacy_mode_label(ack.effective_privacy_mode)
                        )
                    });
                    return AckOutcome::simple(BannerTone::Error, msg);
                }
                let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                    format!(
                        "Applied on the host: {}",
                        privacy_mode_label(ack.effective_privacy_mode)
                    )
                });
                AckOutcome::simple(BannerTone::Success, msg)
            }
            SystemControlKind::LockRemoteInput => {
                if ack.request_seq == 0 {
                    self.remote_input_locked = ack.input_locked;
                    self.input_lock_recovery_pending = ack.recovery_pending;
                    self.legacy_input_lock_uncertain = false;
                    self.input_lock_outcome_unknown = false;
                    self.input_lock_reconcile_seq = None;
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        if ack.input_locked {
                            "Host keyboard & mouse lock synced: locked".to_owned()
                        } else {
                            "Host keyboard & mouse lock synced: unlocked".to_owned()
                        }
                    });
                    return AckOutcome::simple(BannerTone::Info, msg);
                }
                let Some(op) = self.pending_remote_input_lock else {
                    if self.input_lock_reconcile_seq == Some(ack.request_seq) {
                        self.remote_input_locked = ack.input_locked;
                        self.input_lock_recovery_pending = ack.recovery_pending;
                        self.legacy_input_lock_uncertain = false;
                        self.input_lock_outcome_unknown = false;
                        self.input_lock_reconcile_seq = None;
                        let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                            if ack.input_locked {
                                "Keyboard & mouse lock reconciled: locked".to_owned()
                            } else {
                                "Keyboard & mouse lock reconciled: unlocked".to_owned()
                            }
                        });
                        return AckOutcome::simple(BannerTone::Info, msg);
                    }
                    return AckOutcome::simple(BannerTone::Info, "");
                };
                if !op.tracked || op.request_seq != ack.request_seq {
                    return AckOutcome::simple(BannerTone::Info, "");
                }
                self.pending_remote_input_lock = None;
                self.legacy_input_lock_uncertain = false;
                self.input_lock_outcome_unknown = false;
                self.input_lock_reconcile_seq = None;
                self.remote_input_locked = ack.input_locked;
                self.input_lock_recovery_pending = ack.recovery_pending;
                if !ack.accepted {
                    let msg = custom_detail
                        .map(|d| format!("Failed to lock the remote keyboard & mouse: {d}"))
                        .unwrap_or_else(|| {
                            "The host refused to switch the keyboard & mouse lock".to_owned()
                        });
                    return AckOutcome::simple(BannerTone::Error, msg);
                }
                if ack.recovery_pending {
                    let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                        "The host accepted the keyboard & mouse lock request, but the physical input lock still has an unreleased restore responsibility".to_owned()
                    });
                    return AckOutcome::simple(BannerTone::Error, msg);
                }
                let msg = custom_detail.map(str::to_owned).unwrap_or_else(|| {
                    if ack.input_locked {
                        "Remote keyboard & mouse locked".to_owned()
                    } else {
                        "Remote keyboard & mouse unlocked".to_owned()
                    }
                });
                AckOutcome::simple(BannerTone::Success, msg)
            }
            _ => AckOutcome::simple(BannerTone::Info, ""),
        }
    }

    pub fn apply_input_elevation_ack(
        &mut self,
        ack: &SystemControlAck,
        was_explicitly_requested: bool,
    ) -> AckOutcome {
        crate::session::uipi_elevation_model::evaluate_input_elevation_outcome(
            ack,
            was_explicitly_requested,
        )
    }
}
