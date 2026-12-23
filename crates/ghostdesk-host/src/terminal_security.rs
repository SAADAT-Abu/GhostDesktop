//! @author kongweiguang

#[path = "terminal_helper_spawn.rs"]
mod helper_spawn;

use std::path::{Path, PathBuf};

use ghostdesk_application::AppError;
use ghostdesk_infrastructure::ManagedWorkerProcess;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use helper_spawn::{WinHandleGuard, extract_token_user_sid, spawn_strict_user_terminal_helper};

pub fn is_non_system_interactive_user_sid(sid: &str) -> bool {
    let trimmed = sid.trim();
    if trimmed.len() < 9 || trimmed.len() > 184 || trimmed != sid {
        return false;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'S' | b's' | b'-'))
    {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    if !upper.starts_with("S-1-") {
        return false;
    }
    let forbidden_exact = [
        "S-1-0-0", // Null SID
        "S-1-1-0", // Everyone
        "S-1-5-7", // Anonymous
        "S-1-5-18",
        "S-1-5-19",     // LocalService
        "S-1-5-20",     // NetworkService
        "S-1-5-32-544", // Builtin Administrators Group SID
    ];
    if forbidden_exact.contains(&upper.as_str()) {
        return false;
    }
    let forbidden_prefixes = [
        "S-1-5-80-", // NT SERVICE\*
        "S-1-5-82-", // IIS AppPool
        "S-1-5-83-", // Virtual Machines
        "S-1-5-90-", // Window Manager\DWM-*
        "S-1-5-96-", // Font Driver Host\UMFD-*
    ];
    if forbidden_prefixes.iter().any(|p| upper.starts_with(p)) {
        return false;
    }
    let parts: Vec<&str> = upper.split('-').collect();
    if parts
        .iter()
        .skip(1)
        .any(|seg| seg.is_empty() || seg.parse::<u64>().is_err())
    {
        return false;
    }
    (upper.starts_with("S-1-5-21-") && parts.len() >= 8)
        || (upper.starts_with("S-1-12-1-") && parts.len() >= 7)
}

pub fn build_terminal_pipe_sddl(user_sid: &str) -> Result<String, AppError> {
    if !is_non_system_interactive_user_sid(user_sid) {
        return Err(AppError::PermissionDenied(format!(
            "Refusing to build a terminal named pipe DACL for a non-interactive user or privileged system account: {user_sid}"
        )));
    }
    Ok(format!(
        "D:P(A;;GA;;;SY)(A;;GA;;;{})",
        user_sid.to_ascii_uppercase()
    ))
}

pub fn build_terminal_pipe_name(session_id: u32, nonce_hex: &str) -> Result<String, AppError> {
    let trimmed = nonce_hex.trim();
    if trimmed.len() < 8 || trimmed.len() > 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::InvalidState(
            "The terminal named pipe random one-time token must be an 8..=64 character hexadecimal string".to_owned(),
        ));
    }
    Ok(format!(r"\\.\pipe\ghostdesk-term-s{session_id}-{trimmed}"))
}

pub fn generate_pipe_nonce_hex() -> Result<String, AppError> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|err| {
        AppError::Internal(format!(
            "Failed to generate secure random entropy for the terminal pipe: {err}"
        ))
    })?;
    let mut out = String::with_capacity(32);
    for byte in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TerminalPipeManifest {
    pub session_id: u32,
    pub user_sid: String,
    pub pipe_name: String,
}

impl TerminalPipeManifest {
    pub fn path_for_session(config_root: &Path, session_id: u32) -> PathBuf {
        config_root.join(format!("terminal_pipe_s{session_id}.json"))
    }

    pub fn write_atomic(&self, config_root: &Path) -> Result<(), AppError> {
        if !is_non_system_interactive_user_sid(&self.user_sid) {
            return Err(AppError::PermissionDenied(
                "Writing the terminal pipe manifest for SYSTEM or a non-interactive account is forbidden".to_owned(),
            ));
        }
        std::fs::create_dir_all(config_root).map_err(|e| {
            AppError::Storage(format!("Failed to create the config directory: {e}"))
        })?;
        let final_path = Self::path_for_session(config_root, self.session_id);
        let tmp_path = config_root.join(format!("terminal_pipe_s{}.json.tmp", self.session_id));
        let encoded = serde_json::to_vec_pretty(self).map_err(|e| {
            AppError::Storage(format!(
                "Failed to serialize the terminal pipe manifest: {e}"
            ))
        })?;
        std::fs::write(&tmp_path, encoded).map_err(|e| {
            AppError::Storage(format!(
                "Failed to write the temporary terminal pipe manifest: {e}"
            ))
        })?;
        std::fs::rename(&tmp_path, &final_path).map_err(|e| {
            AppError::Storage(format!(
                "Failed to atomically replace the terminal pipe manifest: {e}"
            ))
        })
    }

    pub fn read_validated(config_root: &Path, session_id: u32) -> Option<Self> {
        let path = Self::path_for_session(config_root, session_id);
        let raw = std::fs::read(path).ok()?;
        let parsed: Self = serde_json::from_slice(&raw).ok()?;
        if parsed.session_id != session_id || !is_non_system_interactive_user_sid(&parsed.user_sid)
        {
            return None;
        }
        if !parsed.pipe_name.starts_with(r"\\.\pipe\ghostdesk-term-s") {
            return None;
        }
        Some(parsed)
    }

    pub fn remove_for_session(config_root: &Path, session_id: u32) {
        let _ = std::fs::remove_file(Self::path_for_session(config_root, session_id));
    }
}

pub trait TerminalHelperSpawner: Send + Sync {
    fn query_logged_in_user_sid(&self, session_id: u32) -> Option<String>;

    fn spawn_terminal_helper(
        &self,
        session_id: u32,
        user_sid: &str,
        pipe_name: &str,
    ) -> Result<Box<dyn ManagedWorkerProcess>, AppError>;
}

#[derive(Clone, Debug)]
pub struct WindowsTerminalHelperSpawner {
    exe_path: PathBuf,
    config_root: PathBuf,
}

impl WindowsTerminalHelperSpawner {
    pub fn new(exe_path: impl Into<PathBuf>, config_root: impl Into<PathBuf>) -> Self {
        Self {
            exe_path: exe_path.into(),
            config_root: config_root.into(),
        }
    }
}

impl TerminalHelperSpawner for WindowsTerminalHelperSpawner {
    fn query_logged_in_user_sid(&self, session_id: u32) -> Option<String> {
        query_wts_logged_in_user_sid(session_id)
    }

    fn spawn_terminal_helper(
        &self,
        session_id: u32,
        user_sid: &str,
        pipe_name: &str,
    ) -> Result<Box<dyn ManagedWorkerProcess>, AppError> {
        if !is_non_system_interactive_user_sid(user_sid) {
            return Err(AppError::PermissionDenied(format!(
                "Security block: spawning --terminal-helper for the non-interactive account {user_sid} is forbidden"
            )));
        }
        #[cfg(windows)]
        {
            spawn_strict_user_terminal_helper(
                session_id,
                &self.exe_path,
                &self.config_root,
                user_sid,
                pipe_name,
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (&self.exe_path, &self.config_root, session_id, pipe_name);
            Err(AppError::InvalidState(
                "This platform is not Windows, so the Session 0 --terminal-helper is not supported"
                    .to_owned(),
            ))
        }
    }
}

pub fn ensure_current_process_non_system_user(
    expected_sid: Option<&str>,
) -> Result<String, AppError> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::HANDLE,
            Security::TOKEN_QUERY,
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };

        let mut raw_token: HANDLE = core::ptr::null_mut();
        // SAFETY: Opens this process's token for reading; `WinHandleGuard` closes it.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
        if ok == 0 || raw_token.is_null() {
            return Err(AppError::PermissionDenied(
                "Cannot query the current process security token SID; refusing to start the persistent terminal".to_owned(),
            ));
        }
        let token_guard = WinHandleGuard(raw_token);
        let sid = extract_token_user_sid(token_guard.0)?;
        if !is_non_system_interactive_user_sid(&sid) {
            return Err(AppError::PermissionDenied(format!(
                "Security block: this process runs under a privileged system account ({sid}); starting the persistent terminal is strictly forbidden to prevent SYSTEM elevation"
            )));
        }
        if let Some(exp) = expected_sid
            && !sid.eq_ignore_ascii_case(exp.trim())
        {
            return Err(AppError::PermissionDenied(format!(
                "Security block: the current process SID ({sid}) does not match the expected signed-in user SID ({exp})"
            )));
        }
        Ok(sid)
    }
    #[cfg(not(windows))]
    {
        #[cfg(unix)]
        {
            let _ = expected_sid;
        }
        Ok(expected_sid
            .unwrap_or("S-1-5-21-1000-1000-1000-1001")
            .to_owned())
    }
}

#[cfg(windows)]
pub fn query_wts_logged_in_user_sid(session_id: u32) -> Option<String> {
    use windows_sys::Win32::{Foundation::HANDLE, System::RemoteDesktop::WTSQueryUserToken};

    let mut user_token: HANDLE = core::ptr::null_mut();
    // SAFETY: Queries only the signed-in user's token for the session; fails when nobody is signed
    // in and never falls back to the SYSTEM token!
    let ok = unsafe { WTSQueryUserToken(session_id, &mut user_token) };
    if ok == 0 || user_token.is_null() {
        return None;
    }
    let guard = WinHandleGuard(user_token);
    let sid = extract_token_user_sid(guard.0).ok()?;
    is_non_system_interactive_user_sid(&sid).then_some(sid)
}

#[cfg(not(windows))]
pub fn query_wts_logged_in_user_sid(_session_id: u32) -> Option<String> {
    None
}

pub fn sync_thread_to_active_input_desktop() -> Result<Option<String>, AppError> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::GENERIC_ALL,
            System::StationsAndDesktops::{
                CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
                UOI_NAME,
            },
        };

        // SAFETY: Opens the input desktop, calls `SetThreadDesktop`, then closes the local handle
        // with `CloseDesktop`.
        let hdesk = unsafe { OpenInputDesktop(0, 0, GENERIC_ALL) };
        if hdesk.is_null() {
            return Ok(None);
        }
        let mut name_buf = [0u16; 128];
        let mut needed = 0u32;
        // SAFETY: `name_buf` is valid on the stack and its capacity is given in bytes.
        let got_name = unsafe {
            GetUserObjectInformationW(
                hdesk,
                UOI_NAME,
                name_buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&name_buf) as u32,
                &mut needed,
            )
        };
        // SAFETY: Attaches this worker thread to the input desktop; succeeds if the thread has no
        // windows or hooks.
        let _ = unsafe { SetThreadDesktop(hdesk) };
        // SAFETY: Closes the desktop handle opened here.
        let _ = unsafe { CloseDesktop(hdesk) };

        if got_name == 0 {
            return Ok(None);
        }
        let end = name_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_buf.len());
        Ok(Some(String::from_utf16_lossy(&name_buf[..end])))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}
