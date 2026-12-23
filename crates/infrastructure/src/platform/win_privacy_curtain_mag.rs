//! @author kongweiguang

#![cfg(windows)]

use std::{
    ffi::c_void,
    sync::{Mutex, OnceLock},
};

use windows::Win32::UI::WindowsAndMessaging::{
    SPI_SETCURSORS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

type MagInitFn = unsafe extern "system" fn() -> i32;
type MagShowFn = unsafe extern "system" fn(i32) -> i32;
type MagUninitFn = unsafe extern "system" fn() -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
}

static MAG_CURSOR_SESSION: OnceLock<Mutex<Option<MagSession>>> = OnceLock::new();

struct MagSession {
    module: *mut c_void,
    mag_show: MagShowFn,
    mag_uninit: MagUninitFn,
}

// SAFETY: `MagSession` lives only inside the global `MAG_CURSOR_SESSION` mutex, so access is
// strictly serial.
unsafe impl Send for MagSession {}

impl MagSession {
    fn open() -> Option<Self> {
        let dll: Vec<u16> = "Magnification.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Loads `Magnification.dll` dynamically, to support Windows builds without the
        // magnifier.
        let module = unsafe { LoadLibraryW(dll.as_ptr()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is valid; calls `MagInitialize()` after resolving the exports and frees
        // the library on failure.
        unsafe {
            let init_sym = GetProcAddress(module, c"MagInitialize".as_ptr().cast::<u8>());
            let show_sym = GetProcAddress(module, c"MagShowSystemCursor".as_ptr().cast::<u8>());
            let uninit_sym = GetProcAddress(module, c"MagUninitialize".as_ptr().cast::<u8>());
            if !init_sym.is_null() && !show_sym.is_null() && !uninit_sym.is_null() {
                let mag_init: MagInitFn = std::mem::transmute(init_sym);
                let mag_show: MagShowFn = std::mem::transmute(show_sym);
                let mag_uninit: MagUninitFn = std::mem::transmute(uninit_sym);
                if mag_init() != 0 {
                    return Some(Self {
                        module,
                        mag_show,
                        mag_uninit,
                    });
                }
            }
            let _ = FreeLibrary(module);
        }
        None
    }

    fn show_cursor(&self, show: bool) -> bool {
        // SAFETY: The caller holds the global mutex and `MagInitialize` succeeded, so
        // `MagShowSystemCursor` is safe.
        unsafe { (self.mag_show)(i32::from(show)) != 0 }
    }
}

impl Drop for MagSession {
    fn drop(&mut self) {
        // SAFETY: Built only after `MagInitialize` succeeded and released once under the global
        // mutex.
        unsafe {
            let _ = (self.mag_uninit)();
            let _ = FreeLibrary(self.module);
        }
    }
}

pub(crate) fn set_windows_system_cursor_hidden(hide: bool) -> bool {
    let mut slot = MAG_CURSOR_SESSION
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if hide {
        if slot.is_some() {
            return true;
        }
        let Some(session) = MagSession::open() else {
            return false;
        };
        if session.show_cursor(false) {
            *slot = Some(session);
            true
        } else {
            false
        }
    } else if let Some(session) = slot.as_ref() {
        if session.show_cursor(true) {
            slot.take();
            true
        } else {
            false
        }
    } else {
        true
    }
}

pub(crate) fn force_show_windows_system_cursor() {
    {
        let mut slot = MAG_CURSOR_SESSION
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(session) = slot.as_ref() {
            if session.show_cursor(true) {
                slot.take();
            }
        } else if let Some(session) = MagSession::open() {
            let _ = session.show_cursor(true);
        }
    }
    // SAFETY: Asks the desktop to reload the standard cursors as a second fallback.
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_SETCURSORS,
            0,
            None,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
}
