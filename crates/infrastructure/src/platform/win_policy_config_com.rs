//! @author kongweiguang

#![cfg(windows)]

use std::{ffi::c_void, ptr};

use windows::{
    Win32::{
        Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE},
        Media::Audio::{
            DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator,
            MMDeviceEnumerator, eCapture, eCommunications, eConsole, eMultimedia, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, STGM_READ,
                StructuredStorage::{PROPVARIANT, PropVariantClear},
            },
            Variant::VT_LPWSTR,
        },
    },
    core::{GUID, HRESULT, Interface, PWSTR},
};

use crate::{
    error::InfraError,
    platform::win_audio_endpoint::{
        CaptureEndpointInfo, DefaultCaptureSnapshot, classify_virtual_microphone_rank,
        deduplicate_audio_device_briefs, is_virtual_render_endpoint_name,
    },
};

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

const CLSID_POLICY_CONFIG_VISTA_CLIENT: GUID =
    GUID::from_u128(0x294935ce_f637_4e7c_a41b_ab255460b862);

const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

const IID_IPOLICY_CONFIG_WIN10: GUID = GUID::from_u128(0xca286fc3_91fd_42c3_8e9b_caafa66242e3);

const IID_IPOLICY_CONFIG_WIN7: GUID = GUID::from_u128(0x6be54be8_a068_4875_a49d_0c2966473b11);

const IID_IPOLICY_CONFIG_VISTA: GUID = GUID::from_u128(0x568b9108_44bf_40b4_9006_86afe5b5a620);

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

#[link(name = "ole32")]
unsafe extern "system" {
    #[link_name = "CoCreateInstance"]
    fn raw_co_create_instance(
        rclsid: *const GUID,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

#[repr(C)]
struct RawPolicyConfigVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_mix_format: usize,
    get_device_format: usize,
    reset_device_format: usize,
    set_device_format: usize,
    get_processing_period: usize,
    set_processing_period: usize,
    get_share_mode: usize,
    set_share_mode: usize,
    get_property_value: usize,
    set_property_value: usize,
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
    set_endpoint_visibility: usize,
}

#[repr(C)]
struct RawPolicyConfigObject {
    vtbl: *const RawPolicyConfigVtbl,
}

#[repr(C)]
struct RawPropertyStoreVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_count: usize,
    get_at: usize,
    get_value:
        unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
}

#[repr(C)]
struct RawPropertyStoreObject {
    vtbl: *const RawPropertyStoreVtbl,
}

#[repr(C)]
struct RawImmDeviceVtbl {
    query_interface: usize,
    add_ref: usize,
    release: usize,
    activate: usize,
    open_property_store:
        unsafe extern "system" fn(*mut c_void, u32, *mut *mut RawPropertyStoreObject) -> HRESULT,
}

#[repr(C)]
struct RawImmDeviceObject {
    vtbl: *const RawImmDeviceVtbl,
}

struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    fn init_mta() -> Result<Self, InfraError> {
        // SAFETY: Initializes MTA COM for this thread; an existing STA is reused without
        // `CoUninitialize`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(InfraError::SystemControl {
                action: "audio_endpoint_policy",
                reason: format!("Failed to initialize the COM apartment: {hr:?}"),
            })
        }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Releases the matching successful initialization.
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedCoTaskMem(PWSTR);
impl Drop for OwnedCoTaskMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Frees the wide string allocated from COM task memory.
            unsafe { CoTaskMemFree(Some(self.0.0.cast::<c_void>())) };
        }
    }
}

struct OwnedPolicyConfig(*mut RawPolicyConfigObject);
impl Drop for OwnedPolicyConfig {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Calls `IUnknown::Release` on the COM object.
            unsafe {
                let vtbl = &*(*self.0).vtbl;
                let _ = (vtbl.release)(self.0.cast::<c_void>());
            }
        }
    }
}

struct OwnedPropertyStore(*mut RawPropertyStoreObject);
impl Drop for OwnedPropertyStore {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Calls `IPropertyStore::Release`.
            unsafe {
                let vtbl = &*(*self.0).vtbl;
                let _ = (vtbl.release)(self.0.cast::<c_void>());
            }
        }
    }
}

impl OwnedPolicyConfig {
    fn instantiate() -> Result<Self, InfraError> {
        let candidates = [
            (CLSID_POLICY_CONFIG_CLIENT, IID_IPOLICY_CONFIG),
            (CLSID_POLICY_CONFIG_CLIENT, IID_IPOLICY_CONFIG_WIN10),
            (CLSID_POLICY_CONFIG_CLIENT, IID_IPOLICY_CONFIG_WIN7),
            (CLSID_POLICY_CONFIG_CLIENT, IID_IPOLICY_CONFIG_VISTA),
            (CLSID_POLICY_CONFIG_VISTA_CLIENT, IID_IPOLICY_CONFIG_VISTA),
        ];
        let mut last_hr = HRESULT(0);
        for (clsid, iid) in candidates {
            let mut raw_ptr: *mut c_void = ptr::null_mut();
            // SAFETY: Standard `CoCreateInstance`; `OwnedPolicyConfig` takes over `Release`.
            let hr = unsafe {
                raw_co_create_instance(&clsid, ptr::null_mut(), CLSCTX_ALL.0, &iid, &mut raw_ptr)
            };
            if hr.is_ok() && !raw_ptr.is_null() {
                return Ok(Self(raw_ptr.cast::<RawPolicyConfigObject>()));
            }
            last_hr = hr;
        }
        Err(InfraError::SystemControl {
            action: "audio_endpoint_policy",
            reason: format!(
                "Creating every Windows IPolicyConfig / IPolicyConfigVista instance failed (last HRESULT={last_hr:?})"
            ),
        })
    }

    fn set_default(&self, wide_device_id: &[u16], role: ERole) -> Result<(), InfraError> {
        // SAFETY: `self.0` is non-null and came from `CoCreateInstance` with the exact IID;
        // `wide_device_id` is NUL-terminated.
        let hr = unsafe {
            let vtbl = &*(*self.0).vtbl;
            (vtbl.set_default_endpoint)(self.0.cast::<c_void>(), wide_device_id.as_ptr(), role.0)
        };
        if hr.is_err() {
            return Err(InfraError::SystemControl {
                action: "set_default_audio_endpoint",
                reason: format!(
                    "IPolicyConfig::SetDefaultEndpoint(role={}) failed: {hr:?}",
                    role.0
                ),
            });
        }
        Ok(())
    }
}

fn read_device_id_and_name(device: &IMMDevice) -> Result<(String, String), InfraError> {
    // SAFETY: `GetId()` returns a wide string allocated with `CoTaskMemAlloc`.
    let id_ptr = unsafe { device.GetId() }.map_err(|err| InfraError::SystemControl {
        action: "enum_capture_endpoints",
        reason: format!("IMMDevice::GetId failed: {err}"),
    })?;
    let id_guard = OwnedCoTaskMem(id_ptr);
    let endpoint_id = unsafe { id_guard.0.to_string() }.unwrap_or_default();

    let friendly_name =
        read_friendly_name_from_device(device).unwrap_or_else(|| endpoint_id.clone());
    Ok((endpoint_id, friendly_name))
}

fn read_friendly_name_from_device(device: &IMMDevice) -> Option<String> {
    let raw_dev = device.as_raw().cast::<RawImmDeviceObject>();
    if raw_dev.is_null() {
        return None;
    }
    let mut store_ptr: *mut RawPropertyStoreObject = ptr::null_mut();
    // SAFETY: Calls `IMMDevice` vtable slot 4, `OpenPropertyStore(STGM_READ)`.
    let open_hr = unsafe {
        let vtbl = &*(*raw_dev).vtbl;
        (vtbl.open_property_store)(raw_dev.cast::<c_void>(), STGM_READ.0, &mut store_ptr)
    };
    if open_hr.is_err() || store_ptr.is_null() {
        return None;
    }
    let _store_guard = OwnedPropertyStore(store_ptr);

    let mut propvar = PROPVARIANT::default();
    // SAFETY: Calls `IPropertyStore` vtable slot 5, `GetValue(&PKEY_Device_FriendlyName, &mut
    // propvar)`.
    let val_hr = unsafe {
        let vtbl = &*(*store_ptr).vtbl;
        (vtbl.get_value)(
            store_ptr.cast::<c_void>(),
            &PKEY_DEVICE_FRIENDLY_NAME,
            &mut propvar,
        )
    };
    if val_hr.is_err() {
        return None;
    }
    // SAFETY: Always calls `PropVariantClear` after reading `VT_LPWSTR` to free the string.
    let extracted = unsafe {
        let vt = propvar.Anonymous.Anonymous.vt;
        let text = if vt == VT_LPWSTR {
            let pwsz = propvar.Anonymous.Anonymous.Anonymous.pwszVal;
            (!pwsz.is_null()).then(|| pwsz.to_string().ok()).flatten()
        } else {
            None
        };
        let _ = PropVariantClear(&mut propvar);
        text
    };
    extracted
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(crate) fn enumerate_active_render_endpoints()
-> Result<Vec<ghostdesk_domain::AudioDeviceBrief>, InfraError> {
    let _com = ComInitGuard::init_mta()?;
    {
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        }
        .map_err(|err| InfraError::SystemControl {
            action: "enum_render_endpoints",
            reason: format!("Failed to create IMMDeviceEnumerator: {err}"),
        })?;
        let default_render_id = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .ok()
            .and_then(|dev| {
                let id_ptr = unsafe { dev.GetId() }.ok()?;
                let guard = OwnedCoTaskMem(id_ptr);
                unsafe { guard.0.to_string() }.ok()
            });
        let collection = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
            .map_err(|err| InfraError::SystemControl {
                action: "enum_render_endpoints",
                reason: format!("EnumAudioEndpoints(eRender) failed: {err}"),
            })?;
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for idx in 0..count {
            if let Ok(dev) = unsafe { collection.Item(idx) }
                && let Ok((id, friendly_name)) = read_device_id_and_name(&dev)
                && !id.is_empty()
            {
                let is_default = default_render_id
                    .as_deref()
                    .is_some_and(|def| def.eq_ignore_ascii_case(&id));
                let is_virtual = is_virtual_render_endpoint_name(&friendly_name);
                out.push(ghostdesk_domain::AudioDeviceBrief {
                    id,
                    name: friendly_name,
                    is_default,
                    is_virtual,
                });
            }
        }
        Ok(deduplicate_audio_device_briefs(out))
    }
}

pub(crate) fn enumerate_active_capture_endpoints() -> Result<Vec<CaptureEndpointInfo>, InfraError> {
    let _com = ComInitGuard::init_mta()?;
    {
        // SAFETY: Creates the standard `MMDeviceEnumerator` and lists active `eCapture` devices.
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        }
        .map_err(|err| InfraError::SystemControl {
            action: "enum_capture_endpoints",
            reason: format!("Failed to create IMMDeviceEnumerator: {err}"),
        })?;
        let collection = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }
            .map_err(|err| InfraError::SystemControl {
                action: "enum_capture_endpoints",
                reason: format!("EnumAudioEndpoints(eCapture) failed: {err}"),
            })?;
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for idx in 0..count {
            if let Ok(dev) = unsafe { collection.Item(idx) }
                && let Ok((id, friendly_name)) = read_device_id_and_name(&dev)
                && !id.is_empty()
            {
                let virtual_rank = classify_virtual_microphone_rank(&friendly_name);
                out.push(CaptureEndpointInfo {
                    id,
                    friendly_name,
                    is_virtual_mic: virtual_rank.is_some(),
                    virtual_rank,
                });
            }
        }
        Ok(out)
    }
}

fn query_default_snapshot_for_flow(
    data_flow: EDataFlow,
    action: &'static str,
) -> Result<DefaultCaptureSnapshot, InfraError> {
    let _com = ComInitGuard::init_mta()?;
    {
        // SAFETY: Creates the standard `MMDeviceEnumerator` and reads the default endpoint ID for
        // each role.
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        }
        .map_err(|err| InfraError::SystemControl {
            action,
            reason: format!("Failed to create IMMDeviceEnumerator: {err}"),
        })?;
        let get_role = |role: ERole| -> Option<String> {
            let dev = unsafe { enumerator.GetDefaultAudioEndpoint(data_flow, role) }.ok()?;
            let id_ptr = unsafe { dev.GetId() }.ok()?;
            let guard = OwnedCoTaskMem(id_ptr);
            let s = unsafe { guard.0.to_string() }.ok()?;
            (!s.is_empty()).then_some(s)
        };
        Ok(DefaultCaptureSnapshot {
            console_id: get_role(eConsole),
            communications_id: get_role(eCommunications),
            multimedia_id: get_role(eMultimedia),
        })
    }
}

pub(crate) fn query_default_capture_snapshot() -> Result<DefaultCaptureSnapshot, InfraError> {
    query_default_snapshot_for_flow(eCapture, "query_default_capture")
}

pub(crate) fn query_default_render_snapshot() -> Result<DefaultCaptureSnapshot, InfraError> {
    query_default_snapshot_for_flow(eRender, "query_default_render")
}

fn apply_default_endpoint_roles(
    endpoint_id: &str,
    set_console: bool,
    set_communications: bool,
    set_multimedia: bool,
    empty_reason: &str,
) -> Result<(), InfraError> {
    if endpoint_id.trim().is_empty() {
        return Err(InfraError::invalid_input("endpoint_id", empty_reason));
    }
    let wide_id: Vec<u16> = endpoint_id
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let _com = ComInitGuard::init_mta()?;
    {
        let policy = OwnedPolicyConfig::instantiate()?;
        if set_console {
            policy.set_default(&wide_id, eConsole)?;
        }
        if set_communications {
            policy.set_default(&wide_id, eCommunications)?;
        }
        if set_multimedia {
            policy.set_default(&wide_id, eMultimedia)?;
        }
        Ok(())
    }
}

pub(crate) fn apply_default_capture_endpoint(
    endpoint_id: &str,
    set_console: bool,
    set_communications: bool,
    set_multimedia: bool,
) -> Result<(), InfraError> {
    apply_default_endpoint_roles(
        endpoint_id,
        set_console,
        set_communications,
        set_multimedia,
        "The recording device Endpoint ID cannot be empty",
    )
}

pub(crate) fn apply_default_render_endpoint(
    endpoint_id: &str,
    set_console: bool,
    set_communications: bool,
    set_multimedia: bool,
) -> Result<(), InfraError> {
    apply_default_endpoint_roles(
        endpoint_id,
        set_console,
        set_communications,
        set_multimedia,
        "The playback device Endpoint ID cannot be empty",
    )
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DefaultAudioEndpointsSnapshot {
    pub render: DefaultCaptureSnapshot,
    pub capture: DefaultCaptureSnapshot,
}

impl DefaultAudioEndpointsSnapshot {
    pub(crate) fn is_empty(&self) -> bool {
        let snap_empty = |snap: &DefaultCaptureSnapshot| {
            snap.console_id.is_none()
                && snap.communications_id.is_none()
                && snap.multimedia_id.is_none()
        };
        snap_empty(&self.render) && snap_empty(&self.capture)
    }
}

pub(crate) fn capture_default_audio_endpoints_snapshot() -> DefaultAudioEndpointsSnapshot {
    DefaultAudioEndpointsSnapshot {
        render: query_default_render_snapshot().unwrap_or_default(),
        capture: query_default_capture_snapshot().unwrap_or_default(),
    }
}

pub(crate) fn restore_default_audio_endpoints_snapshot(
    snapshot: &DefaultAudioEndpointsSnapshot,
) -> Result<(), InfraError> {
    if snapshot.is_empty() {
        return Ok(());
    }
    let mut failures = Vec::new();
    restore_single_flow_roles(
        &snapshot.render,
        "playback (eRender)",
        apply_default_render_endpoint,
        &mut failures,
    );
    restore_single_flow_roles(
        &snapshot.capture,
        "recording (eCapture)",
        apply_default_capture_endpoint,
        &mut failures,
    );
    if failures.is_empty() {
        Ok(())
    } else {
        Err(InfraError::SystemControl {
            action: "restore_default_audio_endpoints",
            reason: failures.join("; "),
        })
    }
}

fn restore_single_flow_roles<F>(
    snap: &DefaultCaptureSnapshot,
    flow_label: &str,
    apply_fn: F,
    failures: &mut Vec<String>,
) where
    F: Fn(&str, bool, bool, bool) -> Result<(), InfraError>,
{
    let roles = [
        (snap.console_id.as_deref(), true, false, false, "eConsole"),
        (
            snap.multimedia_id.as_deref(),
            false,
            false,
            true,
            "eMultimedia",
        ),
        (
            snap.communications_id.as_deref(),
            false,
            true,
            false,
            "eCommunications",
        ),
    ];
    for (maybe_id, set_console, set_comm, set_mm, role_name) in roles {
        if let Some(id) = maybe_id.map(str::trim).filter(|s| !s.is_empty())
            && let Err(err) = apply_fn(id, set_console, set_comm, set_mm)
        {
            failures.push(format!(
                "Restoring the default {flow_label}/{role_name} failed: {err}"
            ));
        }
    }
}
