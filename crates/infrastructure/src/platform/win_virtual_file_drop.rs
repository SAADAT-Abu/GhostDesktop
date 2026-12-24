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

pub struct WorkerComSecurityGuard {
    #[cfg(windows)]
    should_uninit: bool,
    _not_send_sync: std::marker::PhantomData<*mut ()>,
}

impl Drop for WorkerComSecurityGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.should_uninit {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
struct OwnedAbsoluteSecurityDescriptor {
    abs_sd_buf: Vec<u8>,
    _dacl_buf: Vec<u8>,
    _sacl_buf: Vec<u8>,
    _owner_buf: Vec<u8>,
    _group_buf: Vec<u8>,
}

#[cfg(windows)]
impl OwnedAbsoluteSecurityDescriptor {
    fn as_ptr(&mut self) -> windows::Win32::Security::PSECURITY_DESCRIPTOR {
        windows::Win32::Security::PSECURITY_DESCRIPTOR(self.abs_sd_buf.as_mut_ptr().cast())
    }
}

#[cfg(windows)]
fn build_worker_com_absolute_sd() -> Result<OwnedAbsoluteSecurityDescriptor, InfraError> {
    use windows::{
        Win32::{
            Foundation::{ERROR_INSUFFICIENT_BUFFER, HLOCAL, LocalFree},
            Security::{
                ACL,
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
                },
                IsValidSecurityDescriptor, MakeAbsoluteSD, PSECURITY_DESCRIPTOR, PSID,
                SECURITY_DESCRIPTOR,
            },
        },
        core::PCWSTR,
    };

    let user_ace = crate::platform::win_session::resolve_active_console_user_identity()
        .map(|(_, sid)| sid)
        .filter(|sid| crate::platform::win_user_process::is_interactive_user_sid(sid))
        .unwrap_or_else(|| "IU".to_owned());
    let sddl = format!("O:SYG:SYD:(A;;0x3;;;SY)(A;;0x3;;;BA)(A;;0x3;;;{user_ace})\0");
    let wide: Vec<u16> = sddl.encode_utf16().collect();
    let mut self_rel_sd = PSECURITY_DESCRIPTOR::default();

    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide.as_ptr()),
            SDDL_REVISION_1,
            &mut self_rel_sd,
            None,
        )
    }
    .map_err(|err| InfraError::Clipboard {
        reason: format!("Could not build the worker COM security descriptor: {err}"),
    })?;

    let mut abs_sd_size = 0u32;
    let mut dacl_size = 0u32;
    let mut sacl_size = 0u32;
    let mut owner_size = 0u32;
    let mut group_size = 0u32;
    let probe_res = unsafe {
        MakeAbsoluteSD(
            self_rel_sd,
            None,
            &mut abs_sd_size,
            None,
            &mut dacl_size,
            None,
            &mut sacl_size,
            None,
            &mut owner_size,
            None,
            &mut group_size,
        )
    };
    if let Err(err) = probe_res
        && err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()
    {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self_rel_sd.0)));
        }
        return Err(InfraError::Clipboard {
            reason: format!(
                "Could not get the buffer size for the absolute COM security descriptor: {err}"
            ),
        });
    }

    let mut abs_sd_buf =
        vec![0u8; abs_sd_size.max(std::mem::size_of::<SECURITY_DESCRIPTOR>() as u32) as usize];
    let mut dacl_buf = vec![0u8; dacl_size as usize];
    let mut sacl_buf = vec![0u8; sacl_size as usize];
    let mut owner_buf = vec![0u8; owner_size as usize];
    let mut group_buf = vec![0u8; group_size as usize];

    let abs_sd_ptr = PSECURITY_DESCRIPTOR(abs_sd_buf.as_mut_ptr().cast());
    let dacl_ptr = (!dacl_buf.is_empty()).then(|| dacl_buf.as_mut_ptr().cast::<ACL>());
    let sacl_ptr = (!sacl_buf.is_empty()).then(|| sacl_buf.as_mut_ptr().cast::<ACL>());
    let owner_ptr = (!owner_buf.is_empty()).then(|| PSID(owner_buf.as_mut_ptr().cast()));
    let group_ptr = (!group_buf.is_empty()).then(|| PSID(group_buf.as_mut_ptr().cast()));

    let make_res = unsafe {
        MakeAbsoluteSD(
            self_rel_sd,
            Some(abs_sd_ptr),
            &mut abs_sd_size,
            dacl_ptr,
            &mut dacl_size,
            sacl_ptr,
            &mut sacl_size,
            owner_ptr,
            &mut owner_size,
            group_ptr,
            &mut group_size,
        )
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(self_rel_sd.0)));
    }
    make_res.map_err(|err| InfraError::Clipboard {
        reason: format!("Could not convert the COM security descriptor to absolute form: {err}"),
    })?;

    if !unsafe { IsValidSecurityDescriptor(abs_sd_ptr) }.as_bool() {
        return Err(InfraError::Clipboard {
            reason:
                "The converted COM security descriptor failed the IsValidSecurityDescriptor check"
                    .to_owned(),
        });
    }

    Ok(OwnedAbsoluteSecurityDescriptor {
        abs_sd_buf,
        _dacl_buf: dacl_buf,
        _sacl_buf: sacl_buf,
        _owner_buf: owner_buf,
        _group_buf: group_buf,
    })
}

#[doc(hidden)]
pub fn validate_worker_com_absolute_security_descriptor() -> Result<(), InfraError> {
    #[cfg(windows)]
    {
        let _ = build_worker_com_absolute_sd()?;
    }
    Ok(())
}

pub fn configure_service_worker_com_security() -> Result<WorkerComSecurityGuard, InfraError> {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::{RPC_E_CHANGED_MODE, RPC_E_TOO_LATE},
            System::Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoInitializeSecurity, CoUninitialize,
                EOAC_NONE, RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IDENTIFY,
            },
        };

        let mut abs_sd = build_worker_com_absolute_sd()?;
        let abs_sd_ptr = abs_sd.as_ptr();

        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_init_ok = if com_hr.is_ok() {
            true
        } else if com_hr == RPC_E_CHANGED_MODE {
            false
        } else {
            return Err(InfraError::Clipboard {
                reason: format!("Could not initialize the worker's COM apartment: {com_hr:?}"),
            });
        };

        let init_res = unsafe {
            CoInitializeSecurity(
                Some(abs_sd_ptr),
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IDENTIFY,
                None,
                EOAC_NONE,
                None,
            )
        };

        match init_res {
            Ok(()) => Ok(WorkerComSecurityGuard {
                should_uninit: com_init_ok,
                _not_send_sync: std::marker::PhantomData,
            }),
            Err(err) if err.code() == RPC_E_TOO_LATE => Ok(WorkerComSecurityGuard {
                should_uninit: com_init_ok,
                _not_send_sync: std::marker::PhantomData,
            }),
            Err(err) => {
                if com_init_ok {
                    unsafe {
                        CoUninitialize();
                    }
                }
                Err(InfraError::Clipboard {
                    reason: format!("Could not set the worker's COM security policy: {err}"),
                })
            }
        }
    }

    #[cfg(not(windows))]
    {
        Ok(WorkerComSecurityGuard {
            _not_send_sync: std::marker::PhantomData,
        })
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
