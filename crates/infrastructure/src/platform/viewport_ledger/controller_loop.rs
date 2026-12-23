//! @author kongweiguang

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ghostdesk_application::ports::system::MobileViewportFitParams;

use super::{
    LedgerConfig, LedgerOwner, OwnerKind, RecoveryReport, ViewportLedger, WindowFitBackend,
    WindowRect, create_window_fit_backend,
};
use crate::{
    error::InfraError,
    paths::DataDirLayout,
    platform::win_display_mode::{
        PhysicalDpiRestoreReport, recover_physical_display_dpi_on_startup,
    },
};

pub const VIEWPORT_LEDGER_FILENAME: &str = "viewport_ledger.json";

const MIN_FIT_WIDTH: i32 = 360;
const MIN_FIT_HEIGHT: i32 = 480;
const MAX_FIT_WIDTH: i32 = 3840;
const MAX_FIT_HEIGHT: i32 = 2160;

pub fn viewport_ledger_path(config_root: &Path) -> PathBuf {
    config_root.join(VIEWPORT_LEDGER_FILENAME)
}

pub fn compute_mobile_target_rect(
    origin_x: i32,
    origin_y: i32,
    params: &MobileViewportFitParams,
    scale_by_dpr: bool,
) -> WindowRect {
    let dpr_x100 = u64::from(params.device_pixel_ratio_x100.clamp(100, 400));
    let scale = |pt: u32| -> i32 {
        let raw = if scale_by_dpr {
            (u64::from(pt).saturating_mul(dpr_x100) + 50) / 100
        } else {
            u64::from(pt)
        };
        raw.min(i32::MAX as u64) as i32
    };
    WindowRect {
        x: origin_x,
        y: origin_y,
        width: scale(params.canvas_width_pt).clamp(MIN_FIT_WIDTH, MAX_FIT_WIDTH),
        height: scale(params.canvas_height_pt).clamp(MIN_FIT_HEIGHT, MAX_FIT_HEIGHT),
    }
}

pub fn recover_viewport_ledger_on_startup(
    ledger_path: &Path,
    owner_kind: OwnerKind,
) -> Result<RecoveryReport, InfraError> {
    if !ledger_path.exists() {
        return Ok(RecoveryReport::default());
    }
    let backend = create_window_fit_backend();
    let owner = LedgerOwner::new(owner_kind, format!("startup-heal-{}", std::process::id()));
    let started = ViewportLedger::start(
        ledger_path,
        owner,
        LedgerConfig::for_current_platform(),
        backend.as_ref(),
        current_unix_ms(),
    )?;
    Ok(started.report)
}

pub fn recover_host_display_and_viewport_on_startup(
    config_root: &Path,
    owner_kind: OwnerKind,
) -> Result<(PhysicalDpiRestoreReport, RecoveryReport), InfraError> {
    let dpi_res = recover_physical_display_dpi_on_startup(config_root);
    let ledger_path = resolve_shared_viewport_ledger_path(Some(config_root))?;
    let viewport_res = recover_viewport_ledger_on_startup(&ledger_path, owner_kind);
    Ok((dpi_res?, viewport_res?))
}

pub const VIEWPORT_POLL_INTERVAL: Duration = Duration::from_millis(300);

pub(super) struct ControllerShared {
    pub(super) backend: Arc<dyn WindowFitBackend>,
    pub(super) ledger: Mutex<Option<ViewportLedger>>,
    pub(super) poll_interval: Duration,
    stop_signal: (Mutex<bool>, Condvar),
}

impl ControllerShared {
    pub(super) fn new(backend: Arc<dyn WindowFitBackend>, poll_interval: Duration) -> Self {
        Self {
            backend,
            ledger: Mutex::new(None),
            poll_interval: poll_interval.max(Duration::from_millis(10)),
            stop_signal: (Mutex::new(false), Condvar::new()),
        }
    }

    pub(super) fn reset_stop_signal(&self) {
        if let Ok(mut stopped) = self.stop_signal.0.lock() {
            *stopped = false;
        }
    }

    pub(super) fn trigger_stop(&self) {
        if let Ok(mut stopped) = self.stop_signal.0.lock() {
            *stopped = true;
        }
        self.stop_signal.1.notify_all();
    }

    fn wait_interval_or_stopped(&self) -> bool {
        let Ok(guard) = self.stop_signal.0.lock() else {
            return true;
        };
        if *guard {
            return true;
        }
        let Ok((guard, _)) = self.stop_signal.1.wait_timeout(guard, self.poll_interval) else {
            return true;
        };
        *guard
    }
}

#[derive(Default)]
pub(super) struct PollerSlot {
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl PollerSlot {
    pub(super) fn ensure_running(&self, shared: &Arc<ControllerShared>) {
        let Ok(mut slot) = self.thread.lock() else {
            return;
        };
        if let Some(existing) = slot.as_ref() {
            if !existing.is_finished() {
                return;
            }
            if let Some(finished) = slot.take() {
                let _ = finished.join();
            }
        }
        shared.reset_stop_signal();
        let worker_shared = Arc::clone(shared);
        match thread::Builder::new()
            .name("ghostdesk-viewport-poller".to_owned())
            .spawn(move || run_poller_loop(&worker_shared))
        {
            Ok(handle) => {
                *slot = Some(handle);
            }
            Err(err) => {
                tracing::warn!(error = %err, "Failed to start the viewport fitting poll thread");
            }
        }
    }

    pub(super) fn stop(&self, shared: &ControllerShared) {
        shared.trigger_stop();
        if let Ok(mut slot) = self.thread.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }
}

fn run_poller_loop(shared: &ControllerShared) {
    while !shared.wait_interval_or_stopped() {
        let (should_sample_fg, should_continue) = match shared.ledger.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(ledger) if !ledger.is_handing_off() => {
                    let active = !ledger.app_restore_exhausted
                        && (!ledger.is_empty() || ledger.next_deadline_ms().is_some());
                    (
                        ledger.app_owner.is_none()
                            && ledger.app_restore.is_none()
                            && !ledger.is_in_disconnect_grace()
                            && !ledger.is_empty(),
                        active,
                    )
                }
                _ => (false, false),
            },
            Err(_) => return,
        };
        if !should_continue {
            return;
        }

        let foreground = if should_sample_fg {
            shared.backend.foreground_window().ok().flatten()
        } else {
            None
        };

        let now_ms = current_unix_ms();
        let Ok(mut guard) = shared.ledger.lock() else {
            return;
        };
        let Some(ledger) = guard.as_mut() else {
            return;
        };
        if ledger.is_handing_off() {
            return;
        }
        if should_sample_fg
            && ledger.app_owner.is_none()
            && ledger.app_restore.is_none()
            && !ledger.is_in_disconnect_grace()
        {
            ledger.set_active_target(foreground, false, now_ms);
        }
        if let Err(err) = ledger.poll(shared.backend.as_ref(), now_ms) {
            tracing::warn!(error = %err, "Failed to restore during a viewport ledger background poll");
        }
        if ledger.is_empty() && ledger.next_deadline_ms().is_none() {
            return;
        }
    }
}

fn normalize_path_for_match(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let unified = stripped.replace('/', "\\");
    unified.trim_end_matches('\\').to_ascii_lowercase()
}

pub(super) fn paths_equivalent(a: &Path, b: &Path) -> bool {
    normalize_path_for_match(a) == normalize_path_for_match(b)
}

pub fn resolve_shared_viewport_ledger_path_with_inputs(
    explicit_config_root: Option<&Path>,
    env_override: Option<&Path>,
    default_user_root: Option<&Path>,
    default_service_root: Option<&Path>,
    prefer_shared_service_dir: bool,
    service_dir_writable: bool,
) -> Result<PathBuf, InfraError> {
    let is_default_prod_root = |root: &Path| {
        default_user_root.is_some_and(|u| paths_equivalent(root, u))
            || default_service_root.is_some_and(|s| paths_equivalent(root, s))
    };

    if let Some(root) = explicit_config_root {
        if !is_default_prod_root(root) {
            return Ok(viewport_ledger_path(root));
        }
        if prefer_shared_service_dir
            && service_dir_writable
            && let Some(svc_root) = default_service_root
        {
            return Ok(viewport_ledger_path(svc_root));
        }
        return Ok(viewport_ledger_path(root));
    }

    if let Some(env_root) = env_override
        && !is_default_prod_root(env_root)
    {
        return Ok(viewport_ledger_path(env_root));
    }
    if prefer_shared_service_dir
        && service_dir_writable
        && let Some(svc_root) = default_service_root
    {
        return Ok(viewport_ledger_path(svc_root));
    }
    env_override
        .or(default_user_root)
        .or(default_service_root)
        .map(viewport_ledger_path)
        .ok_or_else(|| {
            InfraError::invalid_input(
                "viewport_ledger_path",
                "Cannot resolve the default directory of the active window fitting ledger; specify the config root directory explicitly",
            )
        })
}

pub fn resolve_shared_viewport_ledger_path(
    explicit_config_root: Option<&Path>,
) -> Result<PathBuf, InfraError> {
    let env_override = std::env::var_os(crate::paths::CONFIG_ROOT_ENV_VAR)
        .map(|raw| raw.to_string_lossy().trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
        .map(PathBuf::from);
    let default_user_root =
        DataDirLayout::resolve_with_inputs(None, dirs::home_dir(), cfg!(debug_assertions))
            .ok()
            .map(|layout| layout.root().to_path_buf());
    let program_data = std::env::var_os("ProgramData");
    let default_service_root = DataDirLayout::resolve_windows_service_with_inputs(
        None,
        program_data.as_deref().and_then(|v| v.to_str()),
    )
    .ok()
    .map(|layout| layout.root().to_path_buf());
    let resolve = |writable| {
        resolve_shared_viewport_ledger_path_with_inputs(
            explicit_config_root,
            env_override.as_deref(),
            default_user_root.as_deref(),
            default_service_root.as_deref(),
            cfg!(windows),
            writable,
        )
    };
    let candidate = resolve(true)?;
    #[cfg(windows)]
    if let Some(service) = default_service_root.as_deref()
        && candidate
            .parent()
            .is_some_and(|root| paths_equivalent(root, service))
        && !is_dir_writable(service)
    {
        return resolve(false);
    }
    Ok(candidate)
}

#[cfg(windows)]
pub(super) fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".viewport-acl-probe-{}.tmp", std::process::id()));
    match std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub(super) fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}
