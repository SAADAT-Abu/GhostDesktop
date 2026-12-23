//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::InfraError,
    platform::{virtual_display::OnlineIddInterfaces, win_audio_endpoint::PairedVirtualMicRoute},
};

pub const VB_CABLE_OFFICIAL_URL: &str = "https://vb-audio.com/Cable/";

pub const MTT_VDD_OFFICIAL_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest";

pub const BUNDLED_VDD_RELATIVE_DIR: &str = "drivers/vdd";

pub const MTT_VDD_CONFIG_DIR: &str = r"C:\VirtualDisplayDriver";

pub const MTT_VDD_DEFAULT_HARDWARE_ID: &str = r"Root\MttVDD";

pub const GHOSTDESK_MANAGED_VDD_MARKER_FILENAME: &str = ".ghostdesk-managed-vdd.json";

pub const BUILTIN_USERS_SID: &str = "*S-1-5-32-545";

pub const HOST_SETUP_VDD_ARG: &str = "--setup-vdd";

pub const HOST_SETUP_STEAM_AUDIO_ARG: &str = "--setup-steam-audio";

pub const HOST_INSTALL_SERVICE_ARG: &str = "--install-service";

pub const HOST_UNINSTALL_SERVICE_ARG: &str = "--uninstall-service";

pub const MANAGED_VDD_MARKER_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum VirtualDisplayDriverHealth {
    Ready { driver_name: String },
    PermissionRestricted { driver_name: String, detail: String },
    NotInstalled,
    UnsupportedPlatform { detail: String },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum VirtualAudioDriverHealth {
    Ready {
        family_name: String,
        render_device_name: String,
        capture_device_name: String,
    },
    SteamDriverAvailable {
        inf_paths: Vec<String>,
    },
    NotConfigured {
        download_url: String,
    },
    UnsupportedPlatform {
        detail: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DetectedVirtualDisplayDriver {
    pub id: String,
    pub display_name: String,
    pub ready: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DriverHealthReport {
    pub virtual_display: VirtualDisplayDriverHealth,
    pub virtual_audio: VirtualAudioDriverHealth,
    pub bundled_vdd_available: bool,
    pub bundled_vdd_dir: Option<String>,
    pub managed_vdd_installed: bool,
    #[serde(default)]
    pub available_display_drivers: Vec<DetectedVirtualDisplayDriver>,
    #[serde(default)]
    pub available_audio_drivers: Vec<PairedVirtualMicRoute>,
    #[serde(default)]
    pub steam_audio_available: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum DriverSetupAction {
    SetupVdd,
    SetupSteamAudio,
    InstallHostService,
    UninstallHostService,
}

impl DriverSetupAction {
    pub const fn cli_arg(self) -> &'static str {
        match self {
            Self::SetupVdd => HOST_SETUP_VDD_ARG,
            Self::SetupSteamAudio => HOST_SETUP_STEAM_AUDIO_ARG,
            Self::InstallHostService => HOST_INSTALL_SERVICE_ARG,
            Self::UninstallHostService => HOST_UNINSTALL_SERVICE_ARG,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ManagedVddMarker {
    pub schema_version: u32,
    pub source_inf_name: String,
    pub published_oem_inf: Option<String>,
    #[serde(default)]
    pub hardware_id: Option<String>,
    pub installed_at_unix_ms: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DriverHealthProbeInputs {
    pub online_interfaces: OnlineIddInterfaces,
    pub usable_display_driver_name: Option<String>,
    pub usable_display_drivers: Vec<(String, String)>,
    pub mtt_config_dir_writable: bool,
    pub paired_virtual_mic: Option<PairedVirtualMicRoute>,
    pub available_paired_virtual_mics: Vec<PairedVirtualMicRoute>,
    pub steam_audio_infs: Vec<PathBuf>,
    pub bundled_vdd_dir: Option<PathBuf>,
    pub managed_vdd_installed: bool,
}

pub fn summarize_driver_health(inputs: DriverHealthProbeInputs) -> DriverHealthReport {
    let mtt_pipe_ready = inputs.online_interfaces.mtt_vdd_pipe_online
        && !inputs.online_interfaces.mtt_vdd_pipe_access_denied;
    let mtt_pnp_ready = inputs.online_interfaces.mtt_vdd_pnp_ready
        && !inputs.online_interfaces.mtt_vdd_pipe_access_denied;
    let mtt_online = mtt_pipe_ready || mtt_pnp_ready;
    let mtt_ready = mtt_online && inputs.mtt_config_dir_writable;
    let other_connectable_label = if inputs.online_interfaces.parsec_vdd_online {
        Some("Parsec Virtual Display Adapter")
    } else if inputs.online_interfaces.amyuni_vdd_online {
        Some("Amyuni Virtual Display (usbmmidd_v2)")
    } else {
        None
    };
    let usable_adapter_name = inputs
        .usable_display_driver_name
        .filter(|s| !s.trim().is_empty());

    let virtual_display = if mtt_ready {
        VirtualDisplayDriverHealth::Ready {
            driver_name: "Virtual Display Driver (MttVDD)".to_owned(),
        }
    } else if let Some(label) = other_connectable_label {
        VirtualDisplayDriverHealth::Ready {
            driver_name: label.to_owned(),
        }
    } else if let Some(ref name) = usable_adapter_name {
        VirtualDisplayDriverHealth::Ready {
            driver_name: name.clone(),
        }
    } else if inputs.online_interfaces.mtt_vdd_pipe_access_denied {
        VirtualDisplayDriverHealth::PermissionRestricted {
            driver_name: "Virtual Display Driver (MttVDD)".to_owned(),
            detail: "The virtual display driver denied access. Run as administrator and fix the driver permissions".to_owned(),
        }
    } else if mtt_online && !inputs.mtt_config_dir_writable {
        VirtualDisplayDriverHealth::PermissionRestricted {
            driver_name: "Virtual Display Driver (MttVDD)".to_owned(),
            detail: format!(
                "The {MTT_VDD_CONFIG_DIR} directory is not writable. Fix the directory permissions and try again"
            ),
        }
    } else if inputs.online_interfaces.mtt_vdd_pnp_query_failed {
        VirtualDisplayDriverHealth::PermissionRestricted {
            driver_name: "Virtual Display Driver (MttVDD)".to_owned(),
            detail: "Querying the virtual display driver state failed. Check the system permissions or Device Manager".to_owned(),
        }
    } else {
        VirtualDisplayDriverHealth::NotInstalled
    };

    let mut available_display_drivers: Vec<DetectedVirtualDisplayDriver> = Vec::new();
    let mut push_display = |entry: DetectedVirtualDisplayDriver| {
        if !available_display_drivers
            .iter()
            .any(|existing| existing.id.eq_ignore_ascii_case(&entry.id))
        {
            available_display_drivers.push(entry);
        }
    };
    if mtt_ready {
        push_display(DetectedVirtualDisplayDriver {
            id: "mtt_vdd".to_owned(),
            display_name: "Virtual Display Driver (MttVDD)".to_owned(),
            ready: true,
            detail: Some("Supports hot-plugging and high-refresh virtual displays".to_owned()),
        });
    } else if inputs.online_interfaces.mtt_vdd_pipe_access_denied {
        push_display(DetectedVirtualDisplayDriver {
            id: "mtt_vdd".to_owned(),
            display_name: "Virtual Display Driver (MttVDD)".to_owned(),
            ready: false,
            detail: Some(
                "The driver denied access. Fix the permissions as administrator".to_owned(),
            ),
        });
    } else if mtt_online && !inputs.mtt_config_dir_writable {
        push_display(DetectedVirtualDisplayDriver {
            id: "mtt_vdd".to_owned(),
            display_name: "Virtual Display Driver (MttVDD)".to_owned(),
            ready: false,
            detail: Some(format!(
                "The {MTT_VDD_CONFIG_DIR} directory is not writable. Fix the directory permissions"
            )),
        });
    } else if inputs.online_interfaces.mtt_vdd_pnp_query_failed {
        push_display(DetectedVirtualDisplayDriver {
            id: "mtt_vdd".to_owned(),
            display_name: "Virtual Display Driver (MttVDD)".to_owned(),
            ready: false,
            detail: Some(
                "Querying the driver state failed. Check the system permissions or Device Manager"
                    .to_owned(),
            ),
        });
    }
    if inputs.online_interfaces.parsec_vdd_online {
        push_display(DetectedVirtualDisplayDriver {
            id: "parsec_vdd".to_owned(),
            display_name: "Parsec Virtual Display Adapter".to_owned(),
            ready: true,
            detail: Some("Supports hot-plugging and a keep-alive heartbeat".to_owned()),
        });
    }
    if inputs.online_interfaces.amyuni_vdd_online {
        push_display(DetectedVirtualDisplayDriver {
            id: "amyuni_usbmmidd_v2".to_owned(),
            display_name: "Amyuni Virtual Display (usbmmidd_v2)".to_owned(),
            ready: true,
            detail: Some("Supports slot-based virtual display hot-plugging".to_owned()),
        });
    }
    for (id, name) in &inputs.usable_display_drivers {
        let trimmed_name = name.trim();
        let trimmed_id = id.trim();
        if !trimmed_name.is_empty() && !trimmed_id.is_empty() {
            push_display(DetectedVirtualDisplayDriver {
                id: trimmed_id.to_owned(),
                display_name: trimmed_name.to_owned(),
                ready: true,
                detail: Some("A usable virtual display adapter is mounted".to_owned()),
            });
        }
    }
    if let Some(ref name) = usable_adapter_name {
        let inferred_id = infer_display_driver_id_from_name(name);
        push_display(DetectedVirtualDisplayDriver {
            id: inferred_id.to_owned(),
            display_name: name.clone(),
            ready: true,
            detail: Some("A usable virtual display adapter is mounted".to_owned()),
        });
    }

    let mut available_audio_drivers = inputs.available_paired_virtual_mics;
    if let Some(paired) = inputs.paired_virtual_mic {
        let exists = available_audio_drivers.iter().any(|item| {
            item.family == paired.family
                && item
                    .capture_device_id
                    .eq_ignore_ascii_case(&paired.capture_device_id)
        });
        if !exists {
            available_audio_drivers.insert(0, paired);
        }
    }
    let steam_audio_available = has_steam_microphone_inf(&inputs.steam_audio_infs);

    let virtual_audio = if let Some(paired) = available_audio_drivers.first() {
        VirtualAudioDriverHealth::Ready {
            family_name: paired.family.display_name().to_owned(),
            render_device_name: paired.render_device_name.clone(),
            capture_device_name: paired.capture_device_name.clone(),
        }
    } else if steam_audio_available {
        VirtualAudioDriverHealth::SteamDriverAvailable {
            inf_paths: inputs
                .steam_audio_infs
                .into_iter()
                .map(|p| p.display().to_string())
                .collect(),
        }
    } else {
        VirtualAudioDriverHealth::NotConfigured {
            download_url: VB_CABLE_OFFICIAL_URL.to_owned(),
        }
    };

    let bundled_vdd_available = inputs.bundled_vdd_dir.is_some();
    let bundled_vdd_dir = inputs
        .bundled_vdd_dir
        .map(|path| path.display().to_string());

    DriverHealthReport {
        virtual_display,
        virtual_audio,
        bundled_vdd_available,
        bundled_vdd_dir,
        managed_vdd_installed: inputs.managed_vdd_installed,
        available_display_drivers,
        available_audio_drivers,
        steam_audio_available,
    }
}

fn infer_display_driver_id_from_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("ghostdesk") {
        "ghostdesk_idd"
    } else if lower.contains("sudo") {
        "sudo_vda"
    } else if lower.contains("mttvdd") || lower.contains("iddsample") {
        "mtt_vdd"
    } else if lower.contains("parsec") {
        "parsec_vdd"
    } else if lower.contains("amyuni") || lower.contains("usbmmidd") {
        "amyuni_usbmmidd_v2"
    } else if lower.contains("gameviewer") || lower.contains("uu") {
        "gameviewer_vdd"
    } else if lower.contains("oray") || lower.contains("todesk") {
        "oray_vdd"
    } else {
        "third_party_vdd"
    }
}

fn has_steam_microphone_inf(infs: &[PathBuf]) -> bool {
    infs.iter().any(|path| {
        let raw = path.to_string_lossy();
        raw.rsplit(['\\', '/'])
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("SteamStreamingMicrophone.inf"))
    })
}

pub fn find_steam_audio_driver_infs_in(common_program_files_root: &Path) -> Vec<PathBuf> {
    let driver_dir = common_program_files_root
        .join("Steam")
        .join("drivers")
        .join("Windows10")
        .join("x64");
    let mic_inf = driver_dir.join("SteamStreamingMicrophone.inf");
    if !mic_inf.is_file() {
        return Vec::new();
    }
    let mut infs = Vec::with_capacity(2);
    let speakers_inf = driver_dir.join("SteamStreamingSpeakers.inf");
    if speakers_inf.is_file() {
        infs.push(speakers_inf);
    }
    infs.push(mic_inf);
    infs
}

pub fn find_steam_audio_driver_infs_in_roots<P: AsRef<Path>>(roots: &[P]) -> Vec<PathBuf> {
    let mut seen_keys = Vec::with_capacity(roots.len());
    for root in roots {
        let root_path = root.as_ref();
        let norm_key = root_path
            .to_string_lossy()
            .trim()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase();
        if norm_key.is_empty() || seen_keys.contains(&norm_key) {
            continue;
        }
        seen_keys.push(norm_key);
        let found = find_steam_audio_driver_infs_in(root_path);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

pub fn find_steam_audio_driver_infs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let x86_base = std::env::var_os("CommonProgramFiles(x86)")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Common Files"));
        let native_base = std::env::var_os("CommonProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
        find_steam_audio_driver_infs_in_roots(&[x86_base, native_base])
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

pub fn find_inf_files_in_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return Vec::new();
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut infs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            let Ok(meta) = fs::symlink_metadata(path) else {
                return false;
            };
            !meta.file_type().is_symlink()
                && meta.file_type().is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("inf"))
        })
        .collect();
    infs.sort();
    infs
}

pub fn should_disable_idle_mtt_for_setup(
    adapters: &[crate::platform::virtual_display::DisplayAdapterInfo],
) -> bool {
    adapters.iter().any(|adapter| {
        adapter.active
            && !adapter.mirroring_driver
            && adapter.detected_virtual_driver.is_none()
            && !crate::platform::virtual_display::is_mtt_vdd_adapter_device_id(&adapter.device_id)
    })
}

pub fn find_bundled_vdd_dir_near(exe_dir: &Path) -> Option<PathBuf> {
    let candidate = exe_dir.join("drivers").join("vdd");
    if candidate.is_dir() && !find_inf_files_in_dir(&candidate).is_empty() {
        Some(candidate)
    } else {
        None
    }
}

pub fn find_bundled_vdd_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    find_bundled_vdd_dir_near(dir)
}

pub fn resolve_host_exe_path_from(current_exe: &Path) -> Option<PathBuf> {
    let parent = current_exe.parent()?;
    let candidate = parent.join("ghostdesk-host.exe");
    candidate.is_file().then_some(candidate)
}

pub fn is_valid_inf_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name || trimmed.contains("..") {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | ':'))
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".inf") else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn find_oem_inf_in_pnputil_enum(enum_output: &str, source_inf_name: &str) -> Option<String> {
    if !is_valid_inf_filename(source_inf_name) {
        return None;
    }
    let target = source_inf_name.trim();
    let mut current_oem: Option<String> = None;
    for line in enum_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            current_oem = None;
            continue;
        }
        if let Some(oem) = parse_published_oem_inf(trimmed) {
            current_oem = Some(oem);
            continue;
        }
        if let Some(ref oem) = current_oem {
            let exact_matched = trimmed
                .split(|c: char| {
                    c.is_whitespace()
                        || matches!(c, ':' | ';' | ',' | '"' | '\'' | '(' | ')' | '[' | ']')
                })
                .any(|token| token.eq_ignore_ascii_case(target));
            if exact_matched {
                return Some(oem.clone());
            }
        }
    }
    None
}

pub fn is_valid_oem_inf_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("oem") else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(".inf") else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn parse_inf_catalog_filename(inf_text: &str) -> Option<String> {
    for raw_line in inf_text.lines() {
        let line = raw_line.split(';').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("CatalogFile") {
            continue;
        }
        let candidate = value.trim().trim_matches('"');
        if candidate.is_empty()
            || candidate.contains("..")
            || candidate
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | ':'))
        {
            return None;
        }
        if candidate
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("cat"))
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

pub fn parse_inf_root_hardware_id(inf_text: &str) -> Option<String> {
    for raw_line in inf_text.lines() {
        let line = raw_line.split(';').next().unwrap_or("").trim();
        let Some((_, rhs)) = line.split_once('=') else {
            continue;
        };
        for field in rhs.split(',').skip(1) {
            let token = field.trim().trim_matches('"');
            if token.len() > 5
                && token[..5].eq_ignore_ascii_case("root\\")
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'\\' | b'_' | b'-'))
            {
                return Some(token.to_owned());
            }
        }
    }
    None
}

pub fn parse_published_oem_inf(pnputil_output: &str) -> Option<String> {
    for token in pnputil_output.split(|c: char| {
        c.is_whitespace() || matches!(c, ':' | ';' | ',' | '"' | '\'' | '(' | ')' | '[' | ']')
    }) {
        let cleaned = token.trim();
        if is_valid_oem_inf_name(cleaned) {
            return Some(cleaned.to_ascii_lowercase());
        }
    }
    None
}

pub fn probe_driver_health() -> DriverHealthReport {
    #[cfg(windows)]
    {
        use crate::platform::{
            virtual_display::rank_usable_virtual_adapters,
            virtual_display_win::{
                enumerate_host_display_adapters, is_windows_virtual_adapter_usable,
                probe_online_idd_interfaces,
            },
            win_audio_endpoint::enumerate_paired_virtual_mics,
        };

        let online_interfaces = probe_online_idd_interfaces();
        let usable_display_drivers: Vec<(String, String)> = enumerate_host_display_adapters()
            .ok()
            .map(|adapters| {
                let mut seen = Vec::new();
                for (_, adapter) in
                    rank_usable_virtual_adapters(&adapters, is_windows_virtual_adapter_usable)
                {
                    if let Some(kind) = adapter.detected_virtual_driver {
                        let id = kind.stable_id().to_owned();
                        if !seen.iter().any(|(existing_id, _)| existing_id == &id) {
                            seen.push((id, kind.display_name().to_owned()));
                        }
                    }
                }
                seen
            })
            .unwrap_or_default();
        let usable_display_driver_name =
            usable_display_drivers.first().map(|(_, name)| name.clone());
        let mtt_config_dir_writable = if (online_interfaces.mtt_vdd_pipe_online
            && !online_interfaces.mtt_vdd_pipe_access_denied)
            || (online_interfaces.mtt_vdd_pnp_ready
                && !online_interfaces.mtt_vdd_pipe_access_denied)
        {
            crate::platform::win_mtt_settings::mtt_vdd_config_is_ready(Path::new(
                crate::platform::win_idd_mtt::MTT_VDD_DEFAULT_XML_PATH,
            ))
        } else {
            false
        };
        let available_paired_virtual_mics = enumerate_paired_virtual_mics();
        let paired_virtual_mic = available_paired_virtual_mics.first().cloned();
        let steam_audio_infs = find_steam_audio_driver_infs();
        let bundled_vdd_dir = find_bundled_vdd_dir();
        let managed_vdd_installed = Path::new(MTT_VDD_CONFIG_DIR)
            .join(GHOSTDESK_MANAGED_VDD_MARKER_FILENAME)
            .is_file();

        summarize_driver_health(DriverHealthProbeInputs {
            online_interfaces,
            usable_display_driver_name,
            usable_display_drivers,
            mtt_config_dir_writable,
            paired_virtual_mic,
            available_paired_virtual_mics,
            steam_audio_infs,
            bundled_vdd_dir,
            managed_vdd_installed,
        })
    }
    #[cfg(not(windows))]
    {
        DriverHealthReport {
            virtual_display: VirtualDisplayDriverHealth::UnsupportedPlatform {
                detail: "This operating system does not support Windows virtual display driver management".to_owned(),
            },
            virtual_audio: VirtualAudioDriverHealth::UnsupportedPlatform {
                detail: "This operating system does not support enabling the Windows virtual audio driver automatically".to_owned(),
            },
            bundled_vdd_available: false,
            bundled_vdd_dir: None,
            managed_vdd_installed: false,
            available_display_drivers: Vec::new(),
            available_audio_drivers: Vec::new(),
            steam_audio_available: false,
        }
    }
}

pub fn setup_bundled_vdd_driver(driver_dir: &Path) -> Result<String, InfraError> {
    if !driver_dir.is_dir() {
        return Err(InfraError::invalid_input(
            "driver_dir",
            format!(
                "The bundled virtual display driver directory does not exist: {}",
                driver_dir.display()
            ),
        ));
    }
    let infs = find_inf_files_in_dir(driver_dir);
    let primary_inf = select_primary_vdd_inf(&infs).ok_or_else(|| {
        InfraError::invalid_input(
            "driver_dir",
            format!(
                "No .inf install file was found in the virtual display driver directory: {}",
                driver_dir.display()
            ),
        )
    })?;

    #[cfg(windows)]
    {
        win_ops::setup_bundled_vdd_driver_win(&primary_inf)
    }
    #[cfg(not(windows))]
    {
        let _ = primary_inf;
        Err(InfraError::Unsupported {
            feature: "windows_vdd_setup",
            reason: "This is not Windows, so installing the Windows virtual display driver is not supported".to_owned(),
        })
    }
}

pub fn uninstall_managed_vdd_driver() -> Result<String, InfraError> {
    #[cfg(windows)]
    {
        win_ops::uninstall_managed_vdd_driver_win()
    }
    #[cfg(not(windows))]
    {
        Err(InfraError::Unsupported {
            feature: "windows_vdd_uninstall",
            reason: "This is not Windows, so uninstalling the Windows virtual display driver is not supported".to_owned(),
        })
    }
}

pub fn setup_steam_virtual_audio() -> Result<String, InfraError> {
    #[cfg(windows)]
    {
        win_ops::setup_steam_virtual_audio_win()
    }
    #[cfg(not(windows))]
    {
        Err(InfraError::Unsupported {
            feature: "windows_steam_audio_setup",
            reason: "This is not Windows, so enabling the Steam WHQL virtual audio driver is not supported".to_owned(),
        })
    }
}

pub fn launch_elevated_host_driver_setup(action: DriverSetupAction) -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        win_ops::launch_elevated_host_driver_setup_win(action)
    }
    #[cfg(not(windows))]
    {
        let _ = action;
        Err(InfraError::Unsupported {
            feature: "windows_elevated_driver_setup",
            reason: "This is not Windows, so UAC-elevated driver maintenance is not supported"
                .to_owned(),
        })
    }
}

fn select_primary_vdd_inf(infs: &[PathBuf]) -> Option<PathBuf> {
    infs.iter()
        .find(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                let lower = name.to_ascii_lowercase();
                lower.contains("mttvdd") || lower.contains("vdd") || lower.contains("idd")
            })
        })
        .or_else(|| infs.first())
        .cloned()
}

#[cfg(windows)]
mod win_ops {
    use std::{
        fs,
        mem::size_of,
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::Command,
        time::{Duration, Instant},
    };

    use chrono::Utc;
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, FreeLibrary, GetLastError,
                HANDLE, WAIT_OBJECT_0,
            },
            System::{
                LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
                Threading::{GetExitCodeProcess, WaitForSingleObject},
            },
            UI::{
                Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
                WindowsAndMessaging::SW_HIDE,
            },
        },
        core::PCWSTR,
    };

    use super::{
        BUILTIN_USERS_SID, DriverSetupAction, GHOSTDESK_MANAGED_VDD_MARKER_FILENAME,
        MANAGED_VDD_MARKER_SCHEMA_VERSION, MTT_VDD_CONFIG_DIR, MTT_VDD_DEFAULT_HARDWARE_ID,
        ManagedVddMarker, find_oem_inf_in_pnputil_enum, find_steam_audio_driver_infs,
        is_valid_inf_filename, is_valid_oem_inf_name, parse_inf_catalog_filename,
        parse_inf_root_hardware_id, parse_published_oem_inf, resolve_host_exe_path_from,
        should_disable_idle_mtt_for_setup,
    };
    use crate::{
        error::InfraError,
        platform::{
            win_audio_endpoint::probe_paired_virtual_mic,
            win_driver_pnp::{
                ensure_root_vdd_device_installed, remove_root_vdd_devices,
                trust_catalog_signer_certificate,
            },
            win_idd_mtt::probe_primary_hardware_encode_gpu,
            win_mtt_pnp::{MttVddPnpPort, MttVddPnpState, WindowsMttVddPnpPort},
            win_mtt_settings::initialize_mtt_vdd_settings_idle,
            win_policy_config_com::{
                capture_default_audio_endpoints_snapshot, restore_default_audio_endpoints_snapshot,
            },
            win_power_win32::{is_current_process_elevated, to_wide_null},
        },
        storage::atomic::atomic_write_file,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const EXIT_REBOOT_REQUIRED: i32 = 3010;
    const EXIT_NO_MORE_ITEMS: i32 = 259;
    const ELEVATED_SETUP_WAIT_MS: u32 = 120_000;
    const STEAM_AUDIO_PNP_WAIT_TIMEOUT: Duration = Duration::from_secs(6);
    const STEAM_AUDIO_PNP_POLL_INTERVAL: Duration = Duration::from_millis(250);

    type DiInstallDriverWFn = unsafe extern "system" fn(
        hwnd_parent: isize,
        full_inf_path: *const u16,
        flags: u32,
        need_reboot: *mut i32,
    ) -> i32;

    struct OwnedHModule(windows::Win32::Foundation::HMODULE);
    impl Drop for OwnedHModule {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Releases the matching system DLL loaded by `LoadLibraryExW`.
                let _ = unsafe { FreeLibrary(self.0) };
            }
        }
    }

    struct OwnedProcessHandle(HANDLE);
    impl Drop for OwnedProcessHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Releases the matching process handle from `ShellExecuteExW`.
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
    }

    fn system32_tool_path(tool_name: &str) -> PathBuf {
        let system_root = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        system_root.join("System32").join(tool_name)
    }

    pub(super) fn setup_bundled_vdd_driver_win(inf_path: &Path) -> Result<String, InfraError> {
        ensure_elevated(
            "setup_bundled_vdd_driver",
            "Installing the virtual display driver and configuring directory permissions requires administrator rights",
        )?;

        let inf_text = fs::read_to_string(inf_path).unwrap_or_default();
        let hardware_id = parse_inf_root_hardware_id(&inf_text)
            .unwrap_or_else(|| MTT_VDD_DEFAULT_HARDWARE_ID.to_owned());

        let config_dir = Path::new(MTT_VDD_CONFIG_DIR);
        fs::create_dir_all(config_dir)
            .map_err(|err| InfraError::storage_io("Creating the MttVDD config directory", err))?;

        let xml_path = config_dir.join("vdd_settings.xml");
        let bundled_template = inf_path
            .parent()
            .map(|dir| dir.join("vdd_settings.xml"))
            .filter(|path| path.is_file());
        let encode_gpu = probe_primary_hardware_encode_gpu();
        initialize_mtt_vdd_settings_idle(
            &xml_path,
            bundled_template.as_deref(),
            encode_gpu.as_ref(),
        )
        .map_err(|err| err.into_infra_error())?;

        let grant_spec = format!("{BUILTIN_USERS_SID}:(OI)(CI)M");
        let icacls_path = system32_tool_path("icacls.exe");
        let acl_output = Command::new(&icacls_path)
            .args([MTT_VDD_CONFIG_DIR, "/grant", &grant_spec, "/T", "/C"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|err| InfraError::VirtualDisplay {
                reason: format!(
                    "Running {} to configure directory permissions failed: {err}",
                    icacls_path.display()
                ),
            })?;
        if !acl_output.status.success() {
            let acl_diag = format!(
                "{} {}",
                String::from_utf8_lossy(&acl_output.stdout).trim(),
                String::from_utf8_lossy(&acl_output.stderr).trim()
            );
            return Err(InfraError::VirtualDisplay {
                reason: format!(
                    "Configuring Users modify permission for {MTT_VDD_CONFIG_DIR} failed (exit code {:?}): {}",
                    acl_output.status.code(),
                    acl_diag.trim()
                ),
            });
        }

        if let Some(cat_name) = parse_inf_catalog_filename(&inf_text)
            && let Some(cat_path) = inf_path.parent().map(|dir| dir.join(cat_name))
            && cat_path.is_file()
        {
            trust_catalog_signer_certificate(&cat_path)?;
        }

        let pnputil_path = system32_tool_path("pnputil.exe");
        let output = Command::new(&pnputil_path)
            .arg("/add-driver")
            .arg(inf_path)
            .arg("/install")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|err| InfraError::VirtualDisplay {
                reason: format!(
                    "Running {} to install the driver failed: {err}",
                    pnputil_path.display()
                ),
            })?;

        let exit_code = output.status.code().unwrap_or(-1);
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if exit_code != 0 && exit_code != EXIT_REBOOT_REQUIRED && exit_code != EXIT_NO_MORE_ITEMS {
            return Err(InfraError::VirtualDisplay {
                reason: format!(
                    "pnputil failed to install the virtual display driver (exit code {exit_code}): {}",
                    combined.trim()
                ),
            });
        }

        let (created_devnode, pnp_reboot_required) =
            ensure_root_vdd_device_installed(inf_path, &hardware_id)?;

        let source_inf_name = inf_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("MttVDD.inf")
            .to_owned();
        let published_oem_inf = parse_published_oem_inf(&combined)
            .or_else(|| find_oem_inf_by_original_name(&source_inf_name));

        let marker = ManagedVddMarker {
            schema_version: MANAGED_VDD_MARKER_SCHEMA_VERSION,
            source_inf_name: source_inf_name.clone(),
            published_oem_inf: published_oem_inf.clone(),
            hardware_id: Some(hardware_id.clone()),
            installed_at_unix_ms: Utc::now().timestamp_millis(),
        };
        let marker_bytes =
            serde_json::to_vec_pretty(&marker).map_err(|err| InfraError::VirtualDisplay {
                reason: format!("Failed to serialize the virtual display managed marker: {err}"),
            })?;
        let marker_path = config_dir.join(GHOSTDESK_MANAGED_VDD_MARKER_FILENAME);
        atomic_write_file(&marker_path, &marker_bytes)?;

        let adapters = crate::platform::virtual_display_win::enumerate_host_display_adapters()
            .map_err(|err| InfraError::VirtualDisplay {
                reason: format!(
                    "Enumerating host display outputs to reclaim idle MttVDD failed: {err}"
                ),
            })?;
        if should_disable_idle_mtt_for_setup(&adapters) {
            let pnp = WindowsMttVddPnpPort;
            if pnp
                .query_state(&hardware_id)
                .map_err(|err| err.into_infra_error())?
                == MttVddPnpState::Enabled
            {
                pnp.set_enabled(&hardware_id, false)
                    .map_err(|err| err.into_infra_error())?;
            }
        }

        let reboot_hint = if exit_code == EXIT_REBOOT_REQUIRED || pnp_reboot_required {
            " (the system says a restart may be needed to take effect)"
        } else {
            ""
        };
        let oem_hint = published_oem_inf
            .as_deref()
            .map(|oem| format!(" (published name {oem})"))
            .unwrap_or_default();
        let node_hint = if created_devnode {
            format!(", created the {hardware_id} device node")
        } else {
            format!(", updated the {hardware_id} device node")
        };
        Ok(format!(
            "Installed virtual display driver {source_inf_name}{oem_hint}{node_hint} and configured {MTT_VDD_CONFIG_DIR} directory permissions{reboot_hint}"
        ))
    }

    pub(super) fn uninstall_managed_vdd_driver_win() -> Result<String, InfraError> {
        let config_dir = Path::new(MTT_VDD_CONFIG_DIR);
        let dir_meta = match fs::symlink_metadata(config_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(
                    "No marker of a GhostDesk-managed virtual display driver install was detected; uninstall was skipped to protect the user's own driver"
                        .to_owned(),
                );
            }
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Checking the MttVDD config directory metadata",
                    err,
                ));
            }
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            return Err(InfraError::CorruptConfiguration {
                path: config_dir.display().to_string(),
                reason: "The MttVDD config directory is a symbolic link or irregular directory; uninstall refused".to_owned(),
            });
        }

        let marker_path = config_dir.join(GHOSTDESK_MANAGED_VDD_MARKER_FILENAME);
        let marker_meta = match fs::symlink_metadata(&marker_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(
                    "No marker of a GhostDesk-managed virtual display driver install was detected; uninstall was skipped to protect the user's own driver"
                        .to_owned(),
                );
            }
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Reading the virtual display managed marker metadata",
                    err,
                ));
            }
        };
        if marker_meta.file_type().is_symlink() || !marker_meta.file_type().is_file() {
            return Err(InfraError::CorruptConfiguration {
                path: marker_path.display().to_string(),
                reason: "The virtual display managed marker is a symbolic link or irregular file; uninstall refused".to_owned(),
            });
        }

        ensure_elevated(
            "uninstall_managed_vdd_driver",
            "Uninstalling the managed virtual display driver requires administrator rights",
        )?;

        let raw = fs::read_to_string(&marker_path).map_err(|err| {
            InfraError::storage_io("Reading the virtual display managed marker file", err)
        })?;
        let marker: ManagedVddMarker =
            serde_json::from_str(&raw).map_err(|err| InfraError::CorruptConfiguration {
                path: marker_path.display().to_string(),
                reason: format!("Failed to parse the virtual display managed marker: {err}"),
            })?;
        if !is_valid_inf_filename(&marker.source_inf_name) {
            return Err(InfraError::CorruptConfiguration {
                path: marker_path.display().to_string(),
                reason: format!(
                    "The source driver file name in the virtual display managed marker is invalid ({}); uninstall refused to protect system drivers",
                    marker.source_inf_name
                ),
            });
        }

        let hardware_id = marker
            .hardware_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or(MTT_VDD_DEFAULT_HARDWARE_ID);
        let removed_devices = remove_root_vdd_devices(hardware_id)?;

        let target_oem = marker
            .published_oem_inf
            .filter(|oem| is_valid_oem_inf_name(oem))
            .or_else(|| find_oem_inf_by_original_name(&marker.source_inf_name));

        let mut detail = if removed_devices > 0 {
            format!(
                "Removed {removed_devices} managed virtual display device nodes and cleaned up the marker"
            )
        } else {
            String::from("Cleaned up the GhostDesk virtual display managed marker")
        };
        if let Some(oem_inf) = target_oem {
            let pnputil_path = system32_tool_path("pnputil.exe");
            let output = Command::new(&pnputil_path)
                .args(["/delete-driver", &oem_inf, "/uninstall", "/force"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|err| InfraError::VirtualDisplay {
                    reason: format!(
                        "Running {} to uninstall driver {oem_inf} failed: {err}",
                        pnputil_path.display()
                    ),
                })?;
            let exit_code = output.status.code().unwrap_or(-1);
            if exit_code != 0 && exit_code != EXIT_REBOOT_REQUIRED {
                let diag = format!(
                    "{} {}",
                    String::from_utf8_lossy(&output.stdout).trim(),
                    String::from_utf8_lossy(&output.stderr).trim()
                );
                return Err(InfraError::VirtualDisplay {
                    reason: format!(
                        "Uninstalling managed virtual display driver {oem_inf} failed (exit code {exit_code}): {}",
                        diag.trim()
                    ),
                });
            }
            detail = format!(
                "Uninstalled the GhostDesk-managed virtual display driver {oem_inf} (removed {removed_devices} device nodes)"
            );
        }

        match fs::remove_file(&marker_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Cleaning up the virtual display managed marker file",
                    err,
                ));
            }
        }
        Ok(detail)
    }

    pub(super) fn setup_steam_virtual_audio_win() -> Result<String, InfraError> {
        let infs = find_steam_audio_driver_infs();
        if infs.is_empty() {
            return Err(InfraError::Unsupported {
                feature: "steam_virtual_audio_missing",
                reason: "The complete official Steam WHQL virtual audio driver was not detected on this computer (SteamStreamingMicrophone.inf is required). Install Steam first or get VB-Cable"
                    .to_owned(),
            });
        }
        ensure_elevated(
            "setup_steam_virtual_audio",
            "Enabling the Steam WHQL virtual audio driver requires administrator rights",
        )?;

        let dll_wide = to_wide_null("newdev.dll");
        // SAFETY: `LOAD_LIBRARY_SEARCH_SYSTEM32` loads `newdev.dll` from System32 only, preventing
        // DLL hijacking.
        let module = unsafe {
            LoadLibraryExW(
                PCWSTR(dll_wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map_err(|err| InfraError::SystemControl {
            action: "setup_steam_virtual_audio",
            reason: format!("Failed to load the system newdev.dll: {err}"),
        })?;
        let _lib_guard = OwnedHModule(module);

        // SAFETY: Looks up the `DiInstallDriverW` export in the loaded `newdev.dll`.
        let proc_addr = unsafe { GetProcAddress(module, windows::core::s!("DiInstallDriverW")) }
            .ok_or_else(|| InfraError::SystemControl {
                action: "setup_steam_virtual_audio",
                reason: "The system newdev.dll is missing the DiInstallDriverW export".to_owned(),
            })?;
        // SAFETY: The `DiInstallDriverW` ABI is `BOOL WINAPI DiInstallDriverW(HWND, LPCWSTR, DWORD,
        // PBOOL)`.
        let di_install_driver: DiInstallDriverWFn =
            unsafe { std::mem::transmute::<_, DiInstallDriverWFn>(proc_addr) };

        let default_audio_backup = capture_default_audio_endpoints_snapshot();

        let mut installed_names = Vec::with_capacity(infs.len());
        let mut any_reboot = false;
        let mut install_error: Option<InfraError> = None;
        for inf in &infs {
            let wide_path = to_wide_null(&inf.to_string_lossy());
            let mut need_reboot: i32 = 0;
            // SAFETY: Passes a valid NUL-terminated INF path and a writable `need_reboot` pointer.
            let ok = unsafe { di_install_driver(0, wide_path.as_ptr(), 0, &mut need_reboot) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                install_error = Some(if err == ERROR_ACCESS_DENIED {
                    InfraError::PermissionDenied {
                        action: "setup_steam_virtual_audio",
                        reason: format!(
                            "Installing {} was denied access (ERROR_ACCESS_DENIED). Run as administrator",
                            inf.display()
                        ),
                    }
                } else {
                    InfraError::SystemControl {
                        action: "setup_steam_virtual_audio",
                        reason: format!(
                            "Calling DiInstallDriverW to install {} failed (Win32 error code {})",
                            inf.display(),
                            err.0
                        ),
                    }
                });
                break;
            }
            if need_reboot != 0 {
                any_reboot = true;
            }
            installed_names.push(
                inf.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("SteamAudio.inf")
                    .to_owned(),
            );
        }

        let mut paired_ready = false;
        if install_error.is_none() {
            if probe_paired_virtual_mic(None).is_some() {
                paired_ready = true;
            } else {
                let deadline = Instant::now() + STEAM_AUDIO_PNP_WAIT_TIMEOUT;
                while Instant::now() < deadline {
                    std::thread::sleep(STEAM_AUDIO_PNP_POLL_INTERVAL);
                    if probe_paired_virtual_mic(None).is_some() {
                        paired_ready = true;
                        break;
                    }
                }
            }
        }

        if let Err(restore_err) = restore_default_audio_endpoints_snapshot(&default_audio_backup) {
            tracing::warn!(
                error = %restore_err,
                "Some default audio devices could not be restored after enabling the Steam virtual sound card"
            );
        }

        if let Some(err) = install_error {
            return Err(err);
        }

        let reboot_note = if any_reboot {
            " (the system says a restart may be needed to take effect)"
        } else {
            ""
        };
        let pnp_note = if paired_ready {
            ""
        } else {
            " (the driver is registered; the system audio endpoints are still initializing, click Refresh later)"
        };
        Ok(format!(
            "Enabled the official Steam WHQL virtual audio driver: {}{reboot_note}{pnp_note}",
            installed_names.join(", ")
        ))
    }

    pub(super) fn launch_elevated_host_driver_setup_win(
        action: DriverSetupAction,
    ) -> Result<(), InfraError> {
        let current_exe = std::env::current_exe().map_err(|err| InfraError::SystemControl {
            action: "launch_elevated_host_driver_setup",
            reason: format!("Cannot locate the current executable path: {err}"),
        })?;
        let host_exe =
            resolve_host_exe_path_from(&current_exe).ok_or_else(|| InfraError::SystemControl {
                action: "launch_elevated_host_driver_setup",
                reason: format!(
                    "ghostdesk-host.exe was not found in the same directory as {}, so the controlled elevated driver install cannot start",
                    current_exe.display()
                ),
            })?;

        let verb = to_wide_null("runas");
        let file = to_wide_null(&host_exe.to_string_lossy());
        let params = to_wide_null(action.cli_arg());
        let dir = host_exe
            .parent()
            .map(|p| to_wide_null(&p.to_string_lossy()));

        let mut exec_info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            lpDirectory: dir
                .as_ref()
                .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr())),
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        // SAFETY: All wide strings stay alive during `ShellExecuteExW`, and `cbSize` is
        // initialized.
        if let Err(err) = unsafe { ShellExecuteExW(&mut exec_info) } {
            let last_err = unsafe { GetLastError() };
            if err.code() == ERROR_CANCELLED.to_hresult() || last_err == ERROR_CANCELLED {
                return Err(InfraError::PermissionDenied {
                    action: "launch_elevated_host_driver_setup",
                    reason: "The user cancelled the administrator permission prompt (UAC)"
                        .to_owned(),
                });
            }
            return Err(InfraError::SystemControl {
                action: "launch_elevated_host_driver_setup",
                reason: format!(
                    "Elevated launch of ghostdesk-host.exe {} failed: {err}",
                    action.cli_arg()
                ),
            });
        }

        if exec_info.hProcess.is_invalid() {
            return Ok(());
        }
        let proc_guard = OwnedProcessHandle(exec_info.hProcess);
        // SAFETY: Waits up to 120s for the elevated helper to exit, then checks its real exit code.
        let wait_rc = unsafe { WaitForSingleObject(proc_guard.0, ELEVATED_SETUP_WAIT_MS) };
        if wait_rc != WAIT_OBJECT_0 {
            return Err(InfraError::SystemControl {
                action: "launch_elevated_host_driver_setup",
                reason: format!(
                    "Waiting for the elevated driver maintenance child process ({}) timed out or failed (status {:?})",
                    action.cli_arg(),
                    wait_rc
                ),
            });
        }
        let mut exit_code = 0u32;
        if let Err(err) = unsafe { GetExitCodeProcess(proc_guard.0, &mut exit_code) } {
            return Err(InfraError::SystemControl {
                action: "launch_elevated_host_driver_setup",
                reason: format!(
                    "Failed to read the driver maintenance child process exit code: {err}"
                ),
            });
        }
        if exit_code != 0 {
            return Err(InfraError::SystemControl {
                action: "launch_elevated_host_driver_setup",
                reason: format!(
                    "The driver maintenance child process (ghostdesk-host.exe {}) failed with exit code {exit_code}",
                    action.cli_arg()
                ),
            });
        }
        Ok(())
    }

    fn ensure_elevated(action: &'static str, reason: &str) -> Result<(), InfraError> {
        let elevated = is_current_process_elevated()?;
        if !elevated {
            return Err(InfraError::PermissionDenied {
                action,
                reason: reason.to_owned(),
            });
        }
        Ok(())
    }

    fn find_oem_inf_by_original_name(source_inf_name: &str) -> Option<String> {
        if !is_valid_inf_filename(source_inf_name) {
            return None;
        }
        let output = Command::new(system32_tool_path("pnputil.exe"))
            .arg("/enum-drivers")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        find_oem_inf_in_pnputil_enum(&stdout, source_inf_name)
    }
}
