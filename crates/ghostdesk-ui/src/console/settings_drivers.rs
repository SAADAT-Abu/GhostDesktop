//! @author kongweiguang

use gpui_kit::{SharedString, component::select::SelectItem};

use crate::bridge::{
    DriverReadiness, PeripheralDriverSnapshot, VirtualAudioDriverSummary,
    VirtualDisplayDriverSummary,
};
pub(crate) use crate::console::settings_drivers_view::render_drivers_tab;

pub const DRIVER_AUTO_VALUE: &str = "auto";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriverSelectItem {
    pub value: String,
    pub label: SharedString,
    pub disabled: bool,
}

impl DriverSelectItem {
    pub fn enabled(value: impl Into<String>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled_item(value: impl Into<String>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            disabled: true,
        }
    }
}

impl SelectItem for DriverSelectItem {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn disabled(&self) -> bool {
        self.disabled
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriverActionTarget {
    VirtualDisplay,
    VirtualAudio,
    Refresh,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriverBusyState {
    pub target: DriverActionTarget,
    pub label: String,
}

impl DriverBusyState {
    pub fn new(target: DriverActionTarget, label: impl Into<String>) -> Self {
        Self {
            target,
            label: label.into(),
        }
    }

    pub fn label_for(&self, row: DriverActionTarget) -> Option<&str> {
        let applies = self.target == row || self.target == DriverActionTarget::Refresh;
        applies
            .then_some(self.label.trim())
            .filter(|text| !text.is_empty())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisplayDriverAction {
    Busy(String),
    InstallBundled,
    RepairBundled,
    OpenDownloadPage(String),
    Refresh,
    None,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioDriverAction {
    Busy(String),
    EnableSteamAudio,
    OpenVbCable(String),
    RefreshOnly,
    None,
}

pub fn build_display_driver_select_items(
    summary: &VirtualDisplayDriverSummary,
    preferred: Option<&str>,
) -> (Vec<DriverSelectItem>, String) {
    if summary.readiness == DriverReadiness::Unsupported || summary.available_drivers.is_empty() {
        return (Vec::new(), String::new());
    }
    let has_ready = summary.available_drivers.iter().any(|opt| opt.ready);
    let mut items = Vec::with_capacity(summary.available_drivers.len() + 2);
    if has_ready {
        items.push(DriverSelectItem::enabled(
            DRIVER_AUTO_VALUE,
            "Automatic (recommended)",
        ));
    }
    for opt in &summary.available_drivers {
        if opt.ready {
            items.push(DriverSelectItem::enabled(opt.id.clone(), opt.label.clone()));
        } else {
            let suffix = if has_ready {
                "Permission limited · fell back"
            } else {
                "Permission limited · needs repair"
            };
            items.push(DriverSelectItem::disabled_item(
                opt.id.clone(),
                format!("{} ({suffix})", opt.label),
            ));
        }
    }
    let normalized_pref = preferred.map(str::trim).filter(|s| {
        !s.is_empty()
            && !s.eq_ignore_ascii_case(DRIVER_AUTO_VALUE)
            && !s.eq_ignore_ascii_case("default")
    });
    let selected =
        if !has_ready {
            String::new()
        } else if let Some(pref) = normalized_pref {
            if let Some(matched) = summary.available_drivers.iter().find(|opt| {
                opt.id.eq_ignore_ascii_case(pref) || opt.label.eq_ignore_ascii_case(pref)
            }) {
                matched.id.clone()
            } else {
                let missing_label = format_offline_display_pref_label(pref);
                items.push(DriverSelectItem::disabled_item(
                    pref.to_owned(),
                    missing_label,
                ));
                pref.to_owned()
            }
        } else {
            DRIVER_AUTO_VALUE.to_owned()
        };
    (items, selected)
}

pub fn build_audio_driver_select_items(
    summary: &VirtualAudioDriverSummary,
    preferred: Option<&str>,
) -> (Vec<DriverSelectItem>, String) {
    if summary.readiness == DriverReadiness::Unsupported || summary.available_drivers.is_empty() {
        return (Vec::new(), String::new());
    }
    let mut items = Vec::with_capacity(summary.available_drivers.len() + 2);
    items.push(DriverSelectItem::enabled(
        DRIVER_AUTO_VALUE,
        "Automatic (recommended)",
    ));
    for opt in &summary.available_drivers {
        if opt.ready {
            items.push(DriverSelectItem::enabled(opt.id.clone(), opt.label.clone()));
        } else {
            items.push(DriverSelectItem::disabled_item(
                opt.id.clone(),
                opt.label.clone(),
            ));
        }
    }
    let normalized_pref = preferred.map(str::trim).filter(|s| {
        !s.is_empty()
            && !s.eq_ignore_ascii_case(DRIVER_AUTO_VALUE)
            && !s.eq_ignore_ascii_case("default")
    });
    let selected = if let Some(pref) = normalized_pref {
        let stripped_pref = strip_audio_prefix(pref);
        if let Some(matched) = summary.available_drivers.iter().find(|opt| {
            opt.ready
                && (opt.id.eq_ignore_ascii_case(pref)
                    || strip_audio_prefix(&opt.id).eq_ignore_ascii_case(stripped_pref)
                    || opt.label.eq_ignore_ascii_case(pref))
        }) {
            matched.id.clone()
        } else {
            let missing_label = format_offline_audio_pref_label(pref);
            items.push(DriverSelectItem::disabled_item(
                pref.to_owned(),
                missing_label,
            ));
            pref.to_owned()
        }
    } else {
        DRIVER_AUTO_VALUE.to_owned()
    };
    (items, selected)
}

fn strip_audio_prefix(selector: &str) -> &str {
    for prefix in ["wasapi:", "coreaudio:", "alsa:", "pipewire:", "jack:"] {
        if let Some(rest) = selector
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .and_then(|_| selector.get(prefix.len()..))
        {
            return rest.trim();
        }
    }
    selector
}

fn format_offline_display_pref_label(pref: &str) -> String {
    let lower = pref.trim().to_ascii_lowercase();
    let readable = match lower.as_str() {
        "mtt_vdd" => "Virtual Display Driver (MttVDD)",
        "parsec_vdd" => "Parsec Virtual Display Adapter",
        "amyuni_usbmmidd_v2" => "Amyuni Virtual Display (usbmmidd_v2)",
        "sudo_vda" => "SudoVDA Virtual Display",
        "gameviewer_vdd" => "Third-party IddCx virtual display driver",
        "oray_vdd" => "Third-party virtual display driver",
        "ghostdesk_idd" => "GhostDesk Virtual Display (IddCx)",
        "third_party_vdd" => "Third-party virtual display driver",
        _ => pref.trim(),
    };
    format!("{readable} (offline · fell back)")
}

fn format_offline_audio_pref_label(pref: &str) -> String {
    let stripped = strip_audio_prefix(pref.trim());
    let looks_like_raw_id = stripped.starts_with('{')
        || stripped.contains("}.{")
        || stripped.starts_with("\\\\?\\")
        || stripped.len() > 36
            && stripped
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, '-' | '{' | '}' | '.' | '_'));
    if looks_like_raw_id || stripped.is_empty() {
        "Previously selected virtual sound card (offline · fell back)".to_owned()
    } else {
        format!("{stripped} (offline · fell back)")
    }
}

pub fn format_virtual_display_status(summary: &VirtualDisplayDriverSummary) -> String {
    let label = summary.driver_label.trim();
    let detail = summary.detail.trim();
    match summary.readiness {
        DriverReadiness::Ready => {
            if !detail.is_empty()
                && (detail.starts_with("In effect")
                    || detail.starts_with("The previously selected driver"))
            {
                detail.to_owned()
            } else if !label.is_empty() && !label.starts_with("Ready") {
                format!("Ready · {label}")
            } else if !detail.is_empty() {
                detail.to_owned()
            } else {
                "Ready".to_owned()
            }
        }
        DriverReadiness::NeedsInstall => {
            if detail.is_empty() {
                "Not installed · enables dedicated virtual displays and headless remote control"
                    .to_owned()
            } else if detail.starts_with("Not installed") {
                detail.to_owned()
            } else {
                format!("Not installed · {detail}")
            }
        }
        DriverReadiness::ActionAvailable => {
            if !detail.is_empty() {
                detail.to_owned()
            } else if !label.is_empty() {
                format!("Repairable · {label}")
            } else {
                "The virtual display driver can be installed or repaired with one click".to_owned()
            }
        }
        DriverReadiness::Unsupported => {
            if !detail.is_empty() {
                detail.to_owned()
            } else {
                "This platform does not support the built-in virtual display driver".to_owned()
            }
        }
    }
}

pub fn format_virtual_audio_status(summary: &VirtualAudioDriverSummary) -> String {
    let label = summary.driver_label.trim();
    let detail = summary.detail.trim();
    match summary.readiness {
        DriverReadiness::Ready => {
            if !detail.is_empty() {
                if detail.starts_with("Ready")
                    || detail.starts_with("In effect")
                    || detail.starts_with("The previously selected sound card")
                {
                    detail.to_owned()
                } else {
                    format!("Ready · {detail}")
                }
            } else if !label.is_empty() && !label.starts_with("Ready") {
                format!("Ready · {label}")
            } else if !label.is_empty() {
                label.to_owned()
            } else {
                "Ready".to_owned()
            }
        }
        DriverReadiness::ActionAvailable => {
            if !detail.is_empty() {
                detail.to_owned()
            } else if summary.can_enable_steam_audio {
                "Steam driver detected on this computer · the virtual sound card can be enabled with one click".to_owned()
            } else {
                "The virtual microphone driver can be enabled with one click".to_owned()
            }
        }
        DriverReadiness::NeedsInstall => {
            if detail.is_empty() {
                "Not configured · speaker-only voice chat available".to_owned()
            } else if detail.starts_with("Not configured") || detail.starts_with("Not installed") {
                detail.to_owned()
            } else {
                format!("Not configured · {detail}")
            }
        }
        DriverReadiness::Unsupported => {
            if !detail.is_empty() {
                detail.to_owned()
            } else {
                "This platform does not support virtual microphone driver management".to_owned()
            }
        }
    }
}

pub fn resolve_display_driver_action(
    snapshot: &PeripheralDriverSnapshot,
    local_busy: Option<&DriverBusyState>,
) -> DisplayDriverAction {
    if let Some(busy) = active_busy_label(snapshot, local_busy, DriverActionTarget::VirtualDisplay)
    {
        return DisplayDriverAction::Busy(busy);
    }
    let display = &snapshot.virtual_display;
    match display.readiness {
        DriverReadiness::Ready => DisplayDriverAction::Refresh,
        DriverReadiness::NeedsInstall => {
            if display.can_install_bundled {
                DisplayDriverAction::InstallBundled
            } else if let Some(url) = non_empty_url(display.download_url.as_deref()) {
                DisplayDriverAction::OpenDownloadPage(url.to_owned())
            } else {
                DisplayDriverAction::Refresh
            }
        }
        DriverReadiness::ActionAvailable => {
            if display.can_install_bundled {
                DisplayDriverAction::RepairBundled
            } else if let Some(url) = non_empty_url(display.download_url.as_deref()) {
                DisplayDriverAction::OpenDownloadPage(url.to_owned())
            } else {
                DisplayDriverAction::Refresh
            }
        }
        DriverReadiness::Unsupported => DisplayDriverAction::None,
    }
}

pub fn resolve_audio_driver_action(
    snapshot: &PeripheralDriverSnapshot,
    local_busy: Option<&DriverBusyState>,
) -> AudioDriverAction {
    if let Some(busy) = active_busy_label(snapshot, local_busy, DriverActionTarget::VirtualAudio) {
        return AudioDriverAction::Busy(busy);
    }
    let audio = &snapshot.virtual_audio;
    match audio.readiness {
        DriverReadiness::Ready => AudioDriverAction::RefreshOnly,
        DriverReadiness::NeedsInstall | DriverReadiness::ActionAvailable => {
            if audio.can_enable_steam_audio {
                AudioDriverAction::EnableSteamAudio
            } else if let Some(url) = non_empty_url(audio.vb_cable_url.as_deref()) {
                AudioDriverAction::OpenVbCable(url.to_owned())
            } else {
                AudioDriverAction::RefreshOnly
            }
        }
        DriverReadiness::Unsupported => AudioDriverAction::None,
    }
}

pub(crate) fn non_empty_url(url: Option<&str>) -> Option<&str> {
    url.map(str::trim).filter(|u| !u.is_empty())
}

fn active_busy_label(
    snapshot: &PeripheralDriverSnapshot,
    local_busy: Option<&DriverBusyState>,
    row: DriverActionTarget,
) -> Option<String> {
    if let Some(busy) = local_busy {
        return busy.label_for(row).map(str::to_owned);
    }
    snapshot
        .busy_action
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}
