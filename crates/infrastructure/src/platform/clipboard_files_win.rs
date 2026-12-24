//! Windows `CF_HDROP` native clipboard file list read/write implementation (mounted as an internal
//! platform submodule of `clipboard_files`).
//!
//! @author kongweiguang

use std::{ffi::c_void, mem::size_of, path::PathBuf, ptr};

use windows::Win32::{
    Foundation::GetLastError,
    UI::Shell::{DragQueryFileW, HDROP},
};

use super::{
    ClipboardFileFallback, HRESULT_CLIPBRD_E_BAD_DATA, HRESULT_CLIPBRD_E_CANT_OPEN,
    HRESULT_DV_E_DVASPECT, HRESULT_DV_E_FORMATETC, HRESULT_DV_E_LINDEX, HRESULT_DV_E_TYMED,
    HRESULT_RPC_E_CHANGED_MODE, MAX_CLIPBOARD_FILES_COUNT, OleGetDataDisposition,
    classify_ole_getdata_hresult, decide_clipboard_file_fallback,
};
use crate::error::InfraError;

#[path = "clipboard_files_win_probe.rs"]
mod probe;

pub(super) use probe::{
    CLIPBOARD_FILES_PROBE_ARG, enable_windows_service_clipboard_probe,
    is_eligible_for_user_token_probe, run_clipboard_files_probe_child,
    run_probe_pipe_exchange_for_test,
};

const CF_UNICODETEXT_FORMAT: u32 = 13;
const CF_HDROP_FORMAT: u32 = 15;
const GMEM_MOVEABLE_ZERO: u32 = 0x0002 | 0x0040;

const _: () = {
    use windows::Win32::Foundation::{
        CLIPBRD_E_BAD_DATA, CLIPBRD_E_CANT_OPEN, DV_E_DVASPECT, DV_E_FORMATETC, DV_E_LINDEX,
        DV_E_TYMED, RPC_E_CHANGED_MODE,
    };
    assert!(HRESULT_DV_E_FORMATETC == DV_E_FORMATETC.0);
    assert!(HRESULT_DV_E_LINDEX == DV_E_LINDEX.0);
    assert!(HRESULT_DV_E_TYMED == DV_E_TYMED.0);
    assert!(HRESULT_DV_E_DVASPECT == DV_E_DVASPECT.0);
    assert!(HRESULT_CLIPBRD_E_CANT_OPEN == CLIPBRD_E_CANT_OPEN.0);
    assert!(HRESULT_CLIPBRD_E_BAD_DATA == CLIPBRD_E_BAD_DATA.0);
    assert!(HRESULT_RPC_E_CHANGED_MODE == RPC_E_CHANGED_MODE.0);
};

/// Standard 20-byte Win32 `DROPFILES` header (`f_wide = 1` means a UTF-16LE double-NUL list
/// follows).
#[repr(C)]
struct RawDropFilesHeader {
    p_files: u32,
    pt_x: i32,
    pt_y: i32,
    f_nc: i32,
    f_wide: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    /// Opens the Windows system clipboard to read or write data.
    fn OpenClipboard(hwnd_new_owner: isize) -> i32;
    /// Closes the system clipboard previously opened by the current thread.
    fn CloseClipboard() -> i32;
    /// Empties the system clipboard and makes the current thread take ownership.
    fn EmptyClipboard() -> i32;
    /// Non-blocking check of whether the system clipboard contains data in the given format.
    fn IsClipboardFormatAvailable(format: u32) -> i32;
    /// Gets the data handle of the given format in the system clipboard.
    fn GetClipboardData(format: u32) -> isize;
    /// Writes a global memory handle of the given format and hands it over to the system clipboard.
    fn SetClipboardData(format: u32, mem: isize) -> isize;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    /// Allocates a movable global memory block for passing through the clipboard.
    fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    /// Locks a global memory block and returns a read/write raw pointer.
    fn GlobalLock(mem: isize) -> *mut u8;
    /// Unlocks a global memory block.
    fn GlobalUnlock(mem: isize) -> i32;
    /// Frees the global memory block when handing it over to the system clipboard fails.
    fn GlobalFree(mem: isize) -> isize;
}

struct ClipboardOpenGuard;

impl Drop for ClipboardOpenGuard {
    /// Makes sure the clipboard lock is closed when leaving scope, paired with a successful
    /// `OpenClipboard`.
    fn drop(&mut self) {
        // SAFETY: closed in a pair with a successful `OpenClipboard`.
        let _ = unsafe { CloseClipboard() };
    }
}

struct OleInitGuard;

impl Drop for OleInitGuard {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::System::Ole::OleUninitialize();
        }
    }
}

struct OwnedHandle(windows::Win32::Foundation::HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            if let Err(err) = unsafe { windows::Win32::Foundation::CloseHandle(self.0) } {
                tracing::warn!(error = %err, "Could not close a clipboard probe handle");
            }
        }
    }
}

fn current_process_user_sid() -> Option<String> {
    use windows::Win32::{
        Foundation::HANDLE,
        Security::TOKEN_QUERY,
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut raw_token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }.is_err()
        || raw_token.is_invalid()
    {
        return None;
    }
    let _guard = OwnedHandle(raw_token);
    crate::platform::win_user_process::token_user_sid_string_raw(raw_token.0)
}

pub(super) fn read_cf_hdrop() -> Result<Vec<PathBuf>, InfraError> {
    read_cf_hdrop_inner(true)
}

fn extract_paths_from_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    if hdrop.0.is_null() {
        return Vec::new();
    }
    // SAFETY: `0xFFFF_FFFF` queries the number of files in the `HDROP`.
    let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) } as usize;
    let capped = count.min(MAX_CLIPBOARD_FILES_COUNT);
    let mut files = Vec::with_capacity(capped);
    for idx in 0..capped {
        let char_len = unsafe { DragQueryFileW(hdrop, idx as u32, None) } as usize;
        if char_len == 0 {
            continue;
        }
        let mut buf = vec![0u16; char_len + 1];
        let copied = unsafe { DragQueryFileW(hdrop, idx as u32, Some(&mut buf)) } as usize;
        if copied > 0 {
            files.push(PathBuf::from(String::from_utf16_lossy(&buf[..copied])));
        }
    }
    files
}

pub(super) fn read_cf_hdrop_inner(
    allow_user_token_probe: bool,
) -> Result<Vec<PathBuf>, InfraError> {
    let _ = crate::platform::win_session::sync_current_thread_to_active_input_desktop();

    let mut opened = false;
    for attempt in 0..3 {
        if unsafe { OpenClipboard(0) } != 0 {
            opened = true;
            break;
        }
        if attempt < 2 {
            std::thread::yield_now();
        }
    }
    if !opened {
        let win32_err = unsafe { GetLastError().0 };
        return Err(InfraError::Clipboard {
            reason: format!(
                "Could not open the Windows clipboard to read CF_HDROP (Win32 error {win32_err})"
            ),
        });
    }
    let _guard = ClipboardOpenGuard;

    let hdrop_available = unsafe { IsClipboardFormatAvailable(CF_HDROP_FORMAT) } != 0;
    let raw_handle = unsafe { GetClipboardData(CF_HDROP_FORMAT) };
    if raw_handle != 0 {
        return Ok(extract_paths_from_hdrop(HDROP(raw_handle as *mut c_void)));
    }

    let data_object_fmt = ole_data_object_format_id();
    let has_data_object =
        data_object_fmt != 0 && unsafe { IsClipboardFormatAvailable(data_object_fmt) } != 0;
    let has_unicode_text = unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT_FORMAT) } != 0;
    drop(_guard);

    match decide_clipboard_file_fallback(hdrop_available, has_data_object, has_unicode_text) {
        ClipboardFileFallback::Skip => Ok(Vec::new()),
        ClipboardFileFallback::ProbeOrOle { hdrop_available } => {
            if allow_user_token_probe && probe::is_eligible_for_user_token_probe() {
                probe::read_cf_hdrop_via_user_token_probe()
            } else {
                read_cf_hdrop_via_ole(hdrop_available)
            }
        }
    }
}

fn ole_data_object_format_id() -> u32 {
    use std::sync::OnceLock;
    use windows::{Win32::System::DataExchange::RegisterClipboardFormatW, core::PCWSTR};

    static CF_DATA_OBJECT: OnceLock<u32> = OnceLock::new();
    *CF_DATA_OBJECT.get_or_init(|| {
        let wide: Vec<u16> = "DataObject\0".encode_utf16().collect();
        unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
    })
}

fn read_cf_hdrop_via_ole(hdrop_available: bool) -> Result<Vec<PathBuf>, InfraError> {
    use windows::Win32::System::{
        Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
        Ole::{OleGetClipboard, OleInitialize, ReleaseStgMedium},
    };

    if let Err(err) = unsafe { OleInitialize(None) } {
        return Err(InfraError::Clipboard {
            reason: format!(
                "OleInitialize failed to set up the clipboard COM apartment (HRESULT=0x{:08X}): {err}",
                err.code().0 as u32
            ),
        });
    }
    let _ole_guard = OleInitGuard;

    let data_obj = unsafe { OleGetClipboard() }.map_err(|err| InfraError::Clipboard {
        reason: format!(
            "OleGetClipboard failed (HRESULT=0x{:08X}): {err}",
            err.code().0 as u32
        ),
    })?;
    let fmt = FORMATETC {
        cfFormat: CF_HDROP_FORMAT as u16,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut medium = match unsafe { data_obj.GetData(&fmt) } {
        Ok(m) => m,
        Err(err) => {
            let hr_code = err.code().0;
            return match classify_ole_getdata_hresult(hr_code, hdrop_available) {
                OleGetDataDisposition::EmptyConfirmed => Ok(Vec::new()),
                OleGetDataDisposition::RetryableError { hr_code } => Err(InfraError::Clipboard {
                    reason: format!(
                        "IDataObject::GetData(CF_HDROP) failed (HRESULT=0x{:08X}, hdrop_available={hdrop_available}): {err}",
                        hr_code as u32
                    ),
                }),
            };
        }
    };
    if (medium.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
        let tymed = medium.tymed;
        unsafe {
            ReleaseStgMedium(&mut medium);
        }
        return Err(InfraError::Clipboard {
            reason: format!(
                "IDataObject::GetData(CF_HDROP) returned an unexpected medium tymed=0x{tymed:08X} (expected TYMED_HGLOBAL)"
            ),
        });
    }
    let files = extract_paths_from_hdrop(unsafe { HDROP(medium.u.hGlobal.0) });
    unsafe {
        ReleaseStgMedium(&mut medium);
    }
    Ok(files)
}

/// Writes a local file path list into the Windows system clipboard `CF_HDROP` as a UTF-16LE
/// `DROPFILES` struct.
pub(super) fn write_cf_hdrop(paths: &[PathBuf]) -> Result<(), InfraError> {
    let _ = crate::platform::win_session::sync_current_thread_to_active_input_desktop();
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        let s = p.to_string_lossy();
        if s.contains('\0') {
            return Err(InfraError::Clipboard {
                reason: "Clipboard file paths cannot contain embedded NUL characters".to_owned(),
            });
        }
        wide_list.extend(s.encode_utf16());
        wide_list.push(0);
    }
    wide_list.push(0);

    let header_size = size_of::<RawDropFilesHeader>();
    let payload_bytes = wide_list.len() * size_of::<u16>();
    let total_bytes = header_size + payload_bytes;

    // SAFETY: allocates movable global memory for `SetClipboardData` to hand over to the system.
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE_ZERO, total_bytes) };
    if hmem == 0 {
        return Err(InfraError::Clipboard {
            reason: "Failed to allocate CF_HDROP global memory".to_owned(),
        });
    }
    let ptr_mem = unsafe { GlobalLock(hmem) };
    if ptr_mem.is_null() {
        let _ = unsafe { GlobalFree(hmem) };
        return Err(InfraError::Clipboard {
            reason: "Failed to lock CF_HDROP global memory".to_owned(),
        });
    }

    // SAFETY: `total_bytes` exactly holds the 20-byte `RawDropFilesHeader` and the double-NUL wide
    // character array.
    unsafe {
        let header = RawDropFilesHeader {
            p_files: header_size as u32,
            pt_x: 0,
            pt_y: 0,
            f_nc: 0,
            f_wide: 1,
        };
        ptr::write_unaligned(ptr_mem.cast::<RawDropFilesHeader>(), header);
        ptr::copy_nonoverlapping(
            wide_list.as_ptr().cast::<u8>(),
            ptr_mem.add(header_size),
            payload_bytes,
        );
        let _ = GlobalUnlock(hmem);
    }

    if unsafe { OpenClipboard(0) } == 0 {
        let _ = unsafe { GlobalFree(hmem) };
        return Err(InfraError::Clipboard {
            reason: "Failed to open the Windows clipboard to write CF_HDROP".to_owned(),
        });
    }
    let _guard = ClipboardOpenGuard;
    let _ = unsafe { EmptyClipboard() };
    // SAFETY: after `SetClipboardData` succeeds ownership of `hmem` belongs to the Windows
    // clipboard, and on failure this function calls `GlobalFree`.
    if unsafe { SetClipboardData(CF_HDROP_FORMAT, hmem) } == 0 {
        let _ = unsafe { GlobalFree(hmem) };
        return Err(InfraError::Clipboard {
            reason: "SetClipboardData(CF_HDROP) failed".to_owned(),
        });
    }
    Ok(())
}
