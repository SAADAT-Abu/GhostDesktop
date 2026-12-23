//! @author kongweiguang

use std::sync::Arc;

use gpui_kit::Context;

pub use crate::console::settings_hw_codec::{
    can_reprobe_hardware_codecs, can_toggle_hardware_codec,
};
use crate::{
    bridge::HardwareCodecStatusSnapshot,
    console::{
        MainConsoleView, NoticeKind, SettingsSyncOperation,
        settings_hw_codec::{self, HardwareCodecBusyKind},
    },
};

impl MainConsoleView {
    pub(crate) fn toggle_hardware_codec_async(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !can_toggle_hardware_codec(&self.hardware_codec_status)
            || self.hardware_codec_busy.is_some()
        {
            return;
        }
        self.hardware_codec_busy = Some(if enabled {
            HardwareCodecBusyKind::Enabling
        } else {
            HardwareCodecBusyKind::Disabling
        });
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { bridge.set_hardware_codec_enabled(enabled) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.hardware_codec_busy = None;
                view.ui_prefs = view.bridge.ui_preferences();
                view.hardware_codec_status = view.bridge.hardware_codec_status();
                match res {
                    Ok(status) => {
                        view.hardware_codec_status = status.clone();
                        view.settings_save_error = None;
                        view.recover_settings_sync_error_if_converged();
                        view.settings_status_note = Some("Preferences saved automatically".to_owned());
                        if enabled {
                            view.show_hardware_codec_outcome_notice(&status, cx);
                        } else {
                            view.show_notice(
                                NoticeKind::Info,
                                "Hardware codec acceleration disabled; new sessions will use OpenH264 software encoding",
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        view.settings_status_note = None;
                        if let Some(revision) = err.config_revision {
                            view.settings_save_error = None;
                            view.set_settings_sync_error_for_revision(
                                revision,
                                err.message.clone(),
                            );
                        } else {
                            view.settings_save_error = Some(err.message.clone());
                        }
                        view.show_notice(NoticeKind::Error, err.message, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_hardware_codec_outcome_notice(
        &mut self,
        status: &HardwareCodecStatusSnapshot,
        cx: &mut Context<Self>,
    ) {
        let (kind, text) = settings_hw_codec::describe_hardware_codec_outcome_notice(status);
        self.show_notice(kind, text, cx);
    }

    pub(crate) fn reprobe_hardware_codecs_async(&mut self, cx: &mut Context<Self>) {
        if !can_reprobe_hardware_codecs(&self.hardware_codec_status)
            || self.hardware_codec_busy.is_some()
        {
            return;
        }
        self.hardware_codec_busy = Some(HardwareCodecBusyKind::Reprobing);
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { bridge.reprobe_hardware_codecs() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.hardware_codec_busy = None;
                view.hardware_codec_status = view.bridge.hardware_codec_status();
                match res {
                    Ok(status) => {
                        view.hardware_codec_status = status.clone();
                        view.settings_save_error = None;
                        view.complete_settings_sync_operation(
                            SettingsSyncOperation::ReprobeHardwareCodecs,
                        );
                        view.settings_status_note =
                            Some("Hardware codec capabilities detected again".to_owned());
                        view.show_hardware_codec_outcome_notice(&status, cx);
                    }
                    Err(err) => {
                        view.settings_status_note = None;
                        view.set_settings_sync_error_for_operation(
                            err.clone(),
                            SettingsSyncOperation::ReprobeHardwareCodecs,
                        );
                        view.show_notice(
                            NoticeKind::Error,
                            format!("Failed to detect hardware codecs again: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
