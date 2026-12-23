//! @author kongweiguang

pub mod catalog_v2;
#[cfg(windows)]
pub mod icons;
pub mod lnk;
pub mod profile_dirs;
pub mod running;

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use ghostdesk_application::ports::system::InstalledAppDescriptor;

pub use catalog_v2::{
    AppCatalogEntryV2Info, build_windows_v2_entries, infer_windows_english_name,
    list_installed_apps_v2, list_windows_installed_apps_v2,
};
pub use profile_dirs::{
    AppScanDirInputs, decide_app_scan_dirs, decide_user_local_appdata, is_real_user_profile_sid,
    is_system_profile_path, resolve_app_scan_dirs,
};
pub use running::{
    MAX_WINDOW_TITLES_PER_APP, WinProcessInfo, WinRunningSnapshot, WinWindowInfo,
    collect_windows_running_snapshot, match_windows_running_app, normalize_win_path,
    try_collect_windows_running_snapshot,
};

use crate::{error::InfraError, platform::win_user_process};

pub const MAX_DISCOVERED_APPS: usize = 500;

pub fn standalone_target_path(path: &str) -> Option<String> {
    let entry = expand_interactive_template(path);
    let image = match lnk::read_lnk(Path::new(&entry)).and_then(|parsed| parsed.target_path) {
        Some(target) => expand_interactive_template(&target),
        None => entry,
    };
    let image = normalize_win_path(&image);
    (image.ends_with(".exe") && Path::new(&image).is_absolute()).then_some(image)
}

fn expand_interactive_template(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    win_user_process::InteractiveUserContext::resolve(None, None)
        .map(|context| context.environment().expand_template(text))
        .unwrap_or_else(|_| text.to_owned())
}

const MAX_SCAN_DEPTH: usize = 4;

const NOISE_NAME_PATTERNS: &[&str] = &[
    "uninstall",
    "readme",
    "manual",
    "help",
    "license",
    "website",
    "documentation",
];

pub fn discover_apps_from_dirs(
    start_menu_dirs: &[PathBuf],
    builtin_apps: Vec<InstalledAppDescriptor>,
) -> Vec<InstalledAppDescriptor> {
    let mut seen_lower = HashSet::new();
    let mut results = Vec::new();

    for app in builtin_apps {
        let key = app.name.trim().to_ascii_lowercase();
        if !key.is_empty() && seen_lower.insert(key) {
            results.push(app);
        }
    }

    let mut shortcuts = Vec::new();
    for root in start_menu_dirs {
        collect_lnk_shortcuts(root, 0, &mut shortcuts);
    }
    shortcuts.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.executable_path.cmp(&b.executable_path))
    });

    for app in shortcuts {
        if results.len() >= MAX_DISCOVERED_APPS {
            break;
        }
        let key = app.name.trim().to_ascii_lowercase();
        if !key.is_empty() && seen_lower.insert(key) {
            results.push(app);
        }
    }

    results.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    results.truncate(MAX_DISCOVERED_APPS);
    results
}

pub fn list_windows_installed_apps() -> Result<Vec<InstalledAppDescriptor>, InfraError> {
    #[cfg(windows)]
    {
        let inputs = profile_dirs::collect_app_scan_dir_inputs();
        let dirs = decide_app_scan_dirs(&inputs);
        let local_app_data = decide_user_local_appdata(&inputs);
        let builtins = collect_windows_builtin_apps(local_app_data.as_deref());
        Ok(discover_apps_from_dirs(&dirs, builtins))
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

pub fn launch_windows_remote_app(
    name: &str,
    executable_path: &str,
    args: &[String],
) -> Result<(), InfraError> {
    let trimmed = validate_launch_path(executable_path)?;
    #[cfg(windows)]
    {
        win_launch_impl::spawn_detached(name, trimmed, args)
    }
    #[cfg(not(windows))]
    {
        let _ = (name, trimmed, args);
        Err(InfraError::Unsupported {
            feature: "quick_launch",
            reason: "This is not Windows, so Windows quick launch apps are not supported"
                .to_owned(),
        })
    }
}

pub fn validate_launch_path(executable_path: &str) -> Result<&str, InfraError> {
    let trimmed = executable_path.trim();
    if trimmed.is_empty() {
        return Err(InfraError::invalid_input(
            "executable_path",
            "The quick launch app path cannot be empty",
        ));
    }
    if trimmed.contains('\0') {
        return Err(InfraError::invalid_input(
            "executable_path",
            "The quick launch app path contains an illegal NUL character",
        ));
    }
    Ok(trimmed)
}

pub fn infer_app_icon_key(name: &str, path: &str) -> Option<String> {
    let lower = format!(
        "{} {}",
        name.to_ascii_lowercase(),
        path.to_ascii_lowercase()
    );
    let key = if lower.contains("edge")
        || lower.contains("chrome")
        || lower.contains("firefox")
        || lower.contains("browser")
        || lower.contains("safari")
    {
        "browser"
    } else if lower.contains("terminal")
        || lower.contains("powershell")
        || lower.contains("pwsh")
        || lower.contains("wt.exe")
        || lower.contains("cmd")
    {
        "terminal"
    } else if lower.contains("code")
        || lower.contains("notepad")
        || lower.contains("idea")
        || lower.contains("studio")
    {
        "editor"
    } else if lower.contains("explorer") || lower.contains("finder") {
        "folder"
    } else if lower.contains("calc") {
        "calculator"
    } else if lower.contains("taskmgr") {
        "system"
    } else {
        "app"
    };
    Some(key.to_owned())
}

fn collect_lnk_shortcuts(dir: &Path, depth: usize, out: &mut Vec<InstalledAppDescriptor>) {
    if depth > MAX_SCAN_DEPTH || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_lnk_shortcuts(&path, depth + 1, out);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let display_name = stem.trim();
        if display_name.is_empty() || is_noise_shortcut_name(display_name) {
            continue;
        }
        let Some(path_str) = path.to_str() else {
            continue;
        };
        out.push(InstalledAppDescriptor {
            name: display_name.to_owned(),
            executable_path: path_str.to_owned(),
            icon_key: infer_app_icon_key(display_name, path_str),
        });
    }
}

fn is_noise_shortcut_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    NOISE_NAME_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

#[cfg(windows)]
fn collect_windows_builtin_apps(local_app_data: Option<&Path>) -> Vec<InstalledAppDescriptor> {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());

    let mut candidates: Vec<(&str, Vec<PathBuf>, &str)> = vec![
        (
            "Microsoft Edge",
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
                PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
            ],
            "browser",
        ),
        (
            "Notepad",
            vec![
                PathBuf::from(&sys_root)
                    .join("System32")
                    .join("notepad.exe"),
            ],
            "editor",
        ),
        (
            "File Explorer",
            vec![PathBuf::from(&sys_root).join("explorer.exe")],
            "folder",
        ),
        (
            "PowerShell",
            vec![
                PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"),
                PathBuf::from(&sys_root)
                    .join("System32")
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe"),
            ],
            "terminal",
        ),
        (
            "Task Manager",
            vec![
                PathBuf::from(&sys_root)
                    .join("System32")
                    .join("taskmgr.exe"),
            ],
            "system",
        ),
        (
            "Calculator",
            vec![PathBuf::from(&sys_root).join("System32").join("calc.exe")],
            "calculator",
        ),
    ];

    if let Some(local_root) = local_app_data
        && !is_system_profile_path(local_root)
    {
        candidates.insert(
            3,
            (
                "Windows Terminal",
                vec![
                    local_root
                        .join("Microsoft")
                        .join("WindowsApps")
                        .join("wt.exe"),
                ],
                "terminal",
            ),
        );
    }

    let mut builtins = Vec::new();
    for (name, paths, icon) in candidates {
        if let Some(found) = paths.into_iter().find(|p| p.is_file())
            && let Some(path_str) = found.to_str()
        {
            builtins.push(InstalledAppDescriptor {
                name: name.to_owned(),
                executable_path: path_str.to_owned(),
                icon_key: Some(icon.to_owned()),
            });
        }
    }
    builtins
}

#[cfg(windows)]
mod win_launch_impl {
    use std::path::Path;

    use super::lnk;
    use crate::{error::InfraError, platform::win_user_process};

    pub(super) fn spawn_detached(
        name: &str,
        executable_path: &str,
        args: &[String],
    ) -> Result<(), InfraError> {
        let context = win_user_process::InteractiveUserContext::resolve(None, None)
            .map_err(InfraError::from)?;
        let environment = context.environment();
        let expanded_path = environment.expand_template(executable_path);
        let path = Path::new(&expanded_path);
        let is_lnk = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if is_lnk {
            if let Some(parsed) = lnk::read_lnk(path) {
                let working_dir = parsed
                    .working_directory
                    .as_deref()
                    .map(|v| environment.expand_template(v))
                    .filter(|v| !v.trim().is_empty())
                    .map(std::path::PathBuf::from);
                let lnk_args = parsed
                    .arguments
                    .as_deref()
                    .map(|v| environment.expand_template(v))
                    .map(|v| win_user_process::split_windows_command_line(&v))
                    .unwrap_or_default();
                if let Some(target_raw) = parsed.target_path {
                    let target = environment.expand_template(&target_raw);
                    let target_path = Path::new(&target);
                    let is_exe = target_path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
                    let mut combined_args = lnk_args;
                    combined_args.extend(args.iter().cloned());
                    if is_exe {
                        return context
                            .launch(
                                target_path,
                                &combined_args,
                                working_dir.as_deref(),
                                false,
                                true,
                            )
                            .map(|_| ())
                            .map_err(|err| map_launch_error(name, &target, err));
                    }
                    return context
                        .launch_shell_activation(&target, &combined_args, working_dir.as_deref())
                        .map(|_| ())
                        .map_err(|err| map_launch_error(name, &target, err));
                }
            }
            return context
                .launch_shell_activation(&expanded_path, args, None)
                .map(|_| ())
                .map_err(|err| map_launch_error(name, &expanded_path, err));
        }

        let is_exe = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if is_exe {
            return context
                .launch(path, args, None, false, true)
                .map(|_| ())
                .map_err(|err| map_launch_error(name, &expanded_path, err));
        }
        context
            .launch_shell_activation(&expanded_path, args, None)
            .map(|_| ())
            .map_err(|err| map_launch_error(name, &expanded_path, err))
    }

    fn map_launch_error(
        name: &str,
        target: &str,
        error: win_user_process::UserLaunchError,
    ) -> InfraError {
        InfraError::SystemControl {
            action: "launch_remote_app",
            reason: format!("Failed to launch remote app {name} ({target}): {error}"),
        }
    }
}
