//! @author kongweiguang

#![cfg(windows)]

use std::{
    cell::{Cell, RefCell},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use ghostdesk_application::ports::media::GHOSTDESK_INJECTED_EXTRA_INFO;
use ghostdesk_desktop::win_window_ops::{
    apply_host_controlled_banner_layout, configure_host_controlled_banner_native_window,
    host_controlled_banner_tagged_consumed_count,
    host_controlled_banner_tagged_consumption_snapshot, is_host_controlled_banner_input_installed,
    position_host_controlled_banner_initial, reset_host_controlled_banner_avoidance,
    show_host_controlled_banner_no_activate, take_host_controlled_banner_action_authorization,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
            GetCursorPos, GetForegroundWindow, GetMessageExtraInfo, GetMessageW,
            GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, HTCAPTION, HTCLIENT,
            IsWindowVisible, MA_NOACTIVATE, MA_NOACTIVATEANDEAT, MSG, PM_NOREMOVE, PeekMessageW,
            RegisterClassExW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursorPos,
            SetMessageExtraInfo, SetWindowDisplayAffinity, SetWindowPos, TranslateMessage,
            WA_INACTIVE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_ACTIVATE, WM_CANCELMODE,
            WM_CAPTURECHANGED, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCMBUTTONDOWN,
            WM_NCMBUTTONUP, WM_NCMOUSEMOVE, WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_NCXBUTTONDOWN,
            WM_NCXBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
            WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, WindowFromPoint,
        },
    },
};

static WIN32_TEST_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static BASE_LOG: RefCell<Vec<(u32, usize)>> = const { RefCell::new(Vec::new()) };
    static CONSUME_AUTH_ON_UP: Cell<bool> = const { Cell::new(true) };
    static UP_AUTH_CONSUMPTIONS: RefCell<Vec<(bool, bool)>> = const { RefCell::new(Vec::new()) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn test_class_name() -> &'static [u16] {
    static CLASS_NAME: OnceLock<Vec<u16>> = OnceLock::new();
    CLASS_NAME.get_or_init(|| wide("GhostDeskControlledBannerWin32Test"))
}

fn ensure_test_class() -> *mut core::ffi::c_void {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        let wndclass = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(test_window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: test_class_name().as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        // SAFETY: wndclass is fully initialized, and a static OnceLock holds the class name.
        assert_ne!(
            unsafe { RegisterClassExW(&wndclass) },
            0,
            "failed to register test window class"
        );
    });
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

unsafe extern "system" fn test_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: GetMessageExtraInfo only reads the extra info of the current message.
    let extra = unsafe { GetMessageExtraInfo() } as usize;
    BASE_LOG.with(|log| log.borrow_mut().push((msg, extra)));
    match msg {
        WM_LBUTTONDOWN => {
            // SAFETY: The test window is valid; mimics GPUI's capture to cover the synchronous
            // WM_CAPTURECHANGED race.
            unsafe { SetCapture(hwnd) };
            0
        }
        WM_LBUTTONUP => {
            // SAFETY: Releases the test window's capture first, as GPUI's handle_mouse_up_msg does,
            // then runs on_click.
            unsafe {
                let _ = ReleaseCapture();
            }
            if CONSUME_AUTH_ON_UP.with(Cell::get) {
                let first = take_host_controlled_banner_action_authorization(hwnd as isize);
                let second = take_host_controlled_banner_action_authorization(hwnd as isize);
                UP_AUTH_CONSUMPTIONS.with(|log| log.borrow_mut().push((first, second)));
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn clear_base_log() {
    BASE_LOG.with(|log| log.borrow_mut().clear());
    UP_AUTH_CONSUMPTIONS.with(|log| log.borrow_mut().clear());
}

fn set_click_consumes_authorization(enabled: bool) {
    CONSUME_AUTH_ON_UP.with(|flag| flag.set(enabled));
}

fn take_up_auth_consumptions() -> Vec<(bool, bool)> {
    UP_AUTH_CONSUMPTIONS.with(|log| std::mem::take(&mut *log.borrow_mut()))
}

fn base_log() -> Vec<(u32, usize)> {
    BASE_LOG.with(|log| log.borrow().clone())
}

fn base_log_contains(msg: u32) -> bool {
    base_log().iter().any(|(seen, _)| *seen == msg)
}

struct TestWindow(HWND);

impl TestWindow {
    fn create(visible: bool, exstyle: u32, x: i32, y: i32, width: i32, height: i32) -> Self {
        let hinstance = ensure_test_class();
        let title = wide("ghostdesk-controlled-banner-win32-test");
        let style = WS_POPUP | if visible { WS_VISIBLE } else { 0 };
        // SAFETY: The class is registered, strings are alive, parent and menu are null; creates a
        // test window in this process.
        let hwnd = unsafe {
            CreateWindowExW(
                exstyle,
                test_class_name().as_ptr(),
                title.as_ptr(),
                style,
                x,
                y,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "failed to create test window");
        Self(hwnd)
    }

    fn raw(&self) -> isize {
        self.0 as isize
    }

    fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: Destroys only this test's window; WM_NCDESTROY lets the subclass clean up.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn send_with_extra(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, extra: usize) -> LRESULT {
    // SAFETY: SetMessageExtraInfo sets this thread's extra info; SendMessageW calls our own window
    // procedure synchronously.
    unsafe {
        let previous = SetMessageExtraInfo(extra as LPARAM);
        let result = SendMessageW(hwnd, msg, wparam, lparam);
        SetMessageExtraInfo(previous);
        result
    }
}

fn send_local(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    send_with_extra(hwnd, msg, wparam, lparam, 0)
}

fn send_tagged(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    send_with_extra(hwnd, msg, wparam, lparam, GHOSTDESK_INJECTED_EXTRA_INFO)
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: hwnd is valid; GetWindowRect writes only the local rectangle.
    assert_ne!(unsafe { GetWindowRect(hwnd, &mut rect) }, 0);
    rect
}

fn expected_initial_rect(hwnd: HWND) -> RECT {
    // SAFETY: Read-only query of the work area, window DPI and DPI scaling.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        assert!(GetMonitorInfoW(monitor, &mut info) != 0);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = f64::from(dpi) / 96.0;
        let width = (f64::from(ghostdesk_ui::BANNER_WIDTH_DIP) * scale).round() as i32;
        let height = (44.0 * scale).round() as i32;
        let margin = (16.0 * scale).round() as i32;
        let work_width = info.rcWork.right - info.rcWork.left;
        let work_height = info.rcWork.bottom - info.rcWork.top;
        let width = width.min(work_width);
        let height = height.min(work_height);
        let left = info.rcWork.left + ((work_width - width) / 2).max(0);
        let top = (info.rcWork.bottom - margin - height).max(info.rcWork.top);
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }
}

fn client_lparam(x: i32, y: i32) -> LPARAM {
    ((y as isize) << 16) | ((x as isize) & 0xFFFF)
}

fn pump_once() -> bool {
    let mut processed = false;
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: PeekMessage checks the queue first, then GetMessage takes the message and dispatches
    // it to our window procedure.
    unsafe {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) != 0 {
            if GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            processed = true;
        }
    }
    processed
}

fn pump_for(duration: Duration) {
    let start = Instant::now();
    while start.elapsed() < duration {
        pump_once();
        std::thread::sleep(Duration::from_millis(4));
    }
    pump_once();
}

fn pump_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        pump_once();
        if predicate() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

#[path = "suites/controlled_banner_win32_cases.rs"]
mod cases;
#[path = "suites/controlled_banner_win32_sendinput.rs"]
mod sendinput_cases;
