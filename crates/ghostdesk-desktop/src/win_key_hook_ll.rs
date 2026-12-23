//! @author kongweiguang

use std::sync::Once;

use tracing::warn;
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
            VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
            KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

use super::{HookPhysicalModifiers, hook_processing_required, route_physical_key};

static HOOK_THREAD_ONCE: Once = Once::new();

pub(super) fn ensure_windows_hook_thread() {
    HOOK_THREAD_ONCE.call_once(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("ghostdesk-win-key-hook".to_string())
            .spawn(run_hook_message_loop)
        {
            warn!("Failed to start the Windows low-level keyboard hook thread: {err}");
        }
    });
}

fn run_hook_message_loop() {
    // SAFETY: `GetModuleHandleW(null)` returns this executable's module; `SetWindowsHookExW`
    // installs a low-level keyboard hook that is removed later.
    unsafe {
        let hmodule = GetModuleHandleW(std::ptr::null());
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmodule, 0);
        if hook.is_null() {
            warn!(
                "SetWindowsHookExW(WH_KEYBOARD_LL) failed to install; keyboard input explicitly degrades to local GPUI events"
            );
            return;
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
        UnhookWindowsHookEx(hook);
    }
}

fn foreground_window_in_current_process() -> Option<isize> {
    // SAFETY: Queries the foreground window and its process PID with standard Win32 calls.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        (pid != 0 && pid == std::process::id()).then_some(hwnd as isize)
    }
}

fn is_vk_down(vk: u16) -> bool {
    // SAFETY: `GetAsyncKeyState` is a read-only query.
    unsafe { (GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000) != 0 }
}

fn sample_physical_modifiers() -> HookPhysicalModifiers {
    HookPhysicalModifiers {
        ctrl: is_vk_down(VK_CONTROL),
        alt: is_vk_down(VK_MENU),
        shift: is_vk_down(VK_SHIFT),
        lwin: is_vk_down(VK_LWIN),
        rwin: is_vk_down(VK_RWIN),
        lctrl: is_vk_down(VK_LCONTROL),
        rctrl: is_vk_down(VK_RCONTROL),
        lalt: is_vk_down(VK_LMENU),
        ralt: is_vk_down(VK_RMENU),
        lshift: is_vk_down(VK_LSHIFT),
        rshift: is_vk_down(VK_RSHIFT),
    }
}

fn try_route_hook_event(
    vk_code: u32,
    scan_code: u32,
    extended: bool,
    is_key_down: bool,
) -> Option<bool> {
    let phys = sample_physical_modifiers();
    let foreground = foreground_window_in_current_process();
    route_physical_key(vk_code, scan_code, extended, is_key_down, phys, foreground)
}

unsafe extern "system" fn low_level_keyboard_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode < 0 || !hook_processing_required() {
        // SAFETY: Keys that are not intercepted must go to the next hook.
        return unsafe { CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam) };
    }

    let is_key_down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let is_key_up = matches!(wparam as u32, WM_KEYUP | WM_SYSKEYUP);
    if (!is_key_down && !is_key_up) || lparam == 0 {
        return unsafe { CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam) };
    }

    // SAFETY: When `ncode >= 0` and `lparam != 0`, Windows guarantees `lparam` points to a valid
    // `KBDLLHOOKSTRUCT`.
    let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
    if (kb.flags & LLKHF_INJECTED) != 0
        || kb.dwExtraInfo == ghostdesk_media::input::GHOSTDESK_INJECTED_EXTRA_INFO
    {
        return unsafe { CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam) };
    }

    let extended = (kb.flags & LLKHF_EXTENDED) != 0;
    match try_route_hook_event(kb.vkCode, kb.scanCode, extended, is_key_down) {
        Some(true) => 1,
        Some(false) | None => {
            // SAFETY: Keys that do not match or are passed through go back to the system.
            unsafe { CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam) }
        }
    }
}
