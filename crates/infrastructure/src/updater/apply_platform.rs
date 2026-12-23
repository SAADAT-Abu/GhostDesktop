//! @author kongweiguang

#[path = "apply_unix.rs"]
mod unix;
#[path = "apply_windows.rs"]
mod windows_apply;

use std::path::{Path, PathBuf};

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) use unix::apply_linux_appimage_and_relaunch;
#[cfg(target_os = "macos")]
pub(super) use unix::apply_macos_app_bundle_and_relaunch;
#[cfg(not(windows))]
pub(super) use unix::apply_unix_portable_in_place_and_relaunch;
pub use unix::unix_relaunch_wait_script;
#[cfg(windows)]
pub(super) use windows_apply::spawn_windows_installer_helper;
pub use windows_apply::{
    LAST_UPDATE_ERROR_FILE_NAME, render_windows_installer_script, take_last_update_failure_notice,
};
#[cfg(windows)]
pub use windows_apply::{
    spawn_windows_installer_helper_for_pid, spawn_windows_powershell_apply_script,
};

pub(super) fn old_backup_path(target_path: &Path) -> PathBuf {
    let mut os = target_path.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}
