//! @author kongweiguang

#[path = "settings_hw_codec_outcome.rs"]
mod outcome;

pub use outcome::describe_hardware_codec_outcome_notice;
use outcome::{external_disable_subtitle, platform_unsupported_subtitle};

use gpui_kit::{
    AnyElement, Context, Hsla,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        switch::Switch,
    },
    div,
    prelude::*,
};

use crate::{
    bridge::{
        HardwareCodecMode, HardwareCodecSource, HardwareCodecStatusSnapshot,
        HostServiceStatusSnapshot,
    },
    console::{
        MainConsoleView, SettingsSyncOperation,
        settings_tabs::{
            SettingStatusTone, setting_row, setting_status_colors, setting_status_indicator,
        },
    },
    theme::ThemeTokens,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareCodecBusyKind {
    Enabling,
    Disabling,
    Reprobing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareCodecTone {
    Success,
    Warning,
    Muted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HardwareCodecRowPresentation {
    pub subtitle: String,
    pub status_label: &'static str,
    pub tone: HardwareCodecTone,
    pub switch_checked: bool,
    pub switch_disabled: bool,
    pub show_reprobe_button: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HardwareCodecFaultNoticeKey {
    pub mode: HardwareCodecMode,
    pub source: HardwareCodecSource,
    pub fault_recorded_at_unix: Option<u64>,
    pub fault_code_hex: Option<String>,
}

pub fn hardware_codec_fault_notice_key(
    status: &HardwareCodecStatusSnapshot,
) -> HardwareCodecFaultNoticeKey {
    HardwareCodecFaultNoticeKey {
        mode: status.mode,
        source: status.source,
        fault_recorded_at_unix: status.fault_recorded_at_unix,
        fault_code_hex: status.fault_code_hex.clone(),
    }
}

pub fn take_new_hardware_codec_fault_notice(
    status: &HardwareCodecStatusSnapshot,
    last_key: Option<&HardwareCodecFaultNoticeKey>,
) -> Option<(HardwareCodecFaultNoticeKey, String)> {
    let text = startup_driver_fault_notice_text(status)?;
    let key = hardware_codec_fault_notice_key(status);
    if last_key == Some(&key) {
        return None;
    }
    Some((key, text))
}

fn busy_presentation(
    busy: HardwareCodecBusyKind,
    user_enabled: bool,
) -> HardwareCodecRowPresentation {
    let (status_label, subtitle) = match busy {
        HardwareCodecBusyKind::Enabling => (
            "Enabling…",
            "Enabling hardware encoding acceleration and syncing the background service…",
        ),
        HardwareCodecBusyKind::Disabling => (
            "Turning off…",
            "Turning off hardware encoding acceleration and syncing the background service…",
        ),
        HardwareCodecBusyKind::Reprobing => (
            "Detecting…",
            "Detecting hardware encoding capabilities of this computer and the background service…",
        ),
    };
    HardwareCodecRowPresentation {
        subtitle: subtitle.to_owned(),
        status_label,
        tone: HardwareCodecTone::Muted,
        switch_checked: user_enabled,
        switch_disabled: true,
        show_reprobe_button: false,
    }
}

fn platform_unsupported_presentation(
    status: &HardwareCodecStatusSnapshot,
    user_enabled: bool,
) -> HardwareCodecRowPresentation {
    HardwareCodecRowPresentation {
        subtitle: platform_unsupported_subtitle(status).to_owned(),
        status_label: "Not supported on this platform yet",
        tone: HardwareCodecTone::Muted,
        switch_checked: user_enabled,
        switch_disabled: true,
        show_reprobe_button: false,
    }
}

pub fn can_toggle_hardware_codec(status: &HardwareCodecStatusSnapshot) -> bool {
    !matches!(
        status.mode,
        HardwareCodecMode::PlatformUnsupported
            | HardwareCodecMode::DisabledByEnvOrCli
            | HardwareCodecMode::DisabledByPolicy
    )
}

pub fn can_reprobe_hardware_codecs(status: &HardwareCodecStatusSnapshot) -> bool {
    !matches!(
        status.mode,
        HardwareCodecMode::PlatformUnsupported
            | HardwareCodecMode::DisabledByEnvOrCli
            | HardwareCodecMode::DisabledByPolicy
            | HardwareCodecMode::DisabledByUser
    )
}

pub fn describe_hardware_codec_setting(
    status: &HardwareCodecStatusSnapshot,
    user_enabled: bool,
    busy: Option<HardwareCodecBusyKind>,
) -> HardwareCodecRowPresentation {
    if status.mode == HardwareCodecMode::PlatformUnsupported {
        return platform_unsupported_presentation(status, user_enabled);
    }
    if let Some(kind) = busy {
        return busy_presentation(kind, user_enabled);
    }
    if matches!(
        status.mode,
        HardwareCodecMode::DisabledByEnvOrCli | HardwareCodecMode::DisabledByPolicy
    ) {
        return HardwareCodecRowPresentation {
            subtitle: external_disable_subtitle(status).to_owned(),
            status_label: if status.mode == HardwareCodecMode::DisabledByPolicy {
                "Disabled by policy"
            } else {
                "Disabled externally"
            },
            tone: HardwareCodecTone::Muted,
            switch_checked: false,
            switch_disabled: true,
            show_reprobe_button: false,
        };
    }
    if status.service_delegated && status.service_legacy_no_codec_dto {
        let subtitle = if status.hw_decoder {
            "Local hardware decoding available; the current service version cannot report hardware encoding capability"
        } else {
            "The current service version cannot report hardware encoding capability"
        };
        return HardwareCodecRowPresentation {
            subtitle: subtitle.to_owned(),
            status_label: "Status unknown",
            tone: HardwareCodecTone::Muted,
            switch_checked: user_enabled,
            switch_disabled: false,
            show_reprobe_button: false,
        };
    }
    if status.service_delegated && !status.service_connected {
        let subtitle = if status.hw_decoder {
            "Syncing the background system service hardware capabilities; local decoding is ready"
        } else {
            "Connecting to the background system service…"
        };
        return HardwareCodecRowPresentation {
            subtitle: subtitle.to_owned(),
            status_label: "Connecting to service",
            tone: HardwareCodecTone::Muted,
            switch_checked: user_enabled,
            switch_disabled: false,
            show_reprobe_button: false,
        };
    }
    match status.mode {
        HardwareCodecMode::DisabledByEnvOrCli | HardwareCodecMode::DisabledByPolicy => {
            unreachable!("External disabling is handled in the earlier branch")
        }
        HardwareCodecMode::PlatformUnsupported => {
            platform_unsupported_presentation(status, user_enabled)
        }
        HardwareCodecMode::DisabledByUser => HardwareCodecRowPresentation {
            subtitle: "Hardware acceleration turned off manually; OpenH264 software encoding is in use".to_owned(),
            status_label: "Software mode",
            tone: HardwareCodecTone::Muted,
            switch_checked: false,
            switch_disabled: false,
            show_reprobe_button: false,
        },
        HardwareCodecMode::DriverFaultFallback => {
            let code_clause = status
                .fault_code_hex
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(|c| format!(" ({c})"))
                .unwrap_or_default();
            let subtitle = match (status.service_delegated, status.source, status.hw_decoder) {
                (true, HardwareCodecSource::HostService, true) => format!(
                    "The background system service detected a graphics driver fault{code_clause}; switched to software encoding, local hardware decoding is available (software encode / hardware decode)"
                ),
                (true, HardwareCodecSource::HostService, false) => {
                    format!("The background system service detected a graphics driver fault{code_clause}; switched to software encoding")
                }
                (true, HardwareCodecSource::Both, true) => format!(
                    "Both this computer and the background system service detected a graphics driver fault{code_clause}; switched to software encoding, local hardware decoding is available (software encode / hardware decode)"
                ),
                (true, HardwareCodecSource::Both, false) => {
                    format!("Both this computer and the background system service detected a graphics driver fault{code_clause}; switched to software encoding and decoding")
                }
                (true, HardwareCodecSource::Local, _) if !status.hw_encoder => format!(
                    "This computer detected a graphics driver fault{code_clause}; local decoding was downgraded for protection; background encoding is unavailable for now, you can detect again"
                ),
                _ if status.hw_encoder => format!(
                    "This computer detected a graphics driver fault{code_clause}; local decoding fell back to software; background hardware encoding is available (hardware encode / software decode)"
                ),
                _ => format!("Graphics driver fault detected{code_clause}; switched to software encoding and decoding for protection"),
            };
            HardwareCodecRowPresentation {
                subtitle,
                status_label: "Downgraded for protection",
                tone: HardwareCodecTone::Warning,
                switch_checked: user_enabled,
                switch_disabled: false,
                show_reprobe_button: user_enabled,
            }
        }
        HardwareCodecMode::NoHardwareDetected => HardwareCodecRowPresentation {
            subtitle: "No usable GPU hardware codec detected; software encoding is in use".to_owned(),
            status_label: "Software fallback",
            tone: HardwareCodecTone::Muted,
            switch_checked: user_enabled,
            switch_disabled: false,
            show_reprobe_button: user_enabled,
        },
        HardwareCodecMode::ProbeUnavailable => {
            let service_side = status.service_delegated
                && matches!(
                    status.source,
                    HardwareCodecSource::HostService | HardwareCodecSource::Both
                );
            let subtitle = if service_side {
                if status.hw_decoder {
                    "Background system service detection has not finished; software encoding is used for now; local hardware decoding is available (software encode / hardware decode), you can detect again"
                        .to_owned()
                } else {
                    "Background system service detection has not finished; software encoding is used for now; you can detect again".to_owned()
                }
            } else if status.hw_encoder {
                "Local hardware codec detection has not finished; software decoding is used for now; background hardware encoding is available (hardware encode / software decode), you can detect again"
                    .to_owned()
            } else {
                "Local hardware codec detection has not finished; software encoding and decoding are used for now; you can detect again".to_owned()
            };
            HardwareCodecRowPresentation {
                subtitle,
                status_label: "Detection not finished",
                tone: HardwareCodecTone::Warning,
                switch_checked: user_enabled,
                switch_disabled: false,
                show_reprobe_button: user_enabled,
            }
        }
        HardwareCodecMode::Active => match (status.hw_encoder, status.hw_decoder) {
            (true, true) => HardwareCodecRowPresentation {
                subtitle: "Uses GPU hardware acceleration to lower latency and CPU usage (hardware encode / hardware decode)".to_owned(),
                status_label: "Ready",
                tone: HardwareCodecTone::Success,
                switch_checked: user_enabled,
                switch_disabled: false,
                show_reprobe_button: false,
            },
            (true, false) => HardwareCodecRowPresentation {
                subtitle: "Hardware encoding available; controller decoding falls back to software for now (hardware encode / software decode)".to_owned(),
                status_label: "Partial acceleration",
                tone: HardwareCodecTone::Success,
                switch_checked: user_enabled,
                switch_disabled: false,
                show_reprobe_button: false,
            },
            (false, true) => HardwareCodecRowPresentation {
                subtitle: if status.service_delegated {
                    "The background service uses software encoding for now; local hardware decoding is available (software encode / hardware decode)".to_owned()
                } else {
                    "Only local hardware decoding is available (software encode / hardware decode)".to_owned()
                },
                status_label: "Partial acceleration",
                tone: HardwareCodecTone::Success,
                switch_checked: user_enabled,
                switch_disabled: false,
                show_reprobe_button: user_enabled,
            },
            (false, false) => HardwareCodecRowPresentation {
                subtitle: "No usable GPU hardware codec detected; software encoding is in use".to_owned(),
                status_label: "Software fallback",
                tone: HardwareCodecTone::Muted,
                switch_checked: user_enabled,
                switch_disabled: false,
                show_reprobe_button: user_enabled,
            },
        },
    }
}

pub fn startup_driver_fault_notice_text(status: &HardwareCodecStatusSnapshot) -> Option<String> {
    if !status.freshly_tripped_fault || status.mode != HardwareCodecMode::DriverFaultFallback {
        return None;
    }
    let code_clause = status
        .fault_code_hex
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(|c| format!(" ({c})"))
        .unwrap_or_default();
    let message = match (status.service_delegated, status.source, status.hw_decoder) {
        (true, HardwareCodecSource::HostService, true) => format!(
            "The background system service detected a graphics driver fault{code_clause} and switched to software encoding automatically for stability (local hardware decoding is still available). You can view or detect again in “Settings → General”"
        ),
        (true, HardwareCodecSource::HostService, false) => format!(
            "The background system service detected a graphics driver fault{code_clause} and switched to software encoding automatically for stability. You can view or detect again in “Settings → General”"
        ),
        (true, HardwareCodecSource::Both, true) => format!(
            "Both this computer and the background system service detected a graphics driver fault{code_clause} and switched to software encoding automatically for stability (local hardware decoding is still available). You can view or detect again in “Settings → General”"
        ),
        (true, HardwareCodecSource::Both, false) => format!(
            "Both this computer and the background system service detected a graphics driver fault{code_clause} and switched to software encoding and decoding automatically for stability. You can view or detect again in “Settings → General”"
        ),
        (true, HardwareCodecSource::Local, _) if !status.hw_encoder => format!(
            "This computer detected a graphics driver fault{code_clause}; local decoding switched to software automatically for a stable start (background encoding is unavailable for now). You can view or detect again in “Settings → General”"
        ),
        _ if status.hw_encoder => format!(
            "This computer detected a graphics driver fault{code_clause}; local decoding fell back to software automatically for a stable start (background hardware encoding is still available). You can view or detect again in “Settings → General”"
        ),
        _ => format!(
            "Graphics driver fault detected{code_clause}; switched to software encoding and decoding automatically for a stable start. You can view or detect again in “Settings → General”"
        ),
    };
    Some(message)
}

pub fn config_sync_error_is_stale(host_service: &HostServiceStatusSnapshot, revision: u64) -> bool {
    revision > 0 && host_service.synced_config_revision >= revision
}

pub fn settings_sync_error_recovered(
    host_service: &HostServiceStatusSnapshot,
    failed_config_revision: u64,
) -> bool {
    failed_config_revision > 0
        && host_service.supported
        && host_service.installed
        && host_service.running
        && !host_service.starting
        && host_service.delegated_active
        && host_service.ipc_online
        && host_service.desired_config_revision >= failed_config_revision
        && host_service.synced_config_revision >= failed_config_revision
        && host_service.synced_config_revision >= host_service.desired_config_revision
}

pub fn settings_sync_error_cleared_by_operation(
    error_operation: Option<SettingsSyncOperation>,
    success_operation: SettingsSyncOperation,
    host_service: &HostServiceStatusSnapshot,
) -> bool {
    match error_operation {
        Some(SettingsSyncOperation::ConfigRevision(failed_revision))
            if matches!(
                success_operation,
                SettingsSyncOperation::ConfigRevision(_) | SettingsSyncOperation::RetryHostService
            ) =>
        {
            settings_sync_error_recovered(host_service, failed_revision)
        }
        Some(error_operation) => error_operation == success_operation,
        None => false,
    }
}

const fn to_setting_status_tone(tone: HardwareCodecTone) -> SettingStatusTone {
    match tone {
        HardwareCodecTone::Success => SettingStatusTone::Success,
        HardwareCodecTone::Warning => SettingStatusTone::Warning,
        HardwareCodecTone::Muted => SettingStatusTone::Muted,
    }
}

pub const fn hardware_codec_status_colors(
    tone: HardwareCodecTone,
    theme: ThemeTokens,
) -> (Hsla, Hsla) {
    setting_status_colors(to_setting_status_tone(tone), theme)
}

pub(crate) fn render_hardware_codec_row(
    view: &MainConsoleView,
    show_divider: bool,
    theme: ThemeTokens,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let busy = view.hardware_codec_busy;
    let presentation = describe_hardware_codec_setting(
        &view.hardware_codec_status,
        view.ui_prefs.hardware_codec_enabled,
        busy,
    );

    let mut controls =
        div()
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .child(setting_status_indicator(
                presentation.status_label,
                to_setting_status_tone(presentation.tone),
                theme,
            ));

    if presentation.show_reprobe_button {
        controls = controls.child(
            Button::new("settings-hw-codec-reprobe")
                .ghost()
                .small()
                .disabled(busy.is_some())
                .label("Detect again")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.reprobe_hardware_codecs_async(cx);
                })),
        );
    }

    controls = controls.child(
        Switch::new("settings-hardware-codec")
            .checked(presentation.switch_checked)
            .disabled(presentation.switch_disabled || busy.is_some())
            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                view.toggle_hardware_codec_async(*checked, cx);
            })),
    );

    setting_row(
        "Hardware encoding acceleration",
        &presentation.subtitle,
        show_divider,
        theme,
        controls.into_any_element(),
    )
}
