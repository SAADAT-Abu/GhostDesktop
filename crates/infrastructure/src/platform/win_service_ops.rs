//! @author kongweiguang

use std::path::Path;

use crate::error::InfraError;

use super::{WindowsServiceConfig, validate_service_name};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostServiceRuntimeState {
    NotInstalled,
    Stopped,
    StartPending,
    Running,
    StopPending,
    Unsupported,
}

impl HostServiceRuntimeState {
    pub const fn is_active_or_starting(self) -> bool {
        matches!(self, Self::Running | Self::StartPending)
    }
}

#[cfg(windows)]
pub fn query_windows_service_status(
    service_name: &str,
) -> Result<HostServiceRuntimeState, InfraError> {
    use windows::Win32::{
        Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
        System::Services::{
            OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
            SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
            SERVICE_STOP_PENDING, SERVICE_STOPPED,
        },
    };
    use windows::core::PCWSTR;

    use super::{ScHandleGuard, to_wide_null};

    validate_service_name(service_name)?;
    let name_w = to_wide_null(service_name);

    // SAFETY: Opens the local SCM with connect access only; an RAII guard releases the handle.
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
        .map_err(|err| InfraError::InvalidInput {
            field: "scm",
            reason: format!("Failed to connect to the Windows Service Control Manager to query the status: {err}"),
        })?;
    let _scm_guard = ScHandleGuard(scm);

    // SAFETY: `name_w` is NUL-terminated; only `SERVICE_QUERY_STATUS` is requested.
    let service = match unsafe { OpenServiceW(scm, PCWSTR(name_w.as_ptr()), SERVICE_QUERY_STATUS) }
    {
        Ok(handle) => handle,
        Err(err) => {
            let last = unsafe { GetLastError() };
            if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult()
                || last == ERROR_SERVICE_DOES_NOT_EXIST
            {
                return Ok(HostServiceRuntimeState::NotInstalled);
            }
            return Err(InfraError::InvalidInput {
                field: "service",
                reason: format!("Failed to query Windows service {service_name}: {err}"),
            });
        }
    };
    let _svc_guard = ScHandleGuard(service);

    let mut status = SERVICE_STATUS::default();
    // SAFETY: `service` is valid with `SERVICE_QUERY_STATUS` access.
    unsafe { QueryServiceStatus(service, &mut status) }.map_err(|err| {
        InfraError::InvalidInput {
            field: "service_status",
            reason: format!("Failed to read the status of Windows service {service_name}: {err}"),
        }
    })?;

    Ok(match status.dwCurrentState {
        SERVICE_RUNNING => HostServiceRuntimeState::Running,
        SERVICE_START_PENDING => HostServiceRuntimeState::StartPending,
        SERVICE_STOP_PENDING => HostServiceRuntimeState::StopPending,
        SERVICE_STOPPED => HostServiceRuntimeState::Stopped,
        _ => HostServiceRuntimeState::Stopped,
    })
}

#[cfg(not(windows))]
pub fn query_windows_service_status(
    service_name: &str,
) -> Result<HostServiceRuntimeState, InfraError> {
    validate_service_name(service_name)?;
    Ok(HostServiceRuntimeState::Unsupported)
}

#[cfg(windows)]
pub fn ensure_service_data_dir_acl(dir: &Path) -> Result<(), InfraError> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SYSTEM_SID_ACL: &str = "*S-1-5-18:(OI)(CI)F";
    const ADMINS_SID_ACL: &str = "*S-1-5-32-544:(OI)(CI)F";

    std::fs::create_dir_all(dir)
        .map_err(|err| InfraError::storage_io("Creating the system service data directory", err))?;

    let system_root = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    let icacls_path = system_root.join("System32").join("icacls.exe");
    let output = Command::new(&icacls_path)
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", SYSTEM_SID_ACL, ADMINS_SID_ACL])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| InfraError::SystemControl {
            action: "service_dir_acl",
            reason: format!(
                "Calling {} to lock the service data directory permissions failed: {err}",
                icacls_path.display()
            ),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(InfraError::SystemControl {
            action: "service_dir_acl",
            reason: format!(
                "Configuring the ACL of service data directory {} failed (exit={:?}): {} {}",
                dir.display(),
                output.status.code(),
                stdout.trim(),
                stderr.trim()
            ),
        });
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn ensure_service_data_dir_acl(dir: &Path) -> Result<(), InfraError> {
    std::fs::create_dir_all(dir)
        .map_err(|err| InfraError::storage_io("Creating the system service data directory", err))
}

#[cfg(windows)]
const SERVICE_STOP_POLL_INTERVAL_MS: u64 = 250;

#[cfg(windows)]
const SERVICE_STOP_POLL_MAX_ATTEMPTS: usize = 48;

#[cfg(windows)]
const CREATE_SERVICE_DELETE_RETRY_LIMIT: usize = 20;

#[cfg(windows)]
pub fn install_or_update_windows_service(config: &WindowsServiceConfig) -> Result<(), InfraError> {
    use std::time::{Duration, Instant};

    use windows::Win32::{
        Foundation::{
            ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_EXISTS, ERROR_SERVICE_MARKED_FOR_DELETE,
            GetLastError,
        },
        System::Services::{
            ChangeServiceConfig2W, ChangeServiceConfigW, CreateServiceW, OpenSCManagerW,
            OpenServiceW, QueryServiceStatus, SC_ACTION, SC_ACTION_RESTART, SC_MANAGER_CONNECT,
            SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
            SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW,
            SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOP_PENDING,
            SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
        },
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::{ScHandleGuard, to_wide_null};

    if let Some(root) = &config.config_root {
        ensure_service_data_dir_acl(root)?;
    }

    if let Err(err) = crate::platform::win_power_win32::ensure_software_sas_generation_enabled() {
        tracing::warn!(
            %err,
            "Failed to enable the SoftwareSASGeneration policy while installing the Windows service; Ctrl+Alt+Del on the lock screen may be limited by group policy"
        );
    }

    let cmd_line = config.build_service_command_line()?;
    let service_name_w = to_wide_null(&config.service_name);
    let display_name_w = to_wide_null(&config.display_name);
    let cmd_line_w = to_wide_null(&cmd_line);

    // SAFETY: Opens the local SCM with `SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE` (needs
    // administrator); an RAII guard releases it.
    let scm = unsafe {
        OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
        )
    }
    .map_err(|err| InfraError::InvalidInput {
        field: "scm",
        reason: format!("Failed to open the Windows Service Control Manager (run with administrator rights): {err}"),
    })?;
    let _scm_guard = ScHandleGuard(scm);

    let mut marked_delete_retries = 0usize;
    let service = loop {
        // SAFETY: All wide strings are NUL-terminated and outlive the call; `ScHandleGuard`
        // releases the returned handle.
        match unsafe {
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
        } {
            Ok(handle) => break ScHandleGuard(handle),
            Err(err) => {
                let last = unsafe { GetLastError() };
                if (err.code() == ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult()
                    || last == ERROR_SERVICE_MARKED_FOR_DELETE)
                    && marked_delete_retries < CREATE_SERVICE_DELETE_RETRY_LIMIT
                {
                    marked_delete_retries += 1;
                    std::thread::sleep(Duration::from_millis(SERVICE_STOP_POLL_INTERVAL_MS));
                    continue;
                }
                if err.code() == ERROR_SERVICE_EXISTS.to_hresult() || last == ERROR_SERVICE_EXISTS {
                    let existing = ScHandleGuard(
                        unsafe {
                            OpenServiceW(scm, PCWSTR(service_name_w.as_ptr()), SERVICE_ALL_ACCESS)
                        }
                        .map_err(|open_err| InfraError::InvalidInput {
                            field: "service",
                            reason: format!(
                                "Failed to open the existing Windows service {}: {open_err}",
                                config.service_name
                            ),
                        })?,
                    );
                    // SAFETY: All wide strings are NUL-terminated and outlive the call.
                    unsafe {
                        ChangeServiceConfigW(
                            existing.0,
                            SERVICE_WIN32_OWN_PROCESS,
                            SERVICE_AUTO_START,
                            SERVICE_ERROR_NORMAL,
                            PCWSTR(cmd_line_w.as_ptr()),
                            PCWSTR::null(),
                            None,
                            PCWSTR::null(),
                            PCWSTR::null(),
                            PCWSTR::null(),
                            PCWSTR(display_name_w.as_ptr()),
                        )
                    }
                    .map_err(|cfg_err| InfraError::InvalidInput {
                        field: "service",
                        reason: format!(
                            "Failed to update the startup config of Windows service {}: {cfg_err}",
                            config.service_name
                        ),
                    })?;
                    break existing;
                }
                return Err(InfraError::InvalidInput {
                    field: "service",
                    reason: format!(
                        "Failed to register Windows service {}: {err}",
                        config.service_name
                    ),
                });
            }
        }
    };

    let mut actions = [
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 5_000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 5_000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 10_000,
        },
    ];
    let failure_actions = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 86_400,
        lpRebootMsg: PWSTR::null(),
        lpCommand: PWSTR::null(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    // SAFETY: `failure_actions` and `actions` live on the stack, and the count matches the pointer.
    let _ = unsafe {
        ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some((&failure_actions as *const SERVICE_FAILURE_ACTIONSW).cast()),
        )
    };

    let mut last_stop_poll_state = None;
    for _ in 0..SERVICE_STOP_POLL_MAX_ATTEMPTS {
        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(service.0, &mut status) }.is_err() {
            last_stop_poll_state = None;
            break;
        }
        last_stop_poll_state = Some(status.dwCurrentState);
        if status.dwCurrentState == SERVICE_RUNNING {
            return Ok(());
        }
        if status.dwCurrentState != SERVICE_STOP_PENDING {
            break;
        }
        std::thread::sleep(Duration::from_millis(SERVICE_STOP_POLL_INTERVAL_MS));
    }
    if last_stop_poll_state == Some(SERVICE_STOP_PENDING) {
        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(service.0, &mut status) }.is_ok() {
            if status.dwCurrentState == SERVICE_RUNNING {
                return Ok(());
            }
            if status.dwCurrentState == SERVICE_STOP_PENDING {
                return Err(InfraError::InvalidInput {
                    field: "service_start",
                    reason: "The Windows service is stopping and did not finish within the timeout. Try again later".to_owned(),
                });
            }
        }
    }

    // SAFETY: No extra start arguments; on 1056 (ERROR_SERVICE_ALREADY_RUNNING) the SCM is queried
    // to tell running, stopping and just-stopped apart.
    if let Err(err) = unsafe { StartServiceW(service.0, None) } {
        let last = unsafe { GetLastError() };
        if err.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult()
            || last == ERROR_SERVICE_ALREADY_RUNNING
        {
            let mut status = SERVICE_STATUS::default();
            if unsafe { QueryServiceStatus(service.0, &mut status) }.is_ok() {
                if status.dwCurrentState == SERVICE_RUNNING {
                    return Ok(());
                }
                let should_retry_start = match status.dwCurrentState {
                    SERVICE_STOP_PENDING => {
                        if !wait_service_stopped_bounded(service.0) {
                            return Err(InfraError::InvalidInput {
                                field: "service_start",
                                reason: "The Windows service is stopping and did not finish within the timeout. Try again later"
                                    .to_owned(),
                            });
                        }
                        true
                    }
                    SERVICE_STOPPED => true,
                    _ => false,
                };
                if should_retry_start
                    && let Err(retry_err) = unsafe { StartServiceW(service.0, None) }
                {
                    let retry_last = unsafe { GetLastError() };
                    if retry_err.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult()
                        && retry_last != ERROR_SERVICE_ALREADY_RUNNING
                    {
                        return Err(InfraError::InvalidInput {
                            field: "service_start",
                            reason: format!(
                                "Failed to start Windows service {}: {retry_err}",
                                config.service_name
                            ),
                        });
                    }
                }
            }
        } else {
            return Err(InfraError::InvalidInput {
                field: "service_start",
                reason: format!(
                    "Failed to start Windows service {}: {err}",
                    config.service_name
                ),
            });
        }
    }

    let start_deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_start_pending = false;
    let mut last_state = SERVICE_STOPPED;
    while Instant::now() < start_deadline {
        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(service.0, &mut status) }.is_ok() {
            last_state = status.dwCurrentState;
            if status.dwCurrentState == SERVICE_RUNNING {
                return Ok(());
            }
            if status.dwCurrentState == SERVICE_START_PENDING {
                saw_start_pending = true;
            } else if status.dwCurrentState == SERVICE_STOPPED && saw_start_pending {
                return Err(InfraError::InvalidInput {
                    field: "service_start",
                    reason: format!(
                        "Windows service {} stopped unexpectedly after starting (win32_exit={})",
                        config.service_name, status.dwWin32ExitCode
                    ),
                });
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(InfraError::InvalidInput {
        field: "service_start",
        reason: format!(
            "Timed out waiting for Windows service {} to reach the running state (last state code: {:?})",
            config.service_name, last_state
        ),
    })
}

#[cfg(not(windows))]
pub fn install_or_update_windows_service(config: &WindowsServiceConfig) -> Result<(), InfraError> {
    let _ = config.build_service_command_line()?;
    Err(InfraError::invalid_input(
        "platform",
        "This is not Windows, so SCM service installation is not supported",
    ))
}

#[cfg(windows)]
pub(super) fn wait_service_stopped_bounded(
    service: windows::Win32::System::Services::SC_HANDLE,
) -> bool {
    use std::time::Duration;
    use windows::Win32::System::Services::{QueryServiceStatus, SERVICE_STATUS, SERVICE_STOPPED};

    for _ in 0..SERVICE_STOP_POLL_MAX_ATTEMPTS {
        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(service, &mut status) }.is_ok()
            && status.dwCurrentState == SERVICE_STOPPED
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(SERVICE_STOP_POLL_INTERVAL_MS));
    }
    let mut status = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(service, &mut status) }.is_ok()
        && status.dwCurrentState == SERVICE_STOPPED
}
