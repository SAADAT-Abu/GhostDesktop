//! @author kongweiguang

use std::{fs, io, path::Path};

#[cfg(unix)]
const LOCK_FILE_NAME: &str = "ghostdesk-desktop.instance.lock";

#[derive(Debug)]
pub(super) struct OsInstanceLock {
    #[cfg(windows)]
    mutex_handle: isize,
    #[cfg(unix)]
    _lock_file: fs::File,
}

#[cfg(windows)]
impl Drop for OsInstanceLock {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        if self.mutex_handle != 0 {
            // SAFETY: `mutex_handle` came from `CreateMutexW`, belongs to this guard and is closed
            // once on drop.
            unsafe {
                let _ = CloseHandle(self.mutex_handle as HANDLE);
            }
            self.mutex_handle = 0;
        }
    }
}

#[cfg(unix)]
impl Drop for OsInstanceLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd as _;
        // SAFETY: `_lock_file` holds a valid descriptor; if releasing the flock fails, closing the
        // fd releases it.
        unsafe {
            let _ = libc::flock(self._lock_file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub(super) fn try_acquire_os_lock(
    data_root: &Path,
    scope_key: &str,
) -> io::Result<Option<OsInstanceLock>> {
    #[cfg(windows)]
    {
        let _ = data_root;
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateMutexW,
        };

        let mutex_name = format!(r"Local\GhostDesk_SingleInstance_{scope_key}");
        let wide: Vec<u16> = mutex_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: `wide` is a NUL-terminated UTF-16 string; `GetLastError` is read right after
        // `CreateMutexW`.
        let (handle, last_err) = unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            let err = GetLastError();
            (handle, err)
        };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(last_err as i32));
        }
        if last_err == ERROR_ALREADY_EXISTS {
            // SAFETY: The main instance owns the mutex, so this second instance closes its extra
            // handle at once.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(OsInstanceLock {
            mutex_handle: handle as isize,
        }))
    }

    #[cfg(unix)]
    {
        let _ = scope_key;
        use std::os::unix::io::AsRawFd as _;

        let lock_path = data_root.join(LOCK_FILE_NAME);
        let file = open_private_write_file(&lock_path)?;
        // SAFETY: `file` is a freshly opened descriptor; the non-blocking exclusive lock never
        // blocks the main thread.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(Some(OsInstanceLock { _lock_file: file }));
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        Err(err)
    }
}

pub(super) fn grant_foreground_activation_permission(primary_pid: u32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        // SAFETY: `AllowSetForegroundWindow` only grants one foreground switch to the given PID.
        let _ = unsafe { AllowSetForegroundWindow(primary_pid) };
    }
    #[cfg(not(windows))]
    {
        let _ = primary_pid;
    }
}

pub(super) fn open_private_write_file(path: &Path) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
    }
}
