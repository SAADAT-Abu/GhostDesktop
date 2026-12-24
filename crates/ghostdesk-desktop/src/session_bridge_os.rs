//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, ThreadId},
};

#[cfg(any(windows, target_os = "macos"))]
use std::sync::atomic::AtomicI32;

use ghostdesk_application::{ControlMessage, SystemControlKind, ports::system::ClipboardPayload};
use ghostdesk_ui::PortForwardRuleView;
use uuid::Uuid;

use super::DesktopSessionBridge;

#[cfg(windows)]
const MAX_SHOW_CURSOR_ITERS: u32 = 64;

pub fn run_show_cursor_visibility_op(
    visible: bool,
    owned_decrements: i32,
    max_iters: u32,
    mut show_cursor: impl FnMut(bool) -> i32,
) -> (i32, bool) {
    if visible {
        if owned_decrements <= 0 {
            return (0, true);
        }
        let mut last_count = 0;
        for _ in 0..owned_decrements {
            last_count = show_cursor(true);
        }
        (owned_decrements, last_count >= 0)
    } else {
        let mut decrements: i32 = 0;
        for _ in 0..max_iters {
            let count = show_cursor(false);
            decrements += 1;
            if count < 0 {
                return (decrements, true);
            }
        }
        for _ in 0..decrements {
            let _ = show_cursor(true);
        }
        (0, false)
    }
}

pub fn run_macos_cursor_depth_op(
    visible: bool,
    current_depth: i32,
    mut hide_fn: impl FnMut() -> i32,
    mut show_fn: impl FnMut() -> i32,
) -> (i32, bool) {
    if visible {
        let mut depth = current_depth.max(0);
        while depth > 0 {
            if show_fn() != 0 {
                return (depth, false);
            }
            depth -= 1;
        }
        (0, true)
    } else if hide_fn() == 0 {
        (current_depth.max(0) + 1, true)
    } else {
        (current_depth.max(0), false)
    }
}

pub(super) static HIDDEN_CURSOR_OWNERS: AtomicUsize = AtomicUsize::new(0);

static OS_CURSOR_HIDDEN_APPLIED: AtomicBool = AtomicBool::new(false);

static OS_CURSOR_HIDE_FAILED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
static WIN_OWNED_HIDE_DELTA: AtomicI32 = AtomicI32::new(0);

#[cfg(target_os = "macos")]
static MAC_HIDE_DEPTH: AtomicI32 = AtomicI32::new(0);

static GUI_THREAD_ID: Mutex<Option<ThreadId>> = Mutex::new(None);

pub fn record_gui_thread() {
    *GUI_THREAD_ID.lock().unwrap_or_else(|p| p.into_inner()) = Some(thread::current().id());
}

pub fn is_gui_thread() -> bool {
    match *GUI_THREAD_ID.lock().unwrap_or_else(|p| p.into_inner()) {
        Some(gui_id) => thread::current().id() == gui_id,
        None => true,
    }
}

pub fn is_real_gui_thread() -> bool {
    (*GUI_THREAD_ID.lock().unwrap_or_else(|p| p.into_inner())) == Some(thread::current().id())
}

pub fn hidden_cursor_owner_count() -> usize {
    HIDDEN_CURSOR_OWNERS.load(Ordering::Acquire)
}

pub fn native_hide_failed() -> bool {
    OS_CURSOR_HIDE_FAILED.load(Ordering::Acquire)
}

pub static LAST_NATIVE_CURSOR_VISIBILITY_RESULT: Mutex<Option<(bool, bool, u64)>> =
    Mutex::new(None);

pub fn record_native_cursor_visibility_result(should_hide: bool, succeeded: bool, sequence: u64) {
    *LAST_NATIVE_CURSOR_VISIBILITY_RESULT
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some((should_hide, succeeded, sequence));
}

pub fn last_native_cursor_visibility_result() -> Option<(bool, bool, u64)> {
    *LAST_NATIVE_CURSOR_VISIBILITY_RESULT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

pub static NATIVE_CURSOR_VISIBILITY_SEQUENCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub fn next_native_cursor_visibility_sequence() -> u64 {
    NATIVE_CURSOR_VISIBILITY_SEQUENCE.fetch_add(1, Ordering::AcqRel) + 1
}

pub fn native_hide_supported() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

pub fn sync_system_cursor_visibility() -> bool {
    let should_hide = HIDDEN_CURSOR_OWNERS.load(Ordering::Acquire) > 0;
    let prev_applied = OS_CURSOR_HIDDEN_APPLIED.load(Ordering::Acquire);
    let succeeded = if prev_applied == should_hide {
        !should_hide || !native_hide_failed()
    } else {
        let confirmed = set_system_cursor_visible(!should_hide);
        if confirmed {
            OS_CURSOR_HIDDEN_APPLIED.store(should_hide, Ordering::Release);
        }
        OS_CURSOR_HIDE_FAILED.store(should_hide && !confirmed, Ordering::Release);
        confirmed
    };
    let sequence = next_native_cursor_visibility_sequence();
    record_native_cursor_visibility_result(should_hide, succeeded, sequence);
    succeeded
}

pub(super) fn decrement_hidden_cursor_owners() -> usize {
    HIDDEN_CURSOR_OWNERS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            Some(current.saturating_sub(1))
        })
        .unwrap_or(0)
}

pub(super) fn control_message_to_system_kind(
    message: &ControlMessage,
) -> Option<SystemControlKind> {
    match message {
        ControlMessage::PrivacyScreen { .. } | ControlMessage::SetPrivacyMode { .. } => {
            Some(SystemControlKind::PrivacyScreen)
        }
        ControlMessage::LockRemoteInput { .. } | ControlMessage::TrackedLockRemoteInput { .. } => {
            Some(SystemControlKind::LockRemoteInput)
        }
        ControlMessage::TrackedSetPrivacyMode { .. } => Some(SystemControlKind::PrivacyScreen),
        ControlMessage::MuteHostAudio { .. } => Some(SystemControlKind::MuteHostAudio),
        ControlMessage::RequestVirtualDisplay { .. }
        | ControlMessage::AttachVirtualDisplay { .. } => Some(SystemControlKind::VirtualDisplay),
        ControlMessage::DetachVirtualDisplay { .. } => {
            Some(SystemControlKind::DetachVirtualDisplay)
        }
        ControlMessage::RestoreDisplays => Some(SystemControlKind::RestoreDisplays),
        ControlMessage::PowerAction(action) => Some(SystemControlKind::PowerAction(*action)),
        ControlMessage::SetMicPassthrough { .. } => Some(SystemControlKind::MicPassthrough),
        ControlMessage::SetVoiceIntercom { .. } => Some(SystemControlKind::VoiceIntercom),
        ControlMessage::SetDisplayMode { .. } => Some(SystemControlKind::DisplayMode),
        ControlMessage::SetDisplayScale { .. } | ControlMessage::SetDisplayDpiScale { .. } => {
            Some(SystemControlKind::DisplayScale)
        }
        ControlMessage::LaunchRemoteApp { .. } => Some(SystemControlKind::LaunchApp),
        ControlMessage::SetHardwareCodec { .. } => Some(SystemControlKind::HardwareCodec),
        ControlMessage::RequestInputElevation => Some(SystemControlKind::EnableHostService),
        _ => None,
    }
}

fn set_system_cursor_visible(visible: bool) -> bool {
    #[cfg(windows)]
    {
        win32_set_cursor_visible(visible)
    }
    #[cfg(target_os = "macos")]
    {
        macos_set_cursor_visible(visible)
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_none() {
            return false;
        }
        x11_set_cursor_visible(visible)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = visible;
        false
    }
}

#[cfg(windows)]
fn win32_set_cursor_visible(visible: bool) -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowCursor(b_show: i32) -> i32;
    }
    // SAFETY: `ShowCursor` is a thread-safe user-mode API that returns the display count after the
    // call.
    let show_cursor = |b_show: bool| unsafe { ShowCursor(i32::from(b_show)) };
    if visible {
        let owned = WIN_OWNED_HIDE_DELTA.swap(0, Ordering::AcqRel);
        let (_, confirmed) =
            run_show_cursor_visibility_op(true, owned, MAX_SHOW_CURSOR_ITERS, show_cursor);
        confirmed
    } else {
        let (decrements, confirmed) =
            run_show_cursor_visibility_op(false, 0, MAX_SHOW_CURSOR_ITERS, show_cursor);
        if confirmed {
            WIN_OWNED_HIDE_DELTA.fetch_add(decrements, Ordering::AcqRel);
        }
        confirmed
    }
}

#[cfg(target_os = "macos")]
fn macos_set_cursor_visible(visible: bool) -> bool {
    const K_CG_NULL_DIRECT_DISPLAY: u32 = 0;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayHideCursor(display: u32) -> i32;
        fn CGDisplayShowCursor(display: u32) -> i32;
    }
    // SAFETY: Returns a `CGError`; 0 means success.
    let hide_fn = || unsafe { CGDisplayHideCursor(K_CG_NULL_DIRECT_DISPLAY) };
    let show_fn = || unsafe { CGDisplayShowCursor(K_CG_NULL_DIRECT_DISPLAY) };
    let current_depth = MAC_HIDE_DEPTH.load(Ordering::Acquire);
    let (new_depth, confirmed) =
        run_macos_cursor_depth_op(visible, current_depth, hide_fn, show_fn);
    MAC_HIDE_DEPTH.store(new_depth, Ordering::Release);
    confirmed
}

#[cfg(target_os = "linux")]
struct X11CursorHideOwner {
    display: *mut std::ffi::c_void,
    root: std::os::raw::c_ulong,
    hidden_active: bool,
    close_display: unsafe extern "C" fn(*mut std::ffi::c_void) -> std::os::raw::c_int,
    sync: unsafe extern "C" fn(*mut std::ffi::c_void, std::os::raw::c_int) -> std::os::raw::c_int,
    show_cursor: unsafe extern "C" fn(*mut std::ffi::c_void, std::os::raw::c_ulong),
    _xlib: libloading::Library,
    _xfixes: libloading::Library,
}

#[cfg(target_os = "linux")]
unsafe impl Send for X11CursorHideOwner {}

#[cfg(target_os = "linux")]
impl X11CursorHideOwner {
    fn release_hide(&mut self) -> bool {
        if !self.hidden_active {
            return true;
        }
        self.hidden_active = false;
        // SAFETY: The connection lives as long as its owner; the function pointers come from
        // symbols checked at construction.
        unsafe {
            (self.show_cursor)(self.display, self.root);
            (self.sync)(self.display, 0);
        }
        true
    }
}

#[cfg(target_os = "linux")]
impl Drop for X11CursorHideOwner {
    fn drop(&mut self) {
        self.release_hide();
        // SAFETY: `display` came from `XOpenDisplay` and is still open.
        unsafe {
            (self.close_display)(self.display);
        }
    }
}

#[cfg(target_os = "linux")]
static X11_CURSOR_OWNER: Mutex<Option<X11CursorHideOwner>> = Mutex::new(None);

#[cfg(target_os = "linux")]
fn x11_set_cursor_visible(visible: bool) -> bool {
    use std::ffi::{c_char, c_int, c_ulong, c_void};

    type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XDefaultRootWindowFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
    type XSyncFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type XQueryExtensionFn = unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *mut c_int,
        *mut c_int,
        *mut c_int,
    ) -> c_int;
    type XFixesQueryExtensionFn =
        unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
    type XFixesQueryVersionFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
    type XFixesHideCursorFn = unsafe extern "C" fn(*mut c_void, c_ulong);
    type XFixesShowCursorFn = unsafe extern "C" fn(*mut c_void, c_ulong);

    let mut guard = X11_CURSOR_OWNER.lock().unwrap_or_else(|p| p.into_inner());

    if visible {
        let Some(mut owner) = guard.take() else {
            return true;
        };
        let released = owner.release_hide();
        drop(owner);
        return released;
    }

    if guard.is_some() {
        return true;
    }

    let Ok(xlib) = (unsafe { libloading::Library::new("libX11.so.6") }) else {
        return false;
    };
    let Ok(xfixes) = (unsafe { libloading::Library::new("libXfixes.so.3") }) else {
        return false;
    };

    let (open_display, close_display, default_root, sync_fn, query_ext) = {
        let (Ok(open_display), Ok(close_display), Ok(default_root), Ok(sync_fn), Ok(query_ext)) = (
            unsafe { xlib.get::<XOpenDisplayFn>(b"XOpenDisplay\0") },
            unsafe { xlib.get::<XCloseDisplayFn>(b"XCloseDisplay\0") },
            unsafe { xlib.get::<XDefaultRootWindowFn>(b"XDefaultRootWindow\0") },
            unsafe { xlib.get::<XSyncFn>(b"XSync\0") },
            unsafe { xlib.get::<XQueryExtensionFn>(b"XQueryExtension\0") },
        ) else {
            return false;
        };
        (
            *open_display,
            *close_display,
            *default_root,
            *sync_fn,
            *query_ext,
        )
    };
    let (fixes_query_ext, fixes_query_version, hide_cursor, show_cursor) = {
        let (Ok(fixes_query_ext), Ok(fixes_query_version), Ok(hide_cursor), Ok(show_cursor)) = (
            unsafe { xfixes.get::<XFixesQueryExtensionFn>(b"XFixesQueryExtension\0") },
            unsafe { xfixes.get::<XFixesQueryVersionFn>(b"XFixesQueryVersion\0") },
            unsafe { xfixes.get::<XFixesHideCursorFn>(b"XFixesHideCursor\0") },
            unsafe { xfixes.get::<XFixesShowCursorFn>(b"XFixesShowCursor\0") },
        ) else {
            return false;
        };
        (
            *fixes_query_ext,
            *fixes_query_version,
            *hide_cursor,
            *show_cursor,
        )
    };

    // SAFETY: These FFI calls run only after the library loaded, with a pointer from XOpenDisplay.
    let dpy = unsafe { open_display(std::ptr::null()) };
    if dpy.is_null() {
        return false;
    }
    let mut opcode: c_int = 0;
    let mut event_base: c_int = 0;
    let mut error_base: c_int = 0;
    let has_fixes = unsafe {
        query_ext(
            dpy,
            c"XFIXES".as_ptr(),
            &mut opcode,
            &mut event_base,
            &mut error_base,
        )
    } != 0
        && unsafe { fixes_query_ext(dpy, &mut event_base, &mut error_base) } != 0;
    if !has_fixes {
        unsafe { close_display(dpy) };
        return false;
    }
    let mut major: c_int = 0;
    let mut minor: c_int = 0;
    if unsafe { fixes_query_version(dpy, &mut major, &mut minor) } == 0 || major < 4 {
        unsafe { close_display(dpy) };
        return false;
    }
    let root = unsafe { default_root(dpy) };
    if root == 0 {
        unsafe { close_display(dpy) };
        return false;
    }
    unsafe {
        hide_cursor(dpy, root);
        sync_fn(dpy, 0);
    }
    *guard = Some(X11CursorHideOwner {
        display: dpy,
        root,
        hidden_active: true,
        close_display,
        sync: sync_fn,
        show_cursor,
        _xlib: xlib,
        _xfixes: xfixes,
    });
    true
}

impl DesktopSessionBridge {
    pub(super) fn session_port_forward_rules_impl(&self) -> Vec<PortForwardRuleView> {
        self.ui_bridge
            .as_ref()
            .map(|b| b.port_forward_rules_for(self.session.effective_device_id()))
            .unwrap_or_default()
    }

    pub(super) fn session_is_local_port_available_impl(&self, local_port: u16) -> bool {
        if let Some(b) = &self.ui_bridge {
            return b.is_local_port_available(local_port);
        }
        local_port >= 1024 && std::net::TcpListener::bind(("127.0.0.1", local_port)).is_ok()
    }

    pub(super) fn session_recommend_available_local_port_impl(&self, preferred: u16) -> u16 {
        if let Some(b) = &self.ui_bridge {
            return b.recommend_available_local_port(preferred);
        }
        let base = if preferred < 1024 {
            preferred.saturating_add(10_000)
        } else {
            preferred
        };
        for offset in 0..=200u16 {
            let candidate = base.saturating_add(offset);
            if candidate >= 1024 && self.session_is_local_port_available_impl(candidate) {
                return candidate;
            }
        }
        18080
    }

    pub(super) fn session_add_port_forward_rule_impl(
        &self,
        name: Option<String>,
        local_port: u16,
        remote_host: String,
        remote_port: u16,
    ) -> Result<PortForwardRuleView, String> {
        let ui = self.ui_bridge.as_ref().ok_or_else(|| {
            "This session does not have the embedded port forwarding management service yet"
                .to_owned()
        })?;
        ui.add_port_forward_rule_named(
            self.session.effective_device_id(),
            name,
            local_port,
            remote_host,
            remote_port,
        )
    }

    pub(super) fn session_toggle_port_forward_rule_impl(
        &self,
        rule_id: Uuid,
        enabled: bool,
    ) -> Result<PortForwardRuleView, String> {
        let ui = self.ui_bridge.as_ref().ok_or_else(|| {
            "This session does not have the embedded port forwarding management service yet"
                .to_owned()
        })?;
        ui.toggle_port_forward_rule(self.session.effective_device_id(), rule_id, enabled)
    }

    pub(super) fn session_remove_port_forward_rule_impl(
        &self,
        rule_id: Uuid,
    ) -> Result<(), String> {
        let ui = self.ui_bridge.as_ref().ok_or_else(|| {
            "This session does not have the embedded port forwarding management service yet"
                .to_owned()
        })?;
        ui.remove_port_forward_rule(rule_id)
    }

    pub(super) fn session_copy_to_clipboard_impl(&self, text: &str) -> Result<(), String> {
        if let Some(b) = &self.ui_bridge {
            return b.copy_to_clipboard(text);
        }
        if let Some(clip) = &self.session.clipboard {
            let clip = Arc::clone(clip);
            let payload = ClipboardPayload::Text(text.to_owned());
            self.session.runtime.spawn(async move {
                let _ = clip.write(&payload).await;
            });
        }
        Ok(())
    }
}

pub fn query_local_wheel_system_scroll_scale() -> ghostdesk_ui::WheelSystemScrollScale {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
        };
        let query_spi = |action: u32| -> Option<u32> {
            let mut value: u32 = 0;
            let ok = unsafe {
                SystemParametersInfoW(action, 0, (&mut value as *mut u32).cast(), 0) != 0
            };
            ok.then_some(value)
        };
        let lines = query_spi(SPI_GETWHEELSCROLLLINES);
        let chars = query_spi(SPI_GETWHEELSCROLLCHARS);
        ghostdesk_ui::WheelSystemScrollScale::from_windows_spi(lines, chars)
    }
    #[cfg(target_os = "linux")]
    {
        ghostdesk_ui::WheelSystemScrollScale::linux_default()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        ghostdesk_ui::WheelSystemScrollScale::identity()
    }
}
