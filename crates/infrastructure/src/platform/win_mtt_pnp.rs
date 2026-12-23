//! @author kongweiguang

use serde::{Deserialize, Serialize};

use crate::platform::win_idd_mtt::MttVddOpError;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum MttVddPnpState {
    #[default]
    Missing,
    Disabled,
    Problem,
    Enabled,
}

impl MttVddPnpState {
    pub const fn is_installed(self) -> bool {
        !matches!(self, Self::Missing)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MttVddPnpDevice {
    pub hardware_id: String,
    pub state: MttVddPnpState,
}

pub trait MttVddPnpPort: Send + Sync {
    fn enumerate_devices(&self) -> Result<Vec<MttVddPnpDevice>, MttVddOpError>;

    fn query_state(&self, hardware_id: &str) -> Result<MttVddPnpState, MttVddOpError>;

    fn set_enabled(&self, hardware_id: &str, enabled: bool) -> Result<(), MttVddOpError>;
}

pub const MTT_VDD_HARDWARE_ID: &str = r"Root\MttVDD";

const DN_STARTED_BIT: u32 = 0x0000_0008;
const DN_HAS_PROBLEM_BIT: u32 = 0x0000_0400;
const CM_PROB_DISABLED_CODE: u32 = 22;

const ERROR_ACCESS_DENIED_CODE: u32 = 5;
const ERROR_ELEVATION_REQUIRED_CODE: u32 = 740;
const ERROR_PRIVILEGE_NOT_HELD_CODE: u32 = 1314;

pub fn is_mtt_pnp_elevation_code(code: u32) -> bool {
    matches!(
        code,
        ERROR_ACCESS_DENIED_CODE | ERROR_ELEVATION_REQUIRED_CODE | ERROR_PRIVILEGE_NOT_HELD_CODE
    )
}

pub fn classify_mtt_devnode_status(status_bits: u32, problem: u32) -> MttVddPnpState {
    let started = status_bits & DN_STARTED_BIT != 0;
    let has_problem = status_bits & DN_HAS_PROBLEM_BIT != 0;
    if started && !has_problem {
        MttVddPnpState::Enabled
    } else if has_problem && problem == CM_PROB_DISABLED_CODE {
        MttVddPnpState::Disabled
    } else {
        MttVddPnpState::Problem
    }
}

#[cfg(windows)]
mod windows_pnp {
    use std::mem::size_of;

    use windows::{
        Win32::{
            Devices::DeviceAndDriverInstallation::{
                CM_DEVNODE_STATUS_FLAGS, CM_Get_DevNode_Status, CM_LOCATE_DEVNODE_NORMAL,
                CM_Locate_DevNodeW, CM_PROB, CONFIGRET, CR_ACCESS_DENIED, CR_SUCCESS, DICS_DISABLE,
                DICS_ENABLE, DICS_FLAG_GLOBAL, DIF_PROPERTYCHANGE, DIGCF_PRESENT, HDEVINFO,
                SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA, SP_PROPCHANGE_PARAMS, SPDRP_HARDWAREID,
                SetupDiCallClassInstaller, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
                SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
                SetupDiGetDeviceRegistryPropertyW, SetupDiSetClassInstallParamsW,
            },
            Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS},
        },
        core::{GUID, PCWSTR},
    };

    use super::{
        MTT_VDD_HARDWARE_ID, MttVddOpError, MttVddPnpDevice, MttVddPnpPort, MttVddPnpState,
        classify_mtt_devnode_status, is_mtt_pnp_elevation_code,
    };

    const GUID_DEVCLASS_DISPLAY: GUID = GUID::from_u128(0x4d36_e968_e325_11ce_bfc1_0800_2be1_0318);

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum RuntimeDeviceState {
        Enabled,
        Disabled,
        Problem,
    }

    impl RuntimeDeviceState {
        fn aggregate(self) -> MttVddPnpState {
            match self {
                Self::Enabled => MttVddPnpState::Enabled,
                Self::Disabled => MttVddPnpState::Disabled,
                Self::Problem => MttVddPnpState::Problem,
            }
        }
    }

    struct OwnedDevInfoSet(HDEVINFO);
    impl Drop for OwnedDevInfoSet {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created by `SetupDiGetClassDevsW` and is released only here.
                let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
            }
        }
    }

    fn pnp_error(context: &str, err: windows::core::Error) -> MttVddOpError {
        let code = err.code().0 as u32 & 0xFFFF;
        let detail = format!("{context} failed (Win32 error code {code}): {err}");
        if is_mtt_pnp_elevation_code(code) {
            MttVddOpError::ElevationRequired(format!(
                "{detail}; run as administrator or start the GhostDesk Windows system service"
            ))
        } else {
            MttVddOpError::PnpFailed(detail)
        }
    }

    fn configret_error(context: &str, rc: CONFIGRET) -> MttVddOpError {
        let detail = format!("{context} failed (CONFIGRET {})", rc.0);
        if rc == CR_ACCESS_DENIED {
            MttVddOpError::ElevationRequired(format!(
                "{detail}; run as administrator or start the GhostDesk Windows system service"
            ))
        } else {
            MttVddOpError::PnpFailed(detail)
        }
    }

    fn device_matches_hwid(
        dev_info: HDEVINFO,
        dev_data: &SP_DEVINFO_DATA,
        target: &str,
    ) -> Result<bool, MttVddOpError> {
        let mut required = 0u32;
        // SAFETY: Queries the property size first, then allocates that size and reads it.
        let first = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                dev_info,
                dev_data,
                SPDRP_HARDWAREID,
                None,
                None,
                Some(&mut required),
            )
        };
        if let Err(err) = first {
            let code = err.code().0 as u32 & 0xFFFF;
            if code != ERROR_INSUFFICIENT_BUFFER.0 {
                return Err(pnp_error("Reading the MttVDD hardware ID property", err));
            }
        }
        if required < 2 {
            return Ok(false);
        }
        let mut buf = vec![0u8; required as usize];
        // SAFETY: `buf` has exactly the `required` bytes from the first query.
        unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                dev_info,
                dev_data,
                SPDRP_HARDWAREID,
                None,
                Some(&mut buf),
                Some(&mut required),
            )
        }
        .map_err(|err| pnp_error("Reading the MttVDD hardware ID property", err))?;
        let units: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_le_bytes(*chunk))
            .collect();
        Ok(units
            .split(|&ch| ch == 0)
            .filter(|slice| !slice.is_empty())
            .any(|slice| String::from_utf16_lossy(slice).eq_ignore_ascii_case(target)))
    }

    fn device_runtime_state(
        dev_info: HDEVINFO,
        dev_data: &SP_DEVINFO_DATA,
    ) -> Result<RuntimeDeviceState, MttVddOpError> {
        let mut required = 0u32;
        let first =
            unsafe { SetupDiGetDeviceInstanceIdW(dev_info, dev_data, None, Some(&mut required)) };
        if let Err(err) = first {
            let code = err.code().0 as u32 & 0xFFFF;
            if code != ERROR_INSUFFICIENT_BUFFER.0 {
                return Err(pnp_error("Reading the MttVDD device instance ID", err));
            }
        }
        if required < 2 {
            return Err(MttVddOpError::PnpFailed(
                "Reading the MttVDD device instance ID returned an empty buffer".to_owned(),
            ));
        }
        let mut instance = vec![0u16; required as usize];
        unsafe {
            SetupDiGetDeviceInstanceIdW(
                dev_info,
                dev_data,
                Some(&mut instance),
                Some(&mut required),
            )
        }
        .map_err(|err| pnp_error("Reading the MttVDD device instance ID", err))?;
        if let Some(last) = instance.last_mut()
            && *last != 0
        {
            *last = 0;
        }
        let mut devinst = 0u32;
        // SAFETY: `instance` is a NUL-terminated UTF-16 instance ID and the output pointer is
        // valid.
        let locate_rc = unsafe {
            CM_Locate_DevNodeW(
                &mut devinst,
                PCWSTR(instance.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        };
        if locate_rc != CR_SUCCESS {
            return Err(configret_error(
                "Locating the MttVDD device node",
                locate_rc,
            ));
        }
        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        // SAFETY: `devinst` is a located device node, and the status/problem pointers are valid.
        let status_rc = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) };
        if status_rc != CR_SUCCESS {
            return Err(configret_error(
                "Querying the MttVDD device node status",
                status_rc,
            ));
        }
        let state = classify_mtt_devnode_status(status.0, problem.0);
        Ok(match state {
            MttVddPnpState::Enabled => RuntimeDeviceState::Enabled,
            MttVddPnpState::Disabled => RuntimeDeviceState::Disabled,
            MttVddPnpState::Problem => RuntimeDeviceState::Problem,
            MttVddPnpState::Missing => RuntimeDeviceState::Problem,
        })
    }

    fn matching_devices(
        target_hwid: &str,
    ) -> Result<(OwnedDevInfoSet, Vec<(SP_DEVINFO_DATA, RuntimeDeviceState)>), MttVddOpError> {
        // SAFETY: Read-only enumeration of present Display devices, including disabled nodes.
        let dev_info = unsafe {
            SetupDiGetClassDevsW(
                Some(&GUID_DEVCLASS_DISPLAY),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT,
            )
        }
        .map_err(|err| pnp_error("Enumerating the Display device info set", err))?;
        let set = OwnedDevInfoSet(dev_info);
        let mut matches = Vec::new();
        let mut index = 0u32;
        loop {
            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: Walks the device set by index until `ERROR_NO_MORE_ITEMS`.
            if let Err(err) = unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut dev_data) } {
                let code = err.code().0 as u32 & 0xFFFF;
                if code != ERROR_NO_MORE_ITEMS.0 {
                    return Err(pnp_error("Iterating the Display device nodes", err));
                }
                break;
            }
            index = index.saturating_add(1);
            if device_matches_hwid(set.0, &dev_data, target_hwid)? {
                let state = device_runtime_state(set.0, &dev_data)?;
                matches.push((dev_data, state));
            }
        }
        Ok((set, matches))
    }

    #[derive(Default)]
    pub struct WindowsMttVddPnpPort;

    impl MttVddPnpPort for WindowsMttVddPnpPort {
        fn enumerate_devices(&self) -> Result<Vec<MttVddPnpDevice>, MttVddOpError> {
            let (_set, matches) = matching_devices(MTT_VDD_HARDWARE_ID)?;
            Ok(matches
                .into_iter()
                .map(|(_, state)| MttVddPnpDevice {
                    hardware_id: MTT_VDD_HARDWARE_ID.to_owned(),
                    state: state.aggregate(),
                })
                .collect())
        }

        fn query_state(&self, hardware_id: &str) -> Result<MttVddPnpState, MttVddOpError> {
            let (_set, matches) = matching_devices(hardware_id)?;
            if matches.is_empty() {
                return Ok(MttVddPnpState::Missing);
            }
            if matches
                .iter()
                .all(|(_, state)| *state == RuntimeDeviceState::Disabled)
            {
                Ok(MttVddPnpState::Disabled)
            } else if matches
                .iter()
                .all(|(_, state)| *state == RuntimeDeviceState::Enabled)
            {
                Ok(MttVddPnpState::Enabled)
            } else {
                Ok(MttVddPnpState::Problem)
            }
        }

        fn set_enabled(&self, hardware_id: &str, enabled: bool) -> Result<(), MttVddOpError> {
            let (set, matches) = matching_devices(hardware_id)?;
            if matches.is_empty() {
                return Err(MttVddOpError::PipeUnavailable(format!(
                    "No MttVDD display device node with hardware ID {hardware_id} was found"
                )));
            }
            for (dev_data, state) in matches {
                let already_desired = matches!(
                    (enabled, state),
                    (true, RuntimeDeviceState::Enabled) | (false, RuntimeDeviceState::Disabled)
                );
                if already_desired {
                    continue;
                }
                let params = SP_PROPCHANGE_PARAMS {
                    ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                        cbSize: size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                        InstallFunction: DIF_PROPERTYCHANGE,
                    },
                    StateChange: if enabled { DICS_ENABLE } else { DICS_DISABLE },
                    Scope: DICS_FLAG_GLOBAL,
                    HwProfile: 0,
                };
                // SAFETY: `params` matches the size and type SetupAPI expects for the matched node.
                unsafe {
                    SetupDiSetClassInstallParamsW(
                        set.0,
                        Some(&dev_data),
                        Some(&params.ClassInstallHeader),
                        size_of::<SP_PROPCHANGE_PARAMS>() as u32,
                    )
                }
                .map_err(|err| {
                    pnp_error("Setting the MttVDD PnP property change parameters", err)
                })?;
                // SAFETY: Runs the class installer for DICS_ENABLE / DICS_DISABLE after setting the
                // change parameters.
                unsafe { SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set.0, Some(&dev_data)) }
                    .map_err(|err| {
                        let action = if enabled { "Enabling" } else { "Disabling" };
                        pnp_error(&format!("{action} the MttVDD display device node"), err)
                    })?;
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use windows_pnp::WindowsMttVddPnpPort;

#[cfg(not(windows))]
#[derive(Default)]
pub struct WindowsMttVddPnpPort;

#[cfg(not(windows))]
impl MttVddPnpPort for WindowsMttVddPnpPort {
    fn enumerate_devices(&self) -> Result<Vec<MttVddPnpDevice>, MttVddOpError> {
        Err(MttVddOpError::PnpFailed(
            "MttVDD PnP device control is not supported on non-Windows platforms".to_owned(),
        ))
    }

    fn query_state(&self, _hardware_id: &str) -> Result<MttVddPnpState, MttVddOpError> {
        Err(MttVddOpError::PnpFailed(
            "MttVDD PnP device control is not supported on non-Windows platforms".to_owned(),
        ))
    }

    fn set_enabled(&self, _hardware_id: &str, _enabled: bool) -> Result<(), MttVddOpError> {
        Err(MttVddOpError::PnpFailed(
            "MttVDD PnP device control is not supported on non-Windows platforms".to_owned(),
        ))
    }
}
