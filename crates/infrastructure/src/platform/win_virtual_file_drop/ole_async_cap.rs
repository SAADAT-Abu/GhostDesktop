//! @author kongweiguang

use std::{
    ffi::c_void,
    ops::Deref,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering, fence},
    },
};

use windows::{
    Win32::{
        Foundation::{
            DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, E_INVALIDARG,
            E_NOINTERFACE, E_NOTIMPL, E_POINTER, S_FALSE, S_OK,
        },
        System::{
            Com::{
                FORMATETC, IBindCtx, IDataObject, IDataObject_Vtbl, IEnumFORMATETC,
                IEnumFORMATETC_Impl, IEnumFORMATETC_Vtbl,
            },
            Ole::{DROPEFFECT, IDropSource, IDropSource_Impl, IDropSource_Vtbl},
            SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::Shell::{
            IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl,
            IDataObjectAsyncCapability_Vtbl,
        },
    },
    core::{BOOL, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, Ref, Result as WinResult},
};

use super::{
    com_box::{ComBox, ComSupportedIids},
    ole_data_object::VirtualFileDataObject,
};

#[repr(C)]
pub(crate) struct DualVtableDataObjectBox<T: 'static = VirtualFileDataObject> {
    vtable_data_object: *const IDataObject_Vtbl,
    vtable_async_cap: *const IDataObjectAsyncCapability_Vtbl,
    ref_count: AtomicU32,
    inner: T,
}

const _: () = {
    assert!(std::mem::offset_of!(DualVtableDataObjectBox, vtable_data_object) == 0);
    assert!(
        std::mem::offset_of!(DualVtableDataObjectBox, vtable_async_cap)
            == std::mem::size_of::<usize>()
    );
};

static VIRTUAL_FILE_DATA_OBJECT_VTABLE: IDataObject_Vtbl =
    IDataObject_Vtbl::new::<DualVtableDataObjectBox<VirtualFileDataObject>, 0>();

static VIRTUAL_FILE_ASYNC_CAP_VTABLE: IDataObjectAsyncCapability_Vtbl =
    IDataObjectAsyncCapability_Vtbl::new::<DualVtableDataObjectBox<VirtualFileDataObject>, -1>();

impl DualVtableDataObjectBox<VirtualFileDataObject> {
    pub(crate) fn into_data_object(inner: VirtualFileDataObject) -> IDataObject {
        let boxed = Box::new(Self {
            vtable_data_object: &VIRTUAL_FILE_DATA_OBJECT_VTABLE,
            vtable_async_cap: &VIRTUAL_FILE_ASYNC_CAP_VTABLE,
            ref_count: AtomicU32::new(1),
            inner,
        });
        let raw = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: `DualVtableDataObjectBox` is `#[repr(C)]` with a static `IDataObject_Vtbl` at
        // offset 0 and an initial count of 1.
        unsafe { IDataObject::from_raw(raw) }
    }
}

impl<T: 'static> Deref for DualVtableDataObjectBox<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

pub(crate) trait DualComCancelOnDrop: 'static {
    fn on_final_release(&self);
}

impl DualComCancelOnDrop for VirtualFileDataObject {
    fn on_final_release(&self) {
        self.cancel_all_active_streams();
    }
}

impl<T: DualComCancelOnDrop> IUnknownImpl for DualVtableDataObjectBox<T> {
    type Impl = T;

    fn get_impl(&self) -> &Self::Impl {
        &self.inner
    }

    fn get_impl_mut(&mut self) -> &mut Self::Impl {
        &mut self.inner
    }

    fn into_inner(self) -> Self::Impl {
        self.inner
    }

    unsafe fn QueryInterface(&self, iid: *const GUID, interface: *mut *mut c_void) -> HRESULT {
        if interface.is_null() {
            return E_POINTER;
        }
        if iid.is_null() {
            // SAFETY: `interface` was checked for null; the output slot is cleared on error per the
            // COM contract.
            unsafe {
                ptr::write(interface, ptr::null_mut());
            }
            return E_POINTER;
        }

        // SAFETY: `iid` was checked for null; the 16-byte GUID is only copied.
        let requested = unsafe { ptr::read(iid) };
        if requested == IUnknown::IID || requested == IDataObject::IID {
            self.AddRef();
            // SAFETY: The `OFFSET = 0` / `OFFSET = -1` thunks already restored `self` to offset 0
            // of `DualVtableDataObjectBox`.
            unsafe {
                ptr::write(interface, (self as *const Self).cast_mut().cast::<c_void>());
            }
            S_OK
        } else if requested == IDataObjectAsyncCapability::IID {
            self.AddRef();
            // SAFETY: `vtable_async_cap` is in slot 1, strictly matching `OFFSET = -1` of
            // `VIRTUAL_FILE_ASYNC_CAP_VTABLE`.
            unsafe {
                ptr::write(
                    interface,
                    ptr::addr_of!(self.vtable_async_cap)
                        .cast_mut()
                        .cast::<c_void>(),
                );
            }
            S_OK
        } else {
            // SAFETY: Clears the output slot when no supported interface matches, per COM rules.
            unsafe {
                ptr::write(interface, ptr::null_mut());
            }
            E_NOINTERFACE
        }
    }

    fn AddRef(&self) -> u32 {
        self.ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe fn Release(this: *mut Self) -> u32 {
        // SAFETY: The `windows::core` thunks already restored `this` to the object's root pointer
        // using their `OFFSET` (0 or -1).
        let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::Release) };
        if prev == 1 {
            fence(Ordering::Acquire);
            // SAFETY: The count reached zero with cross-thread ordering; unfinished streams are
            // cancelled before the object is freed.
            unsafe {
                (*this).inner.on_final_release();
                drop(Box::from_raw(this));
            }
            0
        } else {
            prev - 1
        }
    }

    fn is_reference_count_one(&self) -> bool {
        self.ref_count.load(Ordering::Acquire) == 1
    }

    unsafe fn GetTrustLevel(&self, value: *mut i32) -> HRESULT {
        if !value.is_null() {
            // SAFETY: The output slot was checked for null.
            unsafe {
                ptr::write(value, 0);
            }
        }
        E_NOTIMPL
    }

    fn to_object(&self) -> windows::core::ComObject<Self::Impl>
    where
        Self::Impl: windows::core::ComObjectInner<Outer = Self>,
    {
        unreachable!("DualVtableDataObjectBox is not wrapped by ComObjectInner")
    }
}

impl IDataObjectAsyncCapability_Impl for DualVtableDataObjectBox<VirtualFileDataObject> {
    fn SetAsyncMode(&self, fdoopasync: BOOL) -> WinResult<()> {
        self.set_async_mode(fdoopasync.as_bool());
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        Ok(BOOL::from(self.async_mode()))
    }

    fn StartOperation(&self, _pbcreserved: Ref<'_, IBindCtx>) -> WinResult<()> {
        self.set_in_async_operation(true);
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        Ok(BOOL::from(self.in_async_operation()))
    }

    fn EndOperation(
        &self,
        hresult: HRESULT,
        _pbcreserved: Ref<'_, IBindCtx>,
        _dweffects: u32,
    ) -> WinResult<()> {
        self.set_in_async_operation(false);
        if hresult.is_err() {
            self.cancel_all_active_streams();
        }
        Ok(())
    }
}

pub(crate) struct VirtualFileFormatEnumerator {
    formats: Vec<FORMATETC>,
    cursor: AtomicUsize,
}

impl ComSupportedIids for VirtualFileFormatEnumerator {
    fn matches_iid(iid: &GUID) -> bool {
        *iid == IEnumFORMATETC::IID
    }
}

type VirtualFileFormatEnumeratorBox = ComBox<VirtualFileFormatEnumerator, IEnumFORMATETC>;

static VIRTUAL_FILE_ENUM_FORMAT_VTABLE: IEnumFORMATETC_Vtbl =
    IEnumFORMATETC_Vtbl::new::<VirtualFileFormatEnumeratorBox, 0>();

impl VirtualFileFormatEnumerator {
    pub(crate) fn into_interface(formats: Vec<FORMATETC>) -> IEnumFORMATETC {
        ComBox::into_interface(
            Self {
                formats,
                cursor: AtomicUsize::new(0),
            },
            &VIRTUAL_FILE_ENUM_FORMAT_VTABLE,
        )
    }
}

impl IEnumFORMATETC_Impl for VirtualFileFormatEnumeratorBox {
    fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
        if celt > 0 && rgelt.is_null() {
            return E_INVALIDARG;
        }
        if celt > 1 && pceltfetched.is_null() {
            return E_INVALIDARG;
        }

        let mut start = 0usize;
        let mut to_copy = 0usize;
        let _ = self
            .cursor
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let available = self.formats.len().saturating_sub(cur);
                let step = available.min(celt as usize);
                start = cur;
                to_copy = step;
                Some(cur + step)
            });

        for idx in 0..to_copy {
            // SAFETY: The COM caller provides at least `celt` consecutive `FORMATETC` slots in
            // `rgelt`.
            unsafe {
                ptr::write(rgelt.add(idx), self.formats[start + idx]);
            }
        }

        if !pceltfetched.is_null() {
            // SAFETY: `pceltfetched` was checked for null.
            unsafe {
                ptr::write(pceltfetched, to_copy as u32);
            }
        }

        if to_copy == celt as usize {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> WinResult<()> {
        let mut overflow = false;
        let _ = self
            .cursor
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let target = cur.saturating_add(celt as usize);
                if target > self.formats.len() {
                    overflow = true;
                    Some(self.formats.len())
                } else {
                    overflow = false;
                    Some(target)
                }
            });
        if overflow {
            return Err(S_FALSE.into());
        }
        Ok(())
    }

    fn Reset(&self) -> WinResult<()> {
        self.cursor.store(0, Ordering::Release);
        Ok(())
    }

    fn Clone(&self) -> WinResult<IEnumFORMATETC> {
        let cloned = VirtualFileFormatEnumerator {
            formats: self.formats.clone(),
            cursor: AtomicUsize::new(self.cursor.load(Ordering::Acquire)),
        };
        Ok(ComBox::into_interface(
            cloned,
            &VIRTUAL_FILE_ENUM_FORMAT_VTABLE,
        ))
    }
}

pub(crate) struct VirtualFileDropSource {
    cancelled: Arc<AtomicBool>,
}

impl ComSupportedIids for VirtualFileDropSource {
    fn matches_iid(iid: &GUID) -> bool {
        *iid == IDropSource::IID
    }
}

type VirtualFileDropSourceBox = ComBox<VirtualFileDropSource, IDropSource>;

static VIRTUAL_FILE_DROP_SOURCE_VTABLE: IDropSource_Vtbl =
    IDropSource_Vtbl::new::<VirtualFileDropSourceBox, 0>();

impl IDropSource_Impl for VirtualFileDropSourceBox {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool()
            || (grfkeystate.0 & MK_RBUTTON.0) != 0
            || self.cancelled.load(Ordering::Acquire)
        {
            self.cancelled.store(true, Ordering::Release);
            return DRAGDROP_S_CANCEL;
        }
        if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

pub(crate) fn create_virtual_file_drop_source(cancelled: Arc<AtomicBool>) -> IDropSource {
    ComBox::into_interface(
        VirtualFileDropSource { cancelled },
        &VIRTUAL_FILE_DROP_SOURCE_VTABLE,
    )
}
