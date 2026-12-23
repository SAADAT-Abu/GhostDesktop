//! @author kongweiguang

use std::{ffi::c_void, mem::size_of, path::Path, ptr};

use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIF_REMOVE, HDEVINFO,
            SETUP_DI_GET_CLASS_DEVS_FLAGS, SP_DEVINFO_DATA, SPDRP_HARDWAREID,
            SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW,
            SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
            SetupDiGetDeviceRegistryPropertyW, SetupDiSetDeviceRegistryPropertyW,
        },
        Foundation::{
            ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, FreeLibrary, GetLastError, HMODULE,
        },
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::{GUID, PCWSTR},
};

use crate::{error::InfraError, platform::win_power_win32::to_wide_null};

const GUID_DEVCLASS_DISPLAY: GUID = GUID::from_u128(0x4d36_e968_e325_11ce_bfc1_0800_2be1_0318);

const INSTALLFLAG_FORCE: u32 = 0x0000_0001;

const CERT_QUERY_OBJECT_FILE: u32 = 1;
const CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED: u32 = 1 << 8;
const CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBEDDED: u32 = 1 << 10;
const CERT_QUERY_FORMAT_FLAG_BINARY: u32 = 1 << 1;
const CERT_STORE_PROV_SYSTEM_W: *const u8 = 10 as *const u8;
const CERT_SYSTEM_STORE_LOCAL_MACHINE: u32 = 2 << 16;
const CERT_STORE_OPEN_EXISTING_FLAG: u32 = 0x0000_4000;
const CERT_STORE_ADD_REPLACE_EXISTING: u32 = 3;
const X509_ASN_ENCODING: u32 = 0x0000_0001;
const PKCS_7_ASN_ENCODING: u32 = 0x0001_0000;
const CMSG_SIGNER_CERT_INFO_PARAM: u32 = 7;

type UpdateDriverForPlugAndPlayDevicesWFn = unsafe extern "system" fn(
    hwnd_parent: isize,
    hardware_id: *const u16,
    full_inf_path: *const u16,
    install_flags: u32,
    reboot_required: *mut i32,
) -> i32;

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptQueryObject(
        object_type: u32,
        object: *const c_void,
        expected_content_type_flags: u32,
        expected_format_type_flags: u32,
        flags: u32,
        msg_and_cert_encoding_type: *mut u32,
        content_type: *mut u32,
        format_type: *mut u32,
        cert_store: *mut *mut c_void,
        msg: *mut *mut c_void,
        context: *mut *const c_void,
    ) -> i32;
    fn CryptMsgGetParam(
        crypt_msg: *mut c_void,
        param_type: u32,
        index: u32,
        data: *mut c_void,
        data_size: *mut u32,
    ) -> i32;
    fn CryptMsgClose(crypt_msg: *mut c_void) -> i32;
    fn CertGetSubjectCertificateFromStore(
        cert_store: *mut c_void,
        cert_encoding_type: u32,
        cert_id: *const c_void,
    ) -> *const c_void;
    fn CertOpenStore(
        store_provider: *const u8,
        encoding_type: u32,
        crypt_prov: usize,
        flags: u32,
        para: *const c_void,
    ) -> *mut c_void;
    fn CertAddCertificateContextToStore(
        cert_store: *mut c_void,
        cert_context: *const c_void,
        add_disposition: u32,
        store_context: *mut *const c_void,
    ) -> i32;
    fn CertFreeCertificateContext(cert_context: *const c_void) -> i32;
    fn CertCloseStore(cert_store: *mut c_void, flags: u32) -> i32;
}

struct OwnedDevInfoSet(HDEVINFO);
impl Drop for OwnedDevInfoSet {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Releases the matching device information set returned by SetupDi.
            let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
        }
    }
}

struct OwnedHModule(HMODULE);
impl Drop for OwnedHModule {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Releases the matching system DLL loaded by `LoadLibraryExW`.
            let _ = unsafe { FreeLibrary(self.0) };
        }
    }
}

struct OwnedCertStore(*mut c_void);
impl Drop for OwnedCertStore {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releases the matching certificate store from `CryptQueryObject` /
            // `CertOpenStore`.
            let _ = unsafe { CertCloseStore(self.0, 0) };
        }
    }
}

struct OwnedCryptMsg(*mut c_void);
impl Drop for OwnedCryptMsg {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releases the matching PKCS#7 message handle from `CryptQueryObject`.
            let _ = unsafe { CryptMsgClose(self.0) };
        }
    }
}

struct OwnedCertContext(*const c_void);
impl Drop for OwnedCertContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releases the matching certificate context from
            // `CertGetSubjectCertificateFromStore`.
            let _ = unsafe { CertFreeCertificateContext(self.0) };
        }
    }
}

pub(crate) fn trust_catalog_signer_certificate(cat_path: &Path) -> Result<(), InfraError> {
    let cat_wide = to_wide_null(&cat_path.to_string_lossy());
    let mut embedded_store: *mut c_void = ptr::null_mut();
    let mut crypt_msg: *mut c_void = ptr::null_mut();

    // SAFETY: `cat_wide` is a valid NUL-terminated path; only the PKCS#7 signature of the `.cat`
    // file is read.
    let query_ok = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            cat_wide.as_ptr().cast::<c_void>(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED | CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBEDDED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut embedded_store,
            &mut crypt_msg,
            ptr::null_mut(),
        )
    };
    if query_ok == 0 || embedded_store.is_null() || crypt_msg.is_null() {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "Failed to parse the driver catalog signature {} (Win32 error code {})",
                cat_path.display(),
                err.0
            ),
        });
    }
    let _store_guard = OwnedCertStore(embedded_store);
    let _msg_guard = OwnedCryptMsg(crypt_msg);

    let mut cert_info_len = 0u32;
    // SAFETY: Queries the `CMSG_SIGNER_CERT_INFO_PARAM` size first, then reads the opaque
    // `CERT_INFO` into an exact allocation.
    let size_ok = unsafe {
        CryptMsgGetParam(
            crypt_msg,
            CMSG_SIGNER_CERT_INFO_PARAM,
            0,
            ptr::null_mut(),
            &mut cert_info_len,
        )
    };
    if size_ok == 0 || cert_info_len == 0 {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "Failed to read the driver signer certificate info length ({}, Win32 error code {})",
                cat_path.display(),
                err.0
            ),
        });
    }

    let mut cert_info_buf = vec![0u8; cert_info_len as usize];
    // SAFETY: `cert_info_buf` is exactly the `cert_info_len` queried in the previous step.
    let read_ok = unsafe {
        CryptMsgGetParam(
            crypt_msg,
            CMSG_SIGNER_CERT_INFO_PARAM,
            0,
            cert_info_buf.as_mut_ptr().cast::<c_void>(),
            &mut cert_info_len,
        )
    };
    if read_ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "Failed to read the driver signer certificate info ({}, Win32 error code {})",
                cat_path.display(),
                err.0
            ),
        });
    }

    // SAFETY: Uses the opaque `CERT_INFO` to find the exact leaf signer in the store embedded in
    // the `.cat`.
    let signer_cert = unsafe {
        CertGetSubjectCertificateFromStore(
            embedded_store,
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            cert_info_buf.as_ptr().cast::<c_void>(),
        )
    };
    if signer_cert.is_null() {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "No leaf signer certificate was found in driver catalog {} (Win32 error code {})",
                cat_path.display(),
                err.0
            ),
        });
    }
    let _cert_guard = OwnedCertContext(signer_cert);

    let store_name_wide = to_wide_null("TrustedPublisher");
    // SAFETY: Opens `LocalMachine\TrustedPublisher` to register the driver publisher idempotently.
    let trusted_store = unsafe {
        CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W,
            0,
            0,
            CERT_SYSTEM_STORE_LOCAL_MACHINE | CERT_STORE_OPEN_EXISTING_FLAG,
            store_name_wide.as_ptr().cast::<c_void>(),
        )
    };
    if trusted_store.is_null() {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "Failed to open the local TrustedPublisher certificate store (Win32 error code {})",
                err.0
            ),
        });
    }
    let _trusted_guard = OwnedCertStore(trusted_store);

    // SAFETY: Writes the leaf signer to `LocalMachine\TrustedPublisher`, replacing any existing
    // entry.
    let add_ok = unsafe {
        CertAddCertificateContextToStore(
            trusted_store,
            signer_cert,
            CERT_STORE_ADD_REPLACE_EXISTING,
            ptr::null_mut(),
        )
    };
    if add_ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "Failed to import the driver signer certificate into TrustedPublisher (Win32 error code {})",
                err.0
            ),
        });
    }
    Ok(())
}

pub(crate) fn ensure_root_vdd_device_installed(
    inf_path: &Path,
    hardware_id: &str,
) -> Result<(bool, bool), InfraError> {
    let already_present = has_display_device_with_hwid(hardware_id)?;
    if already_present {
        let reboot_required = update_driver_for_hardware_id(hardware_id, inf_path)?;
        return Ok((false, reboot_required));
    }

    // SAFETY: Creates an empty Display-class device set used to register a new root-enumerated
    // node.
    let dev_info = unsafe { SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None) }
        .map_err(|err| InfraError::VirtualDisplay {
            reason: format!("Failed to create the Display device info set: {err}"),
        })?;
    let dev_info = OwnedDevInfoSet(dev_info);

    let device_node_name = to_wide_null(device_node_prefix_from_hwid(hardware_id));
    let mut dev_data = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    // SAFETY: Uses `DICD_GENERATE_ID` to generate a canonical `ROOT\<PREFIX>\0000` instance ID.
    unsafe {
        SetupDiCreateDeviceInfoW(
            dev_info.0,
            PCWSTR(device_node_name.as_ptr()),
            &GUID_DEVCLASS_DISPLAY,
            PCWSTR::null(),
            None,
            DICD_GENERATE_ID,
            Some(&mut dev_data),
        )
    }
    .map_err(|err| InfraError::VirtualDisplay {
        reason: format!("Failed to create the virtual display device node ({hardware_id}): {err}"),
    })?;

    let hwid_multi_sz = encode_utf16_multi_sz(hardware_id);
    // SAFETY: Writes the `REG_MULTI_SZ` hardware ID (double-NUL UTF-16LE) to the new device node.
    unsafe {
        SetupDiSetDeviceRegistryPropertyW(
            dev_info.0,
            &mut dev_data,
            SPDRP_HARDWAREID,
            Some(&hwid_multi_sz),
        )
    }
    .map_err(|err| InfraError::VirtualDisplay {
        reason: format!(
            "Failed to write the virtual display device hardware ID ({hardware_id}): {err}"
        ),
    })?;

    // SAFETY: Registers the device node with the PnP manager.
    unsafe { SetupDiCallClassInstaller(DIF_REGISTERDEVICE, dev_info.0, Some(&dev_data)) }.map_err(
        |err| InfraError::VirtualDisplay {
            reason: format!(
                "Failed to register the virtual display device node with Windows PnP: {err}"
            ),
        },
    )?;

    match update_driver_for_hardware_id(hardware_id, inf_path) {
        Ok(reboot_required) => Ok((true, reboot_required)),
        Err(err) => {
            // SAFETY: Rolls back the new node when driver binding fails, so no unknown device is
            // left behind.
            let _ = unsafe { SetupDiCallClassInstaller(DIF_REMOVE, dev_info.0, Some(&dev_data)) };
            Err(err)
        }
    }
}

pub(crate) fn remove_root_vdd_devices(hardware_id: &str) -> Result<usize, InfraError> {
    // SAFETY: Enumerates every Display device, including disabled ones, so the uninstall is
    // complete.
    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            PCWSTR::null(),
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
        )
    }
    .map_err(|err| InfraError::VirtualDisplay {
        reason: format!("Failed to enumerate the Display device class: {err}"),
    })?;
    let dev_info = OwnedDevInfoSet(dev_info);

    let mut removed = 0usize;
    let mut index = 0u32;
    loop {
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: Walks the device set by index until `ERROR_NO_MORE_ITEMS`.
        if unsafe { SetupDiEnumDeviceInfo(dev_info.0, index, &mut dev_data) }.is_err() {
            let err = unsafe { GetLastError() };
            if err == ERROR_NO_MORE_ITEMS {
                break;
            }
            break;
        }
        index = index.saturating_add(1);

        if device_has_matching_hwid(dev_info.0, &dev_data, hardware_id) {
            // SAFETY: Removes only the managed MttVDD node whose hardware ID matches.
            unsafe { SetupDiCallClassInstaller(DIF_REMOVE, dev_info.0, Some(&dev_data)) }.map_err(
                |err| InfraError::VirtualDisplay {
                    reason: format!(
                        "Failed to remove the virtual display device node ({hardware_id}): {err}"
                    ),
                },
            )?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn has_display_device_with_hwid(hardware_id: &str) -> Result<bool, InfraError> {
    // SAFETY: Read-only check of Display devices for the target hardware ID, keeping the install
    // idempotent.
    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            PCWSTR::null(),
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
        )
    }
    .map_err(|err| InfraError::VirtualDisplay {
        reason: format!("Failed to enumerate the local Display device nodes: {err}"),
    })?;
    let dev_info = OwnedDevInfoSet(dev_info);

    let mut index = 0u32;
    loop {
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: Walks Display devices and matches hardware IDs.
        if unsafe { SetupDiEnumDeviceInfo(dev_info.0, index, &mut dev_data) }.is_err() {
            break;
        }
        index = index.saturating_add(1);
        if device_has_matching_hwid(dev_info.0, &dev_data, hardware_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn device_has_matching_hwid(
    dev_info: HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
    target_hwid: &str,
) -> bool {
    let mut required_bytes = 0u32;
    // SAFETY: The first call only queries the byte size of `SPDRP_HARDWAREID`.
    let _ = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            SPDRP_HARDWAREID,
            None,
            None,
            Some(&mut required_bytes),
        )
    };
    if required_bytes < 2 {
        let err = unsafe { GetLastError() };
        if err != ERROR_INSUFFICIENT_BUFFER || required_bytes < 2 {
            return false;
        }
    }

    let mut buf = vec![0u8; required_bytes as usize];
    // SAFETY: `buf` has the exact queried size and receives the UTF-16LE `REG_MULTI_SZ` hardware
    // IDs.
    if unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            SPDRP_HARDWAREID,
            None,
            Some(&mut buf),
            Some(&mut required_bytes),
        )
    }
    .is_err()
    {
        return false;
    }

    let units: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    units
        .split(|&ch| ch == 0)
        .filter(|slice| !slice.is_empty())
        .any(|slice| String::from_utf16_lossy(slice).eq_ignore_ascii_case(target_hwid))
}

fn update_driver_for_hardware_id(hardware_id: &str, inf_path: &Path) -> Result<bool, InfraError> {
    let dll_wide = to_wide_null("newdev.dll");
    // SAFETY: `LOAD_LIBRARY_SEARCH_SYSTEM32` loads `newdev.dll` from System32 only, preventing DLL
    // hijacking.
    let module = unsafe {
        LoadLibraryExW(
            PCWSTR(dll_wide.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
    .map_err(|err| InfraError::VirtualDisplay {
        reason: format!("Failed to load the system newdev.dll: {err}"),
    })?;
    let _lib_guard = OwnedHModule(module);

    // SAFETY: Looks up `UpdateDriverForPlugAndPlayDevicesW` exported by `newdev.dll`.
    let proc_addr = unsafe {
        GetProcAddress(
            module,
            windows::core::s!("UpdateDriverForPlugAndPlayDevicesW"),
        )
    }
    .ok_or_else(|| InfraError::VirtualDisplay {
        reason: "The system newdev.dll is missing the UpdateDriverForPlugAndPlayDevicesW export"
            .to_owned(),
    })?;
    // SAFETY: The Win32 ABI is `BOOL WINAPI UpdateDriverForPlugAndPlayDevicesW(HWND, LPCWSTR,
    // LPCWSTR, DWORD, PBOOL)`.
    let update_driver: UpdateDriverForPlugAndPlayDevicesWFn =
        unsafe { std::mem::transmute::<_, UpdateDriverForPlugAndPlayDevicesWFn>(proc_addr) };

    let hwid_wide = to_wide_null(hardware_id);
    let inf_wide = to_wide_null(&inf_path.to_string_lossy());
    let mut reboot_required: i32 = 0;

    // SAFETY: All wide strings are valid and NUL-terminated; `reboot_required` is writable.
    let ok = unsafe {
        update_driver(
            0,
            hwid_wide.as_ptr(),
            inf_wide.as_ptr(),
            INSTALLFLAG_FORCE,
            &mut reboot_required,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(InfraError::VirtualDisplay {
            reason: format!(
                "Binding virtual display driver {} to {} failed (Win32 error code {})",
                inf_path.display(),
                hardware_id,
                err.0
            ),
        });
    }
    Ok(reboot_required != 0)
}

fn device_node_prefix_from_hwid(hardware_id: &str) -> &str {
    hardware_id
        .split('\\')
        .next_back()
        .filter(|part| !part.is_empty())
        .unwrap_or("MttVDD")
}

fn encode_utf16_multi_sz(value: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((value.len() + 2) * 2);
    for unit in value.encode_utf16().chain([0u16, 0u16]) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}
