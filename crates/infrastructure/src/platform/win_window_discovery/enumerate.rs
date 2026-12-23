//! @author kongweiguang

use super::{
    classify::{WindowHints, eligible, relation_role},
    platform_error,
};
use ghostdesk_application::{
    DiscoveredWindow as Window, DiscoveredWindowKind, DiscoveredWindowRect as Rect,
    ForegroundFacts, NativeWindowHandle, WindowCaptureError as Error, WindowInstanceToken,
    WindowRelationRole, is_owned_effective_foreground,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    mem::size_of,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ClientToScreen,
        System::Threading::*,
        UI::{
            HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, PCWSTR, PWSTR, w},
};

const TH32CS_SNAPPROCESS: u32 = 2;
const DWMWA_CLOAKED: u32 = 14;
const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    image: [u16; 260],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> BOOL;
    fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> BOOL;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut c_void, len: u32) -> i32;
}

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            tracing::warn!(%error, "Failed to close the query handle");
        }
    }
}

fn process_tree(root: u32) -> Result<HashSet<u32>, Error> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_invalid() {
            return Err(platform_error(std::io::Error::last_os_error()));
        }
        let snapshot = Owned(snapshot);
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.size = size_of::<ProcessEntry32W>() as u32;
        if !Process32FirstW(snapshot.0, &mut entry).as_bool() {
            return Err(platform_error(std::io::Error::last_os_error()));
        }
        let mut children = HashMap::<u32, Vec<u32>>::new();
        loop {
            children.entry(entry.parent).or_default().push(entry.pid);
            if !Process32NextW(snapshot.0, &mut entry).as_bool() {
                if GetLastError() != ERROR_NO_MORE_FILES {
                    return Err(platform_error(std::io::Error::last_os_error()));
                }
                break;
            }
        }
        let mut pending = vec![root];
        let mut tree = HashSet::new();
        while let Some(pid) = pending.pop() {
            if tree.insert(pid)
                && let Some(descendants) = children.remove(&pid)
            {
                pending.extend(descendants);
            }
        }
        Ok(tree)
    }
}

fn owner_identity(hwnd: HWND) -> Option<(u32, String)> {
    unsafe {
        let mut name = [0; 256];
        let count = GetClassNameW(hwnd, &mut name);
        if count <= 0 {
            return None;
        }
        let class = String::from_utf16(&name[..count as usize]).ok()?;
        let owner = if class == "ApplicationFrameWindow" {
            FindWindowExW(
                Some(hwnd),
                None,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
            .ok()?
        } else {
            hwnd
        };
        let mut pid = 0;
        GetWindowThreadProcessId(owner, Some(&mut pid));
        (pid != 0).then_some((pid, class))
    }
}

fn creation_time(process: HANDLE) -> Option<u64> {
    unsafe {
        let mut created = FILETIME::default();
        GetProcessTimes(
            process,
            &mut created,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
        .ok()?;
        let time = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        (time != 0).then_some(time)
    }
}

pub(super) fn process_identity(pid: u32) -> Option<(u64, String)> {
    unsafe {
        let process = Owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let time = creation_time(process.0)?;
        let mut path = [0; 32768];
        let mut len = path.len() as u32;
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
        (len > 0).then(|| (time, String::from_utf16_lossy(&path[..len as usize])))
    }
}

pub(super) fn identity(handle: NativeWindowHandle) -> Option<WindowInstanceToken> {
    let hwnd = HWND(usize::try_from(handle.0).ok()? as *mut c_void);
    let (pid, class_name) = owner_identity(hwnd)?;
    let process =
        Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let process_create_time_100ns = creation_time(process.0)?;
    let (after_pid, after_class) = owner_identity(hwnd)?;
    (pid == after_pid && class_name == after_class).then_some(WindowInstanceToken {
        handle,
        pid,
        process_create_time_100ns,
        class_name,
    })
}

pub(super) fn is_minimized(handle: NativeWindowHandle) -> Option<bool> {
    let hwnd = HWND(usize::try_from(handle.0).ok()? as *mut c_void);
    identity(handle)?;
    Some(unsafe { IsIconic(hwnd) }.as_bool())
}

pub(super) fn validate_owned(parent: &WindowInstanceToken, child: &WindowInstanceToken) -> bool {
    let Some(live_parent) = identity(parent.handle) else {
        return false;
    };
    let Some(live_child) = identity(child.handle) else {
        return false;
    };
    if !parent.matches(&live_parent)
        || !child.matches(&live_child)
        || live_parent.pid != live_child.pid
        || live_parent.process_create_time_100ns != live_child.process_create_time_100ns
    {
        return false;
    }
    let hwnd = HWND(child.handle.0 as usize as *mut c_void);
    let owner_hwnd = unsafe { GetWindow(hwnd, GW_OWNER) }.ok();
    let owner_disabled =
        owner_hwnd.is_some_and(|value| !unsafe { IsWindowEnabled(value) }.as_bool());
    let owner = owner_hwnd.map(|value| NativeWindowHandle(value.0 as u64));
    if owner != Some(parent.handle) {
        return false;
    }
    let extended = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let hints = WindowHints {
        owner,
        owner_disabled,
        popup_style: unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 & WS_POPUP.0 != 0,
        tool_or_no_activate: extended & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0,
    };
    relation_role(&live_child.class_name, hints) == WindowRelationRole::VerifiedTransient
}

fn geometry(hwnd: HWND) -> Option<(Rect, Rect)> {
    unsafe {
        let mut frame = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            size_of::<RECT>() as u32,
        ) < 0
        {
            GetWindowRect(hwnd, &mut frame).ok()?;
        }
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client).ok()?;
        let mut origin = POINT::default();
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return None;
        }
        Some((
            Rect {
                x: frame.left,
                y: frame.top,
                width: frame.right.checked_sub(frame.left)?,
                height: frame.bottom.checked_sub(frame.top)?,
            },
            Rect {
                x: origin.x,
                y: origin.y,
                width: client.right,
                height: client.bottom,
            },
        ))
    }
}

unsafe extern "system" fn collect(hwnd: HWND, context: LPARAM) -> BOOL {
    unsafe {
        (*(context.0 as *mut Vec<HWND>)).push(hwnd);
    }
    BOOL(1)
}

pub(super) fn scan(app_id: &str, root: u32) -> Result<Vec<(Window, WindowHints)>, Error> {
    let tree = process_tree(root)?;
    let mut handles = Vec::<HWND>::new();
    unsafe {
        SetLastError(ERROR_SUCCESS);
        if let Err(error) = EnumWindows(Some(collect), LPARAM((&raw mut handles) as isize))
            && (!handles.is_empty() || GetLastError() != ERROR_SUCCESS)
        {
            return Err(platform_error(format!("EnumWindows: {error}")));
        }
    }
    let mut processes = HashMap::new();
    let mut windows: Vec<_> = handles
        .into_iter()
        .enumerate()
        .filter_map(|(order, hwnd)| unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return None;
            }
            let (pid, class_name) = owner_identity(hwnd)?;
            if !tree.contains(&pid) {
                return None;
            }
            let mut cloak = 0u32;
            if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloak).cast(), 4) < 0 {
                return None;
            }
            let (rect, client_rect) = geometry(hwnd)?;
            if !eligible(&class_name, true, cloak != 0, rect) {
                return None;
            }
            let (time, _) = processes
                .entry(pid)
                .or_insert_with(|| process_identity(pid))
                .as_ref()?;
            let token = WindowInstanceToken {
                handle: NativeWindowHandle(hwnd.0 as u64),
                pid,
                process_create_time_100ns: *time,
                class_name,
            };
            let owner = GetWindow(hwnd, GW_OWNER).ok();
            let extended = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let hints = WindowHints {
                owner: owner.map(|value| NativeWindowHandle(value.0 as u64)),
                owner_disabled: owner.is_some_and(|value| !IsWindowEnabled(value).as_bool()),
                popup_style: GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_POPUP.0 != 0,
                tool_or_no_activate: extended & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0,
            };
            let mut title = [0; 2048];
            let len = GetWindowTextW(hwnd, &mut title) as usize;
            let dpi = GetDpiForWindow(hwnd);
            if dpi == 0 || owner_identity(hwnd)? != (pid, token.class_name.clone()) {
                return None;
            }
            Some((
                Window {
                    token,
                    app_id: app_id.to_owned(),
                    window_id: 0,
                    parent_window_id: None,
                    title: String::from_utf16_lossy(&title[..len]),
                    kind: DiscoveredWindowKind::Secondary,
                    rect,
                    client_rect,
                    dpi_scale_percent: ((dpi * 100 + 48) / 96) as u16,
                    minimized: IsIconic(hwnd).as_bool(),
                    maximized: IsZoomed(hwnd).as_bool(),
                    focused: false,
                    z_order: order as u32,
                },
                hints,
            ))
        })
        .collect();
    let foreground = foreground_facts();
    if let Some(foreground) = foreground.as_ref() {
        let facts = foreground.facts();
        for (window, _) in &mut windows {
            window.focused =
                is_owned_effective_foreground(window.token.handle.0, window.token.pid, &facts);
        }
    }
    Ok(windows)
}

struct SnapshottedForeground {
    handle: u64,
    owner: Option<u64>,
    pid: u32,
    visible: bool,
    minimized: bool,
    owner_disabled: bool,
    class_name: String,
    popup_style: bool,
    tool_or_no_activate: bool,
}

impl SnapshottedForeground {
    fn facts(&self) -> ForegroundFacts<'_> {
        ForegroundFacts {
            handle: self.handle,
            owner: self.owner,
            pid: self.pid,
            visible: self.visible,
            minimized: self.minimized,
            owner_disabled: self.owner_disabled,
            class_name: &self.class_name,
            popup_style: self.popup_style,
            tool_or_no_activate: self.tool_or_no_activate,
        }
    }
}

fn foreground_facts() -> Option<SnapshottedForeground> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let owner = GetWindow(fg, GW_OWNER).ok();
        let owner_disabled = owner.is_some_and(|value| !IsWindowEnabled(value).as_bool());
        let style = GetWindowLongW(fg, GWL_STYLE) as u32;
        let extended = GetWindowLongW(fg, GWL_EXSTYLE) as u32;
        let mut class = [0u16; 256];
        let len = GetClassNameW(fg, &mut class);
        let class_name = if len > 0 {
            String::from_utf16_lossy(&class[..len as usize])
        } else {
            String::new()
        };
        Some(SnapshottedForeground {
            handle: fg.0 as u64,
            owner: owner.map(|value| value.0 as u64),
            pid,
            visible: IsWindowVisible(fg).as_bool(),
            minimized: IsIconic(fg).as_bool(),
            owner_disabled,
            class_name,
            popup_style: style & WS_POPUP.0 != 0,
            tool_or_no_activate: extended & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0,
        })
    }
}
