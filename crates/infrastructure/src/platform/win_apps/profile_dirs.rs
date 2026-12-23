//! @author kongweiguang

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use crate::platform::win_session::{ActiveConsoleUserDirs, resolve_active_console_user_known_dirs};

const START_MENU_PROGRAMS_SEGMENTS: [&str; 4] = ["Microsoft", "Windows", "Start Menu", "Programs"];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppScanDirInputs {
    pub program_data: Option<PathBuf>,
    pub public_dir: Option<PathBuf>,
    pub console_user: Option<ActiveConsoleUserDirs>,
    pub process_appdata: Option<PathBuf>,
    pub process_local_appdata: Option<PathBuf>,
    pub process_desktop: Option<PathBuf>,
    pub expected_user_sid: Option<String>,
    pub profile_sid_entries: Vec<(String, PathBuf)>,
}

pub fn is_system_profile_path(path: &Path) -> bool {
    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    normalized.contains("\\systemprofile\\") || normalized.ends_with("\\systemprofile")
}

pub fn is_real_user_profile_sid(sid: &str) -> bool {
    crate::platform::win_user_process::is_interactive_user_sid(sid)
}

fn join_win_path(base: &Path, segments: &[&str]) -> PathBuf {
    let mut text = base.to_string_lossy().into_owned();
    for segment in segments {
        let trimmed = segment.trim_matches(['\\', '/']);
        if trimmed.is_empty() {
            continue;
        }
        if !text.is_empty() && !text.ends_with(['\\', '/']) {
            text.push('\\');
        }
        text.push_str(trimmed);
    }
    PathBuf::from(text)
}

fn start_menu_programs_under(root: &Path) -> PathBuf {
    join_win_path(root, &START_MENU_PROGRAMS_SEGMENTS)
}

fn user_start_menu_from_profile(profile: &Path) -> PathBuf {
    start_menu_programs_under(&join_win_path(profile, &["AppData", "Roaming"]))
}

fn is_usable_user_path(path: &Option<PathBuf>) -> bool {
    path.as_ref()
        .is_some_and(|p| !p.as_os_str().is_empty() && !is_system_profile_path(p))
}

pub fn decide_app_scan_dirs(inputs: &AppScanDirInputs) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut has_real_user_dir = false;

    if let Some(user) = &inputs.console_user {
        if let Some(profile) = &user.profile
            && !is_system_profile_path(profile)
        {
            candidates.push(user_start_menu_from_profile(profile));
            has_real_user_dir = true;
        }
        if let Some(desktop) = &user.desktop
            && !is_system_profile_path(desktop)
        {
            candidates.push(desktop.clone());
            has_real_user_dir = true;
        }
    }

    if is_usable_user_path(&inputs.process_appdata)
        && let Some(appdata) = &inputs.process_appdata
    {
        candidates.push(start_menu_programs_under(appdata));
        has_real_user_dir = true;
    }
    if is_usable_user_path(&inputs.process_desktop)
        && let Some(desktop) = &inputs.process_desktop
    {
        candidates.push(desktop.clone());
        has_real_user_dir = true;
    }

    if !has_real_user_dir && let Some(expected) = inputs.expected_user_sid.as_deref() {
        for (sid, profile_path) in &inputs.profile_sid_entries {
            if sid.eq_ignore_ascii_case(expected)
                && is_real_user_profile_sid(sid)
                && !is_system_profile_path(profile_path)
            {
                candidates.push(user_start_menu_from_profile(profile_path));
                candidates.push(join_win_path(profile_path, &["Desktop"]));
            }
        }
    }

    if let Some(program_data) = &inputs.program_data {
        candidates.push(start_menu_programs_under(program_data));
    }
    if let Some(public_dir) = &inputs.public_dir {
        candidates.push(join_win_path(public_dir, &["Desktop"]));
    }

    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|path| !path.as_os_str().is_empty() && !is_system_profile_path(path))
        .filter(|path| {
            let key = path
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            seen.insert(key)
        })
        .collect()
}

pub fn decide_user_local_appdata(inputs: &AppScanDirInputs) -> Option<PathBuf> {
    if let Some(user) = &inputs.console_user
        && let Some(profile) = &user.profile
        && !is_system_profile_path(profile)
    {
        return Some(join_win_path(profile, &["AppData", "Local"]));
    }
    if is_usable_user_path(&inputs.process_local_appdata) {
        return inputs.process_local_appdata.clone();
    }
    let expected = inputs.expected_user_sid.as_deref()?;
    inputs
        .profile_sid_entries
        .iter()
        .find(|(sid, path)| {
            sid.eq_ignore_ascii_case(expected)
                && is_real_user_profile_sid(sid)
                && !is_system_profile_path(path)
        })
        .map(|(_, profile)| join_win_path(profile, &["AppData", "Local"]))
}

pub fn collect_app_scan_dir_inputs() -> AppScanDirInputs {
    let public_dir = std::env::var_os("PUBLIC").map(PathBuf::from).or_else(|| {
        std::env::var_os("SystemDrive")
            .map(|drive| PathBuf::from(format!("{}\\Users\\Public", drive.to_string_lossy())))
    });
    let console_user = resolve_active_console_user_known_dirs();
    let expected_user_sid = console_user
        .as_ref()
        .and_then(|u| u.user_sid.clone())
        .or_else(crate::platform::win_session::current_process_non_system_user_sid);
    let process_appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let process_local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let process_desktop = dirs::desktop_dir();

    let need_sid_fallback = expected_user_sid.is_some()
        && console_user
            .as_ref()
            .is_none_or(|u| !is_usable_user_path(&u.profile) && !is_usable_user_path(&u.desktop))
        && !is_usable_user_path(&process_appdata)
        && !is_usable_user_path(&process_desktop);

    let profile_sid_entries = if need_sid_fallback {
        let mut entries = read_windows_profile_list_sids();
        if let Some(expected) = expected_user_sid.as_deref() {
            entries.retain(|(sid, _)| sid.eq_ignore_ascii_case(expected));
        }
        entries
    } else {
        Vec::new()
    };

    AppScanDirInputs {
        program_data: std::env::var_os("ProgramData").map(PathBuf::from),
        public_dir,
        console_user,
        process_appdata,
        process_local_appdata,
        process_desktop,
        expected_user_sid,
        profile_sid_entries,
    }
}

pub fn resolve_app_scan_dirs() -> Vec<PathBuf> {
    decide_app_scan_dirs(&collect_app_scan_dir_inputs())
}

#[cfg(not(windows))]
fn read_windows_profile_list_sids() -> Vec<(String, PathBuf)> {
    Vec::new()
}

#[cfg(windows)]
fn read_windows_profile_list_sids() -> Vec<(String, PathBuf)> {
    use windows::{
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{
                HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
                RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
            },
        },
        core::{PCWSTR, PWSTR},
    };

    struct OwnedHkey(HKEY);
    impl Drop for OwnedHkey {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was opened by `RegOpenKeyExW` and is closed only once.
                let _ = unsafe { RegCloseKey(self.0) };
            }
        }
    }

    fn to_wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey_w = to_wide_null(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList");
    let mut root_key = HKEY::default();
    // SAFETY: Opens `HKLM\...\ProfileList` read-only; `OwnedHkey` closes it.
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut root_key,
        )
    };
    if open_err != ERROR_SUCCESS {
        return Vec::new();
    }
    let root_guard = OwnedHkey(root_key);

    let value_name_w = to_wide_null("ProfileImagePath");
    let mut results = Vec::new();
    for index in 0..256u32 {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        // SAFETY: `root_guard.0` is valid and `name_len` matches the length of `name_buf`.
        let err = unsafe {
            RegEnumKeyExW(
                root_guard.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if err != ERROR_SUCCESS {
            break;
        }
        let sid = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        if !is_real_user_profile_sid(&sid) {
            continue;
        }
        let sid_w = to_wide_null(&sid);
        let mut sid_key = HKEY::default();
        // SAFETY: Opens the subkey read-only; `OwnedHkey` closes it.
        let sub_err = unsafe {
            RegOpenKeyExW(
                root_guard.0,
                PCWSTR(sid_w.as_ptr()),
                Some(0),
                KEY_READ,
                &mut sid_key,
            )
        };
        if sub_err != ERROR_SUCCESS {
            continue;
        }
        let sid_guard = OwnedHkey(sid_key);
        let mut data_type = REG_VALUE_TYPE::default();
        let mut data_buf = vec![0u8; 1024];
        let mut data_len = data_buf.len() as u32;
        // SAFETY: Queries the `ProfileImagePath` string with an explicit buffer length and checks
        // the returned byte count.
        let q_err = unsafe {
            RegQueryValueExW(
                sid_guard.0,
                PCWSTR(value_name_w.as_ptr()),
                None,
                Some(&mut data_type),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if q_err != ERROR_SUCCESS || (data_type != REG_SZ && data_type != REG_EXPAND_SZ) {
            continue;
        }
        let byte_len = (data_len as usize).min(data_buf.len());
        let units: Vec<u16> = data_buf[..byte_len]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&p| u16::from_le_bytes(p))
            .take_while(|&u| u != 0)
            .collect();
        let path_str = String::from_utf16_lossy(&units);
        let trimmed = path_str.trim();
        if !trimmed.is_empty() && !trimmed.contains('%') {
            results.push((sid, PathBuf::from(trimmed)));
        }
    }
    results
}
