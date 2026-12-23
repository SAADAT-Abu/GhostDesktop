//! @author kongweiguang

#[cfg(windows)]
use std::path::PathBuf;
use std::{fs, path::Path};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};

#[cfg(windows)]
use crate::error::InfraError;
use crate::updater::install::WINDOWS_INNO_UNINSTALL_SUBKEY;

pub const LAST_UPDATE_ERROR_FILE_NAME: &str = "last-update-error.txt";

pub fn take_last_update_failure_notice(updates_root: &Path) -> Option<String> {
    let notice_path = updates_root.join(LAST_UPDATE_ERROR_FILE_NAME);
    let meta = fs::symlink_metadata(&notice_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    if meta.len() > 64 * 1024 {
        let _ = fs::remove_file(&notice_path);
        return None;
    }
    let raw = fs::read_to_string(&notice_path).ok();
    let _ = fs::remove_file(&notice_path);
    let cleaned = raw.as_deref()?.trim_start_matches('\u{feff}').trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

#[cfg(windows)]
pub(in crate::updater) fn spawn_windows_installer_helper(
    installer_path: &Path,
    staging_dir: &Path,
    current_exe: &Path,
    target_install_dir: Option<&Path>,
    updates_root: &Path,
) -> Result<(), InfraError> {
    spawn_windows_installer_helper_for_pid(
        std::process::id(),
        installer_path,
        staging_dir,
        current_exe,
        target_install_dir,
        updates_root,
    )
    .map(|_| ())
}

#[cfg(windows)]
pub fn spawn_windows_installer_helper_for_pid(
    target_pid: u32,
    installer_path: &Path,
    staging_dir: &Path,
    current_exe: &Path,
    target_install_dir: Option<&Path>,
    updates_root: &Path,
) -> Result<std::process::Child, InfraError> {
    let install_log_path = updates_root.join("last-install.log");
    let script = render_windows_installer_script(
        target_pid,
        installer_path,
        staging_dir,
        current_exe,
        target_install_dir,
        Some(&install_log_path),
    );
    spawn_windows_powershell_apply_script(updates_root, target_pid, &script)
}

#[cfg(windows)]
pub fn spawn_windows_powershell_apply_script(
    updates_root: &Path,
    target_pid: u32,
    script: &str,
) -> Result<std::process::Child, InfraError> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    use uuid::Uuid;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

    let apply_dir = updates_root.join("apply");
    fs::create_dir_all(&apply_dir)
        .map_err(|error| InfraError::storage_io("create_update_apply_dir", error))?;
    let script_path = apply_dir.join(format!(
        "apply-installer-{target_pid}-{}.ps1",
        Uuid::new_v4()
    ));

    let mut script_bytes = Vec::with_capacity(UTF8_BOM.len() + script.len());
    script_bytes.extend_from_slice(UTF8_BOM);
    script_bytes.extend_from_slice(script.as_bytes());
    fs::write(&script_path, &script_bytes)
        .map_err(|error| InfraError::storage_io("write_windows_installer_script", error))?;

    Command::new(resolve_windows_powershell_exe())
        .current_dir(updates_root)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|error| InfraError::Update {
            reason: format!(
                "Failed to start the Windows installer upgrade coordinator process: {error}"
            ),
        })
}

#[cfg(windows)]
fn resolve_windows_powershell_exe() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

pub fn render_windows_installer_script(
    target_pid: u32,
    installer_path: &Path,
    staging_dir: &Path,
    current_exe: &Path,
    target_install_dir: Option<&Path>,
    install_log_path: Option<&Path>,
) -> String {
    let setup_exe_b64 = encode_utf8_b64(&installer_path.to_string_lossy());
    let staging_b64 = encode_utf8_b64(&staging_dir.to_string_lossy());
    let fallback_exe_b64 = encode_utf8_b64(&current_exe.to_string_lossy());
    let uninstall_reg_b64 = encode_utf8_b64(&format!(r"HKLM:\{WINDOWS_INNO_UNINSTALL_SUBKEY}"));

    let mut arg_parts = vec![
        "    '/SILENT'".to_owned(),
        "    '/SUPPRESSMSGBOXES'".to_owned(),
        "    '/NORESTART'".to_owned(),
        "    '/SP-'".to_owned(),
        "    '/CLOSEAPPLICATIONS'".to_owned(),
    ];
    let install_dir_b64 = if let Some(install_dir) = target_install_dir {
        let normalized = normalize_windows_dir_for_inno(install_dir);
        let dir_arg = format_inno_quoted_switch("/DIR", &normalized);
        arg_parts.push(format!(
            "    (Decode-Utf8Base64 '{}')",
            encode_utf8_b64(&dir_arg)
        ));
        encode_utf8_b64(&normalized)
    } else {
        String::new()
    };

    let mut extra_vars = String::new();
    let (pre_log_cleanup, post_success_cleanup, post_failure_logging) = if let Some(log_path) =
        install_log_path
    {
        let log_str = log_path.to_string_lossy();
        let err_file = log_path
            .parent()
            .unwrap_or(Path::new("."))
            .join(LAST_UPDATE_ERROR_FILE_NAME);
        let log_b64 = encode_utf8_b64(&log_str);
        let err_b64 = encode_utf8_b64(&err_file.to_string_lossy());
        extra_vars.push_str(&format!(
            "$installLog = Decode-Utf8Base64 '{log_b64}'\n$updateErrorFile = Decode-Utf8Base64 '{err_b64}'\n"
        ));
        let log_arg = format_inno_quoted_switch("/LOG", &log_str);
        arg_parts.push(format!(
            "    (Decode-Utf8Base64 '{}')",
            encode_utf8_b64(&log_arg)
        ));
        (
            "Remove-Item -LiteralPath $installLog, $updateErrorFile -Force -ErrorAction SilentlyContinue\n",
            "        Remove-Item -LiteralPath $installLog, $updateErrorFile -Force -ErrorAction SilentlyContinue\n",
            "        if (-not (Test-Path -LiteralPath $installLog -ErrorAction SilentlyContinue)) { Set-Content -LiteralPath $installLog -Value \"Installer exited with code $exitCode ($failureReason)\" -Encoding UTF8 -ErrorAction SilentlyContinue }\n        Set-Content -LiteralPath $updateErrorFile -Value $failureReason -Encoding UTF8 -ErrorAction SilentlyContinue\n",
        )
    } else {
        ("", "", "")
    };
    let arg_array_body = arg_parts.join(",\n");
    let install_dir_expr = if install_dir_b64.is_empty() {
        "''".to_owned()
    } else {
        format!("Decode-Utf8Base64 '{install_dir_b64}'")
    };

    format!(
        r#"$ErrorActionPreference = 'Stop'
function Decode-Utf8Base64 {{
    param([string]$Encoded)
    if ([string]::IsNullOrEmpty($Encoded)) {{ return '' }}
    return [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String($Encoded))
}}
if (-not (Get-Command Invoke-GhostDeskElevatedSetup -ErrorAction SilentlyContinue)) {{
    function Invoke-GhostDeskElevatedSetup {{
        param([string]$FilePath, [string]$Arguments)
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $FilePath
        $psi.Arguments = $Arguments
        $psi.UseShellExecute = $true
        $psi.Verb = 'runas'
        $proc = [System.Diagnostics.Process]::Start($psi)
        if ($null -eq $proc) {{ return 1 }}
        try {{
            $proc.WaitForExit()
            return $proc.ExitCode
        }} finally {{
            $proc.Dispose()
        }}
    }}
}}
$targetPid = {target_pid}
$setupExe = Decode-Utf8Base64 '{setup_exe_b64}'
$installDir = {install_dir_expr}
{extra_vars}$fallbackExe = Decode-Utf8Base64 '{fallback_exe_b64}'
$stagingDir = Decode-Utf8Base64 '{staging_b64}'
$uninstallRegPath = Decode-Utf8Base64 '{uninstall_reg_b64}'
$setupArgs = (@(
{arg_array_body}
)) -join ' '
try {{
    for ($i = 0; $i -lt 150; $i++) {{
        if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) {{ break }}
        Start-Sleep -Milliseconds 200
    }}
    {pre_log_cleanup}$exitCode = 1
    $failureReason = ''
    try {{
        $code = Invoke-GhostDeskElevatedSetup -FilePath $setupExe -Arguments $setupArgs
        if ($null -ne $code) {{ $exitCode = [int]$code }}
    }} catch {{
        $win32Ex = $null
        $curEx = $_.Exception
        while ($null -ne $curEx) {{
            if ($curEx -is [System.ComponentModel.Win32Exception]) {{
                $win32Ex = $curEx
                break
            }}
            $curEx = $curEx.InnerException
        }}
        if ($null -ne $win32Ex -and $win32Ex.NativeErrorCode -eq 1223) {{
            $exitCode = 1223
            $failureReason = 'The user cancelled the UAC administrator elevation prompt (exit code 1223)'
        }} else {{
            $exitCode = if ($null -ne $win32Ex -and $win32Ex.NativeErrorCode -ne 0) {{ $win32Ex.NativeErrorCode }} else {{ 1 }}
            $failureReason = "Failed to start the upgrade installer (exit code $exitCode): $($_.Exception.Message)"
        }}
    }}
    if ($exitCode -eq 0) {{
{post_success_cleanup}        $candidates = @()
        if ($installDir -ne '') {{ $candidates += (Join-Path $installDir 'GhostDesk.exe') }}
        try {{
            $regItem = Get-ItemProperty -LiteralPath $uninstallRegPath -Name 'InstallLocation' -ErrorAction SilentlyContinue
            if ($null -ne $regItem -and -not [string]::IsNullOrWhiteSpace($regItem.InstallLocation)) {{
                $candidates += (Join-Path ($regItem.InstallLocation.Trim().Trim('"')) 'GhostDesk.exe')
            }}
        }} catch {{}}
        if (-not [string]::IsNullOrWhiteSpace($env:ProgramFiles)) {{ $candidates += (Join-Path $env:ProgramFiles 'GhostDesk\GhostDesk.exe') }}
        $candidates += $fallbackExe
        foreach ($relaunchExe in $candidates) {{
            try {{
                if (-not [string]::IsNullOrWhiteSpace($relaunchExe) -and (Test-Path -LiteralPath $relaunchExe -PathType Leaf -ErrorAction SilentlyContinue)) {{
                    $workDir = Split-Path -Parent $relaunchExe
                    Start-Process -FilePath $relaunchExe -WorkingDirectory $workDir
                    break
                }}
            }} catch {{}}
        }}
    }} else {{
        if ([string]::IsNullOrWhiteSpace($failureReason)) {{ $failureReason = "The upgrade installer did not finish (exit code $exitCode)" }}
{post_failure_logging}        try {{
            if (-not [string]::IsNullOrWhiteSpace($fallbackExe) -and (Test-Path -LiteralPath $fallbackExe -PathType Leaf -ErrorAction SilentlyContinue)) {{
                $fallbackDir = Split-Path -Parent $fallbackExe
                Start-Process -FilePath $fallbackExe -WorkingDirectory $fallbackDir
            }}
        }} catch {{}}
    }}
}} finally {{
    Remove-Item -LiteralPath $stagingDir -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
}}
"#
    )
}

fn normalize_windows_dir_for_inno(dir: &Path) -> String {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else if trimmed.is_empty() {
        raw.into_owned()
    } else {
        trimmed.to_owned()
    }
}

fn format_inno_quoted_switch(switch_name: &str, value: &str) -> String {
    let sanitized = value.replace('"', "");
    if sanitized.ends_with('\\') {
        format!("{switch_name}=\"{sanitized}\\\"")
    } else {
        format!("{switch_name}=\"{sanitized}\"")
    }
}

fn encode_utf8_b64(raw: &str) -> String {
    BASE64_STANDARD.encode(raw.as_bytes())
}
