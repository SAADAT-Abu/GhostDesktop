//! @author kongweiguang

use std::time::Duration;
#[cfg(windows)]
use std::{mem::size_of, time::Instant};

#[cfg(windows)]
use windows::{
    Win32::Graphics::Gdi::{
        CDS_TYPE, ChangeDisplaySettingsExW, DEVMODE_FIELD_FLAGS, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER,
        DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY,
        DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS,
        ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplaySettingsExW,
    },
    core::PCWSTR,
};

#[cfg(windows)]
use crate::platform::virtual_display::{
    DisplayModeCandidate, DisplayTopologyEntry, classify_virtual_driver, format_disp_change_error,
    pick_plugged_virtual_adapter, select_best_display_mode,
};
use crate::{
    error::InfraError,
    platform::virtual_display::{
        DisplayAdapterInfo, DisplayTopologySnapshot, rank_usable_virtual_adapters,
    },
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OnlineIddInterfaces {
    pub mtt_vdd_pipe_online: bool,
    pub mtt_vdd_pipe_access_denied: bool,
    pub sudo_vda_online: bool,
    pub parsec_vdd_online: bool,
    pub amyuni_vdd_online: bool,
    pub mtt_vdd_pnp_ready: bool,
    pub mtt_vdd_pnp_query_failed: bool,
}

impl OnlineIddInterfaces {
    pub const fn has_any_connectable(&self) -> bool {
        (self.mtt_vdd_pipe_online && !self.mtt_vdd_pipe_access_denied)
            || (self.mtt_vdd_pnp_ready && !self.mtt_vdd_pipe_access_denied)
            || self.parsec_vdd_online
            || self.amyuni_vdd_online
    }

    pub const fn primary_driver_label(&self) -> Option<&'static str> {
        if (self.mtt_vdd_pipe_online || self.mtt_vdd_pnp_ready) && !self.mtt_vdd_pipe_access_denied
        {
            Some("Virtual Display Driver (MttVDD)")
        } else if self.parsec_vdd_online {
            Some("Parsec Virtual Display Adapter")
        } else if self.amyuni_vdd_online {
            Some("Amyuni Virtual Display (usbmmidd_v2)")
        } else {
            None
        }
    }
}

pub fn evaluate_virtual_display_capability<F>(
    interfaces: OnlineIddInterfaces,
    adapters: &[DisplayAdapterInfo],
    is_usable: F,
) -> bool
where
    F: FnMut(&DisplayAdapterInfo) -> bool,
{
    interfaces.has_any_connectable()
        || !rank_usable_virtual_adapters(adapters, is_usable).is_empty()
}

#[cfg(windows)]
pub(crate) fn enumerate_host_display_adapters() -> Result<Vec<DisplayAdapterInfo>, InfraError> {
    const MAX_ADAPTERS: u32 = 128;
    let mut adapters = Vec::new();
    for dev_num in 0..MAX_ADAPTERS {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: `device` is zeroed with the correct `cb`; `lpdevice` is `None` to enumerate local
        // adapters by index.
        let ok = unsafe { EnumDisplayDevicesW(None, dev_num, &mut device, 0) };
        if !ok.as_bool() {
            break;
        }
        let device_name = utf16_null_terminated(&device.DeviceName);
        let device_string = utf16_null_terminated(&device.DeviceString);
        let device_id = utf16_null_terminated(&device.DeviceID);
        let flags = device.StateFlags.0;
        let active = (flags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0) != 0;
        let primary = (flags & DISPLAY_DEVICE_PRIMARY_DEVICE.0) != 0;
        let mirroring_driver = (flags & DISPLAY_DEVICE_MIRRORING_DRIVER.0) != 0;
        let detected_virtual_driver = classify_virtual_driver(&device_string, &device_id);
        adapters.push(DisplayAdapterInfo {
            device_name,
            device_string,
            device_id,
            active,
            primary,
            mirroring_driver,
            detected_virtual_driver,
        });
    }
    Ok(adapters)
}

#[cfg(not(windows))]
pub(crate) fn enumerate_host_display_adapters() -> Result<Vec<DisplayAdapterInfo>, InfraError> {
    Ok(Vec::new())
}

#[cfg(windows)]
pub(crate) fn capture_host_topology_snapshot() -> Result<DisplayTopologySnapshot, InfraError> {
    let adapters = enumerate_host_display_adapters()?;
    let mut entries = Vec::with_capacity(adapters.len());
    for adapter in adapters {
        let mode = read_current_display_mode(&adapter.device_name);
        let (x, y, width, height, refresh_hz, bits_per_pel) = mode.unwrap_or_default();
        entries.push(DisplayTopologyEntry {
            device_name: adapter.device_name,
            device_string: adapter.device_string,
            device_id: adapter.device_id,
            active: adapter.active,
            primary: adapter.primary,
            position_x: x,
            position_y: y,
            width,
            height,
            refresh_hz,
            bits_per_pel,
            detected_virtual_driver: adapter.detected_virtual_driver,
        });
    }
    Ok(DisplayTopologySnapshot { entries })
}

#[cfg(not(windows))]
pub(crate) fn capture_host_topology_snapshot() -> Result<DisplayTopologySnapshot, InfraError> {
    Ok(DisplayTopologySnapshot {
        entries: Vec::new(),
    })
}

#[cfg(windows)]
pub(crate) fn enumerate_supported_modes(
    device_name: &str,
) -> Result<Vec<DisplayModeCandidate>, InfraError> {
    const MAX_MODES: u32 = 2048;
    let wide_name = to_wide_null(device_name);
    let mut modes = Vec::new();
    for index in 0..MAX_MODES {
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: `wide_name` is NUL-terminated; `dm` is zeroed with the correct `dmSize`.
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(wide_name.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(index),
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        };
        if !ok.as_bool() {
            break;
        }
        if dm.dmPelsWidth == 0
            || dm.dmPelsHeight == 0
            || (dm.dmBitsPerPel > 0 && dm.dmBitsPerPel < 16)
        {
            continue;
        }
        let refresh_hz = match u16::try_from(dm.dmDisplayFrequency) {
            Ok(hz) if hz > 1 => hz,
            _ => 60,
        };
        let candidate = DisplayModeCandidate {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            refresh_hz,
            bits_per_pel: dm.dmBitsPerPel,
        };
        if !modes.contains(&candidate) {
            modes.push(candidate);
        }
    }
    Ok(modes)
}

#[cfg(windows)]
pub(crate) fn is_windows_virtual_adapter_usable(adapter: &DisplayAdapterInfo) -> bool {
    if adapter.mirroring_driver || adapter.detected_virtual_driver.is_none() {
        return false;
    }
    if adapter.active {
        return true;
    }
    enumerate_supported_modes(&adapter.device_name)
        .map(|modes| !modes.is_empty())
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub(crate) fn is_windows_virtual_adapter_usable(_adapter: &DisplayAdapterInfo) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn has_usable_windows_virtual_display() -> bool {
    let interfaces = probe_online_idd_interfaces();
    if interfaces.has_any_connectable() {
        return true;
    }
    enumerate_host_display_adapters()
        .map(|adapters| {
            evaluate_virtual_display_capability(
                interfaces,
                &adapters,
                is_windows_virtual_adapter_usable,
            )
        })
        .unwrap_or(false)
}

#[cfg(windows)]
pub fn probe_online_idd_interfaces() -> OnlineIddInterfaces {
    use windows::{
        Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SEM_TIMEOUT, GetLastError},
        core::GUID,
    };

    use crate::platform::{
        win_idd_driver::{
            AMYUNI_USBMMIDD_GUID_U128, PARSEC_VDD_ADAPTER_GUID_U128, SUDO_VDA_INTERFACE_GUID_U128,
        },
        win_idd_mtt::MTT_VDD_PIPE_PATH,
    };

    #[link(name = "cfgmgr32")]
    unsafe extern "system" {
        fn CM_Get_Device_Interface_List_SizeW(
            len: *mut u32,
            interface_class_guid: *const GUID,
            device_id: *const u16,
            flags: u32,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitNamedPipeW(named_pipe_name: *const u16, timeout_ms: u32) -> i32;
    }

    let (mtt_vdd_pipe_online, mtt_vdd_pipe_access_denied) = {
        let wide_pipe = to_wide_null(MTT_VDD_PIPE_PATH);
        // SAFETY: `wide_pipe` is NUL-terminated; the 1ms timeout only probes whether the pipe
        // server is online and opens no handle.
        let ok = unsafe { WaitNamedPipeW(wide_pipe.as_ptr(), 1) };
        if ok != 0 {
            (true, false)
        } else {
            let err = unsafe { GetLastError() };
            if err == ERROR_SEM_TIMEOUT {
                (true, false)
            } else if err == ERROR_ACCESS_DENIED {
                (true, true)
            } else {
                (false, false)
            }
        }
    };

    let has_pnp_interface = |raw_guid: u128| -> bool {
        let guid = GUID::from_u128(raw_guid);
        let mut len = 0u32;
        // SAFETY: Read-only query for the length of the present
        // (`CM_GET_DEVICE_INTERFACE_LIST_PRESENT = 0`) interface list.
        let rc =
            unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &guid, std::ptr::null(), 0) };
        rc == 0 && len > 1
    };

    let (mtt_vdd_pnp_ready, mtt_vdd_pnp_query_failed) = {
        use crate::platform::{
            win_idd_mtt::MTT_VDD_DEFAULT_XML_PATH,
            win_mtt_pnp::{
                MTT_VDD_HARDWARE_ID, MttVddPnpPort, MttVddPnpState, WindowsMttVddPnpPort,
            },
        };
        match WindowsMttVddPnpPort.query_state(MTT_VDD_HARDWARE_ID) {
            Ok(state) => {
                let ready = !mtt_vdd_pipe_access_denied
                    && matches!(state, MttVddPnpState::Disabled | MttVddPnpState::Enabled)
                    && crate::platform::win_mtt_settings::mtt_vdd_config_is_ready(
                        std::path::Path::new(MTT_VDD_DEFAULT_XML_PATH),
                    );
                (ready, false)
            }
            Err(err) => {
                tracing::warn!(%err, "Failed to query the Root\\MttVDD PnP device status");
                (false, true)
            }
        }
    };

    OnlineIddInterfaces {
        mtt_vdd_pipe_online,
        mtt_vdd_pipe_access_denied,
        sudo_vda_online: has_pnp_interface(SUDO_VDA_INTERFACE_GUID_U128),
        parsec_vdd_online: has_pnp_interface(PARSEC_VDD_ADAPTER_GUID_U128),
        amyuni_vdd_online: has_pnp_interface(AMYUNI_USBMMIDD_GUID_U128),
        mtt_vdd_pnp_ready,
        mtt_vdd_pnp_query_failed,
    }
}

#[cfg(not(windows))]
pub fn probe_online_idd_interfaces() -> OnlineIddInterfaces {
    OnlineIddInterfaces::default()
}

#[cfg(windows)]
#[allow(dead_code)]
fn has_connectable_idd_interface() -> bool {
    probe_online_idd_interfaces().has_any_connectable()
}

#[cfg(windows)]
pub(crate) fn apply_in_memory_display_mode(
    device_name: &str,
    width: u32,
    height: u32,
    refresh_hz: u16,
) -> Result<(u32, u32), InfraError> {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{CreateEventW, WaitForSingleObject},
    };

    let wait_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()).ok() };
    let wait_ms = |ms: u32| {
        if let Some(ev) = wait_event {
            // SAFETY: The event is never signalled; waits at most `ms` for the driver mode table to
            // refresh.
            let _ = unsafe { WaitForSingleObject(ev, ms) };
        } else {
            std::thread::sleep(Duration::from_millis(u64::from(ms)));
        }
    };

    let mode_deadline = Instant::now() + Duration::from_millis(500);
    let mut supported = enumerate_supported_modes(device_name)?;
    while !supported
        .iter()
        .any(|m| m.width == width && m.height == height)
        && Instant::now() < mode_deadline
    {
        wait_ms(50);
        supported = enumerate_supported_modes(device_name)?;
    }

    let chosen = select_best_display_mode(&supported, width, height, refresh_hz).unwrap_or(
        DisplayModeCandidate {
            width,
            height,
            refresh_hz: refresh_hz.max(60),
            bits_per_pel: 32,
        },
    );

    let wide_name = to_wide_null(device_name);
    let dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmPelsWidth: chosen.width,
        dmPelsHeight: chosen.height,
        dmDisplayFrequency: u32::from(chosen.refresh_hz.max(30)),
        dmBitsPerPel: if chosen.bits_per_pel >= 16 {
            chosen.bits_per_pel
        } else {
            32
        },
        dmFields: DEVMODE_FIELD_FLAGS(
            DM_PELSWIDTH.0 | DM_PELSHEIGHT.0 | DM_DISPLAYFREQUENCY.0 | DM_BITSPERPEL.0,
        ),
        ..Default::default()
    };

    let apply_once = || -> Result<(), InfraError> {
        // SAFETY: Forces `CDS_TYPE(0)`: changes only this session's in-memory resolution and
        // refresh rate, never the registry.
        let rc = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(wide_name.as_ptr()),
                Some(&dm),
                None,
                CDS_TYPE(0),
                None,
            )
        };
        if rc != DISP_CHANGE_SUCCESSFUL {
            return Err(InfraError::VirtualDisplay {
                reason: format!(
                    "In-memory switch of virtual display {device_name} to {}x{}@{}Hz failed: {}",
                    chosen.width,
                    chosen.height,
                    chosen.refresh_hz,
                    format_disp_change_error(rc.0)
                ),
            });
        }
        Ok(())
    };

    let res = (|| -> Result<(u32, u32), InfraError> {
        apply_once()?;
        let applied = read_current_display_mode(device_name)
            .filter(|&(_, _, w, h, _, _)| w > 0 && h > 0)
            .map(|(_, _, w, h, _, _)| (w, h))
            .unwrap_or((chosen.width, chosen.height));
        Ok(applied)
    })();

    if let Some(ev) = wait_event
        && !ev.is_invalid()
    {
        // SAFETY: Closes the matching temporary wait event.
        let _ = unsafe { CloseHandle(HANDLE(ev.0)) };
    }
    res
}

#[cfg(windows)]
pub(crate) fn wait_for_plugged_virtual_adapter(
    previously_claimed: &[String],
    preferred_selector: Option<&str>,
    timeout: Duration,
) -> Result<DisplayAdapterInfo, InfraError> {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{CreateEventW, WaitForSingleObject},
    };

    let deadline = Instant::now() + timeout;
    // SAFETY: Creates an unnamed manual-reset event for a bounded wait; the handle is closed right
    // after.
    let wait_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()).ok() };
    let res = loop {
        let adapters = enumerate_host_display_adapters()?;
        if let Some(found) = pick_plugged_virtual_adapter(
            &adapters,
            is_windows_virtual_adapter_usable,
            previously_claimed,
            preferred_selector,
            false,
        ) {
            break Ok(found);
        }
        if Instant::now() >= deadline {
            if let Some(found) = pick_plugged_virtual_adapter(
                &adapters,
                is_windows_virtual_adapter_usable,
                previously_claimed,
                preferred_selector,
                true,
            ) {
                break Ok(found);
            }
            break Err(InfraError::VirtualDisplay {
                reason: "The IddCx driver accepted the plug-in command, but Windows did not enumerate a usable virtual display output within the timeout (if you use the old usbmmidd_v2 on Windows 11 24H2+, switch to the WHQL-signed MttVDD driver)".to_owned(),
            });
        }
        if let Some(ev) = wait_event {
            // SAFETY: The event is never signalled; yields at most 40ms so PnP can finish
            // `IddCxMonitorArrival`.
            let _ = unsafe { WaitForSingleObject(ev, 40) };
        }
    };
    if let Some(ev) = wait_event
        && !ev.is_invalid()
    {
        // SAFETY: Closes the matching temporary wait event.
        let _ = unsafe { CloseHandle(HANDLE(ev.0)) };
    }
    res
}

#[cfg(not(windows))]
pub(crate) fn wait_for_plugged_virtual_adapter(
    _previously_claimed: &[String],
    _preferred_selector: Option<&str>,
    _timeout: Duration,
) -> Result<DisplayAdapterInfo, InfraError> {
    Err(InfraError::VirtualDisplay {
        reason: "This operating system does not support mounting Windows IddCx virtual displays"
            .to_owned(),
    })
}

#[cfg(windows)]
pub(crate) fn read_current_display_mode(
    device_name: &str,
) -> Option<(i32, i32, u32, u32, u16, u32)> {
    let wide_name = to_wide_null(device_name);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `wide_name` is NUL-terminated and `dm` has the correct size.
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(wide_name.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    };
    if !ok.as_bool() {
        return None;
    }
    // SAFETY: `dmPosition` is the display branch of `DEVMODEW`, valid after
    // `EnumDisplaySettingsExW`.
    let (x, y) = unsafe {
        (
            dm.Anonymous1.Anonymous2.dmPosition.x,
            dm.Anonymous1.Anonymous2.dmPosition.y,
        )
    };
    let hz = u16::try_from(dm.dmDisplayFrequency).unwrap_or(60);
    Some((x, y, dm.dmPelsWidth, dm.dmPelsHeight, hz, dm.dmBitsPerPel))
}

#[cfg(windows)]
pub(crate) fn utf16_null_terminated(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

#[cfg(windows)]
pub(crate) fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
