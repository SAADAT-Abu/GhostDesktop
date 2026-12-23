//! @author kongweiguang

use std::{os::windows::io::AsRawHandle, time::Duration};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_GROUPS,
            TOKEN_QUERY, TOKEN_USER, TokenGroups, TokenUser,
        },
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
        },
        System::{
            Pipes::{
                CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
                PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
                PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
            },
            RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken},
            SystemServices::{SE_GROUP_ENABLED, SE_GROUP_USE_FOR_DENY_ONLY},
            Threading::{
                OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
    },
    core::{PCWSTR, PWSTR},
};

use super::{
    HOST_CONTROL_PIPE_SDDL, HostServiceRequest, HostServiceResponse, read_host_ipc_frame,
    write_host_ipc_frame,
};
use crate::error::InfraError;

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: The handle was returned by Win32 for exclusive use and is released only here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn create_host_control_pipe_server(
    pipe_name: &str,
    first_instance: bool,
) -> Result<tokio::net::windows::named_pipe::NamedPipeServer, InfraError> {
    if !pipe_name.starts_with(r"\\.\pipe\") || pipe_name.len() <= r"\\.\pipe\".len() {
        return Err(InfraError::InvalidInput {
            field: "pipe_name",
            reason: format!("Invalid Windows named pipe path: {pipe_name}"),
        });
    }

    let sddl_wide: Vec<u16> = HOST_CONTROL_PIPE_SDDL
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let pipe_wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();

    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `sddl_wide` is NUL-terminated; `sd` is freed with `LocalFree` right after
    // `CreateNamedPipeW`.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|err| InfraError::InvalidInput {
        field: "pipe_sddl",
        reason: format!("Failed to compile the control plane named pipe SDDL: {err}"),
    })?;

    let sec_attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }

    // SAFETY: Passes a descriptor limited to `SY + BA + IU` plus `PIPE_REJECT_REMOTE_CLIENTS` to
    // block access over SMB.
    let raw_handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(pipe_wide.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            Some(&sec_attrs),
        )
    };
    // SAFETY: The kernel has copied the descriptor, so its heap allocation can be freed now.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }

    if raw_handle.is_invalid() || raw_handle == INVALID_HANDLE_VALUE {
        return Err(InfraError::storage_io(
            "Creating the control plane named pipe",
            std::io::Error::last_os_error(),
        ));
    }

    // SAFETY: `raw_handle` is a new, exclusive `FILE_FLAG_OVERLAPPED` pipe; `from_raw_handle` hands
    // ownership to Mio before IOCP registration, and its `Drop` closes the handle on failure.
    unsafe { tokio::net::windows::named_pipe::NamedPipeServer::from_raw_handle(raw_handle.0) }
        .map_err(|err| InfraError::storage_io("Binding the control plane named pipe to IOCP", err))
}

pub fn verify_host_control_pipe_client(
    pipe: &tokio::net::windows::named_pipe::NamedPipeServer,
    enforce_console_session: bool,
) -> Result<(), InfraError> {
    let mut client_pid = 0u32;
    // SAFETY: `pipe.as_raw_handle()` is a valid connected named pipe.
    unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut client_pid) }.map_err(
        |err| InfraError::InvalidInput {
            field: "pipe_client",
            reason: format!("Failed to query the named pipe client PID: {err}"),
        },
    )?;

    if client_pid == std::process::id() {
        return Ok(());
    }

    let mut client_session = 0u32;
    // SAFETY: `ProcessIdToSessionId` is a standard read-only query.
    unsafe { ProcessIdToSessionId(client_pid, &mut client_session) }.map_err(|err| {
        InfraError::InvalidInput {
            field: "pipe_client_session",
            reason: format!("Failed to query the named pipe client session ID: {err}"),
        }
    })?;

    let token_guard = open_process_query_token(client_pid, "pipe_client")?;
    let client_sid =
        query_token_user_sid(token_guard.0).ok_or_else(|| InfraError::InvalidInput {
            field: "pipe_client_sid",
            reason: "Cannot resolve the control plane pipe client user SID".to_owned(),
        })?;

    if client_sid.eq_ignore_ascii_case("S-1-5-18") {
        return Ok(());
    }
    if !enforce_console_session {
        return Ok(());
    }

    let active_console =
        crate::platform::win_session::active_console_session_id().ok_or_else(|| {
            InfraError::InvalidInput {
                field: "console_session",
                reason: "There is no active physical console session; the control plane pipe request was refused".to_owned(),
            }
        })?;
    if client_session != active_console {
        return Err(InfraError::InvalidInput {
            field: "pipe_client_session",
            reason: format!(
                "Control plane pipe client session {client_session} does not match the current physical console session {active_console}"
            ),
        });
    }

    if token_has_enabled_builtin_admin_group(token_guard.0) {
        return Ok(());
    }

    let mut console_token = HANDLE::default();
    // SAFETY: Queries the console user's token from the LocalSystem service to compare SIDs.
    if unsafe { WTSQueryUserToken(active_console, &mut console_token) }.is_ok() {
        let _console_guard = HandleGuard(console_token);
        if let Some(active_user_sid) = query_token_user_sid(console_token)
            && active_user_sid.eq_ignore_ascii_case(&client_sid)
        {
            return Ok(());
        }
        return Err(InfraError::InvalidInput {
            field: "pipe_client_sid",
            reason: "The control plane pipe client user SID does not match the current console logon user".to_owned(),
        });
    }

    Err(InfraError::InvalidInput {
        field: "pipe_client_sid",
        reason: "The console has no logged-in interactive user yet; unprivileged control plane requests are refused".to_owned(),
    })
}

pub fn verify_host_control_pipe_server(
    client: &tokio::net::windows::named_pipe::NamedPipeClient,
) -> Result<(), InfraError> {
    let mut server_pid = 0u32;
    // SAFETY: `client.as_raw_handle()` is a valid open named pipe client.
    unsafe { GetNamedPipeServerProcessId(HANDLE(client.as_raw_handle()), &mut server_pid) }
        .map_err(|err| InfraError::InvalidInput {
            field: "pipe_server",
            reason: format!("Failed to query the control plane named pipe server PID: {err}"),
        })?;

    if server_pid == std::process::id() {
        return Ok(());
    }

    match open_process_query_token(server_pid, "pipe_server") {
        Ok(token_guard) => {
            let server_sid =
                query_token_user_sid(token_guard.0).ok_or_else(|| InfraError::InvalidInput {
                    field: "pipe_server_sid",
                    reason: "Cannot resolve the control plane named pipe server SID; the sensitive transfer was aborted".to_owned(),
                })?;
            if server_sid.eq_ignore_ascii_case("S-1-5-18") {
                Ok(())
            } else {
                Err(InfraError::InvalidInput {
                    field: "pipe_server_sid",
                    reason: format!(
                        "A non-LocalSystem process (SID={server_sid}, PID={server_pid}) is listening on the control plane pipe; communication refused"
                    ),
                })
            }
        }
        Err(_) => {
            if let Some(image_path) = query_process_image_path(server_pid) {
                let is_expected_host = image_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("ghostdesk-host.exe"));
                if !is_expected_host {
                    return Err(InfraError::InvalidInput {
                        field: "pipe_server",
                        reason: format!(
                            "An unknown process ({}) is listening on the control plane pipe; communication refused",
                            image_path.display()
                        ),
                    });
                }
            }
            let svc_active = crate::platform::win_service::query_windows_service_status(
                crate::platform::win_service::GHOSTDESK_SERVICE_NAME,
            )
            .map(|state| state.is_active_or_starting())
            .unwrap_or(false);
            if svc_active {
                Ok(())
            } else {
                Err(InfraError::InvalidInput {
                    field: "pipe_server",
                    reason: "The control plane pipe server process cannot be verified and the system service is not running; sending sensitive config was refused"
                        .to_owned(),
                })
            }
        }
    }
}

pub(super) async fn send_host_control_request_win(
    pipe_name: &str,
    request: &HostServiceRequest,
    timeout: Duration,
) -> Result<HostServiceResponse, InfraError> {
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = tokio::time::Instant::now() + timeout;

    let mut client = loop {
        match ClientOptions::new().open(pipe_name) {
            Ok(c) => break c,
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(InfraError::storage_io(
                        "Timed out waiting for the control plane named pipe to become idle",
                        err,
                    ));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => {
                return Err(InfraError::storage_io(
                    "Connecting to the control plane named pipe",
                    err,
                ));
            }
        }
    };

    verify_host_control_pipe_server(&client)?;

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(InfraError::InvalidInput {
            field: "ipc_timeout",
            reason: "The control plane request timed out before writing".to_owned(),
        });
    }

    tokio::time::timeout(remaining, async {
        write_host_ipc_frame(&mut client, request).await?;
        read_host_ipc_frame::<_, HostServiceResponse>(&mut client)
            .await?
            .ok_or_else(|| InfraError::InvalidInput {
                field: "ipc_eof",
                reason: "The control plane named pipe was closed before returning a response"
                    .to_owned(),
            })
    })
    .await
    .map_err(|_| InfraError::InvalidInput {
        field: "ipc_timeout",
        reason: "Timed out waiting for the system service control plane response".to_owned(),
    })?
}

fn query_process_image_path(pid: u32) -> Option<std::path::PathBuf> {
    // SAFETY: Requests only `PROCESS_QUERY_LIMITED_INFORMATION`; an RAII guard releases the handle.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _proc_guard = HandleGuard(proc_handle);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is writable; `len` passes the capacity and receives the characters written, per
    // the Win32 contract.
    unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    if len == 0 {
        return None;
    }
    let path_str = String::from_utf16_lossy(&buf[..len as usize]);
    Some(std::path::PathBuf::from(path_str))
}

fn open_process_query_token(pid: u32, field: &'static str) -> Result<HandleGuard, InfraError> {
    // SAFETY: Requests only limited query access to verify the target process token SID.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|err| InfraError::InvalidInput {
            field,
            reason: format!(
                "Failed to open the handle of process {pid} to verify its identity: {err}"
            ),
        })?;
    let _proc_guard = HandleGuard(proc_handle);

    let mut token_handle = HANDLE::default();
    // SAFETY: `proc_handle` is valid; only read-only `TOKEN_QUERY` is requested.
    unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token_handle) }.map_err(|err| {
        InfraError::InvalidInput {
            field,
            reason: format!("Failed to read the token of process {pid}: {err}"),
        }
    })?;
    Ok(HandleGuard(token_handle))
}

fn sid_to_string(psid: PSID) -> Option<String> {
    let mut raw_str = PWSTR::null();
    // SAFETY: `psid` points to a valid SID; the string from `ConvertSidToStringSidW` is freed with
    // `LocalFree` after copying.
    if unsafe { ConvertSidToStringSidW(psid, &mut raw_str) }.is_err() || raw_str.is_null() {
        return None;
    }
    let converted = unsafe { raw_str.to_string() }.ok();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(raw_str.0.cast())));
    }
    converted
}

fn query_token_user_sid(token: HANDLE) -> Option<String> {
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 || needed > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .is_err()
    {
        return None;
    }
    // SAFETY: After `GetTokenInformation(TokenUser)` succeeds, the buffer starts with a
    // `TOKEN_USER`.
    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    sid_to_string(user.User.Sid)
}

fn token_has_enabled_builtin_admin_group(token: HANDLE) -> bool {
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenGroups, None, 0, &mut needed) };
    if needed == 0 || needed > 256 * 1024 {
        return false;
    }
    let mut buf = vec![0u8; needed as usize];
    if unsafe {
        GetTokenInformation(
            token,
            TokenGroups,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .is_err()
    {
        return false;
    }
    // SAFETY: After `GetTokenInformation(TokenGroups)` succeeds, the buffer is a variable-length
    // `TOKEN_GROUPS`.
    let groups = unsafe { &*(buf.as_ptr().cast::<TOKEN_GROUPS>()) };
    let slice =
        unsafe { std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize) };
    slice.iter().any(|entry| {
        let enabled = (entry.Attributes & (SE_GROUP_ENABLED as u32)) != 0
            && (entry.Attributes & (SE_GROUP_USE_FOR_DENY_ONLY as u32)) == 0;
        enabled
            && sid_to_string(entry.Sid).is_some_and(|sid| sid.eq_ignore_ascii_case("S-1-5-32-544"))
    })
}
