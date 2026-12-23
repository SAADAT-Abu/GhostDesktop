//! @author kongweiguang

#[cfg(windows)]
mod com_box;
#[cfg(windows)]
mod ole_async_cap;
#[cfg(windows)]
mod ole_data_object;
#[cfg(windows)]
mod ole_medium;
#[cfg(windows)]
mod ole_stream;
mod sta_drag;

use std::{
    marker::PhantomData,
    sync::{Arc, atomic::AtomicBool},
};

#[cfg(windows)]
pub use ole_data_object::{
    clipboard_format_virtual_origin, create_virtual_file_clipboard_data_object,
    create_virtual_file_data_object, system_clipboard_has_win_virtual_origin,
};
#[cfg(windows)]
pub use ole_stream::{create_virtual_file_stream, create_virtual_file_stream_with_cancel};
pub use sta_drag::{
    DragOutCompleteCallback, VirtualFileDragHandle, current_os_thread_id,
    spawn_virtual_file_drag_out, spawn_virtual_file_drag_with_runner,
};

#[cfg(windows)]
use crate::platform::virtual_file_source::{
    VirtualClipboardWriteGuard, record_virtual_clipboard_sequence,
};
use crate::{
    error::InfraError,
    platform::virtual_file_source::{
        MAX_VIRTUAL_FILE_NAME_UTF16_UNITS, VirtualFileChunkSource, VirtualFileDescriptor,
        VirtualFileError, is_own_virtual_clipboard_sequence, is_placing_virtual_clipboard,
    },
};

const WINDOWS_TO_UNIX_EPOCH_SECS: u64 = 11_644_473_600;
const FILETIME_TICKS_PER_SEC: u64 = 10_000_000;

pub const WIN32_FILE_DESCRIPTOR_NAME_LEN: usize = 260;
pub const HRESULT_E_ABORT_CODE: i32 = 0x8000_4004_u32 as i32;
pub const HRESULT_STG_E_INVALIDFUNCTION_CODE: i32 = 0x8003_0001_u32 as i32;
pub const HRESULT_STG_E_READFAULT_CODE: i32 = 0x8003_001E_u32 as i32;
pub const HRESULT_E_INVALIDARG_CODE: i32 = 0x8007_0057_u32 as i32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualFileDragOutcome {
    DroppedCopy,
    Cancelled,
    Rejected,
}

pub fn system_clipboard_has_virtual_origin_marker() -> bool {
    if is_placing_virtual_clipboard() {
        return true;
    }
    if crate::platform::clipboard_privacy::system_clipboard_change_sequence()
        .is_some_and(is_own_virtual_clipboard_sequence)
    {
        return true;
    }
    #[cfg(windows)]
    {
        if system_clipboard_has_win_virtual_origin() {
            return true;
        }
    }
    false
}

pub fn encode_file_descriptor_utf16(name: &str) -> [u16; WIN32_FILE_DESCRIPTOR_NAME_LEN] {
    let mut buf = [0u16; WIN32_FILE_DESCRIPTOR_NAME_LEN];
    for (slot, unit) in buf
        .iter_mut()
        .take(MAX_VIRTUAL_FILE_NAME_UTF16_UNITS)
        .zip(name.encode_utf16())
    {
        *slot = unit;
    }
    buf
}

pub fn unix_secs_to_win32_filetime(unix_secs: u64) -> (u32, u32) {
    let ticks = unix_secs
        .saturating_add(WINDOWS_TO_UNIX_EPOCH_SECS)
        .saturating_mul(FILETIME_TICKS_PER_SEC);
    (ticks as u32, (ticks >> 32) as u32)
}

pub fn map_virtual_file_error_to_hresult_code(error: &VirtualFileError) -> i32 {
    match error {
        VirtualFileError::Cancelled { .. } => HRESULT_E_ABORT_CODE,
        VirtualFileError::UnsupportedSeek { .. } => HRESULT_STG_E_INVALIDFUNCTION_CODE,
        VirtualFileError::InvalidFileName { .. } | VirtualFileError::InvalidFileIndex { .. } => {
            HRESULT_E_INVALIDARG_CODE
        }
        VirtualFileError::TimedOut { .. }
        | VirtualFileError::Disconnected { .. }
        | VirtualFileError::RemoteIo { .. }
        | VirtualFileError::SizeOverflow { .. }
        | VirtualFileError::UnexpectedEof { .. }
        | VirtualFileError::LocalIo { .. } => HRESULT_STG_E_READFAULT_CODE,
    }
}

#[cfg(windows)]
mod win_sta {
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    use crate::error::InfraError;

    pub(super) struct OleStaGuard;

    impl OleStaGuard {
        pub(super) fn enter() -> Result<Self, InfraError> {
            // SAFETY: Initializes OLE on the STA thread, strictly paired with the uninitialize in
            // `Drop`.
            unsafe { OleInitialize(None) }.map_err(|err| InfraError::Clipboard {
                reason: format!(
                    "Failed to initialize the Windows OLE STA thread (call it on the UI main thread or a dedicated STA thread, not an MTA thread): {err}"
                ),
            })?;
            Ok(Self)
        }
    }

    impl Drop for OleStaGuard {
        fn drop(&mut self) {
            // SAFETY: Strictly paired with `OleInitialize` in `OleStaGuard::enter`.
            unsafe {
                OleUninitialize();
            }
        }
    }
}

pub struct VirtualFileClipboardSession {
    #[cfg(windows)]
    data_object: windows::Win32::System::Com::IDataObject,
    #[cfg(windows)]
    cleared: bool,
    #[cfg(windows)]
    sequence_after_place: Option<u64>,
    #[cfg(windows)]
    _sta_guard: win_sta::OleStaGuard,
    _not_send: PhantomData<*const ()>,
}

impl VirtualFileClipboardSession {
    pub fn clipboard_sequence_after_place(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            self.sequence_after_place
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn is_current(&self) -> bool {
        #[cfg(windows)]
        {
            if self.cleared {
                return false;
            }
            if let (Some(our_seq), Some(cur_seq)) = (
                self.sequence_after_place,
                crate::platform::clipboard_privacy::system_clipboard_change_sequence(),
            ) && our_seq != cur_seq
            {
                return false;
            }
            #[link(name = "ole32")]
            unsafe extern "system" {
                fn OleIsCurrentClipboard(
                    p_data_obj: *mut std::ffi::c_void,
                ) -> windows::core::HRESULT;
            }
            use windows::core::Interface;
            // SAFETY: Queries the OLE clipboard owner on the STA thread that holds `OleStaGuard`;
            // `as_raw()` is a valid COM pointer.
            let hr = unsafe { OleIsCurrentClipboard(self.data_object.as_raw()) };
            hr == windows::Win32::Foundation::S_OK && system_clipboard_has_win_virtual_origin()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn clear(&mut self) -> Result<(), InfraError> {
        #[cfg(windows)]
        {
            if self.cleared {
                return Ok(());
            }
            if self.is_current() {
                let _write_guard = VirtualClipboardWriteGuard::enter();
                // SAFETY: Clears the OLE clipboard only after confirming this object still owns it.
                unsafe { windows::Win32::System::Ole::OleSetClipboard(None) }.map_err(|err| {
                    InfraError::Clipboard {
                        reason: format!(
                            "Failed to clean up the Windows OLE virtual file clipboard: {err}"
                        ),
                    }
                })?;
                if let Some(seq) =
                    crate::platform::clipboard_privacy::system_clipboard_change_sequence()
                {
                    record_virtual_clipboard_sequence(seq);
                }
            }
            self.cleared = true;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(InfraError::Unsupported {
                feature: "win_virtual_file_clipboard",
                reason: "Only Windows supports direct paste through the OLE virtual file clipboard"
                    .to_string(),
            })
        }
    }

    #[cfg(windows)]
    pub fn data_object(&self) -> &windows::Win32::System::Com::IDataObject {
        &self.data_object
    }
}

impl Drop for VirtualFileClipboardSession {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let _ = self.clear();
        }
    }
}

pub fn place_virtual_files_on_clipboard(
    files: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
) -> Result<VirtualFileClipboardSession, InfraError> {
    #[cfg(windows)]
    {
        let sta_guard = win_sta::OleStaGuard::enter()?;
        let data_object = create_virtual_file_clipboard_data_object(files, source)?;
        let _write_guard = VirtualClipboardWriteGuard::enter();
        // SAFETY: `sta_guard` confirms this is an OLE STA thread, and `data_object` is a valid
        // dual-vtable COM object.
        unsafe { windows::Win32::System::Ole::OleSetClipboard(&data_object) }.map_err(|err| {
            InfraError::Clipboard {
                reason: format!("Failed to register virtual files through OleSetClipboard: {err}"),
            }
        })?;

        let sequence_after_place =
            crate::platform::clipboard_privacy::system_clipboard_change_sequence();
        if let Some(seq) = sequence_after_place {
            record_virtual_clipboard_sequence(seq);
        }
        Ok(VirtualFileClipboardSession {
            data_object,
            cleared: false,
            sequence_after_place,
            _sta_guard: sta_guard,
            _not_send: PhantomData,
        })
    }

    #[cfg(not(windows))]
    {
        let _ = (files, source);
        Err(InfraError::Unsupported {
            feature: "win_virtual_file_clipboard",
            reason: "Only Windows supports placing virtual files through OleSetClipboard"
                .to_string(),
        })
    }
}

pub fn begin_virtual_file_drag_out(
    files: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
    cancel_flag: Option<Arc<AtomicBool>>,
) -> Result<VirtualFileDragOutcome, InfraError> {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP},
            System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop},
        };

        let _sta_guard = win_sta::OleStaGuard::enter()?;
        let file_count = files.len();
        let data_object = create_virtual_file_data_object(files, Arc::clone(&source))?;
        let cancelled = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let drop_source = ole_async_cap::create_virtual_file_drop_source(cancelled);
        let mut final_effect = DROPEFFECT_NONE;

        // SAFETY: This thread is in an OLE STA; valid `IDataObject` and `IDropSource` objects start
        // the modal drag loop.
        let hr = unsafe {
            DoDragDrop(
                &data_object,
                &drop_source,
                DROPEFFECT_COPY,
                &mut final_effect as *mut DROPEFFECT,
            )
        };

        if hr == DRAGDROP_S_DROP {
            return Ok(if final_effect != DROPEFFECT_NONE {
                VirtualFileDragOutcome::DroppedCopy
            } else {
                VirtualFileDragOutcome::Rejected
            });
        }
        if hr == DRAGDROP_S_CANCEL {
            for idx in 0..file_count {
                source.cancel(idx);
            }
            return Ok(VirtualFileDragOutcome::Cancelled);
        }

        Err(InfraError::Clipboard {
            reason: format!(
                "Windows DoDragDrop virtual file drag-out failed (HRESULT=0x{:08X})",
                hr.0 as u32
            ),
        })
    }

    #[cfg(not(windows))]
    {
        let _ = (files, source, cancel_flag);
        Err(InfraError::Unsupported {
            feature: "win_virtual_file_drag_out",
            reason: "Only Windows supports DoDragDrop virtual file edge drag-out".to_string(),
        })
    }
}
