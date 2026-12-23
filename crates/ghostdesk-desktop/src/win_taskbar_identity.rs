//! @author kongweiguang

use ghostdesk_domain::SessionId;

use crate::win_window_ops::SessionWindowTarget;

pub const MAX_APP_USER_MODEL_ID_CHARS: usize = 128;

pub const CONSOLE_TASKBAR_APP_ID: &str = "GhostDesk.Desktop.Console";

pub fn standalone_app_taskbar_app_id(session_id: SessionId, window_id: u64) -> String {
    format!(
        "GhostDesk.StandaloneApp.S{}.W{window_id}",
        session_id.0.simple()
    )
}

pub fn assign_standalone_app_taskbar_identity(
    target: &SessionWindowTarget,
    session_id: SessionId,
    window_id: u64,
) -> Result<String, String> {
    if target.session_id != session_id {
        return Err("The window does not match the remote app session".to_owned());
    }
    let app_id = standalone_app_taskbar_app_id(session_id, window_id);
    #[cfg(windows)]
    {
        let hwnd = crate::win_window_ops::resolve_verified_own_hwnd(target)?;
        win32_store::set_hwnd_app_user_model_id(hwnd, Some(&app_id), true)?;
    }
    Ok(app_id)
}

pub fn build_session_taskbar_app_id(
    _session_id: SessionId,
    _secondary_display_id: Option<u16>,
) -> String {
    CONSOLE_TASKBAR_APP_ID.to_owned()
}

pub fn is_valid_taskbar_app_id(app_id: &str) -> bool {
    if app_id.is_empty() || app_id.len() > MAX_APP_USER_MODEL_ID_CHARS {
        return false;
    }
    let mut segment_count = 0usize;
    for seg in app_id.split('.') {
        if seg.is_empty()
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return false;
        }
        segment_count += 1;
    }
    (2..=4).contains(&segment_count)
}

pub fn apply_process_taskbar_identity() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
        let wide: Vec<u16> = CONSOLE_TASKBAR_APP_ID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 slice that outlives this synchronous call.
        let hr = unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) };
        if hr < 0 {
            tracing::debug!(
                hr,
                "Setting the explicit process AppUserModelID returned a non-success status"
            );
        }
    }
}

pub fn assign_session_window_taskbar_identity(
    target: &SessionWindowTarget,
) -> Result<String, String> {
    let app_id = build_session_taskbar_app_id(target.session_id, target.secondary_display_id);
    #[cfg(windows)]
    {
        let hwnd = crate::win_window_ops::resolve_verified_own_hwnd(target)?;
        win32_store::set_hwnd_app_user_model_id(hwnd, Some(&app_id), false)?;
    }
    #[cfg(not(windows))]
    {
        if target.win32_hwnd.is_none()
            && target.appkit_ns_view.is_none()
            && target.x11_window.is_none()
        {
            return Err(
                "The current session is not bound to a valid native window handle yet".to_owned(),
            );
        }
    }
    Ok(app_id)
}

pub fn read_session_window_taskbar_identity(
    target: &SessionWindowTarget,
) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        let hwnd = crate::win_window_ops::resolve_verified_own_hwnd(target)?;
        win32_store::get_hwnd_app_user_model_id(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        Ok(None)
    }
}

pub fn clear_session_window_taskbar_identity(target: &SessionWindowTarget) {
    #[cfg(windows)]
    if let Ok(hwnd) = crate::win_window_ops::resolve_verified_own_hwnd(target)
        && let Err(error) = win32_store::set_hwnd_app_user_model_id(hwnd, None, false)
    {
        tracing::warn!(%error, "Failed to clear the window taskbar identity");
    }
    #[cfg(not(windows))]
    let _ = target;
}

#[cfg(windows)]
mod win32_store {
    use core::ffi::c_void;

    use windows_sys::{
        Win32::{
            Foundation::{HWND, PROPERTYKEY},
            System::{
                Com::{
                    CoTaskMemAlloc,
                    StructuredStorage::{PROPVARIANT, PropVariantClear},
                },
                Variant::{VT_BOOL, VT_LPWSTR},
            },
            UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow,
        },
        core::{GUID, HRESULT, IUnknown_Vtbl},
    };

    use super::is_valid_taskbar_app_id;

    const IID_IPROPERTY_STORE: GUID = GUID::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);

    const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };

    const PREVENT_PINNING: PROPERTYKEY = PROPERTYKEY {
        pid: 9,
        ..PKEY_APP_USER_MODEL_ID
    };

    #[repr(C)]
    struct IPropertyStoreVtbl {
        base: IUnknown_Vtbl,
        get_count: unsafe extern "system" fn(this: *mut c_void, count: *mut u32) -> HRESULT,
        get_at: unsafe extern "system" fn(
            this: *mut c_void,
            prop_ix: u32,
            key: *mut PROPERTYKEY,
        ) -> HRESULT,
        get_value: unsafe extern "system" fn(
            this: *mut c_void,
            key: *const PROPERTYKEY,
            pv: *mut PROPVARIANT,
        ) -> HRESULT,
        set_value: unsafe extern "system" fn(
            this: *mut c_void,
            key: *const PROPERTYKEY,
            pv: *const PROPVARIANT,
        ) -> HRESULT,
        commit: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct RawPropertyStore {
        vtbl: *const IPropertyStoreVtbl,
    }

    struct PropertyStoreGuard(*mut RawPropertyStore);

    impl PropertyStoreGuard {
        fn open(hwnd: HWND) -> Result<Self, String> {
            let mut raw: *mut c_void = core::ptr::null_mut();
            // SAFETY: The caller checked `hwnd` with `IsWindow` and our PID; the exact
            // `IID_IPROPERTY_STORE` returns the COM pointer.
            let hr = unsafe { SHGetPropertyStoreForWindow(hwnd, &IID_IPROPERTY_STORE, &mut raw) };
            if hr < 0 || raw.is_null() {
                return Err(format!(
                    "Failed to get the window IPropertyStore (HRESULT=0x{hr:08X})"
                ));
            }
            Ok(Self(raw.cast::<RawPropertyStore>()))
        }

        fn vtbl(&self) -> &IPropertyStoreVtbl {
            // SAFETY: The object returned by `SHGetPropertyStoreForWindow` starts with a pointer to
            // a valid static vtable.
            unsafe { &*(*self.0).vtbl }
        }

        fn as_void(&self) -> *mut c_void {
            self.0.cast::<c_void>()
        }
    }

    impl Drop for PropertyStoreGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: This guard owns one COM reference and releases it exactly once on drop.
                unsafe {
                    let release = (*(*self.0).vtbl).base.Release;
                    release(self.0.cast::<c_void>());
                }
            }
        }
    }

    pub(super) fn set_hwnd_app_user_model_id(
        hwnd: HWND,
        app_id: Option<&str>,
        transient: bool,
    ) -> Result<(), String> {
        if let Some(id) = app_id
            && !is_valid_taskbar_app_id(id)
        {
            return Err(format!("Invalid AppUserModelID format: {id}"));
        }
        let store = PropertyStoreGuard::open(hwnd)?;
        let mut pv = PROPVARIANT::default();

        if let Some(id) = app_id {
            let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_len = wide.len() * core::mem::size_of::<u16>();
            // SAFETY: Allocates the `VT_LPWSTR` buffer with the COM allocator so `PropVariantClear`
            // can free it.
            let buf = unsafe { CoTaskMemAlloc(byte_len) }.cast::<u16>();
            if buf.is_null() {
                return Err("Failed to allocate COM memory for the AppUserModelID".to_owned());
            }
            // SAFETY: `buf` is non-null with room for exactly `wide.len()` `u16` values; ownership
            // then moves to `pv`.
            unsafe {
                core::ptr::copy_nonoverlapping(wide.as_ptr(), buf, wide.len());
                pv.Anonymous.Anonymous.vt = VT_LPWSTR;
                pv.Anonymous.Anonymous.Anonymous.pwszVal = buf;
            }
        }

        // SAFETY: `store` and `pv` are valid; `PropVariantClear` always runs, whether
        // `SetValue`/`Commit` succeed or not.
        let mut pin = PROPVARIANT::default();
        let (pin_hr, set_hr, commit_hr) = unsafe {
            if transient {
                pin.Anonymous.Anonymous.vt = VT_BOOL;
                pin.Anonymous.Anonymous.Anonymous.boolVal = -1;
            }
            let set = store.vtbl().set_value;
            let pin_hr = set(store.as_void(), &PREVENT_PINNING, &pin);
            let set_hr = if pin_hr >= 0 || app_id.is_none() {
                set(store.as_void(), &PKEY_APP_USER_MODEL_ID, &pv)
            } else {
                pin_hr
            };
            let commit_hr = if set_hr >= 0 {
                (store.vtbl().commit)(store.as_void())
            } else {
                0
            };
            let _ = PropVariantClear(&mut pv);
            (pin_hr, set_hr, commit_hr)
        };
        if pin_hr < 0 {
            return Err(format!(
                "Failed to write PreventPinning (HRESULT=0x{pin_hr:08X})"
            ));
        }
        if set_hr < 0 {
            return Err(format!(
                "Failed to write the window PKEY_AppUserModel_ID (HRESULT=0x{set_hr:08X})"
            ));
        }
        if commit_hr < 0 {
            return Err(format!(
                "Failed to commit the window IPropertyStore::Commit (HRESULT=0x{commit_hr:08X})"
            ));
        }
        Ok(())
    }

    pub(super) fn get_hwnd_app_user_model_id(hwnd: HWND) -> Result<Option<String>, String> {
        let store = PropertyStoreGuard::open(hwnd)?;
        let mut pv = PROPVARIANT::default();
        // SAFETY: `pv` is a zeroed stack `PROPVARIANT`; `PropVariantClear` always frees its buffer
        // after reading.
        let hr =
            unsafe { (store.vtbl().get_value)(store.as_void(), &PKEY_APP_USER_MODEL_ID, &mut pv) };
        if hr < 0 {
            return Err(format!(
                "Failed to read the window PKEY_AppUserModel_ID (HRESULT=0x{hr:08X})"
            ));
        }
        // SAFETY: Unpacks the `VT_LPWSTR` string according to `vt` and clears `pv` before
        // returning.
        let result = unsafe {
            let out = if pv.Anonymous.Anonymous.vt == VT_LPWSTR {
                let ptr = pv.Anonymous.Anonymous.Anonymous.pwszVal;
                if ptr.is_null() {
                    None
                } else {
                    let mut len = 0usize;
                    while *ptr.add(len) != 0 {
                        len += 1;
                    }
                    let slice = core::slice::from_raw_parts(ptr, len);
                    let decoded = String::from_utf16_lossy(slice).trim().to_owned();
                    (!decoded.is_empty()).then_some(decoded)
                }
            } else {
                None
            };
            let _ = PropVariantClear(&mut pv);
            out
        };
        Ok(result)
    }
}
