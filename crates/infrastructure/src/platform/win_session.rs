//! @author kongweiguang

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use crate::error::InfraError;

pub const WINDOWS_DEFAULT_DESKTOP: &str = "winsta0\\default";

pub const WINDOWS_WINLOGON_DESKTOP: &str = "winsta0\\winlogon";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopKind {
    InteractiveDefault,
    SecureWinlogon,
    ScreenSaver,
    Disconnected,
    Unknown(String),
}

impl DesktopKind {
    pub fn is_secure(&self) -> bool {
        matches!(self, Self::SecureWinlogon)
    }

    pub fn from_desktop_name(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("default") {
            Self::InteractiveDefault
        } else if trimmed.eq_ignore_ascii_case("winlogon") {
            Self::SecureWinlogon
        } else if trimmed.eq_ignore_ascii_case("screen-saver") {
            Self::ScreenSaver
        } else if trimmed.is_empty() {
            Self::Disconnected
        } else {
            Self::Unknown(trimmed.to_owned())
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSnapshot {
    pub active_console_session_id: Option<u32>,
    pub desktop: DesktopKind,
    pub session_locked: bool,
}

pub trait ManagedWorkerProcess: Send {
    fn pid(&self) -> u32;

    fn session_id(&self) -> u32;

    fn desktop(&self) -> &str;

    fn is_alive(&self) -> bool;

    fn terminate(&mut self, deadline: Duration) -> Result<(), InfraError>;
}

pub trait SessionSupervisorBackend: Send + Sync {
    fn query_session(&self) -> SessionSnapshot;

    fn spawn_worker(
        &self,
        session_id: u32,
        desktop: &str,
    ) -> Result<Box<dyn ManagedWorkerProcess>, InfraError>;
}

#[derive(Clone, Debug)]
pub struct WindowsSessionSupervisorBackend {
    worker_exe: PathBuf,
    base_worker_args: Vec<String>,
}

impl WindowsSessionSupervisorBackend {
    pub fn new(worker_exe: impl Into<PathBuf>, base_worker_args: Vec<String>) -> Self {
        Self {
            worker_exe: worker_exe.into(),
            base_worker_args,
        }
    }

    pub fn build_worker_args(&self, session_id: u32, desktop: &str) -> Vec<String> {
        let mut args = vec![
            "--worker".to_owned(),
            "--session-id".to_owned(),
            session_id.to_string(),
            "--desktop".to_owned(),
            desktop.to_owned(),
        ];
        args.extend(self.base_worker_args.iter().cloned());
        args
    }
}

impl SessionSupervisorBackend for WindowsSessionSupervisorBackend {
    fn query_session(&self) -> SessionSnapshot {
        query_host_session_snapshot()
    }

    fn spawn_worker(
        &self,
        session_id: u32,
        desktop: &str,
    ) -> Result<Box<dyn ManagedWorkerProcess>, InfraError> {
        let args = self.build_worker_args(session_id, desktop);
        let handle = spawn_worker_in_session(session_id, &self.worker_exe, &args, desktop)?;
        Ok(Box::new(handle))
    }
}

pub fn query_host_session_snapshot() -> SessionSnapshot {
    let active_console_session_id = active_console_session_id();
    let Some(session_id) = active_console_session_id else {
        return SessionSnapshot {
            active_console_session_id: None,
            desktop: DesktopKind::Disconnected,
            session_locked: false,
        };
    };
    let session_locked = is_session_locked(session_id);
    let detected = detect_input_desktop();
    let desktop = if session_locked && !matches!(detected, DesktopKind::SecureWinlogon) {
        DesktopKind::SecureWinlogon
    } else {
        detected
    };
    SessionSnapshot {
        active_console_session_id: Some(session_id),
        desktop,
        session_locked,
    }
}

#[cfg(windows)]
pub fn active_console_session_id() -> Option<u32> {
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;

    // SAFETY: `WTSGetActiveConsoleSessionId` takes no arguments, is thread-safe and transfers no
    // ownership.
    let id = unsafe { WTSGetActiveConsoleSessionId() };
    (id != u32::MAX).then_some(id)
}

#[cfg(not(windows))]
pub fn active_console_session_id() -> Option<u32> {
    Some(0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLockState {
    Unlocked,
    Locked,
    Unknown,
}

#[cfg(windows)]
use windows::Win32::System::RemoteDesktop::{WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK};
#[cfg(not(windows))]
const WTS_SESSIONSTATE_LOCK: u32 = 0x0000_0000;
#[cfg(not(windows))]
const WTS_SESSIONSTATE_UNLOCK: u32 = 0x0000_0001;

pub const fn parse_session_lock_state(level: u32, session_flags: i32) -> SessionLockState {
    if level != 1 {
        return SessionLockState::Unknown;
    }
    match session_flags as u32 {
        WTS_SESSIONSTATE_LOCK => SessionLockState::Locked,
        WTS_SESSIONSTATE_UNLOCK => SessionLockState::Unlocked,
        _ => SessionLockState::Unknown,
    }
}

#[cfg(windows)]
pub fn query_session_lock_state(session_id: u32) -> SessionLockState {
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
        WTSSessionInfoEx,
    };
    use windows::core::PWSTR;

    let mut buffer = PWSTR::null();
    let mut bytes_returned = 0u32;
    // SAFETY: Passes valid output pointers and always frees the WTS buffer with `WTSFreeMemory` on
    // success.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes_returned,
        )
    };
    if ok.is_err() || buffer.is_null() {
        return SessionLockState::Unknown;
    }
    let state = if usize::try_from(bytes_returned).unwrap_or(0) >= std::mem::size_of::<WTSINFOEXW>()
    {
        // SAFETY: `bytes_returned` is at least the size of `WTSINFOEXW` and `buffer` is non-null.
        let info = unsafe { &*(buffer.0 as *const WTSINFOEXW) };
        let level = info.Level;
        if level == 1 {
            // SAFETY: The `Data.WTSInfoExLevel1` union branch is valid when `Level == 1`.
            let flags = unsafe { info.Data.WTSInfoExLevel1.SessionFlags };
            parse_session_lock_state(level, flags)
        } else {
            SessionLockState::Unknown
        }
    } else {
        SessionLockState::Unknown
    };
    // SAFETY: `buffer` was allocated by `WTSQuerySessionInformationW` and is freed only once.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    state
}

#[cfg(not(windows))]
pub fn query_session_lock_state(_session_id: u32) -> SessionLockState {
    SessionLockState::Unknown
}

#[cfg(windows)]
pub fn is_session_locked(session_id: u32) -> bool {
    query_session_lock_state(session_id) == SessionLockState::Locked
}

#[cfg(not(windows))]
pub fn is_session_locked(_session_id: u32) -> bool {
    false
}

#[cfg(windows)]
pub fn detect_input_desktop() -> DesktopKind {
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const UOI_NAME: i32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenInputDesktop(dw_flags: u32, f_inherit: i32, dw_desired_access: u32) -> isize;
        fn GetUserObjectInformationW(
            h_obj: isize,
            n_index: i32,
            pv_info: *mut core::ffi::c_void,
            n_length: u32,
            lpn_length_needed: *mut u32,
        ) -> i32;
        fn CloseDesktop(h_desktop: isize) -> i32;
    }

    // SAFETY: Opens the input desktop with `DESKTOP_READOBJECTS` only and closes it before
    // returning.
    let hdesk = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if hdesk == 0 {
        return DesktopKind::Unknown("inaccessible-from-current-session".to_owned());
    }

    let mut name_buf = [0u16; 128];
    let mut needed = 0u32;
    let byte_len = u32::try_from(std::mem::size_of_val(&name_buf)).unwrap_or(256);
    // SAFETY: `name_buf` is valid on the stack and `byte_len` is its capacity in bytes.
    let ok = unsafe {
        GetUserObjectInformationW(
            hdesk,
            UOI_NAME,
            name_buf.as_mut_ptr().cast(),
            byte_len,
            &mut needed,
        )
    };
    // SAFETY: `hdesk` is non-null and closed only once.
    unsafe {
        let _ = CloseDesktop(hdesk);
    }

    if ok == 0 {
        return DesktopKind::Unknown("query-failed".to_owned());
    }
    let end = name_buf
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name_buf.len());
    let name = String::from_utf16_lossy(&name_buf[..end]);
    DesktopKind::from_desktop_name(&name)
}

#[cfg(not(windows))]
pub fn detect_input_desktop() -> DesktopKind {
    DesktopKind::InteractiveDefault
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn OpenInputDesktop(dw_flags: u32, f_inherit: i32, dw_desired_access: u32) -> isize;
    fn SetThreadDesktop(h_desktop: isize) -> i32;
    fn CloseDesktop(h_desktop: isize) -> i32;
    fn GetThreadDesktop(thread_id: u32) -> isize;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

#[cfg(windows)]
struct ThreadInputDesktopGuard {
    original: isize,
    owned: isize,
}

#[cfg(windows)]
impl Drop for ThreadInputDesktopGuard {
    fn drop(&mut self) {
        // SAFETY: `original` is a system-owned handle from `GetThreadDesktop`, used only to switch
        // back and never closed; `owned` belongs to this thread and is released once after
        // detaching.
        unsafe {
            if self.original != 0 {
                let _ = SetThreadDesktop(self.original);
            }
            if self.owned != 0 {
                let _ = CloseDesktop(self.owned);
            }
        }
    }
}

#[cfg(windows)]
thread_local! {
    static THREAD_INPUT_DESKTOP: std::cell::RefCell<Option<ThreadInputDesktopGuard>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
pub fn sync_current_thread_to_active_input_desktop() -> bool {
    const GENERIC_ALL_ACCESS: u32 = 0x1000_0000;

    // SAFETY: Opens the active input desktop; ownership moves to the thread-local guard, or it is
    // closed on failure.
    let hdesk = unsafe { OpenInputDesktop(0, 0, GENERIC_ALL_ACCESS) };
    if hdesk == 0 {
        return false;
    }

    THREAD_INPUT_DESKTOP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let original = match guard.as_ref() {
            Some(existing) => existing.original,
            // SAFETY: `GetThreadDesktop` returns a system-owned handle, kept only to switch back at
            // thread exit.
            None => unsafe { GetThreadDesktop(GetCurrentThreadId()) },
        };
        // SAFETY: The new thread's desktop has no windows or hooks; `hdesk` is closed below if
        // attaching fails.
        let attached = unsafe { SetThreadDesktop(hdesk) } != 0;
        if !attached {
            // SAFETY: `hdesk` was never attached, so it is closed now without touching the existing
            // `owned`.
            unsafe {
                let _ = CloseDesktop(hdesk);
            }
            return false;
        }

        let previous_owned = match guard.as_mut() {
            Some(existing) => {
                let old = existing.owned;
                existing.owned = hdesk;
                old
            }
            None => {
                *guard = Some(ThreadInputDesktopGuard {
                    original,
                    owned: hdesk,
                });
                0
            }
        };
        if previous_owned != 0 {
            // SAFETY: The thread switched to `hdesk` and `previous_owned` is detached, so
            // `CloseDesktop` is clean.
            unsafe {
                let _ = CloseDesktop(previous_owned);
            }
        }
        true
    })
}

#[cfg(not(windows))]
pub fn sync_current_thread_to_active_input_desktop() -> bool {
    false
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActiveConsoleUserDirs {
    pub session_id: Option<u32>,
    pub user_sid: Option<String>,
    pub profile: Option<PathBuf>,
    pub desktop: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub pictures: Option<PathBuf>,
    pub videos: Option<PathBuf>,
    pub music: Option<PathBuf>,
}

#[cfg(windows)]
struct ActiveConsoleUserContext {
    session_id: u32,
    token: OwnedWinHandle,
    user_sid: String,
}

#[cfg(windows)]
fn query_active_console_user_context() -> Option<ActiveConsoleUserContext> {
    use core::ffi::c_void;
    use windows::Win32::Foundation::HANDLE;

    #[link(name = "wtsapi32")]
    unsafe extern "system" {
        fn WTSQueryUserToken(session_id: u32, ph_token: *mut *mut c_void) -> i32;
    }

    let Some(session_id) = active_console_session_id() else {
        tracing::debug!(
            stage = "active_console_session",
            "No active physical console session"
        );
        return None;
    };
    let mut raw_token: *mut c_void = core::ptr::null_mut();
    // SAFETY: Queries only the token of the user signed in at the console; `OwnedWinHandle` closes
    // it.
    let ok = unsafe { WTSQueryUserToken(session_id, &mut raw_token) };
    if ok == 0 || raw_token.is_null() {
        let error_code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        tracing::debug!(
            stage = "wts_query_user_token",
            error_code,
            "The active console session has no user token to query"
        );
        return None;
    }
    let token = OwnedWinHandle(HANDLE(raw_token));
    let user_sid = crate::platform::win_user_process::token_user_sid_string_raw(raw_token);
    let Some(user_sid) =
        user_sid.filter(|sid| crate::platform::win_user_process::is_interactive_user_sid(sid))
    else {
        tracing::debug!(
            stage = "token_user_identity",
            "No verified interactive user identity was obtained"
        );
        return None;
    };
    Some(ActiveConsoleUserContext {
        session_id,
        token,
        user_sid,
    })
}

#[cfg(windows)]
pub fn resolve_active_console_user_identity() -> Option<(u32, String)> {
    let context = query_active_console_user_context()?;
    Some((context.session_id, context.user_sid))
}

#[cfg(not(windows))]
pub fn resolve_active_console_user_identity() -> Option<(u32, String)> {
    None
}

#[cfg(windows)]
pub fn resolve_active_console_user_known_dirs() -> Option<ActiveConsoleUserDirs> {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GuidRaw {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // FOLDERID_Profile  {5E6C858F-0E22-4760-9AFE-EA3317B67173}
    const FOLDERID_PROFILE: GuidRaw = GuidRaw {
        data1: 0x5E6C_858F,
        data2: 0x0E22,
        data3: 0x4760,
        data4: [0x9A, 0xFE, 0xEA, 0x33, 0x17, 0xB6, 0x71, 0x73],
    };
    // FOLDERID_Desktop  {B4BFCC3A-DB2C-424C-B029-7FE99A87C641}
    const FOLDERID_DESKTOP: GuidRaw = GuidRaw {
        data1: 0xB4BF_CC3A,
        data2: 0xDB2C,
        data3: 0x424C,
        data4: [0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87, 0xC6, 0x41],
    };
    // FOLDERID_Downloads {374DE290-123F-4565-9164-39C4925E467B}
    const FOLDERID_DOWNLOADS: GuidRaw = GuidRaw {
        data1: 0x374D_E290,
        data2: 0x123F,
        data3: 0x4565,
        data4: [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B],
    };
    // FOLDERID_Documents {FDD39AD0-238F-46AF-ADB4-6C85480369C7}
    const FOLDERID_DOCUMENTS: GuidRaw = GuidRaw {
        data1: 0xFDD3_9AD0,
        data2: 0x238F,
        data3: 0x46AF,
        data4: [0xAD, 0xB4, 0x6C, 0x85, 0x48, 0x03, 0x69, 0xC7],
    };
    // FOLDERID_Pictures {33E28130-4E1E-4676-835A-98395C3BC3BB}
    const FOLDERID_PICTURES: GuidRaw = GuidRaw {
        data1: 0x33E2_8130,
        data2: 0x4E1E,
        data3: 0x4676,
        data4: [0x83, 0x5A, 0x98, 0x39, 0x5C, 0x3B, 0xC3, 0xBB],
    };
    // FOLDERID_Videos {18989B1D-99B5-455B-841C-AB7C74E4DDFC}
    const FOLDERID_VIDEOS: GuidRaw = GuidRaw {
        data1: 0x1898_9B1D,
        data2: 0x99B5,
        data3: 0x455B,
        data4: [0x84, 0x1C, 0xAB, 0x7C, 0x74, 0xE4, 0xDD, 0xFC],
    };
    // FOLDERID_Music {4BD8D571-6D19-48D3-BE97-422220080E43}
    const FOLDERID_MUSIC: GuidRaw = GuidRaw {
        data1: 0x4BD8_D571,
        data2: 0x6D19,
        data3: 0x48D3,
        data4: [0xBE, 0x97, 0x42, 0x22, 0x20, 0x08, 0x0E, 0x43],
    };

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const GuidRaw,
            dw_flags: u32,
            h_token: *mut c_void,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }

    unsafe fn query_folder(
        token: *mut c_void,
        guid: &GuidRaw,
        stage: &'static str,
    ) -> Option<PathBuf> {
        let mut raw_ptr: *mut u16 = core::ptr::null_mut();
        // SAFETY: `guid` points to a static GUID and `token` is an open user token; the returned
        // pointer is freed with `CoTaskMemFree`.
        let hr = unsafe { SHGetKnownFolderPath(guid, 0, token, &mut raw_ptr) };
        if hr != 0 {
            tracing::debug!(
                stage,
                hresult = hr,
                "Failed to resolve a Known Folder of the active console user"
            );
            return None;
        }
        if raw_ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 32_768 && unsafe { *raw_ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { core::slice::from_raw_parts(raw_ptr, len) };
        let path_str = String::from_utf16_lossy(slice);
        // SAFETY: `raw_ptr` was allocated by `SHGetKnownFolderPath` and is freed only here.
        unsafe { CoTaskMemFree(raw_ptr.cast()) };
        let trimmed = path_str.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    let ActiveConsoleUserContext {
        session_id,
        token,
        user_sid,
    } = query_active_console_user_context()?;
    let raw_token = token.0.0;
    let dirs = ActiveConsoleUserDirs {
        session_id: Some(session_id),
        user_sid: Some(user_sid),
        profile: unsafe { query_folder(raw_token, &FOLDERID_PROFILE, "folder_profile") },
        desktop: unsafe { query_folder(raw_token, &FOLDERID_DESKTOP, "folder_desktop") },
        downloads: unsafe { query_folder(raw_token, &FOLDERID_DOWNLOADS, "folder_downloads") },
        documents: unsafe { query_folder(raw_token, &FOLDERID_DOCUMENTS, "folder_documents") },
        pictures: unsafe { query_folder(raw_token, &FOLDERID_PICTURES, "folder_pictures") },
        videos: unsafe { query_folder(raw_token, &FOLDERID_VIDEOS, "folder_videos") },
        music: unsafe { query_folder(raw_token, &FOLDERID_MUSIC, "folder_music") },
    };
    if dirs.profile.is_none()
        && dirs.desktop.is_none()
        && dirs.downloads.is_none()
        && dirs.documents.is_none()
        && dirs.pictures.is_none()
        && dirs.videos.is_none()
        && dirs.music.is_none()
    {
        None
    } else {
        Some(dirs)
    }
}

#[cfg(not(windows))]
pub fn resolve_active_console_user_known_dirs() -> Option<ActiveConsoleUserDirs> {
    None
}

#[cfg(windows)]
pub fn current_process_non_system_user_sid() -> Option<String> {
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut raw_token = windows::Win32::Foundation::HANDLE::default();
    // SAFETY: Opens this process's token for reading; `OwnedWinHandle` closes it.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if opened.is_err() || raw_token.is_invalid() {
        return None;
    }
    let guard = OwnedWinHandle(raw_token);
    let sid = crate::platform::win_user_process::token_user_sid_string_raw(guard.0.0)?;
    crate::platform::win_user_process::is_interactive_user_sid(&sid).then_some(sid)
}

#[cfg(not(windows))]
pub fn current_process_non_system_user_sid() -> Option<String> {
    None
}

pub struct SpawnedWorkerHandle {
    pid: u32,
    session_id: u32,
    desktop: String,
    #[cfg(windows)]
    process_handle: OwnedWinHandle,
}

impl ManagedWorkerProcess for SpawnedWorkerHandle {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn session_id(&self) -> u32 {
        self.session_id
    }

    fn desktop(&self) -> &str {
        &self.desktop
    }

    #[cfg(windows)]
    fn is_alive(&self) -> bool {
        use windows::Win32::{Foundation::STILL_ACTIVE, System::Threading::GetExitCodeProcess};

        let mut exit_code = 0u32;
        // SAFETY: `process_handle` came from `CreateProcessAsUserW` and is still open.
        let ok = unsafe { GetExitCodeProcess(self.process_handle.0, &mut exit_code) };
        ok.is_ok() && exit_code == STILL_ACTIVE.0 as u32
    }

    #[cfg(not(windows))]
    fn is_alive(&self) -> bool {
        false
    }

    #[cfg(windows)]
    fn terminate(&mut self, deadline: Duration) -> Result<(), InfraError> {
        use windows::Win32::{
            Foundation::WAIT_OBJECT_0,
            System::Threading::{TerminateProcess, WaitForSingleObject},
        };

        if !self.is_alive() {
            return Ok(());
        }
        // SAFETY: Terminates a worker process started by this service.
        unsafe { TerminateProcess(self.process_handle.0, 0) }.map_err(|err| {
            InfraError::InvalidInput {
                field: "worker_process",
                reason: format!(
                    "Failed to terminate the Worker process (pid={}): {err}",
                    self.pid
                ),
            }
        })?;
        let wait_ms = u32::try_from(deadline.as_millis())
            .unwrap_or(5_000)
            .min(10_000);
        // SAFETY: Waits a bounded time for the process object to become signalled.
        let wait = unsafe { WaitForSingleObject(self.process_handle.0, wait_ms) };
        if wait != WAIT_OBJECT_0 {
            tracing::warn!(
                pid = self.pid,
                "Timed out waiting for the worker process to exit"
            );
        }
        Ok(())
    }

    #[cfg(not(windows))]
    fn terminate(&mut self, _deadline: Duration) -> Result<(), InfraError> {
        Ok(())
    }
}

pub fn should_use_system_token_for_desktop(desktop: &str) -> bool {
    desktop
        .trim()
        .eq_ignore_ascii_case(WINDOWS_WINLOGON_DESKTOP)
}

#[cfg(windows)]
pub fn spawn_worker_in_session(
    session_id: u32,
    exe_path: &Path,
    args: &[String],
    desktop: &str,
) -> Result<SpawnedWorkerHandle, InfraError> {
    use windows::Win32::{
        Foundation::HANDLE,
        Security::{
            DuplicateTokenEx, SecurityIdentification, SetTokenInformation, TOKEN_ALL_ACCESS,
            TokenPrimary, TokenSessionId, TokenUIAccess,
        },
        System::Threading::{
            CREATE_NO_WINDOW, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken,
            PROCESS_INFORMATION, STARTUPINFOW,
        },
    };
    use windows::core::{PCWSTR, PWSTR};

    let cmd_line = build_worker_command_line(exe_path, args)?;
    let target_desktop = if desktop.trim().is_empty() {
        WINDOWS_DEFAULT_DESKTOP
    } else {
        desktop.trim()
    };

    let mut proc_token = HANDLE::default();
    // SAFETY: Gets the SYSTEM service token; an RAII guard releases it.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut proc_token) }.map_err(
        |err| InfraError::InvalidInput {
            field: "session_token",
            reason: format!(
                "Failed to get the service token needed for session {session_id}: {err}"
            ),
        },
    )?;
    let base_token = OwnedWinHandle(proc_token);

    let mut primary_raw = HANDLE::default();
    // SAFETY: Duplicates it as a primary token for `CreateProcessAsUserW`; an RAII guard owns it.
    unsafe {
        DuplicateTokenEx(
            base_token.0,
            TOKEN_ALL_ACCESS,
            None,
            SecurityIdentification,
            TokenPrimary,
            &mut primary_raw,
        )
    }
    .map_err(|err| InfraError::InvalidInput {
        field: "primary_token",
        reason: format!("Failed to duplicate the primary token: {err}"),
    })?;
    let primary_token = OwnedWinHandle(primary_raw);

    let sid = session_id;
    // SAFETY: `sid` is a 4-byte `u32`, matching the `DWORD` that `TokenSessionId` expects.
    unsafe {
        SetTokenInformation(
            primary_token.0,
            TokenSessionId,
            (&sid as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .map_err(|err| InfraError::InvalidInput {
        field: "token_session_id",
        reason: format!("Failed to bind the service token to target session {session_id}: {err}"),
    })?;

    let ui_access = 1u32;
    // SAFETY: `ui_access` is a 4-byte `DWORD`, matching `TokenUIAccess`.
    if let Err(err) = unsafe {
        SetTokenInformation(
            primary_token.0,
            TokenUIAccess,
            (&ui_access as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    } {
        tracing::debug!(
            session_id,
            desktop = target_desktop,
            "Failed to enable TokenUIAccess on the worker's primary token (can be ignored outside SYSTEM): {err}"
        );
    }

    let mut desktop_wide = to_wide_null(target_desktop);
    let mut cmd_wide = to_wide_null(&cmd_line);
    let startup_info = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop_wide.as_mut_ptr()),
        ..Default::default()
    };
    let mut proc_info = PROCESS_INFORMATION::default();

    // SAFETY: `desktop_wide` and `cmd_wide` are mutable NUL-terminated UTF-16 buffers that outlive
    // the call.
    unsafe {
        CreateProcessAsUserW(
            Some(primary_token.0),
            PCWSTR::null(),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &startup_info,
            &mut proc_info,
        )
    }
    .map_err(|err| InfraError::InvalidInput {
        field: "create_process_as_user",
        reason: format!(
            "Failed to spawn the Worker process in session {session_id} ({target_desktop}): {err}"
        ),
    })?;

    let _thread_guard = OwnedWinHandle(proc_info.hThread);
    Ok(SpawnedWorkerHandle {
        pid: proc_info.dwProcessId,
        session_id,
        desktop: target_desktop.to_owned(),
        process_handle: OwnedWinHandle(proc_info.hProcess),
    })
}

#[cfg(not(windows))]
pub fn spawn_worker_in_session(
    _session_id: u32,
    exe_path: &Path,
    args: &[String],
    _desktop: &str,
) -> Result<SpawnedWorkerHandle, InfraError> {
    let _ = build_worker_command_line(exe_path, args)?;
    Err(InfraError::invalid_input(
        "platform",
        "This is not Windows, so Session 0 CreateProcessAsUserW spawning is not supported",
    ))
}

pub fn quote_windows_command_arg(arg: &str, force_quote: bool) -> Result<String, InfraError> {
    if arg.contains('\0') {
        return Err(InfraError::invalid_input(
            "command_arg",
            "Windows command line arguments cannot contain NUL bytes",
        ));
    }
    let needs_quotes = force_quote
        || arg.is_empty()
        || arg
            .chars()
            .any(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '"'));
    if !needs_quotes {
        return Ok(arg.to_owned());
    }

    let mut out = String::with_capacity(arg.len() + 4);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push(other);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    Ok(out)
}

pub fn build_worker_command_line(exe_path: &Path, args: &[String]) -> Result<String, InfraError> {
    let exe = exe_path.to_str().ok_or_else(|| {
        InfraError::invalid_input(
            "exe_path",
            "The Worker executable path contains non-UTF-8 characters",
        )
    })?;
    if exe.trim().is_empty() {
        return Err(InfraError::invalid_input(
            "exe_path",
            "The Worker executable path cannot be empty",
        ));
    }
    let mut cmd = quote_windows_command_arg(exe, true)?;
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&quote_windows_command_arg(arg, false)?);
    }
    Ok(cmd)
}

#[cfg(windows)]
struct OwnedWinHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: Win32 process and token handles may be moved and closed across threads; ownership is
// unique.
unsafe impl Send for OwnedWinHandle {}

#[cfg(windows)]
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: The handle is valid and released once by this guard.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(windows)]
fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
