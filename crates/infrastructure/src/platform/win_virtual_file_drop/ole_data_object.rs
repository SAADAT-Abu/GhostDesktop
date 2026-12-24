//! @author kongweiguang

use std::{
    mem::ManuallyDrop,
    ptr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

pub use super::ole_medium::{
    clipboard_format_virtual_origin, system_clipboard_has_win_virtual_origin,
};
use super::{
    ole_async_cap::{DualVtableDataObjectBox, VirtualFileFormatEnumerator},
    ole_medium::{
        build_file_group_descriptor_medium, build_origin_marker_medium,
        build_preferred_drop_effect_copy_medium, clipboard_format_file_contents,
        clipboard_format_file_descriptor_w, clipboard_format_preferred_drop_effect,
    },
    ole_stream::create_virtual_file_stream_with_cancel,
};
use windows::{
    Win32::{
        Foundation::{
            DATA_S_SAMEFORMATETC, DV_E_DVASPECT, DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED,
            E_INVALIDARG, E_NOTIMPL, OLE_E_ADVISENOTSUPPORTED, S_OK,
        },
        System::{
            Com::{
                DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject,
                IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0,
                TYMED_HGLOBAL, TYMED_ISTREAM,
            },
            Ole::ReleaseStgMedium,
        },
    },
    core::{BOOL, HRESULT, Ref, Result as WinResult},
};

use crate::{
    error::InfraError,
    platform::virtual_file_source::{
        VirtualFileCancelSignal, VirtualFileChunkSource, VirtualFileDescriptor,
        validate_virtual_file_descriptors,
    },
};

pub(crate) struct VirtualFileDataObject {
    files: Arc<[VirtualFileDescriptor]>,
    source: Arc<dyn VirtualFileChunkSource>,
    cf_descriptor: u16,
    cf_contents: u16,
    cf_preferred_drop_effect: u16,
    cf_origin: u16,
    include_origin_in_enum: bool,
    async_mode: AtomicBool,
    in_operation: AtomicBool,
    active_cancels: Mutex<Vec<Weak<VirtualFileCancelSignal>>>,
}

impl VirtualFileDataObject {
    pub(crate) fn try_new(
        files: Vec<VirtualFileDescriptor>,
        source: Arc<dyn VirtualFileChunkSource>,
        include_origin_in_enum: bool,
    ) -> Result<Self, InfraError> {
        let validated = validate_virtual_file_descriptors(&files)?;
        if validated.len() > i32::MAX as usize {
            return Err(InfraError::invalid_input(
                "files",
                "The virtual file count exceeds the Win32 lindex limit",
            ));
        }
        Ok(Self {
            files: Arc::from(validated),
            source,
            cf_descriptor: clipboard_format_file_descriptor_w()?,
            cf_contents: clipboard_format_file_contents()?,
            cf_preferred_drop_effect: clipboard_format_preferred_drop_effect()?,
            cf_origin: clipboard_format_virtual_origin()?,
            include_origin_in_enum,
            async_mode: AtomicBool::new(true),
            in_operation: AtomicBool::new(false),
            active_cancels: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn async_mode(&self) -> bool {
        self.async_mode.load(Ordering::Acquire)
    }

    pub(crate) fn set_async_mode(&self, enabled: bool) {
        self.async_mode.store(enabled, Ordering::Release);
    }

    pub(crate) fn in_async_operation(&self) -> bool {
        self.in_operation.load(Ordering::Acquire)
    }

    pub(crate) fn set_in_async_operation(&self, active: bool) {
        self.in_operation.store(active, Ordering::Release);
    }

    pub(crate) fn cancel_all_active_streams(&self) {
        let signals: Vec<Arc<VirtualFileCancelSignal>> = {
            let mut guard = self
                .active_cancels
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let upgraded = guard.iter().filter_map(Weak::upgrade).collect();
            guard.clear();
            upgraded
        };
        for sig in signals {
            sig.trigger();
        }
    }

    fn register_stream_cancel(&self, signal: &Arc<VirtualFileCancelSignal>) {
        let mut guard = self
            .active_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.retain(|w| w.strong_count() > 0);
        guard.push(Arc::downgrade(signal));
    }

    fn supported_formats(&self) -> Vec<FORMATETC> {
        let mut list = vec![
            FORMATETC {
                cfFormat: self.cf_descriptor,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
            FORMATETC {
                cfFormat: self.cf_contents,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
        ];
        if self.include_origin_in_enum {
            list.push(FORMATETC {
                cfFormat: self.cf_preferred_drop_effect,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            });
            list.push(FORMATETC {
                cfFormat: self.cf_origin,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            });
        }
        list
    }
}

impl IDataObject_Impl for DualVtableDataObjectBox<VirtualFileDataObject> {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: `pformatetcin` was checked for null.
        let fmt = unsafe { ptr::read(pformatetcin) };
        if fmt.dwAspect != DVASPECT_CONTENT.0 {
            return Err(DV_E_DVASPECT.into());
        }

        if fmt.cfFormat == self.cf_descriptor {
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return build_file_group_descriptor_medium(&self.files);
        }

        if fmt.cfFormat == self.cf_preferred_drop_effect {
            if fmt.lindex != -1 && fmt.lindex != 0 {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return build_preferred_drop_effect_copy_medium();
        }

        if fmt.cfFormat == self.cf_origin {
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return build_origin_marker_medium();
        }

        if fmt.cfFormat == self.cf_contents {
            if (fmt.tymed & (TYMED_ISTREAM.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            if fmt.lindex < 0 || (fmt.lindex as usize) >= self.files.len() {
                return Err(DV_E_LINDEX.into());
            }
            let file_index = fmt.lindex as usize;
            if self.files[file_index].is_directory() {
                return Err(DV_E_LINDEX.into());
            }
            let (stream, cancel_sig) = create_virtual_file_stream_with_cancel(
                file_index,
                self.files[file_index].clone(),
                Arc::clone(&self.source),
            );
            self.register_stream_cancel(&cancel_sig);
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }

        Err(DV_E_FORMATETC.into())
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `pformatetc` was checked for null.
        let fmt = unsafe { ptr::read(pformatetc) };
        if fmt.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }

        if fmt.cfFormat == self.cf_descriptor || fmt.cfFormat == self.cf_origin {
            if fmt.lindex != -1 {
                return DV_E_LINDEX;
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }

        if fmt.cfFormat == self.cf_preferred_drop_effect {
            if fmt.lindex != -1 && fmt.lindex != 0 {
                return DV_E_LINDEX;
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }

        if fmt.cfFormat == self.cf_contents {
            if (fmt.tymed & (TYMED_ISTREAM.0 as u32)) == 0 {
                return DV_E_TYMED;
            }
            if fmt.lindex == -1 {
                return S_OK;
            }
            if fmt.lindex >= 0
                && let Some(desc) = self.files.get(fmt.lindex as usize)
                && !desc.is_directory()
            {
                return S_OK;
            }
            return DV_E_LINDEX;
        }

        DV_E_FORMATETC
    }

    fn GetCanonicalFormatEtc(
        &self,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if pformatectin.is_null() || pformatetcout.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: Both input and output pointers were checked for null.
        unsafe {
            let mut canonical = ptr::read(pformatectin);
            canonical.ptd = ptr::null_mut();
            ptr::write(pformatetcout, canonical);
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> WinResult<()> {
        if pformatetc.is_null() || pmedium.is_null() {
            return Err(E_INVALIDARG.into());
        }
        if frelease.as_bool() {
            // SAFETY: When `frelease == TRUE` the COM caller hands ownership of `pmedium` to this
            // object.
            unsafe {
                ReleaseStgMedium(pmedium.cast_mut());
            }
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        Ok(VirtualFileFormatEnumerator::into_interface(
            self.supported_formats(),
        ))
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<'_, IAdviseSink>,
    ) -> WinResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> WinResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

pub fn create_virtual_file_data_object(
    files: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
) -> Result<IDataObject, InfraError> {
    let data_object = VirtualFileDataObject::try_new(files, source, false)?;
    Ok(DualVtableDataObjectBox::into_data_object(data_object))
}

pub fn create_virtual_file_clipboard_data_object(
    files: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
) -> Result<IDataObject, InfraError> {
    let data_object = VirtualFileDataObject::try_new(files, source, true)?;
    Ok(DualVtableDataObjectBox::into_data_object(data_object))
}
