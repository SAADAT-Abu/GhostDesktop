//! @author kongweiguang

#[path = "win_service_ops.rs"]
mod ops;

pub use ops::{
    HostServiceRuntimeState, ensure_service_data_dir_acl, install_or_update_windows_service,
    query_windows_service_status,
};

#[cfg(windows)]
use std::sync::Mutex;
use std::{path::PathBuf, sync::Arc};

use crate::error::InfraError;

pub const GHOSTDESK_SERVICE_NAME: &str = "GhostDeskHostService";

pub const GHOSTDESK_SERVICE_DISPLAY_NAME: &str = "GhostDesk Remote Desktop Host Service";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowsServiceConfig {
    pub service_name: String,
    pub display_name: String,
    pub binary_path: PathBuf,
    pub config_root: Option<PathBuf>,
}

impl WindowsServiceConfig {
    pub fn for_current_exe(service_name: impl Into<String>) -> Result<Self, InfraError> {
        let binary_path = std::env::current_exe().map_err(|err| {
            InfraError::storage_io("Getting the current host executable path", err)
        })?;
        Ok(Self {
            service_name: service_name.into(),
            display_name: GHOSTDESK_SERVICE_DISPLAY_NAME.to_owned(),
            binary_path,
            config_root: None,
        })
    }

    pub fn build_service_command_line(&self) -> Result<String, InfraError> {
        use crate::platform::win_session::quote_windows_command_arg;

        validate_service_name(&self.service_name)?;
        let exe = self.binary_path.to_str().ok_or_else(|| {
            InfraError::invalid_input(
                "binary_path",
                "The executable path contains non-UTF-8 characters",
            )
        })?;
        if exe.trim().is_empty() {
            return Err(InfraError::invalid_input(
                "binary_path",
                "The executable path cannot be empty",
            ));
        }
        let mut cmd = format!(
            "{} --run-service --service-name {}",
            quote_windows_command_arg(exe, true)?,
            self.service_name
        );
        if let Some(root) = &self.config_root {
            let root_str = root.to_str().ok_or_else(|| {
                InfraError::invalid_input(
                    "config_root",
                    "The config directory path contains non-UTF-8 characters",
                )
            })?;
            if root_str.trim().is_empty() {
                return Err(InfraError::invalid_input(
                    "config_root",
                    "The config directory path cannot be empty",
                ));
            }
            cmd.push_str(" --config-root ");
            cmd.push_str(&quote_windows_command_arg(root_str, true)?);
        }
        Ok(cmd)
    }
}

pub struct ServiceDispatchHooks {
    pub on_stop: Arc<dyn Fn() + Send + Sync>,
    pub on_session_change: Arc<dyn Fn(u32) + Send + Sync>,
    pub run_body: Box<dyn FnOnce() -> Result<(), InfraError> + Send>,
}

pub fn validate_service_name(name: &str) -> Result<(), InfraError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name || trimmed.len() > 128 {
        return Err(InfraError::invalid_input(
            "service_name",
            "The Windows service name must be 1 to 128 bytes long with no leading or trailing whitespace",
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(InfraError::invalid_input(
            "service_name",
            "The Windows service name only allows ASCII letters, digits, '-' and '_'",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn install_windows_service(config: &WindowsServiceConfig) -> Result<(), InfraError> {
    use windows::Win32::System::Services::{
        CreateServiceW, OpenSCManagerW, SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS,
        SERVICE_AUTO_START, SERVICE_ERROR_NORMAL, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows::core::PCWSTR;

    let cmd_line = config.build_service_command_line()?;
    let service_name_w = to_wide_null(&config.service_name);
    let display_name_w = to_wide_null(&config.display_name);
    let cmd_line_w = to_wide_null(&cmd_line);

    // SAFETY: Opens the local SCM database; an RAII guard releases the handle.
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CREATE_SERVICE) }
        .map_err(|err| InfraError::InvalidInput {
            field: "scm",
            reason: format!("Failed to open the Windows Service Control Manager (run with administrator rights): {err}"),
        })?;
    let _scm_guard = ScHandleGuard(scm);

    // SAFETY: All wide strings are NUL-terminated and outlive the call; an RAII guard releases the
    // returned handle.
    let service = unsafe {
        CreateServiceW(
            scm,
            PCWSTR(service_name_w.as_ptr()),
            PCWSTR(display_name_w.as_ptr()),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(cmd_line_w.as_ptr()),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .map_err(|err| InfraError::InvalidInput {
        field: "service",
        reason: format!(
            "Failed to register Windows service {}: {err}",
            config.service_name
        ),
    })?;
    let _svc_guard = ScHandleGuard(service);
    Ok(())
}

#[cfg(windows)]
pub fn uninstall_windows_service(service_name: &str) -> Result<(), InfraError> {
    use windows::Win32::{
        Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
        System::Services::{
            ControlService, DeleteService, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
            SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS, SERVICE_STATUS, SERVICE_STOP,
        },
    };
    use windows::core::PCWSTR;

    const DELETE_RIGHT: u32 = 0x0001_0000;
    validate_service_name(service_name)?;
    let service_name_w = to_wide_null(service_name);

    // SAFETY: Opens the local SCM; an RAII guard closes it.
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
        .map_err(|err| InfraError::InvalidInput {
            field: "scm",
            reason: format!("Failed to open the Windows Service Control Manager (run with administrator rights): {err}"),
        })?;
    let _scm_guard = ScHandleGuard(scm);

    // SAFETY: `service_name_w` is NUL-terminated; only stop, query and delete access is requested.
    let service = match unsafe {
        OpenServiceW(
            scm,
            PCWSTR(service_name_w.as_ptr()),
            SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE_RIGHT,
        )
    } {
        Ok(handle) => handle,
        Err(err) => {
            let last = unsafe { GetLastError() };
            if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult()
                || last == ERROR_SERVICE_DOES_NOT_EXIST
            {
                return Ok(());
            }
            return Err(InfraError::InvalidInput {
                field: "service",
                reason: format!("Failed to open Windows service {service_name}: {err}"),
            });
        }
    };
    let _svc_guard = ScHandleGuard(service);

    let mut status = SERVICE_STATUS::default();
    // SAFETY: `status` is initialized.
    let _ = unsafe { ControlService(service, SERVICE_CONTROL_STOP, &mut status) };
    if !ops::wait_service_stopped_bounded(service) {
        return Err(InfraError::InvalidInput {
            field: "service",
            reason:
                "Timed out waiting for the Windows service to stop. Try uninstalling again later"
                    .to_owned(),
        });
    }

    // SAFETY: The handle has `DELETE` access and is owned by a guard.
    unsafe { DeleteService(service) }.map_err(|err| InfraError::InvalidInput {
        field: "service",
        reason: format!("Failed to delete Windows service {service_name}: {err}"),
    })?;
    Ok(())
}

#[cfg(windows)]
pub fn run_windows_service_dispatcher(
    service_name: &str,
    hooks: ServiceDispatchHooks,
) -> Result<(), InfraError> {
    use windows::Win32::System::Services::{SERVICE_TABLE_ENTRYW, StartServiceCtrlDispatcherW};
    use windows::core::PWSTR;

    validate_service_name(service_name)?;
    {
        let mut slot = DISPATCH_STATE
            .lock()
            .map_err(|_| InfraError::InvalidInput {
                field: "service_dispatch",
                reason: "The Windows service dispatcher state lock is poisoned".to_owned(),
            })?;
        if slot.is_some() {
            return Err(InfraError::invalid_input(
                "service_dispatch",
                "This process already has an active Windows service dispatcher",
            ));
        }
        *slot = Some(ActiveServiceState {
            service_name: service_name.to_owned(),
            hooks: Some(hooks),
            status_handle: None,
            on_stop: None,
            on_session_change: None,
            run_result: Ok(()),
        });
    }

    let mut name_wide = to_wide_null(service_name);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name_wide.as_mut_ptr()),
            lpServiceProc: Some(windows_service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];

    // SAFETY: `table` ends with an empty `SERVICE_TABLE_ENTRYW`, and `name_wide` stays valid during
    // dispatch.
    let dispatch_res = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };

    let final_state = DISPATCH_STATE
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());

    if let Err(err) = dispatch_res {
        return Err(InfraError::InvalidInput {
            field: "scm_dispatcher",
            reason: format!(
                "Failed to start the Windows SCM dispatcher (`--run-service` must be launched by the Windows Service Control Manager; for foreground debugging use `--run-console`): {err}"
            ),
        });
    }
    match final_state {
        Some(state) => state.run_result,
        None => Ok(()),
    }
}

#[cfg(not(windows))]
pub fn install_windows_service(config: &WindowsServiceConfig) -> Result<(), InfraError> {
    let _ = config.build_service_command_line()?;
    Err(InfraError::invalid_input(
        "platform",
        "This is not Windows, so SCM service installation is not supported (on Linux use systemd + `--run-console`)",
    ))
}

#[cfg(not(windows))]
pub fn uninstall_windows_service(service_name: &str) -> Result<(), InfraError> {
    validate_service_name(service_name)?;
    Err(InfraError::invalid_input(
        "platform",
        "This is not Windows, so SCM service uninstallation is not supported",
    ))
}

#[cfg(not(windows))]
pub fn run_windows_service_dispatcher(
    service_name: &str,
    _hooks: ServiceDispatchHooks,
) -> Result<(), InfraError> {
    validate_service_name(service_name)?;
    Err(InfraError::invalid_input(
        "platform",
        "This is not Windows; use `--run-console` mode to run the daemon",
    ))
}

#[cfg(windows)]
pub(super) struct ScHandleGuard(pub(super) windows::Win32::System::Services::SC_HANDLE);

#[cfg(windows)]
impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: The handle came from `OpenSCManagerW`/`CreateServiceW`/`OpenServiceW` and is
            // closed only once.
            let _ = unsafe { windows::Win32::System::Services::CloseServiceHandle(self.0) };
        }
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct SendStatusHandle(windows::Win32::System::Services::SERVICE_STATUS_HANDLE);

#[cfg(windows)]
// SAFETY: `SERVICE_STATUS_HANDLE` is an identifier issued by the SCM; Windows allows
// `SetServiceStatus` from any thread.
unsafe impl Send for SendStatusHandle {}

#[cfg(windows)]
struct ActiveServiceState {
    service_name: String,
    hooks: Option<ServiceDispatchHooks>,
    status_handle: Option<SendStatusHandle>,
    on_stop: Option<Arc<dyn Fn() + Send + Sync>>,
    on_session_change: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    run_result: Result<(), InfraError>,
}

#[cfg(windows)]
static DISPATCH_STATE: Mutex<Option<ActiveServiceState>> = Mutex::new(None);

#[cfg(windows)]
unsafe extern "system" fn windows_service_main(_argc: u32, _argv: *mut windows::core::PWSTR) {
    use windows::Win32::System::Services::{
        RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN,
        SERVICE_ACCEPT_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STOP_PENDING,
        SERVICE_STOPPED,
    };
    use windows::core::PCWSTR;

    let (service_name, hooks) = {
        let Ok(mut guard) = DISPATCH_STATE.lock() else {
            return;
        };
        let Some(state) = guard.as_mut() else {
            return;
        };
        let Some(hooks) = state.hooks.take() else {
            return;
        };
        state.on_stop = Some(Arc::clone(&hooks.on_stop));
        state.on_session_change = Some(Arc::clone(&hooks.on_session_change));
        (state.service_name.clone(), hooks)
    };

    let name_wide = to_wide_null(&service_name);
    // SAFETY: `name_wide` is NUL-terminated and `windows_service_control_handler` is a valid
    // `extern "system"` callback.
    let Ok(status_handle) = (unsafe {
        RegisterServiceCtrlHandlerExW(
            PCWSTR(name_wide.as_ptr()),
            Some(windows_service_control_handler),
            None,
        )
    }) else {
        return;
    };

    if let Ok(mut guard) = DISPATCH_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        state.status_handle = Some(SendStatusHandle(status_handle));
    }

    report_service_status(status_handle, SERVICE_START_PENDING, 0, 0, 5_000);
    report_service_status(
        status_handle,
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE,
        0,
        0,
    );

    let outcome = (hooks.run_body)();
    let exit_code = u32::from(outcome.is_err());

    report_service_status(status_handle, SERVICE_STOP_PENDING, 0, exit_code, 5_000);
    if let Ok(mut guard) = DISPATCH_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        state.run_result = outcome;
    }
    report_service_status(status_handle, SERVICE_STOPPED, 0, exit_code, 0);
}

#[cfg(windows)]
unsafe extern "system" fn windows_service_control_handler(
    control: u32,
    event_type: u32,
    _event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    use windows::Win32::{
        Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR},
        System::Services::{
            SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
            SERVICE_CONTROL_STOP, SERVICE_STOP_PENDING,
        },
    };

    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            let (status_handle, on_stop) = DISPATCH_STATE
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(|s| (s.status_handle, s.on_stop.clone())))
                .unwrap_or((None, None));
            if let Some(handle) = status_handle {
                report_service_status(handle.0, SERVICE_STOP_PENDING, 0, 0, 8_000);
            }
            if let Some(callback) = on_stop {
                callback();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            let on_change = DISPATCH_STATE
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().and_then(|s| s.on_session_change.clone()));
            if let Some(callback) = on_change {
                callback(event_type);
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

#[cfg(windows)]
fn report_service_status(
    handle: windows::Win32::System::Services::SERVICE_STATUS_HANDLE,
    current_state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE,
    controls_accepted: u32,
    exit_code: u32,
    wait_hint_ms: u32,
) {
    use windows::Win32::System::Services::{
        SERVICE_STATUS, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    };

    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: current_state,
        dwControlsAccepted: controls_accepted,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint_ms,
    };
    // SAFETY: `handle` came from this process's `RegisterServiceCtrlHandlerExW`, and `status` is
    // valid on the stack.
    let _ = unsafe { SetServiceStatus(handle, &status) };
}

#[cfg(windows)]
pub(super) fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
