//! @author kongweiguang

use std::path::{Path, PathBuf};

use crate::error::InfraError;

#[cfg(feature = "desktop")]
use crate::platform::win_session::SessionLockState;
#[cfg(all(feature = "desktop", windows))]
use crate::platform::win_session::query_session_lock_state;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserLaunchErrorKind {
    NoInteractiveUser,
    SessionChanged,
    DesktopLocked,
    SessionLockUnknown,
    UserTokenUnavailable,
    IdentityMismatch,
    ElevationRequired,
    ElevationUnknown,
    UserEnvironmentUnavailable,
    InvalidLaunchTarget,
    ProcessCreationFailed,
}

impl UserLaunchErrorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoInteractiveUser => "NoInteractiveUser",
            Self::SessionChanged => "SessionChanged",
            Self::DesktopLocked => "DesktopLocked",
            Self::SessionLockUnknown => "SessionLockUnknown",
            Self::UserTokenUnavailable => "UserTokenUnavailable",
            Self::IdentityMismatch => "IdentityMismatch",
            Self::ElevationRequired => "ElevationRequired",
            Self::ElevationUnknown => "ElevationUnknown",
            Self::UserEnvironmentUnavailable => "UserEnvironmentUnavailable",
            Self::InvalidLaunchTarget => "InvalidLaunchTarget",
            Self::ProcessCreationFailed => "ProcessCreationFailed",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserLaunchError {
    kind: UserLaunchErrorKind,
    detail: String,
}

impl UserLaunchError {
    pub fn new(kind: UserLaunchErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    pub const fn kind(&self) -> UserLaunchErrorKind {
        self.kind
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl std::fmt::Display for UserLaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.detail)
    }
}

impl std::error::Error for UserLaunchError {}

impl From<UserLaunchError> for InfraError {
    fn from(error: UserLaunchError) -> Self {
        match error.kind {
            UserLaunchErrorKind::NoInteractiveUser
            | UserLaunchErrorKind::DesktopLocked
            | UserLaunchErrorKind::SessionLockUnknown
            | UserLaunchErrorKind::UserTokenUnavailable
            | UserLaunchErrorKind::IdentityMismatch
            | UserLaunchErrorKind::ElevationRequired
            | UserLaunchErrorKind::ElevationUnknown => InfraError::PermissionDenied {
                action: "launch_user_process",
                reason: error.detail,
            },
            UserLaunchErrorKind::SessionChanged | UserLaunchErrorKind::InvalidLaunchTarget => {
                InfraError::InvalidInput {
                    field: "launch_target",
                    reason: error.detail,
                }
            }
            UserLaunchErrorKind::UserEnvironmentUnavailable
            | UserLaunchErrorKind::ProcessCreationFailed => InfraError::SystemControl {
                action: "launch_user_process",
                reason: error.detail,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserElevationType {
    Default,
    Full,
    Limited,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InteractiveTokenChoice {
    UseDirect,
    UseLinkedLimited,
}

pub fn ensure_session_unlocked_for_launch(state: SessionLockState) -> Result<(), UserLaunchError> {
    match state {
        SessionLockState::Unlocked => Ok(()),
        SessionLockState::Locked => Err(UserLaunchError::new(
            UserLaunchErrorKind::DesktopLocked,
            "The target interactive session is currently locked or on the secure desktop",
        )),
        SessionLockState::Unknown => Err(UserLaunchError::new(
            UserLaunchErrorKind::SessionLockUnknown,
            "Cannot confirm the lock state of the target interactive session (the WTS query failed or returned an abnormal result)",
        )),
    }
}

pub fn is_interactive_user_sid(sid: &str) -> bool {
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
        "S-1-0-0",
        "S-1-1-0",
        "S-1-5-7",
        "S-1-5-18",
        "S-1-5-19",
        "S-1-5-20",
        "S-1-5-32-544",
    ];
    if forbidden_exact.contains(&upper.as_str()) {
        return false;
    }
    let forbidden_prefixes = [
        "S-1-5-80-",
        "S-1-5-82-",
        "S-1-5-83-",
        "S-1-5-90-",
        "S-1-5-96-",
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

pub fn choose_interactive_user_token(
    elevation: UserElevationType,
    token_sid: &str,
    linked_sid: Option<&str>,
    linked_session_id: Option<u32>,
    expected_session_id: u32,
    expected_sid: Option<&str>,
) -> Result<InteractiveTokenChoice, UserLaunchError> {
    if !is_interactive_user_sid(token_sid) {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::UserTokenUnavailable,
            format!("Token SID ({token_sid}) is not a real non-SYSTEM interactive logon user"),
        ));
    }
    if let Some(expected) = expected_sid
        && !token_sid.eq_ignore_ascii_case(expected.trim())
    {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::IdentityMismatch,
            format!("Token SID ({token_sid}) does not match the expected user SID ({expected})"),
        ));
    }
    match elevation {
        UserElevationType::Full => {
            let Some(linked) = linked_sid else {
                return Err(UserLaunchError::new(
                    UserLaunchErrorKind::ElevationRequired,
                    "The elevated split administrator token has no restricted linked token; refusing to launch the user app with a high-integrity identity",
                ));
            };
            if !linked.eq_ignore_ascii_case(token_sid) {
                return Err(UserLaunchError::new(
                    UserLaunchErrorKind::IdentityMismatch,
                    format!(
                        "Linked token SID ({linked}) does not match the logon user ({token_sid})"
                    ),
                ));
            }
            if linked_session_id != Some(expected_session_id) {
                return Err(UserLaunchError::new(
                    UserLaunchErrorKind::IdentityMismatch,
                    format!(
                        "Linked token session ({linked_session_id:?}) does not match the target session ({expected_session_id})"
                    ),
                ));
            }
            Ok(InteractiveTokenChoice::UseLinkedLimited)
        }
        UserElevationType::Unknown => Err(UserLaunchError::new(
            UserLaunchErrorKind::ElevationUnknown,
            "Cannot read the token elevation type, so a high-integrity identity cannot be ruled out; refusing to launch the user app",
        )),
        UserElevationType::Limited | UserElevationType::Default => {
            Ok(InteractiveTokenChoice::UseDirect)
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UserEnvironmentSnapshot {
    entries: Vec<(String, String)>,
}

impl UserEnvironmentSnapshot {
    pub fn from_entries(entries: Vec<(String, String)>) -> Self {
        Self { entries }
    }

    pub fn parse_unicode_block(raw: &[u16]) -> Self {
        let mut entries = Vec::new();
        let mut start = 0usize;
        while start < raw.len() {
            let mut end = start;
            while end < raw.len() && raw[end] != 0 {
                end += 1;
            }
            if end == start {
                break;
            }
            let entry = String::from_utf16_lossy(&raw[start..end]);
            if let Some((key, value)) = entry.split_once('=')
                && !key.is_empty()
            {
                entries.push((key.to_owned(), value.to_owned()));
            }
            start = end + 1;
        }
        Self { entries }
    }

    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        let expected = key.trim();
        self.entries
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(expected))
            .map(|(_, value)| value.as_str())
    }

    pub fn profile_dir(&self) -> Option<&Path> {
        self.get("USERPROFILE")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(Path::new)
    }

    pub fn expand_template(&self, template: &str) -> String {
        expand_windows_environment_template(template, |name| self.get(name).map(str::to_owned))
    }
}

pub fn expand_windows_environment_template(
    template: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after_start[..end];
        if name.is_empty() {
            out.push_str("%%");
        } else if let Some(value) = lookup(name) {
            out.push_str(&value);
        } else {
            out.push('%');
            out.push_str(name);
            out.push('%');
        }
        rest = &after_start[end + 1..];
    }
    out.push_str(rest);
    out
}

pub fn is_system_or_profile_dir(path: &Path) -> bool {
    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    if normalized.contains("\\systemprofile\\") || normalized.ends_with("\\systemprofile") {
        return true;
    }
    normalized.contains("\\windows\\system32")
        || normalized.contains("\\windows\\syswow64")
        || normalized == r"\windows\system32"
        || normalized == r"\windows\syswow64"
}

pub fn validate_user_environment(
    environment: &UserEnvironmentSnapshot,
) -> Result<(), UserLaunchError> {
    let profile = environment
        .get("USERPROFILE")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserEnvironmentUnavailable,
                "The user environment block has no valid USERPROFILE",
            )
        })?;
    if is_system_or_profile_dir(Path::new(profile)) {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::UserEnvironmentUnavailable,
            format!("USERPROFILE ({profile}) still points to the system service account directory"),
        ));
    }
    for key in ["APPDATA", "LOCALAPPDATA", "TEMP", "TMP"] {
        if let Some(value) = environment.get(key).map(str::trim)
            && !value.is_empty()
            && is_system_or_profile_dir(Path::new(value))
        {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::UserEnvironmentUnavailable,
                format!(
                    "User environment variable {key} ({value}) still points to the system service account directory"
                ),
            ));
        }
    }
    for key in ["APPDATA", "LOCALAPPDATA"] {
        if environment
            .get(key)
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::UserEnvironmentUnavailable,
                format!("The user environment block has no valid {key}"),
            ));
        }
    }
    Ok(())
}

pub fn resolve_user_working_directory(
    requested: Option<&Path>,
    executable: &Path,
    environment: &UserEnvironmentSnapshot,
) -> Result<PathBuf, UserLaunchError> {
    if let Some(dir) = requested
        .map(Path::new)
        .filter(|p| !p.as_os_str().is_empty())
        && dir.is_absolute()
        && dir.is_dir()
        && !is_system_or_profile_dir(dir)
    {
        return Ok(dir.to_path_buf());
    }
    if executable.is_absolute()
        && let Some(parent) = executable.parent().filter(|p| !p.as_os_str().is_empty())
        && !is_system_or_profile_dir(parent)
    {
        return Ok(parent.to_path_buf());
    }
    let profile = environment
        .get("USERPROFILE")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserEnvironmentUnavailable,
                "Cannot resolve the user profile as the fallback working directory",
            )
        })?;
    if is_system_or_profile_dir(Path::new(profile)) {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::UserEnvironmentUnavailable,
            format!(
                "The fallback user working directory ({profile}) still points to systemprofile"
            ),
        ));
    }
    Ok(PathBuf::from(profile))
}

pub fn parse_windows_command_line_args(command_line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut chars = command_line.chars().peekable();
    let mut in_quotes = false;
    let mut arg_started = false;

    while let Some(ch) = chars.next() {
        if matches!(ch, ' ' | '\t') && !in_quotes {
            if arg_started {
                args.push(std::mem::take(&mut current));
                arg_started = false;
            }
            continue;
        }

        match ch {
            '\\' => {
                arg_started = true;
                let mut backslash_count = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    backslash_count += 1;
                }

                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.extend(std::iter::repeat_n('\\', backslash_count / 2));
                    if backslash_count % 2 == 1 {
                        current.push('"');
                    } else if in_quotes && chars.peek() == Some(&'"') {
                        chars.next();
                        current.push('"');
                        in_quotes = false;
                    } else {
                        in_quotes = !in_quotes;
                    }
                } else {
                    current.extend(std::iter::repeat_n('\\', backslash_count));
                }
            }
            '"' => {
                arg_started = true;
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                    in_quotes = false;
                } else {
                    in_quotes = !in_quotes;
                }
            }
            _ => {
                arg_started = true;
                current.push(ch);
            }
        }
    }

    if arg_started {
        args.push(current);
    }
    args
}

#[cfg(windows)]
pub fn split_windows_command_line(command_line: &str) -> Vec<String> {
    use windows::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
    use windows::core::PCWSTR;

    if command_line.is_empty() {
        return Vec::new();
    }
    const DUMMY_EXECUTABLE: &str = "ghostdesk.exe";
    let full = format!("{DUMMY_EXECUTABLE} {command_line}");
    let wide: Vec<u16> = full.encode_utf16().chain(std::iter::once(0)).collect();
    let mut count = 0i32;
    // SAFETY: The input is a NUL-terminated UTF-16 string; the array from `CommandLineToArgvW` is
    // freed with `LocalFree`.
    let argv = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count) };
    if argv.is_null() || count <= 0 {
        return parse_windows_command_line_args(command_line);
    }
    let mut args = Vec::with_capacity(count as usize);
    // SAFETY: The array holds `count` valid string pointers; `0` is the placeholder executable
    // token.
    for idx in 1..count as usize {
        let ptr = unsafe { *argv.add(idx) };
        args.push(unsafe { ptr.to_string() }.unwrap_or_default());
    }
    // SAFETY: Frees the local heap memory allocated by `CommandLineToArgvW`.
    unsafe {
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(argv.cast())));
    }
    args
}

#[cfg(not(windows))]
pub fn split_windows_command_line(command_line: &str) -> Vec<String> {
    parse_windows_command_line_args(command_line)
}

fn is_windows_absolute_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let unc_absolute = value.strip_prefix("\\\\").is_some_and(|rest| {
        let mut parts = rest.split(['\\', '/']).filter(|part| !part.is_empty());
        parts.next().is_some() && parts.next().is_some()
    });
    drive_absolute || unc_absolute
}

fn validate_cmd_token(kind: &str, value: &str) -> Result<(), UserLaunchError> {
    if value
        .chars()
        .any(|ch| matches!(ch, '"' | '%' | '\0' | '\r' | '\n' | '\u{1a}'))
    {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::InvalidLaunchTarget,
            format!(
                "{kind} contains characters that cannot safely be passed to cmd.exe (quotes/percent signs/control characters): {value}"
            ),
        ));
    }
    Ok(())
}

fn cmd_arg_needs_quotes(value: &str) -> bool {
    value.is_empty()
        || value.chars().any(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '&' | '|' | '<' | '>' | '^' | '(' | ')' | ';' | ',' | '=' | '!'
                )
        })
}

pub fn build_shell_activation_command_line(
    comspec: &str,
    target: &str,
    args: &[String],
    working_directory: Option<&Path>,
) -> Result<String, UserLaunchError> {
    let comspec = comspec.trim();
    if comspec.is_empty() || !is_windows_absolute_path(comspec) {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::InvalidLaunchTarget,
            format!("ComSpec must be an absolute path: {comspec}"),
        ));
    }
    validate_cmd_token("ComSpec", comspec)?;

    let target = target.trim();
    if target.is_empty() {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::InvalidLaunchTarget,
            "The shell activation target cannot be empty",
        ));
    }
    validate_cmd_token("shell activation target", target)?;

    let mut tail = String::from("start \"\"");
    if let Some(dir) = working_directory.filter(|p| !p.as_os_str().is_empty()) {
        let dir = dir.to_string_lossy();
        validate_cmd_token("working directory", &dir)?;
        tail.push_str(" /D \"");
        tail.push_str(&dir);
        tail.push('"');
    }
    tail.push_str(" \"");
    tail.push_str(target);
    tail.push('"');
    for arg in args {
        validate_cmd_token("shell activation arguments", arg)?;
        tail.push(' ');
        if cmd_arg_needs_quotes(arg) {
            tail.push('"');
            tail.push_str(arg);
            tail.push('"');
        } else {
            tail.push_str(arg);
        }
    }

    let mut command_line = crate::platform::win_session::quote_windows_command_arg(comspec, true)
        .map_err(|err| {
        UserLaunchError::new(
            UserLaunchErrorKind::InvalidLaunchTarget,
            format!("Failed to build the cmd.exe command line: {err}"),
        )
    })?;
    command_line.push_str(" /d /s /c \"");
    command_line.push_str(&tail);
    command_line.push('"');
    Ok(command_line)
}

pub struct LaunchedUserProcess {
    pid: u32,
    #[cfg(windows)]
    process: OwnedRawHandle,
    #[cfg(windows)]
    thread: OwnedRawHandle,
}

impl LaunchedUserProcess {
    pub const fn pid(&self) -> u32 {
        self.pid
    }

    #[cfg(windows)]
    pub fn into_raw_handles(self) -> (u32, *mut core::ffi::c_void, *mut core::ffi::c_void) {
        let pid = self.pid;
        let process = self.process.into_raw();
        let thread = self.thread.into_raw();
        (pid, process, thread)
    }
}

pub struct InteractiveUserProcessRequest<'a> {
    pub executable: &'a Path,
    pub args: &'a [String],
    pub working_dir: Option<&'a Path>,
    pub session_id: Option<u32>,
    pub expected_user_sid: Option<&'a str>,
    pub create_no_window: bool,
    pub new_process_group: bool,
}

pub struct InteractiveUserContext {
    #[cfg(windows)]
    primary_token: OwnedRawHandle,
    user_sid: String,
    session_id: u32,
    environment: UserEnvironmentSnapshot,
    #[cfg(windows)]
    environment_block: OwnedEnvironmentBlock,
}

impl InteractiveUserContext {
    pub fn resolve(
        session_id: Option<u32>,
        expected_user_sid: Option<&str>,
    ) -> Result<Self, UserLaunchError> {
        #[cfg(windows)]
        {
            win_impl::resolve_context(session_id, expected_user_sid)
        }
        #[cfg(not(windows))]
        {
            let _ = (session_id, expected_user_sid);
            Err(UserLaunchError::new(
                UserLaunchErrorKind::NoInteractiveUser,
                "This is not Windows, so resolving the interactive Windows user context is not supported",
            ))
        }
    }

    pub fn user_sid(&self) -> &str {
        &self.user_sid
    }

    pub const fn session_id(&self) -> u32 {
        self.session_id
    }

    pub fn environment(&self) -> &UserEnvironmentSnapshot {
        &self.environment
    }

    pub fn launch(
        &self,
        executable: &Path,
        args: &[String],
        working_dir: Option<&Path>,
        create_no_window: bool,
        new_process_group: bool,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        #[cfg(windows)]
        {
            win_impl::launch_with_context(
                self,
                executable,
                args,
                working_dir,
                create_no_window,
                new_process_group,
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (
                executable,
                args,
                working_dir,
                create_no_window,
                new_process_group,
            );
            Err(UserLaunchError::new(
                UserLaunchErrorKind::ProcessCreationFailed,
                "This is not Windows, so CreateProcessAsUserW is not supported",
            ))
        }
    }

    pub fn launch_shell_activation(
        &self,
        target: &str,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        let trimmed = target.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::InvalidLaunchTarget,
                "The shell activation target cannot be empty or contain NUL characters",
            ));
        }
        let resolved_dir =
            resolve_user_working_directory(working_dir, Path::new(trimmed), &self.environment)?;
        let comspec = self
            .environment
            .get("ComSpec")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(r"C:\Windows\System32\cmd.exe");
        let command_line =
            build_shell_activation_command_line(comspec, trimmed, args, Some(&resolved_dir))?;
        #[cfg(windows)]
        {
            win_impl::launch_command_line_with_context(
                self,
                Path::new(comspec),
                &command_line,
                Some(&resolved_dir),
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (&command_line, resolved_dir);
            Err(UserLaunchError::new(
                UserLaunchErrorKind::ProcessCreationFailed,
                "This is not Windows, so cmd.exe shell activation is not supported",
            ))
        }
    }
}

pub fn launch_process_as_interactive_user(
    request: &InteractiveUserProcessRequest<'_>,
) -> Result<LaunchedUserProcess, UserLaunchError> {
    let context = InteractiveUserContext::resolve(request.session_id, request.expected_user_sid)?;
    context.launch(
        request.executable,
        request.args,
        request.working_dir,
        request.create_no_window,
        request.new_process_group,
    )
}

#[cfg(windows)]
pub fn spawn_process_with_primary_token(
    primary_token_raw: *mut core::ffi::c_void,
    executable: &Path,
    args: &[String],
    working_dir: Option<&Path>,
    create_no_window: bool,
    new_process_group: bool,
) -> Result<LaunchedUserProcess, UserLaunchError> {
    if primary_token_raw.is_null() {
        return Err(UserLaunchError::new(
            UserLaunchErrorKind::UserTokenUnavailable,
            "The supplied primary token handle is null",
        ));
    }
    let token = windows::Win32::Foundation::HANDLE(primary_token_raw);
    win_impl::launch_with_primary_token(
        token,
        executable,
        win_impl::CommandLineSource::Args(args),
        working_dir,
        create_no_window,
        new_process_group,
    )
}

#[cfg(not(windows))]
pub fn spawn_process_with_primary_token(
    _primary_token_raw: *mut core::ffi::c_void,
    _executable: &Path,
    _args: &[String],
    _working_dir: Option<&Path>,
    _create_no_window: bool,
    _new_process_group: bool,
) -> Result<LaunchedUserProcess, UserLaunchError> {
    Err(UserLaunchError::new(
        UserLaunchErrorKind::ProcessCreationFailed,
        "This is not Windows, so spawning processes with a Windows primary token is not supported",
    ))
}

#[cfg(windows)]
pub(crate) fn token_user_sid_string_raw(raw_token: *mut core::ffi::c_void) -> Option<String> {
    if raw_token.is_null() {
        return None;
    }
    win_impl::token_sid_string(windows::Win32::Foundation::HANDLE(raw_token))
}

#[cfg(windows)]
#[derive(Debug)]
struct OwnedRawHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl OwnedRawHandle {
    fn into_raw(self) -> *mut core::ffi::c_void {
        let raw = self.0.0;
        std::mem::forget(self);
        raw
    }

    fn raw(&self) -> windows::Win32::Foundation::HANDLE {
        self.0
    }
}

#[cfg(windows)]
impl Drop for OwnedRawHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: This guard owns the handle and closes it once on drop.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(windows)]
struct OwnedEnvironmentBlock(*mut core::ffi::c_void);

#[cfg(windows)]
impl Drop for OwnedEnvironmentBlock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: The block came from `CreateEnvironmentBlock` and only this guard destroys it,
            // once.
            let _ = unsafe { windows::Win32::System::Environment::DestroyEnvironmentBlock(self.0) };
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use core::ffi::c_void;
    use windows::Win32::{
        Foundation::{GetLastError, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::ConvertSidToStringSidW, DuplicateTokenEx, GetTokenInformation,
            SecurityIdentification, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
            TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TOKEN_USER,
            TokenElevationType, TokenLinkedToken, TokenPrimary, TokenSessionId, TokenUIAccess,
            TokenUser,
        },
        System::{
            Environment::CreateEnvironmentBlock,
            RemoteDesktop::{
                ProcessIdToSessionId, WTSGetActiveConsoleSessionId, WTSQueryUserToken,
            },
            Threading::{
                CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_PROCESS_LOGON_FLAGS,
                CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, CreateProcessW,
                CreateProcessWithTokenW, GetCurrentProcess, OpenProcessToken,
                PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
            },
        },
    };
    use windows::core::{PCWSTR, PWSTR};

    fn capture_last_error() -> u32 {
        // SAFETY: Called right after a Win32 failure, with no other Win32 call in between.
        unsafe { GetLastError().0 }
    }

    #[derive(Clone, Copy)]
    struct ProcessCreateFlags {
        create_no_window: bool,
        new_process_group: bool,
    }

    #[derive(Clone, Copy)]
    pub(super) enum CommandLineSource<'a> {
        Args(&'a [String]),
        RawTail(&'a str),
    }

    fn disable_token_ui_access(token: HANDLE) -> Result<(), UserLaunchError> {
        let disabled = 0u32;
        // SAFETY: Writes the 4-byte `TokenUIAccess=0` to the primary token.
        unsafe {
            SetTokenInformation(
                token,
                TokenUIAccess,
                (&disabled as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        }
        .map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("Failed to clear TokenUIAccess on the interactive user token: {err}"),
            )
        })?;
        let mut current = u32::MAX;
        let mut returned = 0u32;
        // SAFETY: Reads the 4-byte `TokenUIAccess` back into a valid buffer.
        unsafe {
            GetTokenInformation(
                token,
                TokenUIAccess,
                Some((&mut current as *mut u32).cast()),
                std::mem::size_of::<u32>() as u32,
                &mut returned,
            )
        }
        .map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("Failed to read back TokenUIAccess on the interactive user token: {err}"),
            )
        })?;
        if current != 0 {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                "The interactive user token still carries TokenUIAccess; refusing to launch the app with an identity that can inject across UIPI",
            ));
        }
        Ok(())
    }

    fn process_creation_flags(flags: ProcessCreateFlags) -> PROCESS_CREATION_FLAGS {
        let mut raw = CREATE_UNICODE_ENVIRONMENT;
        if flags.create_no_window {
            raw |= CREATE_NO_WINDOW;
        }
        if flags.new_process_group {
            raw |= CREATE_NEW_PROCESS_GROUP;
        }
        raw
    }

    fn wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn token_sid_string(token: HANDLE) -> Option<String> {
        let mut needed = 0u32;
        // SAFETY: The first call passes an empty buffer to get the `TokenUser` size; its error is
        // ignored and `needed` is checked.
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
        if needed == 0 || needed > 4096 {
            return None;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        // SAFETY: `buf` is pointer-aligned and holds at least `needed` bytes.
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        }
        .ok()?;
        // SAFETY: After `GetTokenInformation(TokenUser)` succeeds, the buffer starts with a valid
        // `TOKEN_USER`.
        let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut sid_wide = PWSTR::null();
        // SAFETY: `token_user.User.Sid` is a valid SID from the API; the converted string is freed
        // with `LocalFree`.
        unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wide) }.ok()?;
        let result = unsafe { sid_wide.to_string() }.ok();
        if !sid_wide.0.is_null() {
            // SAFETY: Frees the local memory allocated by `ConvertSidToStringSidW`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sid_wide.0.cast())));
            }
        }
        result
    }

    fn token_session_id(token: HANDLE) -> Option<u32> {
        let mut sid = 0u32;
        let mut returned = 0u32;
        // SAFETY: `sid` is a 4-byte DWORD, so the output length is fixed.
        unsafe {
            GetTokenInformation(
                token,
                TokenSessionId,
                Some((&mut sid as *mut u32).cast()),
                std::mem::size_of::<u32>() as u32,
                &mut returned,
            )
        }
        .ok()?;
        Some(sid)
    }

    fn token_elevation_type(token: HANDLE) -> UserElevationType {
        let mut raw = TOKEN_ELEVATION_TYPE(0);
        let mut returned = 0u32;
        // SAFETY: `raw` is a 4-byte buffer for the elevation type.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevationType,
                Some((&mut raw as *mut TOKEN_ELEVATION_TYPE).cast()),
                std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
                &mut returned,
            )
        };
        if ok.is_err() {
            return UserElevationType::Unknown;
        }
        if raw == windows::Win32::Security::TokenElevationTypeFull {
            UserElevationType::Full
        } else if raw == windows::Win32::Security::TokenElevationTypeLimited {
            UserElevationType::Limited
        } else if raw == windows::Win32::Security::TokenElevationTypeDefault {
            UserElevationType::Default
        } else {
            UserElevationType::Unknown
        }
    }

    fn token_linked_token(token: HANDLE) -> Option<OwnedRawHandle> {
        let mut out = HANDLE::default();
        let mut returned = 0u32;
        // SAFETY: `TokenLinkedToken` returns one HANDLE; `OwnedRawHandle` closes it.
        unsafe {
            GetTokenInformation(
                token,
                TokenLinkedToken,
                Some((&mut out as *mut HANDLE).cast()),
                std::mem::size_of::<HANDLE>() as u32,
                &mut returned,
            )
        }
        .ok()?;
        (!out.is_invalid()).then_some(OwnedRawHandle(out))
    }

    fn current_process_token() -> Result<OwnedRawHandle, UserLaunchError> {
        let mut raw = HANDLE::default();
        // SAFETY: Opens this process's token for querying; `OwnedRawHandle` closes it.
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY,
                &mut raw,
            )
        }
        .map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("Failed to open the current process token: {err}"),
            )
        })?;
        Ok(OwnedRawHandle(raw))
    }

    fn current_process_session_id() -> Option<u32> {
        let mut session_id = 0u32;
        // SAFETY: Reading the session ID of this process is a read-only query.
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session_id) }.ok()?;
        Some(session_id)
    }

    fn active_console_session() -> Result<u32, UserLaunchError> {
        // SAFETY: `WTSGetActiveConsoleSessionId` is a read-only query without arguments.
        let id = unsafe { WTSGetActiveConsoleSessionId() };
        if id == u32::MAX {
            Err(UserLaunchError::new(
                UserLaunchErrorKind::NoInteractiveUser,
                "There is no active Windows console session",
            ))
        } else {
            Ok(id)
        }
    }

    fn query_wts_user_token(session_id: u32) -> Result<OwnedRawHandle, UserLaunchError> {
        let mut raw = HANDLE::default();
        // SAFETY: Queries WTS only for the user token of the given session; RAII closes it.
        unsafe { WTSQueryUserToken(session_id, &mut raw) }.map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::NoInteractiveUser,
                format!("Session {session_id} has no logged-in interactive user token: {err}"),
            )
        })?;
        if raw.is_invalid() {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("Session {session_id} returned an empty user token"),
            ));
        }
        Ok(OwnedRawHandle(raw))
    }

    fn primary_token_access() -> windows::Win32::Security::TOKEN_ACCESS_MASK {
        TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT
    }

    fn duplicate_primary_token(token: HANDLE) -> Result<OwnedRawHandle, UserLaunchError> {
        let mut raw = HANDLE::default();
        // SAFETY: Duplicates the user token as a primary token for `CreateProcessAsUserW`.
        unsafe {
            DuplicateTokenEx(
                token,
                primary_token_access(),
                None,
                SecurityIdentification,
                TokenPrimary,
                &mut raw,
            )
        }
        .map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("Failed to duplicate the interactive user primary token: {err}"),
            )
        })?;
        let guard = OwnedRawHandle(raw);
        disable_token_ui_access(guard.raw())?;
        Ok(guard)
    }

    fn build_environment_block(
        token: HANDLE,
    ) -> Result<(OwnedEnvironmentBlock, UserEnvironmentSnapshot), UserLaunchError> {
        let mut raw: *mut c_void = core::ptr::null_mut();
        // SAFETY: Creates an environment block from the user token; `OwnedEnvironmentBlock` frees
        // it.
        unsafe { CreateEnvironmentBlock(&mut raw, Some(token), false) }.map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserEnvironmentUnavailable,
                format!("Failed to create the logon user environment block: {err}"),
            )
        })?;
        if raw.is_null() {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::UserEnvironmentUnavailable,
                "CreateEnvironmentBlock returned an empty environment block",
            ));
        }
        let block = OwnedEnvironmentBlock(raw);
        let snapshot = parse_environment_block_from_ptr(raw)?;
        validate_user_environment(&snapshot)?;
        Ok((block, snapshot))
    }

    fn parse_environment_block_from_ptr(
        raw: *const c_void,
    ) -> Result<UserEnvironmentSnapshot, UserLaunchError> {
        let mut units = Vec::new();
        let ptr = raw as *const u16;
        const MAX_UNITS: usize = 512 * 1024;
        loop {
            if units.len() >= MAX_UNITS {
                return Err(UserLaunchError::new(
                    UserLaunchErrorKind::UserEnvironmentUnavailable,
                    "Abnormal user environment block length (exceeds the safety limit)",
                ));
            }
            // SAFETY: The block came from `CreateEnvironmentBlock`, and the caller keeps it valid
            // until this function returns.
            let unit = unsafe { *ptr.add(units.len()) };
            units.push(unit);
            if unit == 0 && units.len() >= 2 && units.get(units.len().saturating_sub(2)) == Some(&0)
            {
                break;
            }
        }
        Ok(UserEnvironmentSnapshot::parse_unicode_block(&units))
    }

    fn render_command_line(
        executable: &Path,
        source: CommandLineSource<'_>,
    ) -> Result<String, UserLaunchError> {
        let exe = executable.to_str().ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::InvalidLaunchTarget,
                "The executable path contains non-UTF-8 characters",
            )
        })?;
        if exe.trim().is_empty() {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::InvalidLaunchTarget,
                "The executable path cannot be empty",
            ));
        }
        if !executable.is_absolute() {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::InvalidLaunchTarget,
                format!("The executable must be an absolute path: {exe}"),
            ));
        }
        let rendered = match source {
            CommandLineSource::Args(args) => {
                crate::platform::win_session::build_worker_command_line(executable, args)
            }
            CommandLineSource::RawTail(tail) => {
                crate::platform::win_session::quote_windows_command_arg(exe, true).map(
                    |mut head| {
                        head.push(' ');
                        head.push_str(tail);
                        head
                    },
                )
            }
        };
        rendered.map_err(|err| {
            UserLaunchError::new(
                UserLaunchErrorKind::InvalidLaunchTarget,
                format!("Failed to build the command line: {err}"),
            )
        })
    }

    fn build_command_line(
        executable: &Path,
        source: CommandLineSource<'_>,
    ) -> Result<(Vec<u16>, Vec<u16>), UserLaunchError> {
        let cmd_line = render_command_line(executable, source)?;
        Ok((
            wide_null(&executable.to_string_lossy()),
            wide_null(&cmd_line),
        ))
    }

    pub(super) fn resolve_context(
        session_id: Option<u32>,
        expected_user_sid: Option<&str>,
    ) -> Result<InteractiveUserContext, UserLaunchError> {
        let desired_session = session_id;
        let own_token = current_process_token()?;
        let own_sid = token_sid_string(own_token.raw()).ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                "Cannot read the current process token user SID",
            )
        })?;
        let own_session = token_session_id(own_token.raw())
            .or_else(current_process_session_id)
            .ok_or_else(|| {
                UserLaunchError::new(
                    UserLaunchErrorKind::UserTokenUnavailable,
                    "Cannot read the current process token session ID, so identity consistency cannot be verified",
                )
            })?;

        if is_interactive_user_sid(&own_sid)
            && desired_session.is_none_or(|target| target == own_session)
        {
            let elevation = token_elevation_type(own_token.raw());
            let primary_token = select_and_duplicate_service_token(
                own_token.raw(),
                &own_sid,
                own_session,
                elevation,
                expected_user_sid,
            )?;
            let (environment_block, environment) = build_environment_block(primary_token.raw())?;
            return Ok(InteractiveUserContext {
                primary_token,
                user_sid: own_sid,
                session_id: own_session,
                environment,
                environment_block,
            });
        }

        let target_session = match desired_session {
            Some(id) => id,
            None => active_console_session()?,
        };
        if let Some(active) = active_console_session().ok()
            && let Some(desired) = desired_session
            && active != desired
        {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::SessionChanged,
                format!(
                    "Target session {desired} does not match the current active console session {active}"
                ),
            ));
        }
        ensure_session_unlocked_for_launch(query_session_lock_state(target_session))?;

        let user_token = query_wts_user_token(target_session)?;
        let token_sid = token_sid_string(user_token.raw()).ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("The user token of session {target_session} has no valid SID"),
            )
        })?;
        let token_session = token_session_id(user_token.raw()).ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                format!("Cannot read the session ID of the user token of session {target_session}, so identity consistency cannot be verified"),
            )
        })?;
        if token_session != target_session {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::IdentityMismatch,
                format!(
                    "User token session {token_session} does not match target session {target_session}"
                ),
            ));
        }
        let elevation = token_elevation_type(user_token.raw());
        let primary_token = select_and_duplicate_service_token(
            user_token.raw(),
            &token_sid,
            target_session,
            elevation,
            expected_user_sid,
        )?;
        ensure_session_unlocked_for_launch(query_session_lock_state(target_session))?;
        if let Ok(active) = active_console_session()
            && desired_session.is_none()
            && active != target_session
        {
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::SessionChanged,
                format!("The active console session switched from {target_session} to {active}"),
            ));
        }
        let (environment_block, environment) = build_environment_block(primary_token.raw())?;
        Ok(InteractiveUserContext {
            primary_token,
            user_sid: token_sid,
            session_id: target_session,
            environment,
            environment_block,
        })
    }

    fn select_and_duplicate_service_token(
        token: HANDLE,
        token_sid: &str,
        session_id: u32,
        elevation: UserElevationType,
        expected_sid: Option<&str>,
    ) -> Result<OwnedRawHandle, UserLaunchError> {
        let linked = token_linked_token(token);
        let linked_sid = linked
            .as_ref()
            .and_then(|handle| token_sid_string(handle.raw()));
        let linked_session = linked
            .as_ref()
            .and_then(|handle| token_session_id(handle.raw()));
        let choice = choose_interactive_user_token(
            elevation,
            token_sid,
            linked_sid.as_deref(),
            linked_session,
            session_id,
            expected_sid,
        )?;
        match choice {
            InteractiveTokenChoice::UseDirect => duplicate_primary_token(token),
            InteractiveTokenChoice::UseLinkedLimited => {
                let linked = linked.ok_or_else(|| {
                    UserLaunchError::new(
                        UserLaunchErrorKind::ElevationRequired,
                        "The elevated token has no restricted linked token for the same user and session",
                    )
                })?;
                duplicate_primary_token(linked.raw())
            }
        }
    }

    pub(super) fn launch_with_primary_token(
        primary_token: HANDLE,
        executable: &Path,
        source: CommandLineSource<'_>,
        working_dir: Option<&Path>,
        create_no_window: bool,
        new_process_group: bool,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        let token_session = token_session_id(primary_token).ok_or_else(|| {
            UserLaunchError::new(
                UserLaunchErrorKind::UserTokenUnavailable,
                "Cannot read the session ID of the target user's primary token; refusing to create the process",
            )
        })?;
        ensure_session_unlocked_for_launch(query_session_lock_state(token_session))?;
        let (exe_wide, mut cmd_wide) = build_command_line(executable, source)?;
        let (environment_block, environment) = build_environment_block(primary_token)?;
        let resolved_dir = resolve_user_working_directory(working_dir, executable, &environment)?;
        let mut dir_wide = wide_null(&resolved_dir.to_string_lossy());
        let mut desktop_wide = wide_null(crate::platform::win_session::WINDOWS_DEFAULT_DESKTOP);

        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = PWSTR(desktop_wide.as_mut_ptr());
        let mut proc_info = PROCESS_INFORMATION::default();
        let mut flags = CREATE_UNICODE_ENVIRONMENT;
        if create_no_window {
            flags |= CREATE_NO_WINDOW;
        }
        if new_process_group {
            flags |= CREATE_NEW_PROCESS_GROUP;
        }
        // SAFETY: All strings, the environment block and STARTUPINFOW are valid during the call;
        // handles are not inherited.
        let result = unsafe {
            CreateProcessAsUserW(
                Some(primary_token),
                PCWSTR(exe_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                Some(environment_block.0),
                PCWSTR(dir_wide.as_mut_ptr()),
                &startup,
                &mut proc_info,
            )
        };
        if let Err(err) = result {
            let _ = err;
            let code = capture_last_error();
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::ProcessCreationFailed,
                format!(
                    "CreateProcessAsUserW failed to start {} (Win32 error {code})",
                    executable.display()
                ),
            ));
        }
        Ok(LaunchedUserProcess {
            pid: proc_info.dwProcessId,
            process: OwnedRawHandle(proc_info.hProcess),
            thread: OwnedRawHandle(proc_info.hThread),
        })
    }

    pub(super) fn launch_with_context(
        context: &InteractiveUserContext,
        executable: &Path,
        args: &[String],
        working_dir: Option<&Path>,
        create_no_window: bool,
        new_process_group: bool,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        launch_with_context_source(
            context,
            executable,
            CommandLineSource::Args(args),
            working_dir,
            create_no_window,
            new_process_group,
        )
    }

    pub(super) fn launch_command_line_with_context(
        context: &InteractiveUserContext,
        executable: &Path,
        command_line: &str,
        working_dir: Option<&Path>,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        launch_with_context_source(
            context,
            executable,
            CommandLineSource::RawTail(command_line),
            working_dir,
            true,
            true,
        )
    }

    fn launch_with_context_source(
        context: &InteractiveUserContext,
        executable: &Path,
        source: CommandLineSource<'_>,
        working_dir: Option<&Path>,
        create_no_window: bool,
        new_process_group: bool,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        let own_token = current_process_token()?;
        let own_sid = token_sid_string(own_token.raw());
        let own_elevation = token_elevation_type(own_token.raw());
        let own_session = token_session_id(own_token.raw()).or_else(current_process_session_id);
        let direct_own_user = own_sid
            .as_deref()
            .is_some_and(|sid| sid.eq_ignore_ascii_case(&context.user_sid))
            && own_session == Some(context.session_id)
            && !matches!(
                own_elevation,
                UserElevationType::Full | UserElevationType::Unknown
            );
        if direct_own_user {
            return launch_direct_process(
                executable,
                source,
                working_dir,
                &context.environment,
                &context.environment_block,
                ProcessCreateFlags {
                    create_no_window,
                    new_process_group,
                },
            );
        }
        let result = launch_with_primary_token(
            context.primary_token.raw(),
            executable,
            source,
            working_dir,
            create_no_window,
            new_process_group,
        );
        match result {
            Ok(process) => Ok(process),
            Err(err) => {
                if matches!(err.kind, UserLaunchErrorKind::ProcessCreationFailed)
                    && own_sid.as_deref().is_some_and(is_interactive_user_sid)
                {
                    launch_with_token_fallback(
                        context.primary_token.raw(),
                        executable,
                        source,
                        working_dir,
                        &context.environment,
                        &context.environment_block,
                        ProcessCreateFlags {
                            create_no_window,
                            new_process_group,
                        },
                    )
                } else {
                    Err(err)
                }
            }
        }
    }

    fn launch_direct_process(
        executable: &Path,
        source: CommandLineSource<'_>,
        working_dir: Option<&Path>,
        environment: &UserEnvironmentSnapshot,
        environment_block: &OwnedEnvironmentBlock,
        flags_in: ProcessCreateFlags,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        let (exe_wide, mut cmd_wide) = build_command_line(executable, source)?;
        validate_user_environment(environment)?;
        let resolved_dir = resolve_user_working_directory(working_dir, executable, environment)?;
        let mut dir_wide = wide_null(&resolved_dir.to_string_lossy());
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut proc_info = PROCESS_INFORMATION::default();
        let flags = process_creation_flags(flags_in);
        // SAFETY: All strings and the environment block are valid during the call; `CreateProcessW`
        // runs as the normal local user.
        let result = unsafe {
            CreateProcessW(
                PCWSTR(exe_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                Some(environment_block.0),
                PCWSTR(dir_wide.as_mut_ptr()),
                &startup,
                &mut proc_info,
            )
        };
        if let Err(err) = result {
            let _ = err;
            let code = capture_last_error();
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::ProcessCreationFailed,
                format!(
                    "CreateProcessW failed to start {} (Win32 error {code})",
                    executable.display()
                ),
            ));
        }
        Ok(LaunchedUserProcess {
            pid: proc_info.dwProcessId,
            process: OwnedRawHandle(proc_info.hProcess),
            thread: OwnedRawHandle(proc_info.hThread),
        })
    }

    fn launch_with_token_fallback(
        primary_token: HANDLE,
        executable: &Path,
        source: CommandLineSource<'_>,
        working_dir: Option<&Path>,
        environment: &UserEnvironmentSnapshot,
        environment_block: &OwnedEnvironmentBlock,
        flags_in: ProcessCreateFlags,
    ) -> Result<LaunchedUserProcess, UserLaunchError> {
        let (exe_wide, mut cmd_wide) = build_command_line(executable, source)?;
        let resolved_dir = resolve_user_working_directory(working_dir, executable, environment)?;
        let mut dir_wide = wide_null(&resolved_dir.to_string_lossy());
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut proc_info = PROCESS_INFORMATION::default();
        let flags = process_creation_flags(flags_in);
        // SAFETY: Starts the process with `CreateProcessWithTokenW` and a restricted token; the
        // block and command line outlive the call.
        let result = unsafe {
            CreateProcessWithTokenW(
                primary_token,
                CREATE_PROCESS_LOGON_FLAGS(0),
                PCWSTR(exe_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                flags,
                Some(environment_block.0),
                PCWSTR(dir_wide.as_mut_ptr()),
                &startup,
                &mut proc_info,
            )
        };
        if let Err(err) = result {
            let _ = err;
            let code = capture_last_error();
            return Err(UserLaunchError::new(
                UserLaunchErrorKind::ProcessCreationFailed,
                format!(
                    "CreateProcessWithTokenW failed to start {} (Win32 error {code})",
                    executable.display()
                ),
            ));
        }
        Ok(LaunchedUserProcess {
            pid: proc_info.dwProcessId,
            process: OwnedRawHandle(proc_info.hProcess),
            thread: OwnedRawHandle(proc_info.hThread),
        })
    }
}
