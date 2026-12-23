//! @author kongweiguang

use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{
    error::InfraError,
    platform::state_watchdog::{STATE_WATCHDOG_CLI_FLAG, WatchdogGuardReason},
    storage::atomic::atomic_write_file,
};

pub(super) const WATCHDOG_CLEAN_DISARM_BYTE: u8 = 0xA5;

static EMERGENCY_HEAL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

pub(super) struct WatchdogChildHandle {
    pub(super) child: Child,
    pub(super) stdin_pipe: Option<ChildStdin>,
}

struct HealReentrancyGuard;

impl HealReentrancyGuard {
    fn try_acquire() -> Option<Self> {
        EMERGENCY_HEAL_IN_PROGRESS
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for HealReentrancyGuard {
    fn drop(&mut self) {
        EMERGENCY_HEAL_IN_PROGRESS.store(false, Ordering::Release);
    }
}

pub(super) fn spawn_watchdog_child(
    exe: &Path,
    state_dir: &Path,
) -> Result<WatchdogChildHandle, InfraError> {
    let mut cmd = Command::new(exe);
    cmd.arg(STATE_WATCHDOG_CLI_FLAG)
        .arg(std::process::id().to_string())
        .arg(state_dir.as_os_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|err| {
        InfraError::storage_io("Spawning the --state-watchdog daemon child process", err)
    })?;
    let stdin_pipe = child.stdin.take();
    Ok(WatchdogChildHandle { child, stdin_pipe })
}

pub(super) fn signal_clean_disarm_and_reap(handle: &mut WatchdogChildHandle) {
    if let Some(mut pipe) = handle.stdin_pipe.take() {
        let _ = pipe.write_all(&[WATCHDOG_CLEAN_DISARM_BYTE]);
        let _ = pipe.flush();
    }
    for _ in 0..15 {
        if let Ok(Some(_)) = handle.child.try_wait() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    let _ = handle.child.kill();
    let _ = handle.child.wait();
}

#[cfg(windows)]
pub(super) fn wait_for_parent_death_or_disarm(parent_pid: u32) -> bool {
    use std::sync::{Arc, Mutex};
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{
            CreateEventW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, SetEvent,
            WaitForMultipleObjects, WaitForSingleObject,
        },
    };

    let clean_flag = Arc::new(AtomicBool::new(false));
    // SAFETY: Creates an anonymous manual-reset event the stdin watcher uses to wake the main
    // waiting thread.
    let disarm_event =
        unsafe { CreateEventW(None, true, false, windows::core::PCWSTR::null()).ok() };
    let shared_event = Arc::new(Mutex::new(
        disarm_event
            .filter(|h| !h.is_invalid())
            .map(|h| h.0 as isize),
    ));
    let event_for_reader = Arc::clone(&shared_event);
    let flag_clone = Arc::clone(&clean_flag);

    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        if let Ok(1) = std::io::stdin().read(&mut byte)
            && byte[0] == WATCHDOG_CLEAN_DISARM_BYTE
        {
            flag_clone.store(true, Ordering::Release);
        }
        let guard = event_for_reader.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(raw) = *guard {
            // SAFETY: The `shared_event` lock guarantees the main thread has not called
            // `CloseHandle` yet, so signalling is safe.
            let _ = unsafe { SetEvent(HANDLE(raw as *mut std::ffi::c_void)) };
        }
    });

    // SAFETY: Requests only `PROCESS_SYNCHRONIZE`, to wait for the parent process to exit.
    let parent_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid).ok() };
    let valid_ev = disarm_event.filter(|h| !h.is_invalid());
    match (parent_handle.filter(|h| !h.is_invalid()), valid_ev) {
        (Some(ph), Some(ev)) => {
            let handles = [ph, ev];
            let _ = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            // SAFETY: `ph` belongs to the main thread alone and is closed right after the wait.
            let _ = unsafe { CloseHandle(ph) };
        }
        (Some(ph), None) => {
            let _ = unsafe { WaitForSingleObject(ph, INFINITE) };
            let _ = unsafe { CloseHandle(ph) };
        }
        (None, Some(ev)) => {
            let _ = unsafe { WaitForSingleObject(ev, INFINITE) };
        }
        (None, None) => {}
    }
    let mut guard = shared_event.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(raw) = guard.take() {
        // SAFETY: `raw` was created by `CreateEventW` here and is closed exactly once.
        let _ = unsafe { CloseHandle(HANDLE(raw as *mut std::ffi::c_void)) };
    }
    clean_flag.load(Ordering::Acquire)
}

#[cfg(unix)]
pub(super) fn wait_for_parent_death_or_disarm(parent_pid: u32) -> bool {
    let mut byte = [0u8; 1];
    if let Ok(1) = std::io::stdin().read(&mut byte)
        && byte[0] == WATCHDOG_CLEAN_DISARM_BYTE
    {
        return true;
    }
    if let Ok(pid) = i32::try_from(parent_pid) {
        for _ in 0..20 {
            // SAFETY: `kill(pid, 0)` sends no signal; it only checks whether the PID is alive.
            if unsafe { libc::kill(pid, 0) } != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    false
}

#[cfg(not(any(windows, unix)))]
pub(super) fn wait_for_parent_death_or_disarm(_parent_pid: u32) -> bool {
    false
}

pub(super) fn execute_idempotent_emergency_heal_with(
    state_dir: &Path,
    reasons: &BTreeSet<WatchdogGuardReason>,
    custom_healer: Option<&mut dyn FnMut()>,
) {
    let Some(_reentrancy_guard) = HealReentrancyGuard::try_acquire() else {
        return;
    };
    if reasons.contains(&WatchdogGuardReason::SimulatedGlobalMutationProbe) {
        let marker = state_dir.join("state_watchdog_probe_healed.marker");
        let _ = atomic_write_file(&marker, b"healed");
    }
    let touches_real_os = reasons.iter().any(|r| {
        matches!(
            r,
            WatchdogGuardReason::WindowsCcdDisplayOff
                | WatchdogGuardReason::WindowsSystemCursorHidden
                | WatchdogGuardReason::MacGammaOrCursorHidden
        )
    });
    if !touches_real_os {
        return;
    }
    if let Some(healer) = custom_healer {
        healer();
        return;
    }

    restore_os_cursor_and_gamma_unconditionally();

    if reasons.contains(&WatchdogGuardReason::WindowsCcdDisplayOff) {
        #[cfg(windows)]
        {
            use ghostdesk_application::ports::media::VirtualDisplayPort;
            let _ = crate::platform::win_session::sync_current_thread_to_active_input_desktop();
            let vdd_path = crate::platform::virtual_display::virtual_display_state_path(state_dir);
            let saved_ccd = crate::platform::virtual_display_state::load_persisted_state(&vdd_path)
                .ok()
                .flatten()
                .and_then(|s| s.baseline_ccd_snapshot);
            let _ = crate::platform::virtual_display_ccd_restore::restore_windows_ccd_with_three_tier_fallback(
                saved_ccd.as_ref(),
                &[],
            );
            let port = crate::platform::virtual_display::SystemVirtualDisplayPort::with_state_file(
                vdd_path,
            );
            let _ = port.restore_all();
            let _ = crate::platform::viewport_ledger::recover_host_display_and_viewport_on_startup(
                state_dir,
                crate::platform::viewport_ledger::OwnerKind::UserWorker,
            );
        }
    }
}

pub(super) fn restore_os_cursor_and_gamma_unconditionally() {
    #[cfg(windows)]
    {
        crate::platform::win_privacy_curtain_wnd::force_show_windows_system_cursor();
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::mac_privacy_curtain::restore_mac_cursor_and_gamma_idempotent();
    }
}
