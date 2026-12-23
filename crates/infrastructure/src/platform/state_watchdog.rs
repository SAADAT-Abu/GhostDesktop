//! @author kongweiguang

#[path = "state_watchdog_os.rs"]
mod state_watchdog_os;

use std::{
    collections::BTreeSet,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Mutex, OnceLock},
};

use serde::{Deserialize, Serialize};
use state_watchdog_os::{
    WatchdogChildHandle, execute_idempotent_emergency_heal_with,
    restore_os_cursor_and_gamma_unconditionally, signal_clean_disarm_and_reap,
    spawn_watchdog_child, wait_for_parent_death_or_disarm,
};

use crate::{
    error::InfraError,
    paths::DataDirLayout,
    storage::atomic::{atomic_write_file, ensure_regular_or_missing},
};

pub const STATE_WATCHDOG_CLI_FLAG: &str = "--state-watchdog";

pub const STATE_WATCHDOG_MANIFEST_FILENAME: &str = "state_watchdog.json";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash, Serialize, Deserialize)]
pub enum WatchdogGuardReason {
    WindowsCcdDisplayOff,
    WindowsSystemCursorHidden,
    MacGammaOrCursorHidden,
    SimulatedGlobalMutationProbe,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct StateWatchdogManifest {
    pub parent_pid: u32,
    pub active_reasons: BTreeSet<WatchdogGuardReason>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StateWatchdogCliArgs {
    pub parent_pid: u32,
    pub state_dir: PathBuf,
}

pub fn state_watchdog_manifest_path(state_dir: &Path) -> PathBuf {
    state_dir.join(STATE_WATCHDOG_MANIFEST_FILENAME)
}

fn wd_err(reason: impl Into<String>) -> InfraError {
    InfraError::SystemControl {
        action: "state_watchdog",
        reason: reason.into(),
    }
}

pub fn parse_state_watchdog_args<I, S>(args: I) -> Option<StateWatchdogCliArgs>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut it = args.into_iter();
    let (_exe, flag) = (it.next()?, it.next()?);
    if flag.as_ref() != STATE_WATCHDOG_CLI_FLAG {
        return None;
    }
    let parent_pid = it
        .next()?
        .as_ref()
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)?;
    let dir_raw = it.next()?;
    let dir = dir_raw.as_ref().trim();
    (!dir.is_empty()).then(|| StateWatchdogCliArgs {
        parent_pid,
        state_dir: PathBuf::from(dir),
    })
}

pub fn maybe_run_state_watchdog_from_args() -> Option<ExitCode> {
    let parsed = parse_state_watchdog_args(env::args())?;
    run_watchdog_child_blocking(parsed.parent_pid, &parsed.state_dir);
    Some(ExitCode::SUCCESS)
}

pub fn run_state_watchdog_and_exit_if_matched() {
    if maybe_run_state_watchdog_from_args().is_some() {
        std::process::exit(0);
    }
}

pub struct StateWatchdogController {
    executable_override: Option<PathBuf>,
    state_dir: PathBuf,
    inner: Mutex<ControllerInner>,
}

#[derive(Default)]
struct ControllerInner {
    active_reasons: BTreeSet<WatchdogGuardReason>,
    running_child: Option<WatchdogChildHandle>,
}

static GLOBAL_WATCHDOG: OnceLock<Mutex<Option<StateWatchdogController>>> = OnceLock::new();

impl StateWatchdogController {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            executable_override: None,
            state_dir,
            inner: Mutex::new(ControllerInner::default()),
        }
    }

    pub fn with_executable_and_dir(executable: PathBuf, state_dir: PathBuf) -> Self {
        Self {
            executable_override: Some(executable),
            state_dir,
            inner: Mutex::new(ControllerInner::default()),
        }
    }

    pub fn arm_reason(&self, reason: WatchdogGuardReason) -> Result<(), InfraError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| wd_err("The controller lock is poisoned"))?;
        guard.active_reasons.insert(reason);
        save_watchdog_manifest(
            &self.state_dir,
            &StateWatchdogManifest {
                parent_pid: std::process::id(),
                active_reasons: guard.active_reasons.clone(),
            },
        )?;
        if guard
            .running_child
            .as_mut()
            .is_some_and(|h| matches!(h.child.try_wait(), Ok(Some(_)) | Err(_)))
        {
            guard.running_child = None;
        }
        if guard.running_child.is_none() {
            let exe = match &self.executable_override {
                Some(p) => p.clone(),
                None => env::current_exe()
                    .map_err(|e| InfraError::storage_io("Reading the binary path", e))?,
            };
            guard.running_child = Some(spawn_watchdog_child(&exe, &self.state_dir)?);
        }
        Ok(())
    }

    pub fn disarm_reason(&self, reason: WatchdogGuardReason) -> Result<(), InfraError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| wd_err("The controller lock is poisoned"))?;
        guard.active_reasons.remove(&reason);
        if guard.active_reasons.is_empty() {
            remove_watchdog_manifest(&self.state_dir)?;
            if let Some(mut handle) = guard.running_child.take() {
                signal_clean_disarm_and_reap(&mut handle);
            }
            return Ok(());
        }
        save_watchdog_manifest(
            &self.state_dir,
            &StateWatchdogManifest {
                parent_pid: std::process::id(),
                active_reasons: guard.active_reasons.clone(),
            },
        )
    }

    pub fn active_reasons(&self) -> BTreeSet<WatchdogGuardReason> {
        self.inner
            .lock()
            .map(|g| g.active_reasons.clone())
            .unwrap_or_default()
    }
}

pub fn configure_global_state_watchdog_dir(state_dir: PathBuf) {
    let slot = GLOBAL_WATCHDOG.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(StateWatchdogController::new(state_dir));
    }
}

pub fn arm_global_state_watchdog(reason: WatchdogGuardReason) -> Result<(), InfraError> {
    with_global_watchdog(|ctrl| ctrl.arm_reason(reason))
}

pub fn disarm_global_state_watchdog(reason: WatchdogGuardReason) -> Result<(), InfraError> {
    with_global_watchdog(|ctrl| ctrl.disarm_reason(reason))
}

pub fn is_global_state_watchdog_armed(reason: WatchdogGuardReason) -> bool {
    GLOBAL_WATCHDOG
        .get()
        .and_then(|slot| slot.lock().ok())
        .and_then(|guard| {
            guard
                .as_ref()
                .map(|controller| controller.active_reasons().contains(&reason))
        })
        .unwrap_or(false)
}

pub fn recover_lingering_global_state_on_startup(state_dir: &Path) -> Result<bool, InfraError> {
    recover_lingering_global_state_with_custom_healer(state_dir, None)
}

pub fn recover_lingering_global_state_with_custom_healer(
    state_dir: &Path,
    custom_healer: Option<&mut dyn FnMut()>,
) -> Result<bool, InfraError> {
    let is_custom = custom_healer.is_some();
    let manifest = load_watchdog_manifest(state_dir)?;
    let had_manifest = manifest.is_some();
    if let Some(ref m) = manifest {
        remove_watchdog_manifest(state_dir)?;
        execute_idempotent_emergency_heal_with(state_dir, &m.active_reasons, custom_healer);
    } else if !is_custom {
        restore_os_cursor_and_gamma_unconditionally();
    }
    Ok(had_manifest)
}

pub fn run_watchdog_child_blocking(parent_pid: u32, state_dir: &Path) {
    let clean_disarmed = wait_for_parent_death_or_disarm(parent_pid);
    if clean_disarmed && load_watchdog_manifest(state_dir).ok().flatten().is_none() {
        return;
    }
    let Some(manifest) = load_watchdog_manifest(state_dir).ok().flatten() else {
        return;
    };
    let _ = remove_watchdog_manifest(state_dir);
    if !manifest.active_reasons.is_empty() {
        execute_idempotent_emergency_heal_with(state_dir, &manifest.active_reasons, None);
    }
}

fn with_global_watchdog(
    f: impl FnOnce(&StateWatchdogController) -> Result<(), InfraError>,
) -> Result<(), InfraError> {
    let slot = GLOBAL_WATCHDOG.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| wd_err("The global state watchdog lock is poisoned"))?;
    if guard.is_none() {
        let root = DataDirLayout::resolve_default()
            .map(|d| d.root().to_path_buf())
            .unwrap_or_else(|_| env::temp_dir().join("ghostdesk-watchdog"));
        *guard = Some(StateWatchdogController::new(root));
    }
    guard.as_ref().map_or(Ok(()), f)
}

fn load_watchdog_manifest(state_dir: &Path) -> Result<Option<StateWatchdogManifest>, InfraError> {
    let path = state_watchdog_manifest_path(state_dir);
    ensure_regular_or_missing(&path)?;
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(InfraError::storage_io(
                "Reading the state watchdog manifest",
                err,
            ));
        }
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| wd_err(format!("Failed to parse the state watchdog manifest: {e}")))
}

pub fn save_watchdog_manifest(
    state_dir: &Path,
    manifest: &StateWatchdogManifest,
) -> Result<(), InfraError> {
    let bytes = serde_json::to_vec_pretty(manifest).map_err(|e| {
        wd_err(format!(
            "Failed to serialize the state watchdog manifest: {e}"
        ))
    })?;
    atomic_write_file(&state_watchdog_manifest_path(state_dir), &bytes)
}

fn remove_watchdog_manifest(state_dir: &Path) -> Result<(), InfraError> {
    let path = state_watchdog_manifest_path(state_dir);
    ensure_regular_or_missing(&path)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(InfraError::storage_io(
            "Cleaning up the state watchdog manifest",
            err,
        )),
    }
}
