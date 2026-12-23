//! @author kongweiguang

use std::{
    ffi::{c_char, c_void},
    mem,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::{RawMouseDeltaCallback, emit_split_raw_delta};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGGetLastMouseDelta(delta_x: *mut i32, delta_y: *mut i32);
}

#[link(name = "objc")]
unsafe extern "C" {
    #[link_name = "objc_getClass"]
    fn objc_get_class(name: *const c_char) -> *mut c_void;
    #[link_name = "sel_registerName"]
    fn sel_register_name(name: *const c_char) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn objc_msg_send();
    #[link_name = "objc_autoreleasePoolPush"]
    fn objc_autorelease_pool_push() -> *mut c_void;
    #[link_name = "objc_autoreleasePoolPop"]
    fn objc_autorelease_pool_pop(pool: *mut c_void);
}

fn is_current_process_frontmost() -> bool {
    let self_pid = std::process::id() as i32;
    // SAFETY: `NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier` reads only
    // pointers and a `pid_t`.
    unsafe {
        type Msg0Ptr = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
        type Msg0I32 = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;

        let pool = objc_autorelease_pool_push();
        let send_ptr = objc_msg_send as *const ();
        let msg_ptr = mem::transmute::<*const (), Msg0Ptr>(send_ptr);
        let msg_i32 = mem::transmute::<*const (), Msg0I32>(send_ptr);

        let cls_ws = objc_get_class(c"NSWorkspace".as_ptr());
        let is_front = if cls_ws.is_null() {
            true
        } else {
            let sel_shared = sel_register_name(c"sharedWorkspace".as_ptr());
            let sel_front = sel_register_name(c"frontmostApplication".as_ptr());
            let sel_pid = sel_register_name(c"processIdentifier".as_ptr());
            let ws = msg_ptr(cls_ws, sel_shared);
            let front = if ws.is_null() {
                std::ptr::null_mut()
            } else {
                msg_ptr(ws, sel_front)
            };
            if front.is_null() {
                true
            } else {
                msg_i32(front, sel_pid) == self_pid
            }
        };
        objc_autorelease_pool_pop(pool);
        is_front
    }
}

pub(super) fn activate(
    on_delta: RawMouseDeltaCallback,
    worker_slot: &Mutex<Option<Arc<AtomicBool>>>,
) -> bool {
    let status = unsafe { CGAssociateMouseAndMouseCursorPosition(false) };
    if status != 0 {
        return false;
    }
    let mut flush_x = 0i32;
    let mut flush_y = 0i32;
    unsafe {
        CGGetLastMouseDelta(&mut flush_x, &mut flush_y);
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::clone(&stop);
    let spawned = std::thread::Builder::new()
        .name("ghostdesk-macos-raw-mouse".to_owned())
        .spawn(move || {
            let mut ticks: u32 = 0;
            let mut dissociated = true;
            while !stop_loop.load(Ordering::Acquire) {
                if ticks.is_multiple_of(25) {
                    let frontmost = is_current_process_frontmost();
                    if !frontmost && dissociated {
                        release_association();
                        dissociated = false;
                    } else if frontmost
                        && !dissociated
                        && unsafe { CGAssociateMouseAndMouseCursorPosition(false) } == 0
                    {
                        let mut fx = 0i32;
                        let mut fy = 0i32;
                        unsafe { CGGetLastMouseDelta(&mut fx, &mut fy) };
                        dissociated = true;
                    }
                }
                ticks = ticks.wrapping_add(1);
                if dissociated {
                    let mut dx = 0i32;
                    let mut dy = 0i32;
                    unsafe {
                        CGGetLastMouseDelta(&mut dx, &mut dy);
                    }
                    if dx != 0 || dy != 0 {
                        emit_split_raw_delta(dx, dy, &*on_delta);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if dissociated {
                release_association();
            }
        })
        .is_ok();
    if !spawned {
        release_association();
        return false;
    }
    *worker_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(stop);
    true
}

pub(super) fn release_association() {
    unsafe {
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
    }
}
