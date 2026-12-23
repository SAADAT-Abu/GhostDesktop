//! @author kongweiguang

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use ghostdesk_domain::AudioDeviceBrief;
use serde::{Deserialize, Serialize};

use crate::{
    error::InfraError,
    storage::atomic::{atomic_write_file, ensure_regular_or_missing},
};

pub const AUDIO_ENDPOINT_STATE_FILENAME: &str = "audio_endpoint_state.json";

pub const AUDIO_ENDPOINT_STATE_SCHEMA_VERSION: u32 = 1;

const MAX_AUDIO_STATE_BYTES: u64 = 512 * 1024;

const VIRTUAL_MIC_RENDER_PATTERNS: &[&str] = &[
    "cable input",
    "vb-audio",
    "virtual audio",
    "virtual cable",
    "blackhole",
    "voicemeeter",
    "ghostdesk virtual",
    "ghostdesk mic",
    "virtual mic",
    "steam streaming microphone",
    "gameviewer",
    "uuremote",
    "uu remote",
    "oray virtual",
];

pub fn audio_endpoint_state_path(config_root: &Path) -> PathBuf {
    config_root.join(AUDIO_ENDPOINT_STATE_FILENAME)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CaptureEndpointInfo {
    pub id: String,
    pub friendly_name: String,
    pub is_virtual_mic: bool,
    pub virtual_rank: Option<u8>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefaultCaptureSnapshot {
    pub console_id: Option<String>,
    pub communications_id: Option<String>,
    pub multimedia_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PersistedAudioEndpointState {
    pub schema_version: u32,
    pub original_console_id: Option<String>,
    pub original_communications_id: Option<String>,
    pub original_multimedia_id: Option<String>,
    pub active_virtual_endpoint_id: String,
    pub switched_at_unix_ms: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VirtualAudioFamily {
    GhostDesk,
    VbCable,
    SteamStreaming,
    Voicemeeter,
    UuRemote,
    ToDesk,
    GenericVirtual,
}

impl VirtualAudioFamily {
    pub const fn priority_rank(self) -> u8 {
        match self {
            Self::GhostDesk => 0,
            Self::VbCable => 1,
            Self::SteamStreaming => 2,
            Self::Voicemeeter => 3,
            Self::UuRemote => 4,
            Self::ToDesk => 5,
            Self::GenericVirtual => 6,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::GhostDesk => "GhostDesk virtual audio",
            Self::VbCable => "VB-Cable virtual sound card",
            Self::SteamStreaming => "Steam virtual sound card",
            Self::Voicemeeter => "VoiceMeeter virtual sound card",
            Self::UuRemote => "UU Remote virtual audio",
            Self::ToDesk => "ToDesk virtual audio",
            Self::GenericVirtual => "Generic virtual sound card",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairedVirtualMicRoute {
    pub family: VirtualAudioFamily,
    pub render_device_id: String,
    pub render_device_name: String,
    pub capture_device_id: String,
    pub capture_device_name: String,
}

pub fn classify_virtual_audio_family(friendly_name: &str) -> Option<VirtualAudioFamily> {
    let lower = friendly_name.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("ghostdesk")
        && (lower.contains("virtual")
            || lower.contains("mic")
            || lower.contains("audio")
            || lower.contains("speaker"))
    {
        return Some(VirtualAudioFamily::GhostDesk);
    }
    if lower.contains("voicemeeter") {
        return Some(VirtualAudioFamily::Voicemeeter);
    }
    if lower.contains("vb-audio") || lower.contains("cable input") || lower.contains("cable output")
    {
        return Some(VirtualAudioFamily::VbCable);
    }
    if lower.contains("steam streaming") {
        return Some(VirtualAudioFamily::SteamStreaming);
    }
    if lower.contains("uuremote") || lower.contains("uu remote") || lower.contains("gameviewer") {
        return Some(VirtualAudioFamily::UuRemote);
    }
    if lower.contains("todesk virtual audio")
        || lower.contains("oray virtual")
        || (lower.contains("todesk") && (lower.contains("virtual") || lower.contains("audio")))
    {
        return Some(VirtualAudioFamily::ToDesk);
    }
    if lower.contains("virtual audio")
        || lower.contains("virtual cable")
        || lower.contains("virtual mic")
        || lower.contains("virtual microphone")
        || lower.contains("virtual speaker")
        || lower.contains("blackhole")
        || lower.contains("scream")
    {
        return Some(VirtualAudioFamily::GenericVirtual);
    }
    None
}

pub fn enumerate_paired_virtual_mic_devices(
    render_devices: &[AudioDeviceBrief],
    capture_devices: &[AudioDeviceBrief],
) -> Vec<PairedVirtualMicRoute> {
    let virtual_renders: Vec<(&AudioDeviceBrief, VirtualAudioFamily)> = render_devices
        .iter()
        .filter_map(|dev| classify_virtual_audio_family(&dev.name).map(|fam| (dev, fam)))
        .collect();
    let virtual_captures: Vec<(&AudioDeviceBrief, VirtualAudioFamily)> = capture_devices
        .iter()
        .filter_map(|dev| classify_virtual_audio_family(&dev.name).map(|fam| (dev, fam)))
        .collect();

    if virtual_renders.is_empty() || virtual_captures.is_empty() {
        return Vec::new();
    }

    let mut ranked_captures: Vec<(usize, &AudioDeviceBrief, VirtualAudioFamily)> = virtual_captures
        .iter()
        .enumerate()
        .map(|(idx, &(dev, fam))| (idx, dev, fam))
        .collect();
    ranked_captures.sort_by_key(|(idx, dev, fam)| {
        (
            fam.priority_rank(),
            capture_role_penalty(*fam, &dev.name),
            *idx,
        )
    });

    let mut routes = Vec::new();
    for (_, cap_dev, family) in ranked_captures {
        let Some(render_dev) = pick_best_render_for_family(&virtual_renders, family, Some(cap_dev))
        else {
            continue;
        };
        let duplicate = routes.iter().any(|existing: &PairedVirtualMicRoute| {
            existing.family == family
                && (existing.capture_device_id.eq_ignore_ascii_case(&cap_dev.id)
                    || existing
                        .capture_device_name
                        .eq_ignore_ascii_case(&cap_dev.name))
        });
        if !duplicate {
            routes.push(build_paired_route(family, render_dev, cap_dev));
        }
    }
    routes
}

fn capture_role_penalty(family: VirtualAudioFamily, friendly_name: &str) -> u8 {
    let lower = friendly_name.to_lowercase();
    match family {
        VirtualAudioFamily::SteamStreaming => u8::from(!lower.contains("microphone")),
        VirtualAudioFamily::VbCable | VirtualAudioFamily::Voicemeeter => {
            u8::from(!(lower.contains("output") || lower.contains("out")))
        }
        _ => 0,
    }
}

pub fn resolve_paired_virtual_mic_devices(
    render_devices: &[AudioDeviceBrief],
    capture_devices: &[AudioDeviceBrief],
    preferred: Option<&str>,
) -> Option<PairedVirtualMicRoute> {
    let pref = preferred.map(str::trim).filter(|s| {
        !s.is_empty() && !s.eq_ignore_ascii_case("default") && !s.eq_ignore_ascii_case("auto")
    });

    let virtual_renders: Vec<(&AudioDeviceBrief, VirtualAudioFamily)> = render_devices
        .iter()
        .filter_map(|dev| classify_virtual_audio_family(&dev.name).map(|fam| (dev, fam)))
        .collect();
    let virtual_captures: Vec<(&AudioDeviceBrief, VirtualAudioFamily)> = capture_devices
        .iter()
        .filter_map(|dev| classify_virtual_audio_family(&dev.name).map(|fam| (dev, fam)))
        .collect();

    if virtual_renders.is_empty() || virtual_captures.is_empty() {
        return None;
    }

    if let Some(pref_selector) = pref {
        let matched_captures: Vec<(&AudioDeviceBrief, VirtualAudioFamily)> = virtual_captures
            .iter()
            .copied()
            .filter(|(dev, _)| device_matches_selector(dev, pref_selector))
            .collect();
        let matched_renders: Vec<(&AudioDeviceBrief, VirtualAudioFamily)> = virtual_renders
            .iter()
            .copied()
            .filter(|(dev, _)| device_matches_selector(dev, pref_selector))
            .collect();

        let mut tried_capture_families = Vec::new();
        for &(_, family) in &matched_captures {
            if tried_capture_families.contains(&family) {
                continue;
            }
            tried_capture_families.push(family);
            if let Some(cap_dev) = pick_best_capture_for_family(&matched_captures, family, None)
                && let Some(render_dev) =
                    pick_best_render_for_family(&matched_renders, family, Some(cap_dev)).or_else(
                        || pick_best_render_for_family(&virtual_renders, family, Some(cap_dev)),
                    )
            {
                return Some(build_paired_route(family, render_dev, cap_dev));
            }
        }

        let mut tried_render_families = Vec::new();
        for &(_, family) in &matched_renders {
            if tried_render_families.contains(&family) {
                continue;
            }
            tried_render_families.push(family);
            if let Some(render_dev) = pick_best_render_for_family(&matched_renders, family, None)
                && let Some(cap_dev) =
                    pick_best_capture_for_family(&virtual_captures, family, Some(render_dev))
            {
                return Some(build_paired_route(family, render_dev, cap_dev));
            }
        }
    }

    const PRIORITY_ORDER: [VirtualAudioFamily; 7] = [
        VirtualAudioFamily::GhostDesk,
        VirtualAudioFamily::VbCable,
        VirtualAudioFamily::SteamStreaming,
        VirtualAudioFamily::Voicemeeter,
        VirtualAudioFamily::UuRemote,
        VirtualAudioFamily::ToDesk,
        VirtualAudioFamily::GenericVirtual,
    ];

    for family in PRIORITY_ORDER {
        if let Some(cap_dev) = pick_best_capture_for_family(&virtual_captures, family, None)
            && let Some(render_dev) =
                pick_best_render_for_family(&virtual_renders, family, Some(cap_dev))
        {
            return Some(build_paired_route(family, render_dev, cap_dev));
        }
    }
    None
}

fn build_paired_route(
    family: VirtualAudioFamily,
    render_dev: &AudioDeviceBrief,
    capture_dev: &AudioDeviceBrief,
) -> PairedVirtualMicRoute {
    PairedVirtualMicRoute {
        family,
        render_device_id: render_dev.id.clone(),
        render_device_name: render_dev.name.clone(),
        capture_device_id: capture_dev.id.clone(),
        capture_device_name: capture_dev.name.clone(),
    }
}

fn device_matches_selector(dev: &AudioDeviceBrief, selector: &str) -> bool {
    let trimmed_sel = selector.trim();
    if trimmed_sel.is_empty() {
        return false;
    }
    let stripped_sel = strip_audio_host_prefix(trimmed_sel);
    let dev_id = dev.id.trim();
    if !dev_id.is_empty() {
        let stripped_dev_id = strip_audio_host_prefix(dev_id);
        if dev_id.eq_ignore_ascii_case(trimmed_sel)
            || dev_id.eq_ignore_ascii_case(stripped_sel)
            || stripped_dev_id.eq_ignore_ascii_case(trimmed_sel)
            || stripped_dev_id.eq_ignore_ascii_case(stripped_sel)
        {
            return true;
        }
    }
    let lower_sel = stripped_sel.to_lowercase();
    let dev_name_lower = dev.name.trim().to_lowercase();
    if dev_name_lower.is_empty() {
        return false;
    }
    dev_name_lower.contains(&lower_sel) || lower_sel.contains(&dev_name_lower)
}

pub(crate) fn is_virtual_mic_render_endpoint_name(friendly_name: &str) -> bool {
    let lower = friendly_name.trim().to_lowercase();
    VIRTUAL_MIC_RENDER_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

fn pick_best_render_for_family<'a>(
    virtual_renders: &[(&'a AudioDeviceBrief, VirtualAudioFamily)],
    family: VirtualAudioFamily,
    counterpart_capture: Option<&AudioDeviceBrief>,
) -> Option<&'a AudioDeviceBrief> {
    virtual_renders
        .iter()
        .enumerate()
        .filter(|(_, (_, fam))| *fam == family)
        .min_by_key(|(idx, (dev, _))| {
            let lower = dev.name.to_lowercase();
            let role_penalty: u8 = match family {
                VirtualAudioFamily::SteamStreaming => u8::from(!lower.contains("microphone")),
                VirtualAudioFamily::VbCable | VirtualAudioFamily::Voicemeeter => {
                    u8::from(!lower.contains("input"))
                }
                _ => u8::from(!is_virtual_mic_render_endpoint_name(&dev.name)),
            };
            let overlap_bonus = counterpart_capture
                .map(|cap| shared_subchannel_score(&dev.name, &cap.name))
                .unwrap_or(0);
            (role_penalty, std::cmp::Reverse(overlap_bonus), *idx)
        })
        .map(|(_, (dev, _))| *dev)
}

fn pick_best_capture_for_family<'a>(
    virtual_captures: &[(&'a AudioDeviceBrief, VirtualAudioFamily)],
    family: VirtualAudioFamily,
    counterpart_render: Option<&AudioDeviceBrief>,
) -> Option<&'a AudioDeviceBrief> {
    virtual_captures
        .iter()
        .enumerate()
        .filter(|(_, (_, fam))| *fam == family)
        .min_by_key(|(idx, (dev, _))| {
            let role_penalty = capture_role_penalty(family, &dev.name);
            let overlap_bonus = counterpart_render
                .map(|ren| shared_subchannel_score(&ren.name, &dev.name))
                .unwrap_or(0);
            (role_penalty, std::cmp::Reverse(overlap_bonus), *idx)
        })
        .map(|(_, (dev, _))| *dev)
}

fn shared_subchannel_score(render_name: &str, capture_name: &str) -> usize {
    let tokenize = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| {
                !c.is_alphanumeric() && c != '-' && !('\u{4e00}'..='\u{9fff}').contains(&c)
            })
            .filter(|tok| {
                !tok.is_empty()
                    && !matches!(
                        *tok,
                        "input" | "output" | "in" | "out" | "speakers" | "microphone" | "mic"
                    )
            })
            .map(str::to_owned)
            .collect()
    };
    let a = tokenize(render_name);
    let b = tokenize(capture_name);
    a.iter().filter(|tok| b.contains(tok)).count()
}

pub fn classify_virtual_microphone_rank(friendly_name: &str) -> Option<u8> {
    classify_virtual_audio_family(friendly_name).map(VirtualAudioFamily::priority_rank)
}

pub fn is_virtual_render_endpoint_name(friendly_name: &str) -> bool {
    let lower = friendly_name.to_lowercase();
    classify_virtual_microphone_rank(friendly_name).is_some() || lower.contains("virtual")
}

pub fn deduplicate_audio_device_briefs(devices: Vec<AudioDeviceBrief>) -> Vec<AudioDeviceBrief> {
    let mut out: Vec<AudioDeviceBrief> = Vec::with_capacity(devices.len());
    for candidate in devices {
        let cid = candidate.id.trim();
        let cname = candidate.name.trim();
        if cid.is_empty() && cname.is_empty() {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|item| {
            (!cid.is_empty() && item.id.trim().eq_ignore_ascii_case(cid))
                || (!cname.is_empty() && item.name.trim().eq_ignore_ascii_case(cname))
        }) {
            if candidate.is_default && !existing.is_default {
                *existing = candidate;
            }
            continue;
        }
        out.push(candidate);
    }
    out
}

pub fn select_best_virtual_microphone<'a>(
    endpoints: &'a [CaptureEndpointInfo],
    preferred_id_or_name: Option<&str>,
) -> Option<&'a CaptureEndpointInfo> {
    if let Some(pref) = preferred_id_or_name.map(str::trim).filter(|s| {
        !s.is_empty() && !s.eq_ignore_ascii_case("auto") && !s.eq_ignore_ascii_case("default")
    }) {
        let stripped_pref = strip_audio_host_prefix(pref);
        let pref_lower = stripped_pref.to_lowercase();
        if let Some(exact) = endpoints.iter().find(|ep| {
            ep.is_virtual_mic
                && (ep.id.eq_ignore_ascii_case(pref)
                    || ep.id.eq_ignore_ascii_case(stripped_pref)
                    || ep.friendly_name.to_lowercase().contains(&pref_lower))
        }) {
            return Some(exact);
        }
    }
    endpoints
        .iter()
        .filter(|ep| ep.is_virtual_mic)
        .min_by_key(|ep| {
            (
                ep.virtual_rank.unwrap_or(u8::MAX),
                ep.friendly_name.as_str(),
            )
        })
}

fn strip_audio_host_prefix(selector: &str) -> &str {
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

pub(crate) fn load_audio_state(
    path: &Path,
) -> Result<Option<PersistedAudioEndpointState>, InfraError> {
    ensure_regular_or_missing(path)?;
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(InfraError::storage_io(
                "Reading the microphone restore state metadata",
                err,
            ));
        }
    };
    if meta.len() > MAX_AUDIO_STATE_BYTES {
        return Err(InfraError::CorruptConfiguration {
            path: path.display().to_string(),
            reason: "The microphone restore state file is abnormally large".to_owned(),
        });
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(InfraError::storage_io(
                "Reading the microphone restore state file",
                err,
            ));
        }
    };
    let parsed: PersistedAudioEndpointState =
        serde_json::from_str(&raw).map_err(|err| InfraError::CorruptConfiguration {
            path: path.display().to_string(),
            reason: format!("Failed to parse audio_endpoint_state.json: {err}"),
        })?;
    Ok(Some(parsed))
}

pub(crate) fn save_audio_state(
    path: &Path,
    state: &PersistedAudioEndpointState,
) -> Result<(), InfraError> {
    let bytes = serde_json::to_vec_pretty(state).map_err(|err| InfraError::SystemControl {
        action: "save_audio_endpoint_state",
        reason: format!("Failed to serialize audio_endpoint_state.json: {err}"),
    })?;
    atomic_write_file(path, &bytes)
}

pub(crate) fn remove_audio_state(path: &Path) -> Result<(), InfraError> {
    ensure_regular_or_missing(path)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(InfraError::storage_io(
            "Cleaning up the microphone restore state file",
            err,
        )),
    }
}
