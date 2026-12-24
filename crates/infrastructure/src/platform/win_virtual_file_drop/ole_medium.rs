//! @author kongweiguang

use std::{
    mem::{ManuallyDrop, size_of},
    ptr,
    sync::OnceLock,
};

use windows::{
    Win32::{
        Foundation::{E_OUTOFMEMORY, FILETIME, GlobalFree},
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
        System::{
            Com::{STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
            DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW},
            Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::DROPEFFECT_COPY,
        },
        UI::Shell::{
            CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, FD_ATTRIBUTES,
            FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME, FILEDESCRIPTORW,
        },
    },
    core::{PCWSTR, Result as WinResult},
};

use super::{encode_file_descriptor_utf16, unix_secs_to_win32_filetime};
use crate::{
    error::InfraError,
    platform::virtual_file_source::{VirtualFileDescriptor, WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT},
};

const ORIGIN_MARKER_MAGIC: &[u8; 8] = b"NNDKVCLP";

static CF_FILE_DESCRIPTOR_W: OnceLock<u16> = OnceLock::new();
static CF_FILE_CONTENTS: OnceLock<u16> = OnceLock::new();
static CF_PREFERRED_DROP_EFFECT: OnceLock<u16> = OnceLock::new();
static CF_VIRTUAL_ORIGIN: OnceLock<u16> = OnceLock::new();

pub(crate) fn clipboard_format_file_descriptor_w() -> Result<u16, InfraError> {
    if let Some(&cached) = CF_FILE_DESCRIPTOR_W.get() {
        return Ok(cached);
    }
    // SAFETY: `CFSTR_FILEDESCRIPTORW` points to a static NUL-terminated UTF-16 constant.
    let id = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) };
    cache_registered_format(id, &CF_FILE_DESCRIPTOR_W, "CFSTR_FILEDESCRIPTORW")
}

pub(crate) fn clipboard_format_file_contents() -> Result<u16, InfraError> {
    if let Some(&cached) = CF_FILE_CONTENTS.get() {
        return Ok(cached);
    }
    // SAFETY: `CFSTR_FILECONTENTS` points to a static NUL-terminated UTF-16 constant.
    let id = unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) };
    cache_registered_format(id, &CF_FILE_CONTENTS, "CFSTR_FILECONTENTS")
}

pub(crate) fn clipboard_format_preferred_drop_effect() -> Result<u16, InfraError> {
    if let Some(&cached) = CF_PREFERRED_DROP_EFFECT.get() {
        return Ok(cached);
    }
    let id = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
    cache_registered_format(id, &CF_PREFERRED_DROP_EFFECT, "CFSTR_PREFERREDDROPEFFECT")
}

pub(crate) fn build_preferred_drop_effect_copy_medium() -> WinResult<STGMEDIUM> {
    let hglobal = unsafe { GlobalAlloc(GHND, size_of::<u32>()) }
        .map_err(|_| windows::core::Error::from(E_OUTOFMEMORY))?;
    let locked = unsafe { GlobalLock(hglobal) }.cast::<u32>();
    if locked.is_null() {
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe {
        ptr::write_unaligned(locked, DROPEFFECT_COPY.0);
        let _ = GlobalUnlock(hglobal);
    }
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

pub fn clipboard_format_virtual_origin() -> Result<u16, InfraError> {
    if let Some(&cached) = CF_VIRTUAL_ORIGIN.get() {
        return Ok(cached);
    }
    let wide: Vec<u16> = WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 slice.
    let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
    cache_registered_format(id, &CF_VIRTUAL_ORIGIN, WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT)
}

pub fn system_clipboard_has_win_virtual_origin() -> bool {
    let Ok(cf) = clipboard_format_virtual_origin() else {
        return false;
    };
    // SAFETY: `IsClipboardFormatAvailable` is a read-only, lock-free query.
    unsafe { IsClipboardFormatAvailable(u32::from(cf)).is_ok() }
}

fn cache_registered_format(
    id: u32,
    slot: &'static OnceLock<u16>,
    label: &str,
) -> Result<u16, InfraError> {
    if id == 0 || id > u32::from(u16::MAX) {
        return Err(InfraError::Clipboard {
            reason: format!("Failed to register the {label} clipboard format (returned {id})"),
        });
    }
    let fmt = id as u16;
    let _ = slot.set(fmt);
    Ok(fmt)
}

pub(crate) fn build_origin_marker_medium() -> WinResult<STGMEDIUM> {
    // SAFETY: Allocates an 8-byte zeroed global block for the marker used to detect our own data.
    let hglobal = unsafe { GlobalAlloc(GHND, ORIGIN_MARKER_MAGIC.len()) }
        .map_err(|_| windows::core::Error::from(E_OUTOFMEMORY))?;
    // SAFETY: Locks the new `hglobal` and copies the 8-byte constant.
    let locked = unsafe { GlobalLock(hglobal) }.cast::<u8>();
    if locked.is_null() {
        // SAFETY: Frees `hglobal` when locking fails.
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return Err(E_OUTOFMEMORY.into());
    }
    // SAFETY: The target is exactly 8 bytes and does not overlap the static constant.
    unsafe {
        ptr::copy_nonoverlapping(
            ORIGIN_MARKER_MAGIC.as_ptr(),
            locked,
            ORIGIN_MARKER_MAGIC.len(),
        );
        let _ = GlobalUnlock(hglobal);
    }
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

pub(crate) fn build_file_group_descriptor_medium(
    files: &[VirtualFileDescriptor],
) -> WinResult<STGMEDIUM> {
    let header_size = size_of::<u32>();
    let item_size = size_of::<FILEDESCRIPTORW>();
    let total_bytes = files
        .len()
        .checked_mul(item_size)
        .and_then(|bytes| bytes.checked_add(header_size))
        .ok_or_else(|| windows::core::Error::from(E_OUTOFMEMORY))?;

    // SAFETY: `GHND` allocates a zeroed, movable global block.
    let hglobal = unsafe { GlobalAlloc(GHND, total_bytes) }
        .map_err(|_| windows::core::Error::from(E_OUTOFMEMORY))?;
    // SAFETY: `hglobal` was just allocated; it is locked to write `FILEGROUPDESCRIPTORW`.
    let locked = unsafe { GlobalLock(hglobal) }.cast::<u8>();
    if locked.is_null() {
        // SAFETY: Frees `hglobal` when locking fails.
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return Err(E_OUTOFMEMORY.into());
    }

    // SAFETY: `locked` has at least `header_size + files.len() * item_size` bytes and is written
    // unaligned as packed(1).
    unsafe {
        ptr::write_unaligned(locked.cast::<u32>(), files.len() as u32);
        let mut cursor = locked.add(header_size);
        for desc in files.iter() {
            let entry = build_win32_file_descriptor(desc);
            ptr::write_unaligned(cursor.cast::<FILEDESCRIPTORW>(), entry);
            cursor = cursor.add(item_size);
        }
        let _ = GlobalUnlock(hglobal);
    }

    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

fn build_win32_file_descriptor(desc: &VirtualFileDescriptor) -> FILEDESCRIPTORW {
    let is_dir = desc.is_directory();
    let mut flags = (FD_PROGRESSUI.0 | FD_ATTRIBUTES.0 | FD_UNICODE.0) as u32;
    if !is_dir {
        flags |= FD_FILESIZE.0 as u32;
    }
    let mut write_time = FILETIME::default();
    if let Some(secs) = desc.modified_unix_secs {
        let (low, high) = unix_secs_to_win32_filetime(secs);
        write_time = FILETIME {
            dwLowDateTime: low,
            dwHighDateTime: high,
        };
        flags |= FD_WRITESTIME.0 as u32;
    }

    FILEDESCRIPTORW {
        dwFlags: flags,
        dwFileAttributes: if is_dir {
            FILE_ATTRIBUTE_DIRECTORY.0
        } else {
            FILE_ATTRIBUTE_NORMAL.0
        },
        ftLastWriteTime: write_time,
        nFileSizeHigh: if is_dir { 0 } else { (desc.size >> 32) as u32 },
        nFileSizeLow: if is_dir { 0 } else { desc.size as u32 },
        cFileName: encode_file_descriptor_utf16(&desc.name),
        ..FILEDESCRIPTORW::default()
    }
}
