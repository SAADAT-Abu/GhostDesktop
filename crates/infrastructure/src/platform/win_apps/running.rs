//! @author kongweiguang

use std::collections::HashSet;

pub const MAX_WINDOW_TITLES_PER_APP: usize = 8;

const GENERIC_HOST_EXES: [&str; 7] = [
    "update.exe",
    "squirrel.exe",
    "launcher.exe",
    "rundll32.exe",
    "msiexec.exe",
    "conhost.exe",
    "svchost.exe",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WinProcessInfo {
    pub pid: u32,
    pub image_path: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WinWindowInfo {
    pub pid: u32,
    pub title: String,
    pub image_path: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WinRunningSnapshot {
    pub processes: Vec<WinProcessInfo>,
    pub windows: Vec<WinWindowInfo>,
}

pub fn normalize_win_path(path: &str) -> String {
    let trimmed = path.trim().replace('/', "\\");
    let stripped = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| trimmed.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or(trimmed);
    stripped.to_ascii_lowercase()
}

pub fn win_exe_filename(normalized_path: &str) -> Option<&str> {
    let file_name = normalized_path.rsplit('\\').next()?;
    file_name.ends_with(".exe").then_some(file_name)
}

fn allows_filename_fallback(normalized_target: &str, exe_name: &str) -> bool {
    if GENERIC_HOST_EXES.contains(&exe_name) {
        return false;
    }
    !normalized_target.contains('\\')
        || normalized_target.contains("\\system32\\")
        || normalized_target.contains("\\syswow64\\")
        || normalized_target.contains("\\windowsapps\\")
}

fn image_matches_target(
    normalized_image: &str,
    normalized_target: &str,
    fallback_exe_name: Option<&str>,
) -> bool {
    if normalized_image.is_empty() {
        return false;
    }
    if normalized_image == normalized_target {
        return true;
    }
    if let Some(target_exe) = fallback_exe_name
        && let Some(image_exe) = win_exe_filename(normalized_image)
    {
        return image_exe == target_exe;
    }
    false
}

pub fn match_windows_running_app(
    entry_path: &str,
    resolved_target_exe: Option<&str>,
    snapshot: &WinRunningSnapshot,
) -> (bool, Vec<String>) {
    let candidate = resolved_target_exe
        .map(normalize_win_path)
        .filter(|path| win_exe_filename(path).is_some())
        .or_else(|| {
            let norm = normalize_win_path(entry_path);
            win_exe_filename(&norm).is_some().then_some(norm)
        });
    let Some(target_norm) = candidate else {
        return (false, Vec::new());
    };
    let Some(target_exe) = win_exe_filename(&target_norm) else {
        return (false, Vec::new());
    };
    let fallback_exe = allows_filename_fallback(&target_norm, target_exe).then_some(target_exe);

    let mut matched_pids: HashSet<u32> = HashSet::new();
    for proc_info in &snapshot.processes {
        let img = normalize_win_path(&proc_info.image_path);
        if image_matches_target(&img, &target_norm, fallback_exe) {
            matched_pids.insert(proc_info.pid);
        }
    }

    let mut titles = Vec::new();
    let mut matched_any_window = false;
    for win in &snapshot.windows {
        let img = normalize_win_path(&win.image_path);
        let matched = matched_pids.contains(&win.pid)
            || image_matches_target(&img, &target_norm, fallback_exe);
        if !matched {
            continue;
        }
        matched_any_window = true;
        matched_pids.insert(win.pid);
        let title = win.title.trim();
        if !title.is_empty()
            && titles.len() < MAX_WINDOW_TITLES_PER_APP
            && !titles.iter().any(|existing| existing == title)
        {
            titles.push(title.to_owned());
        }
    }

    let is_running = !matched_pids.is_empty() || matched_any_window;
    (is_running, titles)
}

pub fn try_collect_windows_running_snapshot() -> std::io::Result<WinRunningSnapshot> {
    #[cfg(windows)]
    {
        win32_impl::collect_snapshot()
    }
    #[cfg(not(windows))]
    {
        Ok(WinRunningSnapshot::default())
    }
}

pub fn collect_windows_running_snapshot() -> WinRunningSnapshot {
    match try_collect_windows_running_snapshot() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(%error, "Failed to list system processes; returning an empty running snapshot");
            WinRunningSnapshot::default()
        }
    }
}

#[cfg(windows)]
mod win32_impl {
    use std::{
        collections::{HashMap, HashSet},
        mem::size_of,
    };

    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, HWND, LPARAM},
            Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            System::{
                ProcessStatus::EnumProcesses,
                Threading::{
                    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                    QueryFullProcessImageNameW,
                },
            },
            UI::WindowsAndMessaging::{
                EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
                IsWindowVisible,
            },
        },
        core::{BOOL, PWSTR},
    };

    use super::{WinProcessInfo, WinRunningSnapshot, WinWindowInfo};

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was returned by `OpenProcess` and is closed only once.
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
    }

    #[derive(Default)]
    struct WindowScan {
        visible: Vec<(u32, String)>,
        cloaked: HashSet<u32>,
    }

    pub(super) fn collect_snapshot() -> std::io::Result<WinRunningSnapshot> {
        let mut pid_paths: HashMap<u32, Option<String>> = HashMap::new();
        let mut processes = Vec::new();

        for pid in enumerate_pids()? {
            if pid == 0 {
                continue;
            }
            let image = resolve_pid_image(pid, &mut pid_paths);
            if let Some(image_path) = image {
                processes.push(WinProcessInfo { pid, image_path });
            }
        }

        let mut scan = WindowScan::default();
        let lparam = LPARAM((&raw mut scan) as isize);
        let _ = unsafe { EnumWindows(Some(enum_visible_windows_proc), lparam) };

        let mut windows = Vec::with_capacity(scan.visible.len());
        for (pid, title) in scan.visible {
            scan.cloaked.remove(&pid);
            if let Some(image_path) = resolve_pid_image(pid, &mut pid_paths) {
                windows.push(WinWindowInfo {
                    pid,
                    title,
                    image_path,
                });
            }
        }

        processes.retain(|proc| !scan.cloaked.contains(&proc.pid));
        Ok(WinRunningSnapshot { processes, windows })
    }

    fn enumerate_pids() -> std::io::Result<Vec<u32>> {
        let mut capacity = 1024usize;
        for _ in 0..5 {
            let mut pids = vec![0u32; capacity];
            let cb = (pids.len() * size_of::<u32>()) as u32;
            let mut bytes_returned = 0u32;
            // SAFETY: `pids` has exactly `cb` writable bytes; `bytes_returned` receives the number
            // written.
            let ok = unsafe { EnumProcesses(pids.as_mut_ptr(), cb, &mut bytes_returned) };
            if let Err(error) = ok {
                return Err(std::io::Error::from_raw_os_error(error.code().0));
            }
            let count = (bytes_returned as usize) / size_of::<u32>();
            if count < capacity || capacity >= 16_384 {
                pids.truncate(count);
                return Ok(pids);
            }
            capacity *= 2;
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "The number of system processes exceeds the enumeration limit",
        ))
    }

    fn resolve_pid_image(pid: u32, cache: &mut HashMap<u32, Option<String>>) -> Option<String> {
        cache
            .entry(pid)
            .or_insert_with(|| query_process_image_path(pid))
            .clone()
    }

    fn query_process_image_path(pid: u32) -> Option<String> {
        // SAFETY: Requests only `PROCESS_QUERY_LIMITED_INFORMATION`; `HandleGuard` closes the
        // handle.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let _guard = HandleGuard(handle);
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` is valid and writable, and `len` states its exact length.
        unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .ok()?;
        if len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    unsafe extern "system" fn enum_visible_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out_ptr = lparam.0 as *mut WindowScan;
        if out_ptr.is_null() {
            return BOOL(0);
        }
        // SAFETY: `EnumWindows` guarantees `hwnd` is the window being enumerated.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let mut cloaked = 0u32;
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
        }
        .is_ok()
            && cloaked != 0
        {
            unsafe { (*out_ptr).cloaked.insert(pid) };
            return BOOL(1);
        }
        let text_len = unsafe { GetWindowTextLengthW(hwnd) };
        if text_len <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (text_len as usize).min(512) + 1];
        // SAFETY: `buf` fits at least the NUL terminator; `GetWindowTextW` returns the characters
        // written without the NUL.
        let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if copied <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize]);
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return BOOL(1);
        }
        if pid != 0 {
            unsafe { (*out_ptr).visible.push((pid, trimmed.to_owned())) };
        }
        BOOL(1)
    }
}
