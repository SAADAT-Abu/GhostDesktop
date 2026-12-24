//! @author kongweiguang

#[path = "file_access_guard_paths.rs"]
mod paths;

use std::{
    collections::BTreeSet,
    fmt, fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub use self::paths::{
    AuthorizedRootDirectory, canonical_compare_key, collect_restricted_root_directories,
    dir_modified_unix_secs, is_filesystem_root, is_path_within_root, normalize_display_path,
    resolve_authorized_root_directory,
};
use self::paths::{
    is_key_within_root, normalize_root_list, resolve_canonical_target, validate_raw_path_syntax,
};
#[cfg(feature = "desktop")]
use crate::platform::win_session::ActiveConsoleUserDirs;
use crate::{
    error::InfraError,
    paths::{DEV_DATA_DIR_NAME, DataDirLayout, RELEASE_DATA_DIR_NAME},
};

pub const MAX_OFFERED_CLIPBOARD_FILES: usize = 512;

pub type ConsoleIdentityProbe = Arc<dyn Fn() -> Option<(u32, String)> + Send + Sync>;

const CONSOLE_IDENTITY_MISMATCH_REASON: &str = "The current console session user switched or signed out. Reconnect the session before accessing files";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileAccessOperation {
    ListDir,
    ReadDownload,
    WriteUpload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileSessionTrust {
    TrustedOwner,
    AssistPin,
}

#[derive(Clone, Debug)]
pub struct HostFileAccessPolicy {
    pub forbidden_roots: Vec<PathBuf>,
    pub allowed_roots: Option<Vec<PathBuf>>,
    pub session_trust: FileSessionTrust,
    pub allow_assist_file_transfer: bool,
}

#[derive(Default)]
struct OfferedClipboardWhitelist {
    keys: BTreeSet<String>,
    revision: u64,
}

#[derive(Clone, Debug)]
pub struct ClipboardOfferRollback {
    expected_revision: u64,
    previous_keys: BTreeSet<String>,
}

#[derive(Clone)]
pub struct HostFileAccessGuard {
    forbidden_keys: Vec<String>,
    config_root_keys: Vec<String>,
    config_listable_keys: Vec<String>,
    config_download_keys: Vec<String>,
    allowed_roots: Option<Vec<PathBuf>>,
    allowed_keys: Option<Vec<String>>,
    #[cfg(feature = "desktop")]
    system_user_dirs: Option<ActiveConsoleUserDirs>,
    bound_console_identity: Option<(u32, String)>,
    console_identity_probe: Option<ConsoleIdentityProbe>,
    session_trust: FileSessionTrust,
    allow_assist_file_transfer: bool,
    dynamic_assist_toggle: Option<Arc<AtomicBool>>,
    offered_files: Arc<Mutex<OfferedClipboardWhitelist>>,
}

impl fmt::Debug for HostFileAccessGuard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostFileAccessGuard")
            .field("session_trust", &self.session_trust)
            .field(
                "has_bound_console_identity",
                &self.bound_console_identity.is_some(),
            )
            .finish_non_exhaustive()
    }
}

impl HostFileAccessGuard {
    pub fn with_policy(policy: HostFileAccessPolicy) -> Self {
        let forbidden_keys = normalize_root_list(&policy.forbidden_roots);
        let allowed_keys = policy.allowed_roots.as_deref().map(normalize_root_list);
        Self {
            forbidden_keys,
            config_root_keys: Vec::new(),
            config_listable_keys: Vec::new(),
            config_download_keys: Vec::new(),
            allowed_roots: policy.allowed_roots,
            allowed_keys,
            #[cfg(feature = "desktop")]
            system_user_dirs: None,
            bound_console_identity: None,
            console_identity_probe: None,
            session_trust: policy.session_trust,
            allow_assist_file_transfer: policy.allow_assist_file_transfer,
            dynamic_assist_toggle: None,
            offered_files: Arc::new(Mutex::new(OfferedClipboardWhitelist::default())),
        }
    }

    pub fn for_current_host(
        config_root: &Path,
        is_system_service: bool,
        session_trust: FileSessionTrust,
        allow_assist_file_transfer: bool,
    ) -> Self {
        if is_system_service {
            #[cfg(feature = "desktop")]
            {
                let system_user_dirs =
                    crate::platform::win_session::resolve_active_console_user_known_dirs();
                let public_dir = std::env::var_os("PUBLIC").map(PathBuf::from);
                return Self::for_system_service_with_snapshot(
                    config_root,
                    session_trust,
                    allow_assist_file_transfer,
                    system_user_dirs,
                    public_dir,
                );
            }
            #[cfg(not(feature = "desktop"))]
            {
                return Self::with_policy(HostFileAccessPolicy {
                    forbidden_roots: collect_default_forbidden_roots(config_root),
                    allowed_roots: Some(Vec::new()),
                    session_trust,
                    allow_assist_file_transfer,
                });
            }
        }
        Self::with_policy(HostFileAccessPolicy {
            forbidden_roots: collect_default_forbidden_roots(config_root),
            allowed_roots: None,
            session_trust,
            allow_assist_file_transfer,
        })
    }

    #[cfg(feature = "desktop")]
    pub fn for_system_service_with_snapshot(
        config_root: &Path,
        session_trust: FileSessionTrust,
        allow_assist_file_transfer: bool,
        system_user_dirs: Option<ActiveConsoleUserDirs>,
        public_dir: Option<PathBuf>,
    ) -> Self {
        let forbidden_roots = collect_default_forbidden_roots(config_root);
        let forbidden_keys = normalize_root_list(&forbidden_roots);
        let allowed_roots = collect_system_service_allowed_roots(
            system_user_dirs.as_ref(),
            public_dir.as_deref(),
            &forbidden_keys,
        );
        let guard = Self::with_policy(HostFileAccessPolicy {
            forbidden_roots,
            allowed_roots: Some(allowed_roots),
            session_trust,
            allow_assist_file_transfer,
        });
        match system_user_dirs {
            Some(dirs) => guard.with_system_user_dirs(dirs),
            None => guard,
        }
    }

    pub fn allowed_roots(&self) -> Option<&[PathBuf]> {
        self.allowed_roots.as_deref()
    }

    #[cfg(feature = "desktop")]
    pub fn system_user_dirs(&self) -> Option<&ActiveConsoleUserDirs> {
        self.system_user_dirs.as_ref()
    }

    #[cfg(feature = "desktop")]
    pub fn with_system_user_dirs(mut self, dirs: ActiveConsoleUserDirs) -> Self {
        if self.bound_console_identity.is_none() {
            self.bound_console_identity = match (dirs.session_id, dirs.user_sid.as_deref()) {
                (Some(session_id), Some(user_sid)) => Some((session_id, user_sid.to_owned())),
                _ => None,
            };
        }
        if self.bound_console_identity.is_some() && self.console_identity_probe.is_none() {
            self.console_identity_probe = Some(default_console_identity_probe());
        }
        self.system_user_dirs = Some(dirs);
        self
    }

    pub fn with_console_identity_binding(
        mut self,
        session_id: u32,
        user_sid: impl Into<String>,
    ) -> Self {
        self.bound_console_identity = Some((session_id, user_sid.into()));
        if self.console_identity_probe.is_none() {
            self.console_identity_probe = Some(default_console_identity_probe());
        }
        self
    }

    pub fn with_console_identity_probe(mut self, probe: ConsoleIdentityProbe) -> Self {
        self.console_identity_probe = Some(probe);
        self
    }

    pub fn verify_console_identity(&self) -> Result<(), InfraError> {
        let Some((expected_session_id, expected_user_sid)) = &self.bound_console_identity else {
            return Ok(());
        };
        let identity_matches = self
            .console_identity_probe
            .as_ref()
            .and_then(|probe| probe())
            .is_some_and(|(session_id, user_sid)| {
                session_id == *expected_session_id
                    && user_sid.eq_ignore_ascii_case(expected_user_sid)
            });
        if identity_matches {
            Ok(())
        } else {
            Err(InfraError::PermissionDenied {
                action: "file_access_identity",
                reason: CONSOLE_IDENTITY_MISMATCH_REASON.to_owned(),
            })
        }
    }

    pub fn is_identity_mismatch_error(err: &InfraError) -> bool {
        matches!(
            err,
            InfraError::PermissionDenied {
                action: "file_access_identity",
                ..
            }
        )
    }

    pub fn format_error_for_user(err: &InfraError) -> String {
        match err {
            InfraError::PermissionDenied { reason, .. } => reason.clone(),
            _ => err.to_string(),
        }
    }

    pub fn with_config_download_exception(mut self, root: &Path, download: &Path) -> Self {
        self.config_root_keys = normalize_root_list(&[root.to_path_buf()]);
        self.config_listable_keys = self.config_root_keys.clone();
        let default_download_keys = normalize_root_list(&[root.join("downloads")]);
        self.config_download_keys = normalize_root_list(&[download.to_path_buf()])
            .into_iter()
            .filter(|download_key| {
                default_download_keys.contains(download_key)
                    && self.config_root_keys.iter().any(|root_key| {
                        download_key != root_key && is_key_within_root(download_key, root_key)
                    })
            })
            .collect();
        #[cfg(windows)]
        if let Some(program_data) = std::env::var_os("ProgramData") {
            let parent = PathBuf::from(program_data).join("GhostDesk");
            let parent_keys = normalize_root_list(&[parent]);
            let applicable: Vec<_> = parent_keys
                .into_iter()
                .filter(|parent_key| {
                    self.config_listable_keys
                        .iter()
                        .any(|root_key| is_key_within_root(root_key, parent_key))
                })
                .collect();
            self.forbidden_keys.retain(|key| !applicable.contains(key));
            self.config_root_keys.extend(applicable);
        }
        self
    }

    pub fn check_list_roots_permitted(&self) -> Result<(), InfraError> {
        self.verify_console_identity()?;
        if self.session_trust == FileSessionTrust::AssistPin && !self.is_assist_transfer_allowed() {
            return Err(InfraError::PermissionDenied {
                action: "file_access",
                reason: "This temporary assistance session has no file transfer permission; only files explicitly shared through the clipboard can be downloaded"
                    .to_owned(),
            });
        }
        if self
            .allowed_keys
            .as_ref()
            .is_some_and(|keys| keys.is_empty())
        {
            return Err(InfraError::PermissionDenied {
                action: "file_access",
                reason: "The system service could not resolve the active console user's directories; browsing the file system is not allowed yet".to_owned(),
            });
        }
        Ok(())
    }

    pub fn prepare_clipboard_offered_files(&self, raw_paths: &[PathBuf]) -> Vec<PathBuf> {
        if self.verify_console_identity().is_err() {
            return Vec::new();
        }
        let mut accepted_paths = Vec::new();
        let mut accepted_keys = BTreeSet::new();
        for raw in raw_paths.iter().take(MAX_OFFERED_CLIPBOARD_FILES) {
            if validate_raw_path_syntax(raw).is_err() {
                continue;
            }
            let Ok(canonical) = fs::canonicalize(raw) else {
                continue;
            };
            let key = canonical_compare_key(&canonical);
            if self.is_forbidden_key(&key) {
                continue;
            }
            if accepted_keys.insert(key) {
                accepted_paths.push(canonical);
            }
        }
        accepted_paths
    }

    pub fn commit_clipboard_offered_files(&self, prepared_canonical: &[PathBuf]) {
        let _ = self.commit_clipboard_offered_files_with_rollback(prepared_canonical);
    }

    pub fn commit_clipboard_offered_files_with_rollback(
        &self,
        prepared_canonical: &[PathBuf],
    ) -> Option<ClipboardOfferRollback> {
        let mut accepted_keys = BTreeSet::new();
        for path in prepared_canonical.iter().take(MAX_OFFERED_CLIPBOARD_FILES) {
            if validate_raw_path_syntax(path).is_err() {
                continue;
            }
            let key = canonical_compare_key(path);
            if !self.is_forbidden_key(&key) {
                accepted_keys.insert(key);
            }
        }
        let mut guard = self.offered_files.lock().ok()?;
        let previous_keys = std::mem::replace(&mut guard.keys, accepted_keys);
        guard.revision = guard.revision.wrapping_add(1);
        Some(ClipboardOfferRollback {
            expected_revision: guard.revision,
            previous_keys,
        })
    }

    pub fn rollback_clipboard_offered_files(&self, rollback: ClipboardOfferRollback) -> bool {
        let Ok(mut guard) = self.offered_files.lock() else {
            return false;
        };
        if guard.revision != rollback.expected_revision {
            return false;
        }
        guard.keys = rollback.previous_keys;
        guard.revision = guard.revision.wrapping_add(1);
        true
    }

    pub fn replace_clipboard_offered_files(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let accepted_paths = self.prepare_clipboard_offered_files(paths);
        self.commit_clipboard_offered_files(&accepted_paths);
        accepted_paths
    }

    pub fn clear_clipboard_offered_files(&self) {
        if let Ok(mut guard) = self.offered_files.lock() {
            guard.keys.clear();
            guard.revision = guard.revision.wrapping_add(1);
        }
    }

    pub fn is_offered_clipboard_file(&self, path: &Path) -> bool {
        if validate_raw_path_syntax(path).is_err() || self.verify_console_identity().is_err() {
            return false;
        }
        let Ok(canonical) = fs::canonicalize(path) else {
            return false;
        };
        let key = canonical_compare_key(&canonical);
        !self.is_forbidden_key(&key)
            && self
                .offered_files
                .lock()
                .ok()
                .is_some_and(|state| state.keys.contains(&key))
    }

    pub fn with_dynamic_assist_toggle(mut self, toggle: Arc<AtomicBool>) -> Self {
        self.dynamic_assist_toggle = Some(toggle);
        self
    }

    fn is_assist_transfer_allowed(&self) -> bool {
        self.dynamic_assist_toggle
            .as_ref()
            .map(|flag| flag.load(Ordering::Acquire))
            .unwrap_or(self.allow_assist_file_transfer)
    }

    pub fn authorize(
        &self,
        raw_path: &Path,
        operation: FileAccessOperation,
    ) -> Result<PathBuf, InfraError> {
        if raw_path.as_os_str().is_empty() {
            return Err(InfraError::invalid_input(
                "path",
                "The file path cannot be empty",
            ));
        }
        validate_raw_path_syntax(raw_path)?;
        self.verify_console_identity()?;

        if self.session_trust == FileSessionTrust::AssistPin && !self.is_assist_transfer_allowed() {
            let may_match_offer = operation == FileAccessOperation::ReadDownload
                && self
                    .offered_files
                    .lock()
                    .ok()
                    .is_some_and(|state| !state.keys.is_empty());
            if !may_match_offer {
                return Err(InfraError::PermissionDenied {
                    action: "file_access",
                    reason: "This temporary assistance session has no file transfer permission; only files explicitly shared through the clipboard can be downloaded"
                        .to_owned(),
                });
            }
        }

        let canonical = resolve_canonical_target(raw_path, operation)?;
        let key = canonical_compare_key(&canonical);

        if self.is_forbidden_key(&key)
            && !(operation == FileAccessOperation::ListDir
                && self.config_listable_keys.contains(&key)
                && !self.is_always_forbidden_key(&key))
        {
            return Err(InfraError::PermissionDenied {
                action: "file_access",
                reason: "The target path is in the GhostDesk config key area or a sensitive system directory; access is blocked".to_owned(),
            });
        }

        if operation == FileAccessOperation::ReadDownload
            && self
                .offered_files
                .lock()
                .ok()
                .is_some_and(|state| state.keys.contains(&key))
        {
            return Ok(canonical);
        }

        if self.session_trust == FileSessionTrust::AssistPin && !self.is_assist_transfer_allowed() {
            return Err(InfraError::PermissionDenied {
                action: "file_access",
                reason: "This temporary assistance session has no file transfer permission; only files explicitly shared through the clipboard can be downloaded"
                    .to_owned(),
            });
        }

        if let Some(allowed) = &self.allowed_keys
            && !allowed.iter().any(|root| is_key_within_root(&key, root))
        {
            return Err(InfraError::PermissionDenied {
                action: "file_access",
                reason: "The system service only allows access to the active console user's directories or files explicitly shared through the clipboard"
                    .to_owned(),
            });
        }

        Ok(canonical)
    }

    fn is_forbidden_key(&self, key: &str) -> bool {
        self.is_always_forbidden_key(key)
            || (self
                .config_root_keys
                .iter()
                .any(|root| is_key_within_root(key, root))
                && !self
                    .config_download_keys
                    .iter()
                    .any(|root| is_key_within_root(key, root)))
    }

    fn is_always_forbidden_key(&self, key: &str) -> bool {
        if key.contains("/systemprofile/") || key.ends_with("/systemprofile") {
            return true;
        }
        self.forbidden_keys
            .iter()
            .any(|root| is_key_within_root(key, root))
    }
}

pub fn collect_default_forbidden_roots(config_root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![config_root.to_path_buf()];
    if let Ok(default_layout) = DataDirLayout::resolve_default() {
        roots.push(default_layout.root().to_path_buf());
    }
    if let Ok(svc_layout) = DataDirLayout::resolve_windows_service_default() {
        roots.push(svc_layout.root().to_path_buf());
    }
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(RELEASE_DATA_DIR_NAME));
        roots.push(home.join(DEV_DATA_DIR_NAME));
    }
    if let Some(appdata) = dirs::config_dir() {
        roots.push(appdata.join("GhostDesk"));
    }
    if let Some(local_data) = dirs::data_local_dir() {
        roots.push(local_data.join("GhostDesk"));
    }
    #[cfg(windows)]
    {
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let sys_drive = std::env::var_os("SystemDrive")
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "C:".to_owned());
        roots.push(sys_root);
        roots.push(PathBuf::from(format!(
            r"{sys_drive}\System Volume Information"
        )));
        roots.push(PathBuf::from(format!(r"{sys_drive}\Recovery")));
        roots.push(PathBuf::from(format!(
            r"{sys_drive}\Program Files\WindowsApps"
        )));
        if let Some(prog_data) = std::env::var_os("ProgramData") {
            roots.push(PathBuf::from(prog_data).join("GhostDesk"));
        }
    }
    #[cfg(not(windows))]
    {
        for sensitive in [
            "/etc",
            "/private/etc",
            "/System",
            "/var/db",
            "/proc",
            "/sys",
            "/dev",
            "/boot",
        ] {
            roots.push(PathBuf::from(sensitive));
        }
    }
    roots
}

#[cfg(feature = "desktop")]
fn default_console_identity_probe() -> ConsoleIdentityProbe {
    Arc::new(crate::platform::win_session::resolve_active_console_user_identity)
}

#[cfg(not(feature = "desktop"))]
fn default_console_identity_probe() -> ConsoleIdentityProbe {
    Arc::new(|| None)
}

#[cfg(feature = "desktop")]
fn collect_system_service_allowed_roots(
    user_dirs: Option<&ActiveConsoleUserDirs>,
    public_dir: Option<&Path>,
    forbidden_keys: &[String],
) -> Vec<PathBuf> {
    let Some(profile) = user_dirs
        .and_then(|dirs| dirs.profile.as_deref())
        .and_then(|path| validate_system_service_allowed_root(path, forbidden_keys))
    else {
        return Vec::new();
    };
    let mut allowed = vec![profile];
    if let Some(public) =
        public_dir.and_then(|path| validate_system_service_allowed_root(path, forbidden_keys))
        && canonical_compare_key(&allowed[0]) != canonical_compare_key(&public)
    {
        allowed.push(public);
    }
    allowed
}

#[cfg(feature = "desktop")]
fn validate_system_service_allowed_root(
    raw_path: &Path,
    forbidden_keys: &[String],
) -> Option<PathBuf> {
    if raw_path.as_os_str().is_empty() || raw_path.to_string_lossy().trim().is_empty() {
        return None;
    }
    validate_raw_path_syntax(raw_path).ok()?;
    let canonical = fs::canonicalize(raw_path).ok()?;
    if !canonical.is_dir() || is_filesystem_root(&canonical) {
        return None;
    }
    let key = canonical_compare_key(&canonical);
    let hits_forbidden = key.contains("/systemprofile/")
        || key.ends_with("/systemprofile")
        || forbidden_keys
            .iter()
            .any(|root| is_key_within_root(&key, root));
    (!hits_forbidden).then_some(canonical)
}
