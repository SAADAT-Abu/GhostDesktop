//! @author kongweiguang

#![cfg(windows)]

#[path = "win_privacy_curtain_hooks.rs"]
mod win_privacy_curtain_hooks;

use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ghostdesk_domain::PrivacyScreenMode;
use tracing::warn;
use win_privacy_curtain_hooks::{
    GuiHooks, handle_physical_emergency_exit, reset_hotkey_tracker, sync_tls_curtains,
};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
    Graphics::Gdi::{InvalidateRect, UpdateWindow},
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::*,
    },
};

use crate::{
    error::InfraError,
    platform::{
        privacy_lifecycle::{
            PRIVACY_TRANSITION_TIMEOUT, PrivacyCompletionDecision, PrivacyLifecycleController,
            PrivacyLifecyclePhase, PrivacyResource, PrivacyTransitionToken,
        },
        win_privacy_curtain::{
            apply_true_power_off_or_cursor_fallback, is_privacy_takeover_active,
            release_true_power_off_and_cursor, release_true_power_off_and_cursor_detailed,
        },
        win_privacy_curtain_render::clear_curtain_artwork_cache,
        win_privacy_curtain_wnd::*,
    },
};

const WM_APP_CURTAIN_CMD: u32 = WM_APP + 0x41;
pub(super) const WM_APP_CURTAIN_EMERGENCY: u32 = WM_APP + 0x43;
pub(super) const TOPMOST_PATROL_INTERVAL_MS: u32 = 500;
const COMMAND_REPLY_TIMEOUT: Duration = PRIVACY_TRANSITION_TIMEOUT;
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_millis(800);

static CONTROLLER: OnceLock<Mutex<Option<CurtainRuntime>>> = OnceLock::new();
static LIFECYCLE: OnceLock<Mutex<PrivacyLifecycleController>> = OnceLock::new();
pub(super) static ACTIVE_MODE_TAG: AtomicU8 = AtomicU8::new(0);
pub(super) static HOOK_CMD_HWND: AtomicIsize = AtomicIsize::new(0);

fn gui_err(reason: impl Into<String>) -> InfraError {
    InfraError::SystemControl {
        action: "privacy_screen",
        reason: reason.into(),
    }
}

pub(super) fn with_lifecycle<R>(f: impl FnOnce(&mut PrivacyLifecycleController) -> R) -> R {
    let mut guard = LIFECYCLE
        .get_or_init(|| Mutex::new(PrivacyLifecycleController::new()))
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    f(&mut guard)
}

pub(crate) fn privacy_recovery_pending() -> bool {
    with_lifecycle(|c| c.recovery_pending())
}

enum CurtainCommand {
    ApplyMode {
        token: PrivacyTransitionToken,
        ticket: Option<ghostdesk_application::SecurityCommandTicket>,
        reply: mpsc::Sender<Result<PrivacyApplyOutcome, InfraError>>,
    },
    CompensateOff {
        token: PrivacyTransitionToken,
        ticket: Option<ghostdesk_application::SecurityCommandTicket>,
    },
    RollbackActiveMode {
        token: PrivacyTransitionToken,
        prior_mode: PrivacyScreenMode,
        prior_resources: Vec<PrivacyResource>,
        reply: mpsc::Sender<Result<(), InfraError>>,
    },
    Shutdown,
}

#[derive(Clone, Debug)]
pub(crate) struct PrivacyApplyOutcome {
    pub effective: PrivacyScreenMode,
    pub recovery_pending: bool,
}

struct CurtainRuntime {
    cmd_hwnd_raw: isize,
    cmd_tx: mpsc::Sender<CurtainCommand>,
    done_rx: mpsc::Receiver<()>,
    join: Option<JoinHandle<()>>,
}

impl CurtainRuntime {
    fn spawn() -> Result<Self, InfraError> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<CurtainCommand>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, InfraError>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_thread = Arc::clone(&cancelled);
        let cmd_tx_for_thread = cmd_tx.clone();

        let join = thread::Builder::new()
            .name("ghostdesk-privacy-curtain".to_owned())
            .spawn(move || {
                let _ = crate::platform::win_session::sync_current_thread_to_active_input_desktop();
                run_curtain_gui_loop(cmd_rx, cmd_tx_for_thread, ready_tx, cancelled_for_thread);
                let _ = done_tx.send(());
            })
            .map_err(|e| {
                gui_err(format!(
                    "Failed to start the Windows privacy curtain GUI thread: {e}"
                ))
            })?;

        match ready_rx.recv_timeout(COMMAND_REPLY_TIMEOUT) {
            Ok(Ok(cmd_hwnd_raw)) => Ok(Self {
                cmd_hwnd_raw,
                cmd_tx,
                done_rx,
                join: Some(join),
            }),
            Ok(Err(err)) => {
                cancelled.store(true, Ordering::Release);
                Err(err)
            }
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                let _ = cmd_tx.send(CurtainCommand::Shutdown);
                Err(gui_err(
                    "Timed out waiting for the Windows privacy curtain GUI thread to initialize; the late thread was told to clean up and exit",
                ))
            }
        }
    }

    fn apply_mode(
        &mut self,
        token: PrivacyTransitionToken,
        ticket: Option<ghostdesk_application::SecurityCommandTicket>,
    ) -> Result<PrivacyApplyOutcome, InfraError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CurtainCommand::ApplyMode {
                token,
                ticket,
                reply: reply_tx,
            })
            .map_err(|_| gui_err("The privacy curtain GUI thread command channel is closed"))?;
        self.wake();
        reply_rx.recv_timeout(COMMAND_REPLY_TIMEOUT).map_err(|_| {
            gui_err("Timed out waiting for the Windows privacy curtain mode switch acknowledgment")
        })?
    }

    fn rollback_active_mode(
        &mut self,
        token: PrivacyTransitionToken,
        prior_mode: PrivacyScreenMode,
        prior_resources: Vec<PrivacyResource>,
    ) -> Result<(), InfraError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CurtainCommand::RollbackActiveMode {
                token,
                prior_mode,
                prior_resources,
                reply: reply_tx,
            })
            .map_err(|_| gui_err("The privacy curtain GUI thread command channel is closed"))?;
        self.wake();
        reply_rx.recv_timeout(COMMAND_REPLY_TIMEOUT).map_err(|_| {
            gui_err("Timed out waiting for the Windows privacy curtain rollback acknowledgment")
        })?
    }

    fn enqueue_compensation(
        &self,
        token: PrivacyTransitionToken,
        ticket: Option<ghostdesk_application::SecurityCommandTicket>,
    ) {
        if self
            .cmd_tx
            .send(CurtainCommand::CompensateOff { token, ticket })
            .is_ok()
        {
            self.wake();
        }
    }

    fn wake(&self) {
        let cmd_hwnd = HWND(self.cmd_hwnd_raw as *mut c_void);
        if unsafe { PostMessageW(Some(cmd_hwnd), WM_APP_CURTAIN_CMD, WPARAM(0), LPARAM(0)) }
            .is_err()
        {
            warn!("Failed to post the wake-up message to the privacy GUI thread");
        }
    }

    fn teardown(&mut self) {
        if self.join.is_none() {
            return;
        }
        if self.cmd_tx.send(CurtainCommand::Shutdown).is_err() {
            warn!(
                "The privacy GUI thread's command channel is closed; cannot send the exit command"
            );
        }
        self.wake();
        if self.done_rx.recv_timeout(SHUTDOWN_WAIT_TIMEOUT).is_ok()
            && let Some(handle) = self.join.take()
            && handle.join().is_err()
        {
            warn!("Failed to join the privacy GUI thread on exit");
        } else if self.join.is_some() {
            warn!(
                "Timed out waiting for the privacy GUI thread to exit; forced cleanup and marked it finished"
            );
            self.join.take();
        }
    }
}

impl Drop for CurtainRuntime {
    fn drop(&mut self) {
        self.teardown();
    }
}

pub(crate) fn active_mode() -> PrivacyScreenMode {
    match ACTIVE_MODE_TAG.load(Ordering::Acquire) {
        1 => PrivacyScreenMode::BlackoutCurtain,
        2 => PrivacyScreenMode::MonitorPowerOff,
        _ => PrivacyScreenMode::Off,
    }
}

pub(crate) fn request_curtain_rebuild_from_window() {
    let raw = HOOK_CMD_HWND.load(Ordering::Acquire);
    if raw != 0 {
        let cmd_hwnd = HWND(raw as *mut c_void);
        let _ = unsafe {
            PostMessageW(
                Some(cmd_hwnd),
                WM_APP_CURTAIN_DISPLAY_CHANGE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

pub(crate) fn confirm_input_lock_resource_recovered() {
    with_lifecycle(|c| {
        c.confirm_resource_recovered(PrivacyResource::InputLockReference);
        if c.target() == PrivacyScreenMode::Off
            && !c.recovery_pending()
            && !c.needs_cleanup_on_exit()
        {
            let _ = c.note_recovery_attempt(Ok(()), Instant::now());
        }
        publish_active_mode(c);
    });
    crate::platform::privacy_lifecycle::notify_privacy_state_push_callbacks();
}

fn encode_mode_tag(mode: PrivacyScreenMode) -> u8 {
    match mode {
        PrivacyScreenMode::Off => 0,
        PrivacyScreenMode::BlackoutCurtain => 1,
        PrivacyScreenMode::MonitorPowerOff => 2,
    }
}

pub(super) fn publish_active_mode(lifecycle: &mut PrivacyLifecycleController) {
    ACTIVE_MODE_TAG.store(
        encode_mode_tag(lifecycle.effective_mode()),
        Ordering::Release,
    );
}

pub(crate) fn set_mode(mode: PrivacyScreenMode) -> Result<(), InfraError> {
    set_mode_inner(mode, None)
}

pub(crate) fn set_mode_with_ticket(
    mode: PrivacyScreenMode,
    ticket: ghostdesk_application::SecurityCommandTicket,
) -> Result<(), InfraError> {
    ticket.check().map_err(|err| gui_err(err.to_string()))?;
    set_mode_inner(mode, Some(ticket))
}

fn set_mode_inner(
    mode: PrivacyScreenMode,
    ticket: Option<ghostdesk_application::SecurityCommandTicket>,
) -> Result<(), InfraError> {
    let slot = CONTROLLER.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| gui_err("The Windows privacy curtain controller lock is poisoned"))?;
    if let Some(ticket) = &ticket {
        ticket.check().map_err(|err| gui_err(err.to_string()))?;
    }
    let now = Instant::now();
    let direct_off = mode == PrivacyScreenMode::Off
        && guard.is_none()
        && !with_lifecycle(|c| c.needs_cleanup_on_exit());
    let token = with_lifecycle(|c| c.begin(mode, now));

    if direct_off {
        if let Some(ticket) = &ticket
            && let Err(err) = ticket.check()
        {
            with_lifecycle(|c| c.abort_uncommitted(token));
            return Err(gui_err(err.to_string()));
        }
        let res = release_true_power_off_and_cursor();
        if res.is_ok()
            && let Some(ticket) = &ticket
        {
            ticket.record_outcome(false);
        }
        return finalize_direct_off(token, res, now);
    }

    if guard.is_none() {
        *guard = Some(CurtainRuntime::spawn()?);
    }
    let prior_mode = active_mode();
    let prior_active_resources: Vec<PrivacyResource> = with_lifecycle(|c| {
        [
            PrivacyResource::CurtainWindows,
            PrivacyResource::CursorHidden,
            PrivacyResource::CursorWatchdog,
            PrivacyResource::PhysicalDisplayTakeover,
            PrivacyResource::VirtualDisplaySlot,
            PrivacyResource::CcdWatchdog,
        ]
        .into_iter()
        .filter(|resource| c.has_active_resource(*resource))
        .collect()
    });
    let runtime = guard
        .as_mut()
        .ok_or_else(|| gui_err("Abnormal privacy curtain runtime initialization"))?;
    match runtime.apply_mode(token, ticket.clone()) {
        Ok(outcome) => {
            if let Some(ticket) = &ticket
                && let Err(err) = ticket.check()
            {
                if mode != PrivacyScreenMode::Off {
                    runtime.rollback_active_mode(token, prior_mode, prior_active_resources)?;
                } else if with_lifecycle(|c| c.can_apply(token)) {
                    with_lifecycle(|c| c.abort_uncommitted(token));
                }
                return Err(gui_err(err.to_string()));
            }
            let decision =
                with_lifecycle(|c| c.complete(token, Ok(outcome.effective), Instant::now()));
            match decision {
                PrivacyCompletionDecision::Applied { phase, effective }
                    if !outcome.recovery_pending
                        && phase != PrivacyLifecyclePhase::RecoveryPending =>
                {
                    with_lifecycle(publish_active_mode);
                    if phase == PrivacyLifecyclePhase::Off && mode == PrivacyScreenMode::Off {
                        let _ = guard.take();
                        crate::platform::privacy_lifecycle::notify_privacy_state_push_callbacks();
                    }
                    if effective == outcome.effective {
                        return Ok(());
                    }
                    Err(gui_err(
                        "The privacy screen's effective mode does not match the acknowledgment",
                    ))
                }
                _ => {
                    let token_off = with_lifecycle(|c| {
                        if c.target() == PrivacyScreenMode::Off {
                            PrivacyTransitionToken {
                                generation: c.generation(),
                                requested: PrivacyScreenMode::Off,
                            }
                        } else {
                            c.force_target_off("Privacy screen resource restore is unconfirmed; continuing the compensating close", Instant::now())
                        }
                    });
                    runtime.enqueue_compensation(token_off, None);
                    with_lifecycle(publish_active_mode);
                    Err(gui_err(
                        "Privacy screen resource restore is unconfirmed; moved to RecoveryPending for continuous restore",
                    ))
                }
            }
        }
        Err(err) => {
            let ticket_aborted = ticket
                .as_ref()
                .is_some_and(|ticket| ticket.check().is_err());
            let token_current = with_lifecycle(|c| c.can_apply(token));
            if ticket_aborted || !token_current {
                if ticket_aborted {
                    with_lifecycle(|c| c.abort_uncommitted(token));
                }
                return Err(err);
            }
            let now = Instant::now();
            let token_off = with_lifecycle(|c| {
                c.complete(token, Err(err.to_string()), now);
                PrivacyTransitionToken {
                    generation: c.generation(),
                    requested: PrivacyScreenMode::Off,
                }
            });
            runtime.enqueue_compensation(token_off, None);
            with_lifecycle(publish_active_mode);
            Err(err)
        }
    }
}

fn finalize_direct_off(
    token: PrivacyTransitionToken,
    res: Result<(), InfraError>,
    now: Instant,
) -> Result<(), InfraError> {
    let decision = match res {
        Ok(()) => with_lifecycle(|c| c.complete(token, Ok(PrivacyScreenMode::Off), now)),
        Err(err) => {
            let message = err.to_string();
            let _ = with_lifecycle(|c| c.complete(token, Err(message), now));
            with_lifecycle(publish_active_mode);
            return Err(err);
        }
    };
    with_lifecycle(publish_active_mode);
    match decision {
        PrivacyCompletionDecision::Applied {
            phase: PrivacyLifecyclePhase::Off,
            ..
        } => Ok(()),
        PrivacyCompletionDecision::Failed { error, .. } => Err(gui_err(error)),
        _ => Err(gui_err(
            "Closing the privacy screen moved to the restore-pending state",
        )),
    }
}

fn compensation_ticket(
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Option<ghostdesk_application::SecurityCommandTicket> {
    ticket
        .filter(|ticket| !ticket.is_conditional_privacy_release())
        .map(|ticket| {
            ghostdesk_application::SecurityCommandTicket::compensation(ticket.credential())
        })
}

pub(crate) fn shutdown() {
    if let Some(slot) = CONTROLLER.get()
        && let Ok(mut guard) = slot.lock()
        && let Some(mut runtime) = guard.take()
    {
        runtime.teardown();
    }
    let now = Instant::now();
    let token = with_lifecycle(|c| {
        c.begin_all_recovery();
        c.begin(PrivacyScreenMode::Off, now)
    });
    let report = release_true_power_off_and_cursor_detailed();
    if report.takeover_released.is_ok() {
        with_lifecycle(|c| {
            c.confirm_resource_recovered(PrivacyResource::CurtainWindows);
            c.confirm_resource_recovered(PrivacyResource::PhysicalDisplayTakeover);
            c.confirm_resource_recovered(PrivacyResource::VirtualDisplaySlot);
        });
    }
    if report.cursor_restored.is_ok() {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CursorHidden));
    }
    if report.physical_display.is_confirmed() && report.ccd_watchdog_disarmed {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CcdWatchdog));
    }
    if report.cursor_watchdog_disarmed {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CursorWatchdog));
    }
    let res = report.combined();
    if let Err(err) = finalize_direct_off(token, res, now) {
        warn!(
            "The direct close path could not fully confirm the privacy cover was restored: {err}"
        );
    }
}

pub fn reconcile_privacy_resources_for_exit() -> Result<(), InfraError> {
    let needs_work = with_lifecycle(|c| c.needs_cleanup_on_exit() || c.recovery_pending());
    if !needs_work && active_mode() == PrivacyScreenMode::Off {
        return Ok(());
    }
    set_mode(PrivacyScreenMode::Off)
}

fn run_curtain_gui_loop(
    cmd_rx: mpsc::Receiver<CurtainCommand>,
    _cmd_tx: mpsc::Sender<CurtainCommand>,
    ready_tx: mpsc::Sender<Result<isize, InfraError>>,
    cancelled: Arc<AtomicBool>,
) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let (hinstance, cmd_hwnd) = match init_window_classes_and_cmd_hwnd() {
        Ok(pair) => {
            HOOK_CMD_HWND.store(pair.1.0 as isize, Ordering::Release);
            let _ = ready_tx.send(Ok(pair.1.0 as isize));
            pair
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    if cancelled.load(Ordering::Acquire) {
        sync_tls_curtains(&[]);
        unsafe {
            let _ = DestroyWindow(cmd_hwnd);
        }
        return;
    }
    let mut hooks = GuiHooks::install(hinstance);
    let mut curtain_hwnds: Vec<HWND> = Vec::new();
    let mut pending_reclaim: Vec<HWND> = Vec::new();
    let mut topology_rebuild_pending = false;
    let mut msg = MSG::default();

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
            break;
        }
        if msg.message == WM_TIMER && hooks.timer != 0 && msg.wParam.0 == hooks.timer {
            if !pending_reclaim.is_empty() {
                reclaim_pending_windows(&curtain_hwnds, &mut pending_reclaim);
            }
            if crate::platform::physical_input_lock::global_physical_input_lock_ledger()
                .recovery_pending()
            {
                let _ = crate::platform::physical_input_lock::retry_global_physical_input_unlock();
            }
            if topology_rebuild_pending && active_mode() != PrivacyScreenMode::Off {
                topology_rebuild_pending = !try_rebuild_curtain_windows(
                    hinstance,
                    &mut curtain_hwnds,
                    &mut pending_reclaim,
                );
            }
            if privacy_recovery_pending() {
                let _ = recover_privacy_resources_on_gui_thread(
                    &mut curtain_hwnds,
                    &mut pending_reclaim,
                );
            } else if active_mode() != PrivacyScreenMode::Off && !curtain_hwnds.is_empty() {
                raise_curtain_windows_topmost(&curtain_hwnds);
            }
            continue;
        }
        if msg.message == WM_APP_CURTAIN_EMERGENCY {
            handle_physical_emergency_exit(&mut curtain_hwnds, &mut pending_reclaim);
            topology_rebuild_pending = false;
            continue;
        }
        if msg.message == WM_APP_CURTAIN_CMD {
            let mut should_quit = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    CurtainCommand::ApplyMode {
                        token,
                        ticket,
                        reply,
                    } => {
                        let result = apply_mode_step(
                            hinstance,
                            &mut curtain_hwnds,
                            &mut pending_reclaim,
                            &mut topology_rebuild_pending,
                            token,
                            ticket.as_ref(),
                        );
                        let _ = reply.send(result);
                    }
                    CurtainCommand::CompensateOff { token, ticket } => {
                        compensate_off_on_gui_thread(
                            hinstance,
                            &mut curtain_hwnds,
                            &mut pending_reclaim,
                            token,
                            ticket.as_ref(),
                        );
                        topology_rebuild_pending = false;
                    }
                    CurtainCommand::RollbackActiveMode {
                        token,
                        prior_mode,
                        prior_resources,
                        reply,
                    } => {
                        let result = rollback_active_mode_on_gui_thread(
                            &mut curtain_hwnds,
                            &mut pending_reclaim,
                            token,
                            prior_mode,
                            &prior_resources,
                        );
                        let _ = reply.send(result);
                    }
                    CurtainCommand::Shutdown => {
                        let now = Instant::now();
                        let token = with_lifecycle(|c| c.begin(PrivacyScreenMode::Off, now));
                        let _ = teardown_and_confirm_on_gui_thread(
                            &mut curtain_hwnds,
                            &mut pending_reclaim,
                            token,
                            now,
                        );
                        should_quit = true;
                        break;
                    }
                }
            }
            if should_quit {
                hooks.teardown(Some(cmd_hwnd));
                unsafe { PostQuitMessage(0) };
                return;
            }
            continue;
        }
        if msg.message == WM_APP_CURTAIN_DISPLAY_CHANGE {
            let (mut pending, ch) = (MSG::default(), Some(cmd_hwnd));
            while unsafe {
                PeekMessageW(
                    &mut pending,
                    ch,
                    WM_APP_CURTAIN_DISPLAY_CHANGE,
                    WM_APP_CURTAIN_DISPLAY_CHANGE,
                    PM_REMOVE,
                )
                .as_bool()
            } {}
            if active_mode() != PrivacyScreenMode::Off && !curtain_hwnds.is_empty() {
                topology_rebuild_pending = !try_rebuild_curtain_windows(
                    hinstance,
                    &mut curtain_hwnds,
                    &mut pending_reclaim,
                );
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }

    let now = Instant::now();
    let token = with_lifecycle(|c| c.begin(PrivacyScreenMode::Off, now));
    if let Err(err) =
        teardown_and_confirm_on_gui_thread(&mut curtain_hwnds, &mut pending_reclaim, token, now)
    {
        warn!("Some resources were not confirmed restored when the privacy GUI loop exited: {err}");
    }
    hooks.teardown(Some(cmd_hwnd));
}

fn restore_lifecycle_resources(
    lifecycle: &mut PrivacyLifecycleController,
    resources: &[PrivacyResource],
) {
    for resource in [
        PrivacyResource::CurtainWindows,
        PrivacyResource::CursorHidden,
        PrivacyResource::CursorWatchdog,
        PrivacyResource::PhysicalDisplayTakeover,
        PrivacyResource::VirtualDisplaySlot,
        PrivacyResource::CcdWatchdog,
    ] {
        if resources.contains(&resource) {
            lifecycle.activate_resource(resource);
        } else {
            lifecycle.confirm_resource_recovered(resource);
        }
    }
}

fn rollback_active_mode_on_gui_thread(
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
    token: PrivacyTransitionToken,
    prior_mode: PrivacyScreenMode,
    prior_resources: &[PrivacyResource],
) -> Result<(), InfraError> {
    if prior_mode == PrivacyScreenMode::Off {
        let now = Instant::now();
        let off_token = with_lifecycle(|c| {
            c.force_target_off("The ticket expired after commit; rolling back and closing the newly created privacy curtain", now)
        });
        return teardown_and_confirm_on_gui_thread(curtain_hwnds, pending_reclaim, off_token, now);
    }
    let restored = match apply_true_power_off_or_cursor_fallback(prior_mode) {
        Ok(restored) => restored,
        Err(err) => {
            let reason = format!(
                "Rolling back to the original privacy mode failed; restore responsibility is kept for the patrol: {err}"
            );
            with_lifecycle(|c| {
                let _ = c.complete(token, Err(reason.clone()), Instant::now());
            });
            return Err(gui_err(reason));
        }
    };
    if restored != prior_mode {
        let reason = format!(
            "Rolling back to the original privacy mode is unconfirmed: expected {prior_mode:?}, actual {restored:?}"
        );
        with_lifecycle(|c| {
            let _ = c.complete(token, Err(reason.clone()), Instant::now());
        });
        return Err(gui_err(reason));
    }
    ACTIVE_MODE_TAG.store(encode_mode_tag(prior_mode), Ordering::Release);
    for &hwnd in curtain_hwnds.iter() {
        // SAFETY: hwnd comes from the active curtain windows kept by this GUI thread.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = UpdateWindow(hwnd);
        }
    }
    with_lifecycle(|c| {
        restore_lifecycle_resources(c, prior_resources);
        c.abort_uncommitted(token);
        publish_active_mode(c);
    });
    Ok(())
}

fn rollback_new_curtain_windows_after_stale_ticket(
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
    token: PrivacyTransitionToken,
    previously_active: &[PrivacyResource],
    ticket_error: &str,
) -> InfraError {
    let now = Instant::now();
    match destroy_all_curtain_windows(curtain_hwnds, pending_reclaim) {
        Ok(()) => {
            clear_curtain_artwork_cache();
            sync_tls_curtains(&[]);
            with_lifecycle(|c| {
                for resource in [
                    PrivacyResource::CurtainWindows,
                    PrivacyResource::CursorHidden,
                    PrivacyResource::CursorWatchdog,
                    PrivacyResource::PhysicalDisplayTakeover,
                    PrivacyResource::VirtualDisplaySlot,
                    PrivacyResource::CcdWatchdog,
                ] {
                    if !previously_active.contains(&resource) {
                        c.confirm_resource_recovered(resource);
                    }
                }
                c.abort_uncommitted(token);
            });
            gui_err(format!(
                "The ticket expired after the native curtain was created; this round's new resources were destroyed: {ticket_error}"
            ))
        }
        Err(cleanup_err) => {
            sync_tls_curtains(curtain_hwnds);
            let reason = format!(
                "The ticket expired and rolling back the new curtain failed; the leftover handles are kept for the patrol: {cleanup_err} ({ticket_error})"
            );
            with_lifecycle(|c| {
                let _ = c.complete(token, Err(reason.clone()), now);
            });
            gui_err(reason)
        }
    }
}

fn apply_mode_step(
    hinstance: HINSTANCE,
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
    topology_rebuild_pending: &mut bool,
    token: PrivacyTransitionToken,
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Result<PrivacyApplyOutcome, InfraError> {
    if let Some(ticket) = ticket {
        ticket.check().map_err(|err| gui_err(err.to_string()))?;
    }
    let allowed = with_lifecycle(|c| c.can_apply(token));
    if !allowed {
        if ticket.is_some_and(|ticket| ticket.is_conditional_privacy_release()) {
            *topology_rebuild_pending = false;
            return Err(gui_err(
                "The conditional release ticket has expired; refusing to touch the new lifecycle",
            ));
        }
        compensate_off_on_gui_thread(
            hinstance,
            curtain_hwnds,
            pending_reclaim,
            token,
            compensation_ticket(ticket).as_ref(),
        );
        *topology_rebuild_pending = false;
        return Err(gui_err(
            "The privacy mode command expired or the target was revoked; a compensating close was performed",
        ));
    }
    reset_hotkey_tracker();

    if token.requested == PrivacyScreenMode::Off {
        let outcome = teardown_and_confirm_on_gui_thread(
            curtain_hwnds,
            pending_reclaim,
            token,
            Instant::now(),
        );
        if outcome.is_ok()
            && let Some(ticket) = ticket
        {
            ticket.record_outcome(false);
        }
        return outcome.map(|()| PrivacyApplyOutcome {
            effective: PrivacyScreenMode::Off,
            recovery_pending: privacy_recovery_pending(),
        });
    }

    let created_new_windows = curtain_hwnds.is_empty();
    let previously_active: Vec<PrivacyResource> = with_lifecycle(|c| {
        [
            PrivacyResource::CurtainWindows,
            PrivacyResource::CursorHidden,
            PrivacyResource::CursorWatchdog,
            PrivacyResource::PhysicalDisplayTakeover,
            PrivacyResource::VirtualDisplaySlot,
            PrivacyResource::CcdWatchdog,
        ]
        .into_iter()
        .filter(|resource| c.has_active_resource(*resource))
        .collect()
    });
    with_lifecycle(|c| {
        c.activate_resource(PrivacyResource::CurtainWindows);
        c.activate_resource(PrivacyResource::CursorHidden);
        c.activate_resource(PrivacyResource::CursorWatchdog);
        c.activate_resource(PrivacyResource::PhysicalDisplayTakeover);
        c.activate_resource(PrivacyResource::VirtualDisplaySlot);
        c.activate_resource(PrivacyResource::CcdWatchdog);
    });

    if created_new_windows {
        let hwnds = spawn_curtain_windows_for_all_monitors(hinstance, pending_reclaim)?;
        *curtain_hwnds = hwnds;
        sync_tls_curtains(curtain_hwnds);
    } else {
        for &hwnd in curtain_hwnds.iter() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
                let _ = UpdateWindow(hwnd);
            }
        }
    }

    if let Some(ticket) = ticket
        && let Err(err) = ticket.check()
    {
        if created_new_windows {
            return Err(rollback_new_curtain_windows_after_stale_ticket(
                curtain_hwnds,
                pending_reclaim,
                token,
                &previously_active,
                &err.to_string(),
            ));
        }
        with_lifecycle(|c| restore_lifecycle_resources(c, &previously_active));
        return Err(gui_err(err.to_string()));
    }
    let prior_mode = active_mode();
    let actual = match apply_true_power_off_or_cursor_fallback(token.requested) {
        Ok(actual) => actual,
        Err(err) => {
            if created_new_windows {
                let _ = destroy_all_curtain_windows(curtain_hwnds, pending_reclaim);
                clear_curtain_artwork_cache();
                sync_tls_curtains(&[]);
            } else {
                with_lifecycle(|c| restore_lifecycle_resources(c, &previously_active));
            }
            return Err(err);
        }
    };
    ACTIVE_MODE_TAG.store(encode_mode_tag(actual), Ordering::Release);
    for &hwnd in curtain_hwnds.iter() {
        // SAFETY: hwnd comes from the curtain windows this GUI thread just created and still keeps.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = UpdateWindow(hwnd);
        }
    }
    let takeover_active = is_privacy_takeover_active();
    with_lifecycle(|c| {
        if takeover_active && actual == PrivacyScreenMode::MonitorPowerOff {
            c.confirm_resource_recovered(PrivacyResource::CursorHidden);
            c.confirm_resource_recovered(PrivacyResource::CursorWatchdog);
        } else {
            c.confirm_resource_recovered(PrivacyResource::PhysicalDisplayTakeover);
            c.confirm_resource_recovered(PrivacyResource::VirtualDisplaySlot);
            c.confirm_resource_recovered(PrivacyResource::CcdWatchdog);
        }
    });

    if let Some(ticket) = ticket {
        if ticket.is_compensating() {
            ticket.record_outcome(actual != PrivacyScreenMode::Off);
        } else if !ticket.try_commit_effect(actual != PrivacyScreenMode::Off) {
            if prior_mode != PrivacyScreenMode::Off {
                rollback_active_mode_on_gui_thread(
                    curtain_hwnds,
                    pending_reclaim,
                    token,
                    prior_mode,
                    &previously_active,
                )?;
            } else {
                let release = apply_true_power_off_or_cursor_fallback(PrivacyScreenMode::Off);
                if let Err(release_err) = release {
                    let reason = format!(
                        "The ticket expired before the security command was committed and rolling back the screen-off resources failed: {release_err}"
                    );
                    with_lifecycle(|c| {
                        let _ = c.complete(token, Err(reason.clone()), Instant::now());
                    });
                    return Err(gui_err(reason));
                }
                ACTIVE_MODE_TAG.store(encode_mode_tag(prior_mode), Ordering::Release);
                return Err(rollback_new_curtain_windows_after_stale_ticket(
                    curtain_hwnds,
                    pending_reclaim,
                    token,
                    &previously_active,
                    "The ticket expired before the security command was committed",
                ));
            }
            return Err(gui_err(
                "The ticket expired before the security command was committed; the original Windows privacy mode was rolled back locally",
            ));
        }
    }
    Ok(PrivacyApplyOutcome {
        effective: actual,
        recovery_pending: with_lifecycle(|c| c.recovery_pending()),
    })
}

fn compensate_off_on_gui_thread(
    _hinstance: HINSTANCE,
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
    token: PrivacyTransitionToken,
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) {
    if let Some(ticket) = ticket {
        if let Err(err) = ticket.check() {
            warn!(
                "The compensating close ticket is stale; refusing side effects from an old generation: {err}"
            );
            return;
        }
    } else if !with_lifecycle(|c| {
        c.generation() == token.generation && c.target() == PrivacyScreenMode::Off
    }) {
        warn!(
            "The internal compensating close expired or a newer privacy generation took over; skipping old cleanup"
        );
        return;
    }
    let now = Instant::now();
    let result = teardown_and_confirm_on_gui_thread(curtain_hwnds, pending_reclaim, token, now);
    match result {
        Ok(()) => {
            if let Some(ticket) = ticket {
                ticket.record_outcome(false);
            }
        }
        Err(err) => {
            warn!(
                "The compensating privacy close was not fully confirmed; it stays pending and will be retried: {err}"
            );
        }
    }
    with_lifecycle(publish_active_mode);
}

fn recover_privacy_resources_on_gui_thread(
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
) -> Result<(), InfraError> {
    let now = Instant::now();
    let token = with_lifecycle(|c| {
        if c.target() != PrivacyScreenMode::Off {
            c.force_target_off("Restore patrol forced the target to Off", now)
        } else {
            PrivacyTransitionToken {
                generation: c.generation(),
                requested: PrivacyScreenMode::Off,
            }
        }
    });
    let result = teardown_and_confirm_on_gui_thread(curtain_hwnds, pending_reclaim, token, now);
    let resolved = with_lifecycle(|c| {
        publish_active_mode(c);
        c.phase() == PrivacyLifecyclePhase::Off
    });
    if result.is_ok() || resolved {
        crate::platform::privacy_lifecycle::notify_privacy_state_push_callbacks();
    }
    result
}

fn teardown_and_confirm_on_gui_thread(
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
    _token: PrivacyTransitionToken,
    now: Instant,
) -> Result<(), InfraError> {
    let mut failures = Vec::new();
    with_lifecycle(|c| c.begin_all_recovery());
    let windows_res = destroy_all_curtain_windows(curtain_hwnds, pending_reclaim);
    if windows_res.is_ok() {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CurtainWindows));
        clear_curtain_artwork_cache();
        sync_tls_curtains(&[]);
    } else if let Err(err) = &windows_res {
        failures.push(err.to_string());
    }

    let report = release_true_power_off_and_cursor_detailed();
    let physical_confirmed = report.physical_display.is_confirmed();
    if report.takeover_released.is_ok() {
        with_lifecycle(|c| {
            c.confirm_resource_recovered(PrivacyResource::VirtualDisplaySlot);
            if physical_confirmed {
                c.confirm_resource_recovered(PrivacyResource::PhysicalDisplayTakeover);
            }
        });
    }
    if report.cursor_restored.is_ok() {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CursorHidden));
    }
    if physical_confirmed && report.ccd_watchdog_disarmed {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CcdWatchdog));
    }
    if report.cursor_watchdog_disarmed {
        with_lifecycle(|c| c.confirm_resource_recovered(PrivacyResource::CursorWatchdog));
    }
    if let Err(err) = report.combined() {
        failures.push(err.to_string());
    }

    let result = if failures.is_empty() {
        Ok(())
    } else {
        Err(gui_err(failures.join("; ")))
    };
    let phase = with_lifecycle(|c| {
        let outcome = match &result {
            Ok(()) => Ok(()),
            Err(err) => Err(err.to_string()),
        };
        c.note_recovery_attempt(outcome, now)
    });
    with_lifecycle(publish_active_mode);
    if phase == PrivacyLifecyclePhase::Off {
        Ok(())
    } else {
        result
    }
}

fn destroy_all_curtain_windows(
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
) -> Result<(), InfraError> {
    let mut failures = Vec::new();
    if let Err(err) = destroy_curtain_windows(curtain_hwnds) {
        failures.push(err.to_string());
    }
    let mut pending = std::mem::take(pending_reclaim);
    if let Err(err) = destroy_curtain_windows(&mut pending) {
        failures.push(err.to_string());
    }
    if !pending.is_empty() {
        pending_reclaim.extend(pending);
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(gui_err(failures.join("; ")))
    }
}

fn reclaim_pending_windows(curtain_hwnds: &[HWND], pending_reclaim: &mut Vec<HWND>) {
    let mut pending = std::mem::take(pending_reclaim);
    match destroy_curtain_windows(&mut pending) {
        Ok(()) => {
            if pending.is_empty() && curtain_hwnds.is_empty() {
                with_lifecycle(|c| {
                    c.confirm_resource_recovered(PrivacyResource::CurtainWindows);
                    publish_active_mode(c);
                });
            }
        }
        Err(err) => {
            warn!("Failed to reclaim an old privacy cover handle; kept for the next retry: {err}");
            pending_reclaim.extend(pending);
        }
    }
}

fn try_rebuild_curtain_windows(
    hinstance: HINSTANCE,
    curtain_hwnds: &mut Vec<HWND>,
    pending_reclaim: &mut Vec<HWND>,
) -> bool {
    let mut new_hwnds = match spawn_curtain_windows_for_all_monitors(hinstance, pending_reclaim) {
        Ok(hwnds) => hwnds,
        Err(err) => {
            warn!(
                "Failed to create a new privacy cover after a display change; keeping the old one and retrying: {err}"
            );
            return false;
        }
    };
    let old = std::mem::take(curtain_hwnds);
    let mut failed = Vec::new();
    for hwnd in old {
        if hwnd.is_invalid() {
            continue;
        }
        if unsafe { DestroyWindow(hwnd) }.is_err() {
            failed.push(hwnd);
        }
    }
    if !failed.is_empty() {
        warn!(
            "Failed to destroy {} old privacy cover windows; kept in a separate set for retry",
            failed.len()
        );
        pending_reclaim.extend(failed);
    }
    *curtain_hwnds = std::mem::take(&mut new_hwnds);
    sync_tls_curtains(curtain_hwnds);
    true
}
