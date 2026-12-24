//! @author kongweiguang

use std::path::{Path, PathBuf};

use ghostdesk_application::ports::media::DisplayInfo;

pub fn normalized_drop_to_screen_point(
    displays: &[DisplayInfo],
    display_id: u16,
    x_norm: u16,
    y_norm: u16,
) -> Option<(i32, i32)> {
    let target = displays
        .iter()
        .find(|d| d.id == display_id)
        .or_else(|| displays.iter().find(|d| d.is_primary))
        .or_else(|| displays.first())?;
    if target.width == 0 || target.height == 0 {
        return None;
    }
    let max_x = target.width.saturating_sub(1) as f64;
    let max_y = target.height.saturating_sub(1) as f64;
    let rel_x = ((f64::from(x_norm) / 65535.0) * max_x).round() as i32;
    let rel_y = ((f64::from(y_norm) / 65535.0) * max_y).round() as i32;
    Some((
        target.x.saturating_add(rel_x),
        target.y.saturating_add(rel_y),
    ))
}

pub fn resolve_system_default_drop_dir(fallback_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(user_dirs) = crate::platform::win_session::resolve_active_console_user_known_dirs()
    {
        if let Some(desktop) = user_dirs.desktop
            && desktop.is_dir()
        {
            return desktop;
        }
        if let Some(downloads) = user_dirs.downloads
            && downloads.is_dir()
        {
            return downloads;
        }
    }
    if let Some(desktop) = dirs::desktop_dir()
        && desktop.is_dir()
    {
        return desktop;
    }
    if let Some(downloads) = dirs::download_dir()
        && downloads.is_dir()
    {
        return downloads;
    }
    fallback_dir.to_path_buf()
}

pub fn resolve_drop_target_dir_at_point(
    screen_x: i32,
    screen_y: i32,
    fallback_dir: &Path,
) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(dir) = win_impl::detect_windows_drop_dir(screen_x, screen_y)
            && dir.is_dir()
        {
            return dir;
        }
    }
    #[cfg(not(windows))]
    let _ = (screen_x, screen_y);

    resolve_system_default_drop_dir(fallback_dir)
}

#[cfg(windows)]
mod win_impl {
    use std::path::PathBuf;

    use windows::{
        Win32::{
            Foundation::{HWND, MAX_PATH, POINT},
            System::{
                Com::{
                    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                    CoTaskMemFree, CoUninitialize, IServiceProvider,
                },
                Variant::VARIANT,
            },
            UI::{
                Shell::{
                    IFolderView, IPersistFolder2, IShellBrowser, IShellWindows, IWebBrowserApp,
                    SHGetPathFromIDListW, SID_STopLevelBrowser, ShellWindows,
                },
                WindowsAndMessaging::{
                    FindWindowExW, GA_ROOT, GetAncestor, GetClassNameW, IsWindowVisible,
                    WindowFromPoint,
                },
            },
        },
        core::{Interface, PCWSTR, w},
    };

    struct ComStaGuard {
        should_uninit: bool,
    }

    impl ComStaGuard {
        fn enter() -> Option<Self> {
            // SAFETY: Runs on a dedicated blocking thread and calls `CoUninitialize` only if
            // `CoInitializeEx` succeeded.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_ok() {
                Some(Self {
                    should_uninit: true,
                })
            } else {
                // This includes `RPC_E_CHANGED_MODE`: the thread already uses another COM mode, and
                // that initialization is not ours to undo.
                None
            }
        }
    }

    impl Drop for ComStaGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Calls `CoUninitialize` only when `CoInitializeEx` succeeded during
                // construction.
                unsafe { CoUninitialize() };
            }
        }
    }

    pub(super) fn detect_windows_drop_dir(screen_x: i32, screen_y: i32) -> Option<PathBuf> {
        let _ = crate::platform::win_session::sync_current_thread_to_active_input_desktop();
        let pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // SAFETY: `WindowFromPoint` is a read-only hit test with no lifetime effects.
        let hit_hwnd = unsafe { WindowFromPoint(pt) };
        if hit_hwnd.0.is_null() {
            return None;
        }
        // SAFETY: `GetAncestor(GA_ROOT)` is a read-only top-level window query.
        let root_hwnd = unsafe { GetAncestor(hit_hwnd, GA_ROOT) };
        let target_hwnd = if root_hwnd.0.is_null() {
            hit_hwnd
        } else {
            root_hwnd
        };

        let class_name = read_window_class_name(target_hwnd);
        if class_name.eq_ignore_ascii_case("Progman") || class_name.eq_ignore_ascii_case("WorkerW")
        {
            if let Some(desktop) =
                crate::platform::win_session::resolve_active_console_user_known_dirs()
                    .and_then(|d| d.desktop)
                    .filter(|p| p.is_dir())
            {
                return Some(desktop);
            }
            return dirs::desktop_dir().filter(|p| p.is_dir());
        }
        if class_name.eq_ignore_ascii_case("CabinetWClass") {
            let raw_hwnd = target_hwnd.0 as usize;
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let _ = std::thread::Builder::new()
                .name("ghostdesk-win-drop-sta".to_owned())
                .spawn(move || {
                    let _ =
                        crate::platform::win_session::sync_current_thread_to_active_input_desktop();
                    let _ = tx.send(query_explorer_window_folder(HWND(raw_hwnd as *mut _)));
                })
                .ok()?;
            return rx
                .recv_timeout(std::time::Duration::from_millis(800))
                .ok()
                .flatten();
        }
        None
    }

    fn read_window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        // SAFETY: `buf` is valid and its length is given in wide characters; `GetClassNameW`
        // returns the count written.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
    }

    fn find_active_explorer_tab_hwnd(explorer_hwnd: HWND) -> Option<HWND> {
        let mut child = HWND::default();
        loop {
            // SAFETY: Enumerating direct children only reads handles.
            let next = unsafe {
                FindWindowExW(
                    Some(explorer_hwnd),
                    Some(child),
                    w!("ShellTabWindowClass"),
                    PCWSTR::null(),
                )
            }
            .ok()?;
            if next.0.is_null() {
                return None;
            }
            // SAFETY: Read-only visibility check.
            if unsafe { IsWindowVisible(next) }.as_bool() {
                return Some(next);
            }
            child = next;
        }
    }

    fn query_explorer_window_folder(explorer_hwnd: HWND) -> Option<PathBuf> {
        let _com = ComStaGuard::enter()?;
        let active_tab = find_active_explorer_tab_hwnd(explorer_hwnd);

        // SAFETY: The STA is initialized; creates the system `ShellWindows` COM collection.
        let shell_windows: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.ok()?;
        // SAFETY: Read-only query of the collection length.
        let count = unsafe { shell_windows.Count() }.ok()?;
        let mut fallback_same_window: Option<PathBuf> = None;

        for idx in 0..count {
            let index_var = VARIANT::from(idx);
            // SAFETY: The index is within `0..count`.
            let Ok(disp) = (unsafe { shell_windows.Item(&index_var) }) else {
                continue;
            };
            let Ok(browser) = disp.cast::<IWebBrowserApp>() else {
                continue;
            };
            // SAFETY: Reads the associated top-level `HWND`.
            let Ok(raw_hwnd) = (unsafe { browser.HWND() }) else {
                continue;
            };
            if raw_hwnd.0 != explorer_hwnd.0 as isize {
                continue;
            }

            let Ok(service_provider) = browser.cast::<IServiceProvider>() else {
                continue;
            };
            // SAFETY: Queries the tab's `IShellBrowser` through the standard
            // `SID_STopLevelBrowser`.
            let Ok(shell_browser) =
                (unsafe { service_provider.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) })
            else {
                continue;
            };

            let tab_matches = match active_tab {
                Some(active_tab_hwnd) => {
                    // SAFETY: Reads the tab's handle and compares it with the visible
                    // `ShellTabWindowClass`.
                    unsafe { shell_browser.GetWindow() }
                        .map(|h| h == active_tab_hwnd)
                        .unwrap_or(false)
                }
                None => true,
            };

            let Some(path) = extract_shell_browser_fs_path(&shell_browser) else {
                continue;
            };
            if tab_matches {
                return Some(path);
            }
            if active_tab.is_none() && fallback_same_window.is_none() {
                fallback_same_window = Some(path);
            }
        }
        fallback_same_window
    }

    fn extract_shell_browser_fs_path(shell_browser: &IShellBrowser) -> Option<PathBuf> {
        // SAFETY: Queries the active `IShellView` and casts it to `IFolderView` and
        // `IPersistFolder2`.
        let shell_view = unsafe { shell_browser.QueryActiveShellView() }.ok()?;
        let folder_view: IFolderView = shell_view.cast().ok()?;
        let persist_folder: IPersistFolder2 = unsafe { folder_view.GetFolder() }.ok()?;
        let pidl = unsafe { persist_folder.GetCurFolder() }.ok()?;
        if pidl.is_null() {
            return None;
        }
        let mut path_buf = [0u16; MAX_PATH as usize];
        // SAFETY: `pidl` is allocated by `GetCurFolder` and freed below with `CoTaskMemFree`.
        let ok = unsafe { SHGetPathFromIDListW(pidl, &mut path_buf) }.as_bool();
        unsafe { CoTaskMemFree(Some(pidl.cast())) };
        if !ok {
            return None;
        }
        let nul_pos = path_buf
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(path_buf.len());
        let path_str = String::from_utf16_lossy(&path_buf[..nul_pos]);
        let trimmed = path_str.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = PathBuf::from(trimmed);
        path.is_dir().then_some(path)
    }
}
