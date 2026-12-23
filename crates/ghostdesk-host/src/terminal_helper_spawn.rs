//! @author kongweiguang

#[cfg(windows)]
use std::{path::Path, time::Duration};

#[cfg(windows)]
use ghostdesk_application::AppError;
#[cfg(windows)]
use ghostdesk_infrastructure::{
    InfraError, ManagedWorkerProcess, WINDOWS_DEFAULT_DESKTOP, build_worker_command_line,
};

#[cfg(windows)]
use super::is_non_system_interactive_user_sid;

#[cfg(windows)]
pub(super) fn extract_token_user_sid(
    token: windows_sys::Win32::Foundation::HANDLE,
) -> Result<String, AppError> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_USER, TokenUser,
        },
    };

    let mut needed = 0u32;
    // SAFETY: The first call passes an empty buffer to get the size of `TOKEN_USER`.
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, core::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 4096 {
        return Err(AppError::PermissionDenied(
            "Abnormal length reading the token user information".to_owned(),
        ));
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` holds `needed` bytes and is aligned for pointer reads.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(AppError::PermissionDenied(
            "Failed to extract the token user information".to_owned(),
        ));
    }
    // SAFETY: After `GetTokenInformation(TokenUser)` succeeds, the buffer starts with a valid
    // `TOKEN_USER`.
    let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_wide_ptr: *mut u16 = core::ptr::null_mut();
    // SAFETY: `token_user.User.Sid` is valid; the converted string is freed with `LocalFree`.
    let conv_ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wide_ptr) };
    if conv_ok == 0 || sid_wide_ptr.is_null() {
        return Err(AppError::PermissionDenied(
            "Failed to convert the token SID string".to_owned(),
        ));
    }
    let mut len = 0usize;
    // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated wide string.
    unsafe {
        while *sid_wide_ptr.add(len) != 0 && len < 256 {
            len += 1;
        }
    }
    // SAFETY: `sid_wide_ptr[..len]` stays valid until `LocalFree`.
    let sid_str =
        String::from_utf16_lossy(unsafe { core::slice::from_raw_parts(sid_wide_ptr, len) });
    // SAFETY: Frees the local heap memory allocated by `ConvertSidToStringSidW`.
    unsafe {
        let _ = LocalFree(sid_wide_ptr.cast());
    }
    Ok(sid_str)
}

#[cfg(windows)]
pub(super) fn spawn_strict_user_terminal_helper(
    session_id: u32,
    exe_path: &Path,
    config_root: &Path,
    expected_user_sid: &str,
    pipe_name: &str,
) -> Result<Box<dyn ManagedWorkerProcess>, AppError> {
    use windows_sys::Win32::{
        Foundation::HANDLE,
        Security::{DuplicateTokenEx, SecurityIdentification, TOKEN_ALL_ACCESS, TokenPrimary},
        System::RemoteDesktop::WTSQueryUserToken,
    };

    let mut raw_user_token: HANDLE = core::ptr::null_mut();
    // SAFETY: Only calls `WTSQueryUserToken` and never falls back to `OpenProcessToken(SYSTEM)`!
    let ok = unsafe { WTSQueryUserToken(session_id, &mut raw_user_token) };
    if ok == 0 || raw_user_token.is_null() {
        return Err(AppError::PermissionDenied(format!(
            "Session {session_id} has no signed-in interactive user token; refusing to create --terminal-helper"
        )));
    }
    let user_token = WinHandleGuard(raw_user_token);
    let actual_sid = extract_token_user_sid(user_token.0)?;
    if !is_non_system_interactive_user_sid(&actual_sid)
        || !actual_sid.eq_ignore_ascii_case(expected_user_sid)
    {
        return Err(AppError::PermissionDenied(format!(
            "The token SID ({actual_sid}) of session {session_id} did not pass the non-SYSTEM signed-in user consistency check"
        )));
    }

    let mut primary_raw: HANDLE = core::ptr::null_mut();
    // SAFETY: Duplicates the interactive user token as a primary token for `CreateProcessAsUserW`.
    let dup_ok = unsafe {
        DuplicateTokenEx(
            user_token.0,
            TOKEN_ALL_ACCESS,
            core::ptr::null(),
            SecurityIdentification,
            TokenPrimary,
            &mut primary_raw,
        )
    };
    if dup_ok == 0 || primary_raw.is_null() {
        return Err(AppError::PermissionDenied(
            "Failed to duplicate the interactive logon user primary token".to_owned(),
        ));
    }
    let primary_token = WinHandleGuard(primary_raw);

    let args = vec![
        "--terminal-helper".to_owned(),
        "--session-id".to_owned(),
        session_id.to_string(),
        "--terminal-pipe".to_owned(),
        pipe_name.to_owned(),
        "--user-sid".to_owned(),
        actual_sid,
        "--config-root".to_owned(),
        config_root.to_string_lossy().into_owned(),
    ];
    let _ = build_worker_command_line(exe_path, &args)?;
    let launched =
        ghostdesk_infrastructure::platform::win_user_process::spawn_process_with_primary_token(
            primary_token.0,
            exe_path,
            &args,
            None,
            true,
            false,
        )
        .map_err(|err| {
            AppError::Internal(format!(
                "Spawning --terminal-helper in user session {session_id} failed: {err}"
            ))
        })?;
    let (pid, process_raw, thread_raw) = launched.into_raw_handles();
    let _thread_guard = WinHandleGuard(thread_raw);
    Ok(Box::new(HelperProcessHandle {
        pid,
        session_id,
        process_handle: WinHandleGuard(process_raw),
    }))
}

#[cfg(windows)]
pub(super) struct WinHandleGuard(pub(super) windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: An exclusively owned kernel handle may be moved and closed across threads.
unsafe impl Send for WinHandleGuard {}
#[cfg(windows)]
unsafe impl Sync for WinHandleGuard {}

#[cfg(windows)]
impl Drop for WinHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            // SAFETY: The exclusive handle is closed only once, on drop.
            let _ = unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(windows)]
struct HelperProcessHandle {
    pid: u32,
    session_id: u32,
    process_handle: WinHandleGuard,
}

#[cfg(windows)]
impl ManagedWorkerProcess for HelperProcessHandle {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn session_id(&self) -> u32 {
        self.session_id
    }

    fn desktop(&self) -> &str {
        WINDOWS_DEFAULT_DESKTOP
    }

    fn is_alive(&self) -> bool {
        use windows_sys::Win32::{Foundation::STILL_ACTIVE, System::Threading::GetExitCodeProcess};
        let mut code = 0u32;
        // SAFETY: The process handle is valid.
        let ok = unsafe { GetExitCodeProcess(self.process_handle.0, &mut code) };
        ok != 0 && code == STILL_ACTIVE as u32
    }

    fn terminate(&mut self, deadline: Duration) -> Result<(), InfraError> {
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0,
            System::Threading::{TerminateProcess, WaitForSingleObject},
        };
        if !self.is_alive() {
            return Ok(());
        }
        // SAFETY: Terminates the `--terminal-helper` started by this supervisor only on sign-out or
        // service stop.
        let _ = unsafe { TerminateProcess(self.process_handle.0, 0) };
        let wait_ms = u32::try_from(deadline.as_millis())
            .unwrap_or(3_000)
            .min(8_000);
        // SAFETY: Waits a bounded time for the child process to exit.
        let _ = unsafe { WaitForSingleObject(self.process_handle.0, wait_ms) };
        let _ = WAIT_OBJECT_0;
        Ok(())
    }
}
