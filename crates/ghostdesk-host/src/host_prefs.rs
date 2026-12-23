//! @author kongweiguang

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use ghostdesk_application::AssistAuthMode;
use ghostdesk_infrastructure::HostAssistAuthModeDto;
use serde::{Deserialize, Serialize};
use tracing::warn;

fn atomic_replace_file(tmp_path: &Path, target_path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };

        let wide_from: Vec<u16> = tmp_path.as_os_str().encode_wide().chain(Some(0)).collect();
        let wide_to: Vec<u16> = target_path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: Both wide strings are NUL-terminated and alive during the call; the flags are a
        // valid combination.
        let result = unsafe {
            MoveFileExW(
                wide_from.as_ptr(),
                wide_to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp_path, target_path)?;
        if let Some(parent) = target_path.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

pub const HOST_RUNTIME_PREFS_FILENAME: &str = "host_runtime_prefs.json";

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostRuntimePrefs {
    #[serde(default)]
    pub assist_auth_mode: Option<HostAssistAuthModeDto>,
    #[serde(default = "default_true")]
    pub allow_file_transfer: bool,
    #[serde(default = "default_true")]
    pub allow_same_account: bool,
    #[serde(default)]
    pub preferred_virtual_display: Option<String>,
    #[serde(default)]
    pub preferred_virtual_audio: Option<String>,
    #[serde(default = "default_true")]
    pub hardware_codec_enabled: bool,
    #[serde(default)]
    pub keep_virtual_displays_on_disconnect: bool,
    #[serde(default)]
    pub config_revision: u64,
}

impl Default for HostRuntimePrefs {
    fn default() -> Self {
        Self {
            assist_auth_mode: None,
            allow_file_transfer: true,
            allow_same_account: true,
            preferred_virtual_display: None,
            preferred_virtual_audio: None,
            hardware_codec_enabled: true,
            keep_virtual_displays_on_disconnect: false,
            config_revision: 0,
        }
    }
}

impl HostRuntimePrefs {
    pub fn file_path(root: &Path) -> PathBuf {
        root.join(HOST_RUNTIME_PREFS_FILENAME)
    }

    pub fn load_from_root(root: &Path) -> Self {
        let path = Self::file_path(root);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(prefs) => prefs,
            Err(err) => {
                warn!(path = %path.display(), "Failed to parse the service runtime preference file; using defaults: {err}");
                Self::default()
            }
        }
    }

    pub fn save_atomic(&self, root: &Path) -> Result<(), String> {
        static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
        let path = Self::file_path(root);
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create the service preference directory: {err}"))?;
        let json = serde_json::to_vec_pretty(self)
            .map_err(|err| format!("Failed to encode the service runtime preferences: {err}"))?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(HOST_RUNTIME_PREFS_FILENAME);
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        if let Err(err) = std::fs::write(&tmp, &json) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "Failed to write the service preference temporary file: {err}"
            ));
        }
        if let Err(err) = atomic_replace_file(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "Failed to atomically replace the service preference file (the original file was kept): {err}"
            ));
        }
        Ok(())
    }
}

pub fn map_dto_auth_mode(mode: HostAssistAuthModeDto) -> AssistAuthMode {
    match mode {
        HostAssistAuthModeDto::PinOnly => AssistAuthMode::TempPinOnly,
        HostAssistAuthModeDto::UnattendedOnly => AssistAuthMode::UnattendedOnly,
        HostAssistAuthModeDto::Both => AssistAuthMode::Both,
    }
}

pub fn map_app_auth_mode_to_dto(mode: AssistAuthMode) -> HostAssistAuthModeDto {
    match mode {
        AssistAuthMode::TempPinOnly => HostAssistAuthModeDto::PinOnly,
        AssistAuthMode::UnattendedOnly => HostAssistAuthModeDto::UnattendedOnly,
        AssistAuthMode::Both => HostAssistAuthModeDto::Both,
    }
}
