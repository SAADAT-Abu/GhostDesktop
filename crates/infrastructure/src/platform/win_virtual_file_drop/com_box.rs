//! @author kongweiguang

use std::{
    ffi::c_void,
    ops::Deref,
    ptr,
    sync::atomic::{AtomicU32, Ordering, fence},
};

use windows::{
    Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, E_POINTER, S_OK},
    core::{GUID, HRESULT, IUnknown, IUnknownImpl, Interface},
};

pub(crate) trait ComSupportedIids: 'static {
    fn matches_iid(iid: &GUID) -> bool;
}

#[repr(C)]
pub(crate) struct ComBox<T: ComSupportedIids, I: Interface + 'static> {
    vtable: *const I::Vtable,
    inner: T,
    ref_count: AtomicU32,
}

impl<T: ComSupportedIids, I: Interface + 'static> ComBox<T, I> {
    pub(crate) fn into_interface(inner: T, vtable: &'static I::Vtable) -> I {
        let boxed = Box::new(Self {
            vtable,
            inner,
            ref_count: AtomicU32::new(1),
        });
        let raw = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: `ComBox` is `#[repr(C)]`, its first field points to a static `I::Vtable`, and its
        // count starts at 1, as `Interface::from_raw` requires.
        unsafe { I::from_raw(raw) }
    }
}

impl<T: ComSupportedIids, I: Interface + 'static> Deref for ComBox<T, I> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<T: ComSupportedIids, I: Interface + 'static> IUnknownImpl for ComBox<T, I> {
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
            // SAFETY: `interface` was checked for null; the output slot is cleared on error per COM
            // rules.
            unsafe {
                ptr::write(interface, ptr::null_mut());
            }
            return E_POINTER;
        }

        // SAFETY: `iid` was checked for null; the caller's 16-byte `GUID` is only read.
        let requested = unsafe { ptr::read(iid) };
        if requested == IUnknown::IID || T::matches_iid(&requested) {
            self.AddRef();
            // SAFETY: `self` is at the start of `ComBox`, which is the COM pointer; it is written
            // to a non-null slot.
            unsafe {
                ptr::write(interface, (self as *const Self).cast_mut().cast::<c_void>());
            }
            S_OK
        } else {
            // SAFETY: Clears the output slot and returns `E_NOINTERFACE` when no interface matches.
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
        // SAFETY: The COM contract guarantees `this` points to a live `ComBox` when `Release` is
        // called.
        let prev = unsafe { (*this).ref_count.fetch_sub(1, Ordering::Release) };
        if prev == 1 {
            fence(Ordering::Acquire);
            // SAFETY: The count dropped from 1 to 0 with Acquire ordering, so this thread alone may
            // free the object.
            unsafe {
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
        unreachable!("ComBox is not wrapped by ComObjectInner")
    }
}
