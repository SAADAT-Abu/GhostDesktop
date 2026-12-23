//! @author kongweiguang

use std::path::Path;

use ghostdesk_application::ports::system::InstalledAppDescriptor;

use super::{
    lnk::read_lnk_target_path,
    running::{WinRunningSnapshot, collect_windows_running_snapshot, match_windows_running_app},
};
use crate::error::InfraError;

const GENERIC_EXE_STEMS: [&str; 8] = [
    "update", "launcher", "squirrel", "rundll32", "cmd", "msiexec", "setup", "install",
];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppCatalogEntryV2Info {
    pub app_id: String,
    pub name: String,
    pub english_name: Option<String>,
    pub executable_path: String,
    pub icon_key: Option<String>,
    pub is_running: bool,
    pub window_titles: Vec<String>,
}

pub fn infer_windows_english_name(name: &str, target_exe: Option<&str>) -> Option<String> {
    if name.is_ascii() {
        return None;
    }

    let exe_path = target_exe?;
    let file_name = exe_path.rsplit(['\\', '/']).next()?;
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .or_else(|| {
            file_name
                .len()
                .checked_sub(4)
                .filter(|&idx| {
                    file_name
                        .get(idx..)
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".exe"))
                })
                .and_then(|idx| file_name.get(..idx))
        })?;
    let trimmed = stem.trim();
    if trimmed.is_empty()
        || !trimmed.is_ascii()
        || !trimmed.chars().any(|ch| ch.is_ascii_alphabetic())
        || GENERIC_EXE_STEMS.contains(&trimmed.to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn build_windows_v2_entries(
    apps: Vec<InstalledAppDescriptor>,
    resolve_lnk: &dyn Fn(&Path) -> Option<String>,
    snapshot: &WinRunningSnapshot,
) -> Vec<AppCatalogEntryV2Info> {
    apps.into_iter()
        .map(|app| {
            let resolved_target = resolve_lnk(Path::new(&app.executable_path));
            let target_for_english = resolved_target.as_deref().or_else(|| {
                app.executable_path
                    .to_ascii_lowercase()
                    .ends_with(".exe")
                    .then_some(app.executable_path.as_str())
            });
            let english_name = infer_windows_english_name(&app.name, target_for_english);
            let (is_running, window_titles) = match_windows_running_app(
                &app.executable_path,
                resolved_target.as_deref(),
                snapshot,
            );
            AppCatalogEntryV2Info {
                app_id: ghostdesk_application::ports::system::stable_app_id(&app.executable_path),
                name: app.name,
                english_name,
                executable_path: app.executable_path,
                icon_key: app.icon_key,
                is_running,
                window_titles,
            }
        })
        .collect()
}

pub fn list_windows_installed_apps_v2() -> Result<Vec<AppCatalogEntryV2Info>, InfraError> {
    #[cfg(windows)]
    {
        let apps = super::list_windows_installed_apps()?;
        let snapshot = collect_windows_running_snapshot();
        Ok(build_windows_v2_entries(
            apps,
            &read_lnk_target_path,
            &snapshot,
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = (read_lnk_target_path, collect_windows_running_snapshot);
        Ok(Vec::new())
    }
}

pub fn list_installed_apps_v2() -> Result<Vec<AppCatalogEntryV2Info>, InfraError> {
    #[cfg(windows)]
    {
        list_windows_installed_apps_v2()
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::mac_power::list_mac_installed_apps_v2()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok(Vec::new())
    }
}
