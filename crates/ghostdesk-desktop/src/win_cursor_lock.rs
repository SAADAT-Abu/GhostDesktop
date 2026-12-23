//! @author kongweiguang

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering},
};

use crate::win_window_ops::SessionWindowTarget;

#[cfg(target_os = "linux")]
#[path = "x11_cursor_lock.rs"]
mod x11_raw;

#[cfg(target_os = "macos")]
#[path = "macos_cursor_lock.rs"]
mod macos_raw;

pub type RawMouseDeltaCallback = Arc<dyn Fn(i16, i16) + Send + Sync>;

static ACTIVE_LOCK_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn emit_split_raw_delta(raw_dx: i32, raw_dy: i32, on_delta: &dyn Fn(i16, i16)) {
    let mut rem_x = raw_dx;
    let mut rem_y = raw_dy;
    while rem_x != 0 || rem_y != 0 {
        let step_x = rem_x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let step_y = rem_y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        on_delta(step_x, step_y);
        rem_x -= i32::from(step_x);
        rem_y -= i32::from(step_y);
    }
}

pub struct PointerLockHandle {
    active: AtomicBool,
    hardware_raw_active: AtomicBool,
    win32_hwnd: AtomicIsize,
    x11_window: AtomicU64,
    on_delta: Option<RawMouseDeltaCallback>,
    worker_stop: Mutex<Option<Arc<AtomicBool>>>,
}

impl PointerLockHandle {
    pub fn attach_window_on_gui_thread(&self, target: &SessionWindowTarget) {
        if let Some(hwnd) = target.win32_hwnd.filter(|h| *h != 0) {
            self.win32_hwnd.store(hwnd, Ordering::Release);
            #[cfg(windows)]
            if let Some(cb) = &self.on_delta {
                win32_raw::install_subclass_on_gui_thread(hwnd, Arc::clone(cb));
            }
        }
        if let Some(xid) = target.x11_window.filter(|w| *w != 0) {
            self.x11_window.store(xid, Ordering::Release);
        }
    }

    pub fn delivers_hardware_deltas(&self) -> bool {
        self.hardware_raw_active.load(Ordering::Acquire)
    }

    pub fn set_active(&self, active: bool) {
        if active {
            if self.activate_platform_raw_lock() {
                self.hardware_raw_active.store(true, Ordering::Release);
                if !self.active.swap(true, Ordering::AcqRel) {
                    ACTIVE_LOCK_COUNT.fetch_add(1, Ordering::AcqRel);
                }
            } else {
                self.release_if_held();
            }
        } else {
            self.release_if_held();
        }
    }

    fn activate_platform_raw_lock(&self) -> bool {
        let Some(cb) = &self.on_delta else {
            return false;
        };

        #[cfg(windows)]
        {
            let hwnd = self.win32_hwnd.load(Ordering::Acquire);
            win32_raw::activate_for_hwnd(hwnd, Arc::clone(cb))
        }

        #[cfg(target_os = "macos")]
        {
            self.stop_worker_thread();
            macos_raw::activate(Arc::clone(cb), &self.worker_stop)
        }

        #[cfg(target_os = "linux")]
        {
            self.stop_worker_thread();
            let x11_win = self.x11_window.load(Ordering::Acquire);
            x11_raw::activate(x11_win, Arc::clone(cb), &self.worker_stop)
        }

        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = cb;
            false
        }
    }

    fn release_if_held(&self) {
        self.hardware_raw_active.store(false, Ordering::Release);
        self.stop_worker_thread();

        #[cfg(windows)]
        {
            let hwnd = self.win32_hwnd.load(Ordering::Acquire);
            if hwnd != 0 {
                win32_raw::deactivate_for_hwnd(hwnd);
            }
        }

        if self.active.swap(false, Ordering::AcqRel) {
            let prev = ACTIVE_LOCK_COUNT.fetch_sub(1, Ordering::AcqRel);
            if prev <= 1 {
                release_global_platform_lock();
            }
        }
    }

    fn stop_worker_thread(&self) {
        if let Some(stop) = self
            .worker_stop
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            stop.store(true, Ordering::Release);
        }
    }
}

impl Drop for PointerLockHandle {
    fn drop(&mut self) {
        self.release_if_held();
        #[cfg(windows)]
        {
            let hwnd = self.win32_hwnd.load(Ordering::Acquire);
            if hwnd != 0 {
                win32_raw::unregister_slot(hwnd);
            }
        }
    }
}

pub fn new_pointer_lock_handle() -> PointerLockHandle {
    PointerLockHandle {
        active: AtomicBool::new(false),
        hardware_raw_active: AtomicBool::new(false),
        win32_hwnd: AtomicIsize::new(0),
        x11_window: AtomicU64::new(0),
        on_delta: None,
        worker_stop: Mutex::new(None),
    }
}

pub fn new_pointer_lock_handle_with_callback(on_delta: RawMouseDeltaCallback) -> PointerLockHandle {
    PointerLockHandle {
        active: AtomicBool::new(false),
        hardware_raw_active: AtomicBool::new(false),
        win32_hwnd: AtomicIsize::new(0),
        x11_window: AtomicU64::new(0),
        on_delta: Some(on_delta),
        worker_stop: Mutex::new(None),
    }
}

fn release_global_platform_lock() {
    #[cfg(windows)]
    win32_raw::release_global_raw_and_clip();

    #[cfg(target_os = "macos")]
    macos_raw::release_association();
}

#[cfg(windows)]
mod win32_raw {
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
        },
    };

    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        UI::{
            Input::{
                GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE,
                RAWINPUTHEADER, RID_INPUT, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                ClipCursor, GetClientRect, GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
                SetCursorPos, WA_INACTIVE, WM_ACTIVATE, WM_INPUT, WM_KILLFOCUS, WM_NCDESTROY,
            },
        },
    };

    use super::{RawMouseDeltaCallback, emit_split_raw_delta};

    const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
    const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
    const CURSOR_LOCK_SUBCLASS_ID: usize = 0x4E4E_444B;
    const SAFE_CLIP_INSET_PX: i32 = 8;

    struct Win32RawSlot {
        active: AtomicBool,
        on_delta: RawMouseDeltaCallback,
    }

    static SLOTS: OnceLock<Mutex<HashMap<isize, Arc<Win32RawSlot>>>> = OnceLock::new();

    fn slots() -> &'static Mutex<HashMap<isize, Arc<Win32RawSlot>>> {
        SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn install_subclass_on_gui_thread(hwnd_raw: isize, on_delta: RawMouseDeltaCallback) {
        let hwnd = hwnd_raw as HWND;
        // SAFETY: Installs the subclass only on the thread that owns the window; `WM_NCDESTROY`
        // removes it.
        unsafe {
            if IsWindow(hwnd) == 0 {
                return;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 || pid != std::process::id() {
                return;
            }
            slots().lock().unwrap_or_else(|p| p.into_inner()).insert(
                hwnd_raw,
                Arc::new(Win32RawSlot {
                    active: AtomicBool::new(false),
                    on_delta,
                }),
            );
            let _ = SetWindowSubclass(
                hwnd,
                Some(raw_input_subclass_proc),
                CURSOR_LOCK_SUBCLASS_ID,
                0,
            );
        }
    }

    pub(super) fn activate_for_hwnd(hwnd_raw: isize, on_delta: RawMouseDeltaCallback) -> bool {
        if hwnd_raw == 0 {
            return false;
        }
        let hwnd = hwnd_raw as HWND;
        // SAFETY: Checks that `hwnd` is valid, ours and in the foreground, so a background window
        // cannot grab the mouse.
        unsafe {
            if IsWindow(hwnd) == 0 || GetForegroundWindow() != hwnd {
                return false;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 || pid != std::process::id() {
                return false;
            }
        }

        let slot = {
            let mut guard = slots().lock().unwrap_or_else(|p| p.into_inner());
            Arc::clone(guard.entry(hwnd_raw).or_insert_with(|| {
                Arc::new(Win32RawSlot {
                    active: AtomicBool::new(false),
                    on_delta,
                })
            }))
        };

        let rid = RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: 0,
            hwndTarget: hwnd,
        };
        // SAFETY: Registers raw mouse input for the session window (`dwFlags = 0` delivers
        // `WM_INPUT` only while focused).
        let registered = unsafe {
            RegisterRawInputDevices(&rid, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) != 0
        };
        if !registered || !recenter_and_clip_hwnd(hwnd) {
            return false;
        }
        slot.active.store(true, Ordering::Release);
        true
    }

    pub(super) fn deactivate_for_hwnd(hwnd_raw: isize) {
        if let Some(slot) = slots()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&hwnd_raw)
        {
            slot.active.store(false, Ordering::Release);
        }
    }

    pub(super) fn unregister_slot(hwnd_raw: isize) {
        if let Some(slot) = slots()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&hwnd_raw)
        {
            slot.active.store(false, Ordering::Release);
        }
    }

    pub(super) fn release_global_raw_and_clip() {
        let rid = RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        };
        // SAFETY: `RIDEV_REMOVE` requires `hwndTarget == NULL`, and `ClipCursor(NULL)` is the
        // standard unlock.
        unsafe {
            let _ = RegisterRawInputDevices(&rid, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            let _ = ClipCursor(std::ptr::null());
        }
    }

    fn recenter_and_clip_hwnd(hwnd: HWND) -> bool {
        // SAFETY: `hwnd` is valid; `GetClientRect` + `ClientToScreen` give the client area's screen
        // coordinates.
        unsafe {
            let mut client: RECT = std::mem::zeroed();
            if GetClientRect(hwnd, &mut client) == 0 {
                return false;
            }
            let width = client.right - client.left;
            let height = client.bottom - client.top;
            if width <= SAFE_CLIP_INSET_PX * 2 || height <= SAFE_CLIP_INSET_PX * 2 {
                return false;
            }
            let mut top_left = POINT {
                x: client.left,
                y: client.top,
            };
            let mut bottom_right = POINT {
                x: client.right,
                y: client.bottom,
            };
            if ClientToScreen(hwnd, &mut top_left) == 0
                || ClientToScreen(hwnd, &mut bottom_right) == 0
            {
                return false;
            }
            let clip = RECT {
                left: top_left.x + SAFE_CLIP_INSET_PX,
                top: top_left.y + SAFE_CLIP_INSET_PX,
                right: bottom_right.x - SAFE_CLIP_INSET_PX,
                bottom: bottom_right.y - SAFE_CLIP_INSET_PX,
            };
            if clip.right <= clip.left || clip.bottom <= clip.top {
                return false;
            }
            let center_x = (clip.left + clip.right) / 2;
            let center_y = (clip.top + clip.bottom) / 2;
            let _ = ClipCursor(&clip);
            let _ = SetCursorPos(center_x, center_y);
            true
        }
    }

    unsafe extern "system" fn raw_input_subclass_proc(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _uidsubclass: usize,
        _dwrefdata: usize,
    ) -> LRESULT {
        let hwnd_key = hwnd as isize;
        match umsg {
            WM_INPUT => {
                let maybe_slot = slots()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&hwnd_key)
                    .cloned();
                if let Some(slot) = maybe_slot
                    && slot.active.load(Ordering::Acquire)
                {
                    let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
                    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
                    let copied = unsafe {
                        GetRawInputData(
                            lparam as HRAWINPUT,
                            RID_INPUT,
                            (&mut raw as *mut RAWINPUT).cast(),
                            &mut size,
                            std::mem::size_of::<RAWINPUTHEADER>() as u32,
                        )
                    };
                    if copied != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE {
                        let mouse = unsafe { raw.data.mouse };
                        if (mouse.usFlags & MOUSE_MOVE_ABSOLUTE) == 0
                            && (mouse.lLastX != 0 || mouse.lLastY != 0)
                        {
                            emit_split_raw_delta(mouse.lLastX, mouse.lLastY, &*slot.on_delta);
                            let _ = recenter_and_clip_hwnd(hwnd);
                        }
                    }
                }
            }
            WM_KILLFOCUS => unsafe {
                let _ = ClipCursor(std::ptr::null());
            },
            WM_ACTIVATE => {
                let state = (wparam & 0xFFFF) as u32;
                if state == WA_INACTIVE {
                    unsafe {
                        let _ = ClipCursor(std::ptr::null());
                    }
                } else {
                    let is_locked = slots()
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&hwnd_key)
                        .is_some_and(|s| s.active.load(Ordering::Acquire));
                    if is_locked {
                        let _ = recenter_and_clip_hwnd(hwnd);
                    }
                }
            }
            WM_NCDESTROY => {
                unregister_slot(hwnd_key);
                unsafe {
                    let _ = ClipCursor(std::ptr::null());
                    let _ = RemoveWindowSubclass(
                        hwnd,
                        Some(raw_input_subclass_proc),
                        CURSOR_LOCK_SUBCLASS_ID,
                    );
                }
            }
            _ => {}
        }
        unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) }
    }
}
