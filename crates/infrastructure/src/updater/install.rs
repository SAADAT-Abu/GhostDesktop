//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
};

use uuid::Uuid;

pub const WINDOWS_INNO_APP_ID: &str = "{8374C7FE-C4BB-44CF-B535-1F795EB4A7BE}";

pub const WINDOWS_INNO_APP_MUTEX: &str = r"Global\GhostDesk_Running_Mutex";

pub const WINDOWS_INNO_UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8374C7FE-C4BB-44CF-B535-1F795EB4A7BE}_is1";

pub struct WindowsAppMutexGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for WindowsAppMutexGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: The handle came from `CreateMutexW`, belongs to this guard and is closed once
            // on drop.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

pub fn acquire_windows_installer_app_mutex() -> Option<WindowsAppMutexGuard> {
    #[cfg(windows)]
    {
        acquire_windows_named_mutex(WINDOWS_INNO_APP_MUTEX)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
pub fn acquire_windows_named_mutex(mutex_name: &str) -> Option<WindowsAppMutexGuard> {
    use windows::{Win32::System::Threading::CreateMutexW, core::PCWSTR};

    let wide: Vec<u16> = mutex_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string; no initial ownership is requested, it only
    // marks the app as running.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }.ok()?;
    (!handle.is_invalid()).then_some(WindowsAppMutexGuard { handle })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CurrentInstallKind {
    WindowsInnoMachine { install_dir: PathBuf },
    WindowsInnoLegacyUser { install_dir: PathBuf },
    MacosAppBundle { bundle_path: PathBuf },
    LinuxAppImage { appimage_path: PathBuf },
    Portable { install_dir: PathBuf },
    ManualOnly { reason: String },
}

impl CurrentInstallKind {
    pub fn can_self_install(&self) -> bool {
        !matches!(self, Self::ManualOnly { .. })
    }

    pub fn manual_update_reason(&self) -> Option<&str> {
        match self {
            Self::ManualOnly { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

pub fn detect_current_install_kind() -> CurrentInstallKind {
    let Ok(current_exe) = std::env::current_exe() else {
        return CurrentInstallKind::ManualOnly {
            reason: "Cannot resolve the current program path. Go to GitHub Releases to download the new version manually".to_owned(),
        };
    };

    #[cfg(windows)]
    {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

        let machine_dir = read_windows_inno_install_dir_from_hive(HKEY_LOCAL_MACHINE);
        let legacy_user_dir = read_windows_inno_install_dir_from_hive(HKEY_CURRENT_USER);
        detect_windows_install_kind(
            &current_exe,
            machine_dir.as_deref(),
            legacy_user_dir.as_deref(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        detect_macos_install_kind(&current_exe)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let appimage_env = std::env::var_os("APPIMAGE").map(PathBuf::from);
        detect_linux_install_kind(&current_exe, appimage_env.as_deref())
    }
}

pub fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".ghostdesk-write-probe-{}", Uuid::new_v4()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn detect_windows_install_kind(
    current_exe: &Path,
    machine_install_dir: Option<&Path>,
    legacy_user_install_dir: Option<&Path>,
) -> CurrentInstallKind {
    if current_exe.parent().is_none() {
        return CurrentInstallKind::ManualOnly {
            reason: "Cannot resolve the current program's directory. Go to GitHub Releases to update manually".to_owned(),
        };
    }

    if let Some(reg_dir) = machine_install_dir
        && windows_installed_binary_matches(current_exe, reg_dir)
    {
        let resolved_dir = fs::canonicalize(reg_dir).unwrap_or_else(|_| reg_dir.to_path_buf());
        return CurrentInstallKind::WindowsInnoMachine {
            install_dir: strip_windows_verbatim_prefix(resolved_dir),
        };
    }

    if let Some(reg_dir) = legacy_user_install_dir
        && windows_installed_binary_matches(current_exe, reg_dir)
    {
        let resolved_dir = fs::canonicalize(reg_dir).unwrap_or_else(|_| reg_dir.to_path_buf());
        return CurrentInstallKind::WindowsInnoLegacyUser {
            install_dir: strip_windows_verbatim_prefix(resolved_dir),
        };
    }

    CurrentInstallKind::ManualOnly {
        reason: "This is a development or uninstalled runtime. Run the official installer to install or upgrade".to_owned(),
    }
}

pub fn detect_macos_install_kind(current_exe: &Path) -> CurrentInstallKind {
    if let Some(bundle_path) = resolve_macos_app_bundle_path(current_exe) {
        let Some(parent) = bundle_path.parent() else {
            return CurrentInstallKind::ManualOnly {
                reason: "Cannot resolve the app's parent directory. Go to GitHub Releases to download the DMG and update manually"
                    .to_owned(),
            };
        };
        if is_dir_writable(parent) {
            return CurrentInstallKind::MacosAppBundle { bundle_path };
        }
        return CurrentInstallKind::ManualOnly {
            reason:
                "GhostDesk is running from a read-only disk image or a directory without write permission. Drag it into “Applications” before updating, or go to the releases page to download the DMG"
                    .to_owned(),
        };
    }

    match current_exe.parent() {
        Some(parent) if is_dir_writable(parent) => CurrentInstallKind::Portable {
            install_dir: parent.to_path_buf(),
        },
        _ => CurrentInstallKind::ManualOnly {
            reason: "There is no write permission on the program directory. Go to GitHub Releases to download the DMG and update manually".to_owned(),
        },
    }
}

pub fn detect_linux_install_kind(
    current_exe: &Path,
    appimage_env: Option<&Path>,
) -> CurrentInstallKind {
    if let Some(appimage_path) = appimage_env.filter(|path| !path.as_os_str().is_empty()) {
        let Ok(meta) = fs::symlink_metadata(appimage_path) else {
            return CurrentInstallKind::ManualOnly {
                reason: "The current AppImage file path is invalid. Go to GitHub Releases to download the new version manually"
                    .to_owned(),
            };
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return CurrentInstallKind::ManualOnly {
                reason: "The current AppImage path is not a replaceable regular file. Go to GitHub Releases to update manually"
                    .to_owned(),
            };
        }
        let Some(parent) = appimage_path.parent() else {
            return CurrentInstallKind::ManualOnly {
                reason: "Cannot resolve the AppImage's directory. Go to GitHub Releases to update manually".to_owned(),
            };
        };
        if is_dir_writable(parent) {
            return CurrentInstallKind::LinuxAppImage {
                appimage_path: appimage_path.to_path_buf(),
            };
        }
        return CurrentInstallKind::ManualOnly {
            reason: "There is no write permission on the AppImage's directory. Move it to your user directory or go to the releases page to update manually"
                .to_owned(),
        };
    }

    if is_linux_system_managed_path(current_exe) {
        return CurrentInstallKind::ManualOnly {
            reason: "This version was installed by the system package manager (DEB). Go to GitHub Releases to download the new package and upgrade"
                .to_owned(),
        };
    }

    match current_exe.parent() {
        Some(parent) if is_dir_writable(parent) => CurrentInstallKind::Portable {
            install_dir: parent.to_path_buf(),
        },
        _ => CurrentInstallKind::ManualOnly {
            reason: "There is no write permission on the program directory. Go to GitHub Releases to download the new version manually".to_owned(),
        },
    }
}

pub fn resolve_macos_app_bundle_path(current_exe: &Path) -> Option<PathBuf> {
    let macos_dir = current_exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    let bundle_name = bundle_dir.file_name()?.to_str()?;
    bundle_name
        .to_ascii_lowercase()
        .ends_with(".app")
        .then(|| bundle_dir.to_path_buf())
}

pub fn is_linux_system_managed_path(executable: &Path) -> bool {
    const SYSTEM_PREFIXES: &[&str] = &["/usr", "/bin", "/sbin", "/opt", "/lib", "/lib64"];
    SYSTEM_PREFIXES
        .iter()
        .any(|prefix| executable.starts_with(Path::new(prefix)))
}

pub fn decode_windows_registry_dir(utf16_units: &[u16]) -> Option<PathBuf> {
    let end = utf16_units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(utf16_units.len());
    let mut slice = &utf16_units[..end];
    if slice.first() == Some(&u16::from(b'"')) || slice.last() == Some(&u16::from(b'"')) {
        if slice.len() < 2
            || slice.first() != Some(&u16::from(b'"'))
            || slice.last() != Some(&u16::from(b'"'))
        {
            return None;
        }
        slice = &slice[1..slice.len() - 1];
    }
    if slice.is_empty() {
        return None;
    }
    let text = String::from_utf16(slice).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn windows_installed_binary_matches(executable: &Path, registered_dir: &Path) -> bool {
    let is_ghostdesk_exe = executable
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("GhostDesk.exe"));
    if !is_ghostdesk_exe {
        return false;
    }
    let Some(parent) = executable.parent() else {
        return false;
    };
    let Ok(actual_dir) = fs::canonicalize(parent) else {
        return false;
    };
    let Ok(expected_dir) = fs::canonicalize(registered_dir) else {
        return false;
    };
    actual_dir == expected_dir
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

#[cfg(windows)]
fn read_windows_inno_install_dir_from_hive(
    hive: windows::Win32::System::Registry::HKEY,
) -> Option<PathBuf> {
    use std::ffi::c_void;

    use windows::{
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{RRF_RT_REG_SZ, RegGetValueW},
        },
        core::PCWSTR,
    };

    const MAX_REG_VALUE_BYTES: u32 = 64 * 1024;
    let subkey: Vec<u16> = WINDOWS_INNO_UNINSTALL_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = "InstallLocation\0".encode_utf16().collect();

    let mut byte_len: u32 = 0;
    // SAFETY: Pointers refer to NUL-terminated UTF-16 buffers; the first call only queries the
    // output length.
    let status = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if status != ERROR_SUCCESS
        || byte_len == 0
        || byte_len > MAX_REG_VALUE_BYTES
        || !byte_len.is_multiple_of(2)
    {
        return None;
    }

    let mut buffer = vec![0u16; (byte_len / 2) as usize];
    // SAFETY: The buffer has exactly the `byte_len` from the first query, and Win32 checks the
    // bounds.
    let status = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_len),
        )
    };
    if status != ERROR_SUCCESS || byte_len == 0 || (byte_len as usize) > buffer.len() * 2 {
        return None;
    }

    decode_windows_registry_dir(&buffer)
}
