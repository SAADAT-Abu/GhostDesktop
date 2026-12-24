//! @author kongweiguang

#![cfg(target_os = "macos")]

use std::{
    collections::HashMap,
    ffi::{c_char, c_void},
    mem, ptr,
    sync::{Mutex, OnceLock},
};

use ghostdesk_domain::SessionId;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const NS_NORMAL_WINDOW_LEVEL: isize = 0;
const NS_FLOATING_WINDOW_LEVEL: isize = 3;
const NS_WINDOW_SHARING_READ_ONLY: usize = 1;
const NS_COLLECTION_BEHAVIOR_OVERLAY: usize = (1 << 0) | (1 << 4) | (1 << 8);

const MINI_WINDOW_WIDTH: f64 = 520.0;
const MINI_WINDOW_HEIGHT: f64 = 340.0;
const MINI_WINDOW_MARGIN: f64 = 24.0;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct NsPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct NsSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct NsRect {
    origin: NsPoint,
    size: NsSize,
}

type WindowRectKey = (SessionId, Option<u16>);

static SAVED_MAC_MINI_RECTS: OnceLock<Mutex<HashMap<WindowRectKey, NsRect>>> = OnceLock::new();

fn saved_mac_mini_rects() -> &'static Mutex<HashMap<WindowRectKey, NsRect>> {
    SAVED_MAC_MINI_RECTS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[link(name = "objc")]
unsafe extern "C" {
    #[link_name = "objc_getClass"]
    fn objc_get_class(name: *const c_char) -> *mut c_void;
    #[link_name = "sel_registerName"]
    fn sel_register_name(name: *const c_char) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn objc_msg_send();
    #[cfg(target_arch = "x86_64")]
    #[link_name = "objc_msgSend_stret"]
    fn objc_msg_send_stret();
}

#[link(name = "System")]
unsafe extern "C" {
    static mut _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

struct DeferredMacWindowFrame {
    ns_win: *mut c_void,
    rect: NsRect,
}

extern "C" fn apply_deferred_mac_window_frame(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` came from `Box::into_raw` in `set_mini_mode`, and `ns_win` was retained to
    // match.
    unsafe {
        let task = Box::from_raw(ctx.cast::<DeferredMacWindowFrame>());
        type MsgBool = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8;
        type MsgSetFrame = unsafe extern "C" fn(*mut c_void, *mut c_void, NsRect, u8, u8);
        type MsgVoid = unsafe extern "C" fn(*mut c_void, *mut c_void);

        let send_ptr = objc_msg_send as *const ();
        let msg_bool = mem::transmute::<*const (), MsgBool>(send_ptr);
        let msg_set_frame = mem::transmute::<*const (), MsgSetFrame>(send_ptr);
        let msg_void = mem::transmute::<*const (), MsgVoid>(send_ptr);

        let sel_is_visible = sel_register_name(c"isVisible".as_ptr());
        let sel_set_frame = sel_register_name(c"setFrame:display:animate:".as_ptr());
        let sel_release = sel_register_name(c"release".as_ptr());

        if msg_bool(task.ns_win, sel_is_visible) != 0 {
            msg_set_frame(task.ns_win, sel_set_frame, task.rect, 1, 0);
        }
        msg_void(task.ns_win, sel_release);
    }
}

unsafe fn ns_window_from_view(ns_view: *mut c_void) -> Option<*mut c_void> {
    if ns_view.is_null() {
        return None;
    }
    type Msg0Ptr = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    let msg = unsafe { mem::transmute::<*const (), Msg0Ptr>(objc_msg_send as *const ()) };
    let sel_window = unsafe { sel_register_name(c"window".as_ptr()) };
    let win = unsafe { msg(ns_view, sel_window) };
    if win.is_null() { None } else { Some(win) }
}

fn resolve_ns_window_from_gpui(window: &gpui_kit::Window) -> Option<*mut c_void> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    // SAFETY: `appkit.ns_view` is the live AppKit view of the GPUI window.
    unsafe { ns_window_from_view(appkit.ns_view.as_ptr()) }
}

unsafe fn query_ns_rect(obj: *mut c_void, sel_name: &'static std::ffi::CStr) -> NsRect {
    let sel = unsafe { sel_register_name(sel_name.as_ptr()) };
    #[cfg(target_arch = "aarch64")]
    {
        type MsgRect = unsafe extern "C" fn(*mut c_void, *mut c_void) -> NsRect;
        let msg = unsafe { mem::transmute::<*const (), MsgRect>(objc_msg_send as *const ()) };
        unsafe { msg(obj, sel) }
    }
    #[cfg(target_arch = "x86_64")]
    {
        type MsgRectStret = unsafe extern "C" fn(*mut NsRect, *mut c_void, *mut c_void);
        let msg =
            unsafe { mem::transmute::<*const (), MsgRectStret>(objc_msg_send_stret as *const ()) };
        let mut out = NsRect {
            origin: NsPoint { x: 0.0, y: 0.0 },
            size: NsSize {
                width: 0.0,
                height: 0.0,
            },
        };
        unsafe { msg(&mut out, obj, sel) };
        out
    }
}

pub(crate) fn set_always_on_top(ns_view: Option<usize>, enabled: bool) -> Result<(), String> {
    let Some(view_addr) = ns_view.filter(|&v| v != 0) else {
        return Err(
            "Could not get the macOS session window handle. Please focus that session window first"
                .to_owned(),
        );
    };
    // SAFETY: `view_addr` is the AppKit `NSView*` taken from the GPUI `Window` when the session
    // opened.
    unsafe {
        let Some(ns_win) = ns_window_from_view(view_addr as *mut c_void) else {
            return Err("The current macOS session window is closed".to_owned());
        };
        type MsgSetLevel = unsafe extern "C" fn(*mut c_void, *mut c_void, isize);
        let msg = mem::transmute::<*const (), MsgSetLevel>(objc_msg_send as *const ());
        let sel = sel_register_name(c"setLevel:".as_ptr());
        let level = if enabled {
            NS_FLOATING_WINDOW_LEVEL
        } else {
            NS_NORMAL_WINDOW_LEVEL
        };
        msg(ns_win, sel, level);
    }
    Ok(())
}

pub(crate) fn set_opacity(ns_view: Option<usize>, opacity: f32) -> Result<(), String> {
    let Some(view_addr) = ns_view.filter(|&v| v != 0) else {
        return Err(
            "Could not get the macOS session window handle. Please focus that session window first"
                .to_owned(),
        );
    };
    let clamped = f64::from(opacity.clamp(0.30, 1.0));
    // SAFETY: `view_addr` is a valid AppKit `NSView*`; `setAlphaValue:` takes a `CGFloat` (`f64` on
    // 64-bit).
    unsafe {
        let Some(ns_win) = ns_window_from_view(view_addr as *mut c_void) else {
            return Err("The current macOS session window is closed".to_owned());
        };
        type MsgSetAlpha = unsafe extern "C" fn(*mut c_void, *mut c_void, f64);
        let msg = mem::transmute::<*const (), MsgSetAlpha>(objc_msg_send as *const ());
        let sel = sel_register_name(c"setAlphaValue:".as_ptr());
        msg(ns_win, sel, clamped);
    }
    Ok(())
}

pub(crate) fn set_mini_mode(
    session_id: SessionId,
    secondary_display_id: Option<u16>,
    ns_view: Option<usize>,
    enabled: bool,
) -> Result<(), String> {
    let Some(view_addr) = ns_view.filter(|&v| v != 0) else {
        return Err(
            "Could not get the macOS session window handle. Please focus that session window first"
                .to_owned(),
        );
    };
    let key = (session_id, secondary_display_id);
    // SAFETY: Reads and writes the window `frame` and `level` through AppKit on the main thread
    // only.
    unsafe {
        let Some(ns_win) = ns_window_from_view(view_addr as *mut c_void) else {
            return Err("The current macOS session window is closed".to_owned());
        };
        type Msg0Ptr = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
        type MsgSetLevel = unsafe extern "C" fn(*mut c_void, *mut c_void, isize);

        let send_ptr = objc_msg_send as *const ();
        let msg_ptr = mem::transmute::<*const (), Msg0Ptr>(send_ptr);
        let msg_set_level = mem::transmute::<*const (), MsgSetLevel>(send_ptr);
        let sel_screen = sel_register_name(c"screen".as_ptr());
        let sel_set_level = sel_register_name(c"setLevel:".as_ptr());
        let sel_retain = sel_register_name(c"retain".as_ptr());

        let (target_level, target_rect) = if enabled {
            let current_frame = query_ns_rect(ns_win, c"frame");
            let mut guard = saved_mac_mini_rects()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.entry(key).or_insert(current_frame);
            drop(guard);

            let screen = msg_ptr(ns_win, sel_screen);
            let rect = if !screen.is_null() {
                let visible = query_ns_rect(screen, c"visibleFrame");
                let x = (visible.origin.x + visible.size.width
                    - MINI_WINDOW_WIDTH
                    - MINI_WINDOW_MARGIN)
                    .max(visible.origin.x + 8.0);
                let y = (visible.origin.y + visible.size.height
                    - MINI_WINDOW_HEIGHT
                    - MINI_WINDOW_MARGIN)
                    .max(visible.origin.y + 8.0);
                NsRect {
                    origin: NsPoint { x, y },
                    size: NsSize {
                        width: MINI_WINDOW_WIDTH,
                        height: MINI_WINDOW_HEIGHT,
                    },
                }
            } else {
                NsRect {
                    origin: current_frame.origin,
                    size: NsSize {
                        width: MINI_WINDOW_WIDTH,
                        height: MINI_WINDOW_HEIGHT,
                    },
                }
            };
            (NS_FLOATING_WINDOW_LEVEL, Some(rect))
        } else {
            let restored = saved_mac_mini_rects()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            (NS_NORMAL_WINDOW_LEVEL, restored)
        };

        msg_set_level(ns_win, sel_set_level, target_level);

        if let Some(rect) = target_rect {
            let _ = msg_ptr(ns_win, sel_retain);
            let task = Box::into_raw(Box::new(DeferredMacWindowFrame { ns_win, rect }));
            dispatch_async_f(
                &raw mut _dispatch_main_q,
                task.cast(),
                apply_deferred_mac_window_frame,
            );
        }
    }
    Ok(())
}

pub(crate) fn hide_console_window(window: &gpui_kit::Window) -> bool {
    let Some(ns_win) = resolve_ns_window_from_gpui(window) else {
        return false;
    };
    // SAFETY: `ns_win` is the live `NSWindow*` of the main console.
    unsafe {
        type MsgOrder = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
        let msg = mem::transmute::<*const (), MsgOrder>(objc_msg_send as *const ());
        let sel = sel_register_name(c"orderOut:".as_ptr());
        msg(ns_win, sel, ptr::null_mut());
    }
    true
}

pub(crate) fn restore_console_window(window: &gpui_kit::Window) -> bool {
    let Some(ns_win) = resolve_ns_window_from_gpui(window) else {
        return false;
    };
    // SAFETY: `ns_win` is the live `NSWindow*` of the main console.
    unsafe {
        type MsgOrder = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
        let msg = mem::transmute::<*const (), MsgOrder>(objc_msg_send as *const ());
        let sel = sel_register_name(c"makeKeyAndOrderFront:".as_ptr());
        msg(ns_win, sel, ptr::null_mut());
    }
    true
}

pub(crate) fn configure_controlled_banner(window: &gpui_kit::Window) -> bool {
    let Some(ns_win) = resolve_ns_window_from_gpui(window) else {
        return false;
    };
    // SAFETY: `ns_win` is the `NSWindow*` of the being-controlled banner; sets sharing, floating
    // level and Spaces behaviour.
    unsafe {
        type MsgUsize = unsafe extern "C" fn(*mut c_void, *mut c_void, usize);
        type MsgIsize = unsafe extern "C" fn(*mut c_void, *mut c_void, isize);
        let send_ptr = objc_msg_send as *const ();
        let msg_usize = mem::transmute::<*const (), MsgUsize>(send_ptr);
        let msg_isize = mem::transmute::<*const (), MsgIsize>(send_ptr);

        let sel_sharing = sel_register_name(c"setSharingType:".as_ptr());
        let sel_level = sel_register_name(c"setLevel:".as_ptr());
        let sel_behavior = sel_register_name(c"setCollectionBehavior:".as_ptr());

        msg_usize(ns_win, sel_sharing, NS_WINDOW_SHARING_READ_ONLY);
        msg_isize(ns_win, sel_level, NS_FLOATING_WINDOW_LEVEL);
        msg_usize(ns_win, sel_behavior, NS_COLLECTION_BEHAVIOR_OVERLAY);
    }
    true
}

pub(crate) fn position_controlled_banner_initial(window: &gpui_kit::Window) -> bool {
    let Some(ns_win) = resolve_ns_window_from_gpui(window) else {
        return false;
    };
    unsafe {
        type Msg0Ptr = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
        type MsgSetFrame = unsafe extern "C" fn(*mut c_void, *mut c_void, NsRect, u8, u8);

        let send_ptr = objc_msg_send as *const ();
        let msg_ptr = mem::transmute::<*const (), Msg0Ptr>(send_ptr);
        let msg_set_frame = mem::transmute::<*const (), MsgSetFrame>(send_ptr);

        let sel_screen = sel_register_name(c"screen".as_ptr());
        let mut screen = msg_ptr(ns_win, sel_screen);
        if screen.is_null() {
            let ns_screen_class = objc_get_class(c"NSScreen".as_ptr());
            if !ns_screen_class.is_null() {
                let sel_main_screen = sel_register_name(c"mainScreen".as_ptr());
                screen = msg_ptr(ns_screen_class, sel_main_screen);
            }
        }
        if screen.is_null() {
            return false;
        }

        let visible = query_ns_rect(screen, c"visibleFrame");
        let current_frame = query_ns_rect(ns_win, c"frame");
        if !visible.origin.x.is_finite()
            || !visible.origin.y.is_finite()
            || !visible.size.width.is_finite()
            || !visible.size.height.is_finite()
            || !current_frame.size.width.is_finite()
            || !current_frame.size.height.is_finite()
            || visible.size.width <= 0.0
            || visible.size.height <= 0.0
            || current_frame.size.width <= 0.0
            || current_frame.size.height <= 0.0
        {
            return false;
        }

        let (x, y) = crate::win_window_ops::compute_mac_banner_bottom_center_origin(
            visible.origin.x,
            visible.origin.y,
            visible.size.width,
            visible.size.height,
            current_frame.size.width,
            current_frame.size.height,
            crate::win_window_ops::MAC_BANNER_BOTTOM_MARGIN_PT,
        );
        let target_frame = NsRect {
            origin: NsPoint { x, y },
            size: current_frame.size,
        };
        let sel_set_frame = sel_register_name(c"setFrame:display:animate:".as_ptr());
        msg_set_frame(ns_win, sel_set_frame, target_frame, 1, 0);
    }
    true
}
