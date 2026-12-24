//! @author kongweiguang

#[path = "session_bridge_commands.rs"]
mod commands;
#[path = "session_bridge_ext.rs"]
mod ext;
#[path = "session_bridge_hook_policy.rs"]
mod hook_policy;
#[path = "mouse_coalescer.rs"]
pub mod mouse_coalescer;
#[path = "session_bridge_native_cursor.rs"]
mod native_cursor;
#[path = "session_bridge_os.rs"]
mod os_state;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crossbeam_channel::Sender;
use ghostdesk_application::{ControlMessage, ReliableInputEvent};
use ghostdesk_domain::AccessMode;
use ghostdesk_ui::{SystemControlAck, UiAppBridge};
use tokio::sync::mpsc;
use tracing::warn;

pub use mouse_coalescer::{CoalescedMouseEvent, MouseMoveCoalescer};
use os_state::control_message_to_system_kind;
pub use os_state::{
    hidden_cursor_owner_count, is_gui_thread, is_real_gui_thread,
    last_native_cursor_visibility_result, native_hide_failed, native_hide_supported,
    next_native_cursor_visibility_sequence, query_local_wheel_system_scroll_scale,
    record_gui_thread, record_native_cursor_visibility_result, run_macos_cursor_depth_op,
    run_show_cursor_visibility_op, sync_system_cursor_visibility,
};

pub use hook_policy::HookModifierPolicySnapshot;
use hook_policy::session_modifier_policy;
pub use native_cursor::{
    DEFAULT_MAX_NATIVE_RESTORE_RETRY_TICKS, NativeCursorRestoreRuntime,
    NativeCursorVisibilityState, NativeRestoreRetrySlotGuard, RestoreRetryStep,
    SharedNativeCursorRestoreCoordinator,
};
use native_cursor::{DEFAULT_NATIVE_RESTORE_RETRY_INTERVAL, run_native_restore_retry_task};

use crate::{
    port_forward_runtime::PortForwardRuntime,
    runtime::WindowCommand,
    transfer_manager::TransferManager,
    viewer_session::LiveViewerSession,
    win_cursor_lock::{PointerLockHandle, new_pointer_lock_handle_with_callback},
    win_key_hook::{
        HookLocalAction, KeyboardCaptureMode, KeyboardHookHandle, prepare_hook_event_for_policy,
        register_keyboard_capture_hook,
    },
    win_taskbar_identity::{
        assign_session_window_taskbar_identity, clear_session_window_taskbar_identity,
    },
    win_window_ops::{SessionWindowTarget, clear_saved_mini_window_rect},
};

const RELIABLE_INPUT_QUEUE_CAPACITY: usize = 512;

type CursorRuntimeOverride = (
    Arc<dyn NativeCursorRestoreRuntime>,
    Arc<SharedNativeCursorRestoreCoordinator>,
);

struct ProductionCursorBinding {
    window_cmd_tx: Option<Sender<WindowCommand>>,
    runtime: tokio::runtime::Handle,
}

static PRODUCTION_CURSOR_BINDING: Mutex<Option<ProductionCursorBinding>> = Mutex::new(None);

fn register_production_cursor_binding(
    window_cmd_tx: &Option<Sender<WindowCommand>>,
    runtime: &tokio::runtime::Handle,
) {
    let mut slot = PRODUCTION_CURSOR_BINDING
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    match slot.as_mut() {
        Some(binding) if window_cmd_tx.is_some() => {
            binding.window_cmd_tx = window_cmd_tx.clone();
            binding.runtime = runtime.clone();
        }
        Some(_) => {}
        None => {
            *slot = Some(ProductionCursorBinding {
                window_cmd_tx: window_cmd_tx.clone(),
                runtime: runtime.clone(),
            });
        }
    }
}

static SHARED_NATIVE_CURSOR_RESTORE_COORDINATOR: OnceLock<
    Arc<SharedNativeCursorRestoreCoordinator>,
> = OnceLock::new();

fn shared_native_cursor_restore_coordinator() -> Arc<SharedNativeCursorRestoreCoordinator> {
    Arc::clone(SHARED_NATIVE_CURSOR_RESTORE_COORDINATOR.get_or_init(|| {
        SharedNativeCursorRestoreCoordinator::new(Arc::new(ProductionNativeCursorRuntime))
    }))
}

struct ProductionNativeCursorRuntime;

impl NativeCursorRestoreRuntime for ProductionNativeCursorRuntime {
    fn is_direct_thread(&self) -> bool {
        os_state::is_gui_thread()
    }

    fn increment_owners(&self) -> usize {
        os_state::HIDDEN_CURSOR_OWNERS.fetch_add(1, Ordering::AcqRel)
    }

    fn decrement_owners(&self) -> usize {
        os_state::decrement_hidden_cursor_owners()
    }

    fn owner_count(&self) -> usize {
        os_state::hidden_cursor_owner_count()
    }

    fn hide_failed(&self) -> bool {
        os_state::native_hide_failed()
    }

    fn execute_sync_direct(&self) -> bool {
        os_state::sync_system_cursor_visibility()
    }

    fn dispatch_gui_sync(&self) -> bool {
        let tx = PRODUCTION_CURSOR_BINDING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|binding| binding.window_cmd_tx.clone());
        let Some(tx) = tx else {
            return false;
        };
        tx.send(WindowCommand::SyncSystemCursorVisibility).is_ok()
    }

    fn last_result(&self) -> Option<(bool, bool, u64)> {
        os_state::last_native_cursor_visibility_result()
    }

    fn next_sequence(&self) -> u64 {
        os_state::next_native_cursor_visibility_sequence()
    }

    fn spawn_restore_retry(
        &self,
        coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
        generation: u64,
        cancel: tokio_util::sync::CancellationToken,
        min_result_seq: u64,
    ) {
        let runtime = PRODUCTION_CURSOR_BINDING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|binding| binding.runtime.clone());
        let Some(runtime) = runtime else {
            return;
        };
        runtime.spawn(async move {
            run_native_restore_retry_task(
                coordinator,
                generation,
                cancel,
                min_result_seq,
                DEFAULT_NATIVE_RESTORE_RETRY_INTERVAL,
            )
            .await;
        });
    }
}

#[derive(Debug, Default)]
pub struct ReliableInputSequenceGate {
    epoch: AtomicU64,
    barrier_pending: AtomicBool,
}

impl ReliableInputSequenceGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn mark_overflow(&self) -> u64 {
        self.barrier_pending.store(true, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn take_barrier(&self) -> Option<u64> {
        self.barrier_pending
            .swap(false, Ordering::AcqRel)
            .then(|| self.epoch.load(Ordering::Acquire))
    }

    pub fn is_stale(&self, item_epoch: u64) -> bool {
        item_epoch < self.snapshot_epoch()
    }

    pub fn barrier_pending(&self) -> bool {
        self.barrier_pending.load(Ordering::Acquire)
    }
}

pub(super) enum ReliableInputQueueItem {
    Input {
        event: ReliableInputEvent,
        epoch: u64,
        pre_paste: bool,
    },
    ReleaseAllModifiers {
        epoch: u64,
    },
}

impl ReliableInputQueueItem {
    fn epoch(&self) -> u64 {
        match self {
            Self::Input { epoch, .. } | Self::ReleaseAllModifiers { epoch } => *epoch,
        }
    }
}

pub struct DesktopSessionBridge {
    pub(crate) session: Arc<LiveViewerSession>,
    pub(crate) secondary_display_id: Option<u16>,
    pub(crate) window_cmd_tx: Option<Sender<WindowCommand>>,
    pub(crate) transfer_manager: Option<Arc<TransferManager>>,
    pub(super) port_forward_runtime: Option<Arc<PortForwardRuntime>>,
    pub(super) ui_bridge: Option<Arc<dyn UiAppBridge>>,
    pub(super) window_target: Mutex<Option<SessionWindowTarget>>,
    pub(super) reliable_input_tx: mpsc::Sender<ReliableInputQueueItem>,
    pub(super) input_sequence: Arc<ReliableInputSequenceGate>,
    pub(super) mouse_coalescer: Arc<MouseMoveCoalescer>,
    pub(super) pending_release_all: Arc<AtomicBool>,
    pub(super) pending_pre_paste: AtomicBool,
    pub(super) hook_generation: AtomicU64,
    pub(super) hook_modifier_policy: Arc<HookModifierPolicySnapshot>,
    pub(super) wheel_system_scroll_scale: ghostdesk_ui::WheelSystemScrollScale,
    pub(super) keyboard_hook: KeyboardHookHandle,
    pub(super) pointer_lock: PointerLockHandle,
    pub(super) native_cursor_visibility: Arc<NativeCursorVisibilityState>,
    pub(super) local_display_probed: AtomicBool,
    pub(super) last_seen_ack_seq: AtomicU64,
    pub(super) last_seen_tracked_ack_seq: AtomicU64,
    pub(super) last_seen_security_feedback_seq: AtomicU64,
    pub(super) reconnect_error: Arc<Mutex<Option<String>>>,
}

impl DesktopSessionBridge {
    pub fn new(session: Arc<LiveViewerSession>) -> Arc<Self> {
        Self::build(session, None, None, None, None, None)
    }

    pub fn with_desktop_hooks(
        session: Arc<LiveViewerSession>,
        window_cmd_tx: Sender<WindowCommand>,
        transfer_manager: Arc<TransferManager>,
    ) -> Arc<Self> {
        Self::build(
            session,
            None,
            Some(window_cmd_tx),
            Some(transfer_manager),
            None,
            None,
        )
    }

    #[doc(hidden)]
    pub fn with_desktop_hooks_and_cursor_runtime_for_test(
        session: Arc<LiveViewerSession>,
        window_cmd_tx: Sender<WindowCommand>,
        transfer_manager: Arc<TransferManager>,
        runtime: Arc<dyn NativeCursorRestoreRuntime>,
        coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
    ) -> Arc<Self> {
        Self::build_with_cursor_runtime(
            session,
            None,
            Some(window_cmd_tx),
            Some(transfer_manager),
            None,
            None,
            Some((runtime, coordinator)),
        )
    }

    pub fn with_desktop_hooks_for_display(
        session: Arc<LiveViewerSession>,
        secondary_display_id: Option<u16>,
        window_cmd_tx: Sender<WindowCommand>,
        transfer_manager: Arc<TransferManager>,
        port_forward_runtime: Arc<PortForwardRuntime>,
    ) -> Arc<Self> {
        Self::build(
            session,
            secondary_display_id,
            Some(window_cmd_tx),
            Some(transfer_manager),
            Some(port_forward_runtime),
            None,
        )
    }

    pub fn with_desktop_hooks_and_ui_for_display(
        session: Arc<LiveViewerSession>,
        secondary_display_id: Option<u16>,
        window_cmd_tx: Sender<WindowCommand>,
        transfer_manager: Arc<TransferManager>,
        port_forward_runtime: Arc<PortForwardRuntime>,
        ui_bridge: Arc<dyn UiAppBridge>,
    ) -> Arc<Self> {
        Self::build(
            session,
            secondary_display_id,
            Some(window_cmd_tx),
            Some(transfer_manager),
            Some(port_forward_runtime),
            Some(ui_bridge),
        )
    }

    pub fn attach_window_on_gui_thread(&self, target: SessionWindowTarget) {
        self.pointer_lock.attach_window_on_gui_thread(&target);
        if target.win32_hwnd.is_some()
            && let Err(err) = assign_session_window_taskbar_identity(&target)
        {
            warn!(
                "Failed to set the unified taskbar group AppUserModelID for the remote control session window: {err}"
            );
        }
        self.hook_generation.fetch_add(1, Ordering::AcqRel);
        *self.window_target.lock().unwrap_or_else(|p| p.into_inner()) = Some(target);
    }

    fn build(
        session: Arc<LiveViewerSession>,
        secondary_display_id: Option<u16>,
        window_cmd_tx: Option<Sender<WindowCommand>>,
        transfer_manager: Option<Arc<TransferManager>>,
        port_forward_runtime: Option<Arc<PortForwardRuntime>>,
        ui_bridge: Option<Arc<dyn UiAppBridge>>,
    ) -> Arc<Self> {
        Self::build_with_cursor_runtime(
            session,
            secondary_display_id,
            window_cmd_tx,
            transfer_manager,
            port_forward_runtime,
            ui_bridge,
            None,
        )
    }

    fn build_with_cursor_runtime(
        session: Arc<LiveViewerSession>,
        secondary_display_id: Option<u16>,
        window_cmd_tx: Option<Sender<WindowCommand>>,
        transfer_manager: Option<Arc<TransferManager>>,
        port_forward_runtime: Option<Arc<PortForwardRuntime>>,
        ui_bridge: Option<Arc<dyn UiAppBridge>>,
        cursor_runtime: Option<CursorRuntimeOverride>,
    ) -> Arc<Self> {
        let (tx, mut rx) = mpsc::channel::<ReliableInputQueueItem>(RELIABLE_INPUT_QUEUE_CAPACITY);
        let pending_release_all = Arc::new(AtomicBool::new(false));
        let input_sequence = Arc::new(ReliableInputSequenceGate::new());
        let bridge_slot: Arc<OnceLock<Weak<DesktopSessionBridge>>> = Arc::new(OnceLock::new());
        let orch = Arc::clone(&session.orchestrator);
        let release_flag = Arc::clone(&pending_release_all);
        let sequence_for_pump = Arc::clone(&input_sequence);
        let bridge_slot_for_pump = Arc::clone(&bridge_slot);
        session.runtime.spawn(async move {
            let mut deferred: VecDeque<ReliableInputQueueItem> = VecDeque::new();
            loop {
                let item = match deferred.pop_front() {
                    Some(item) => item,
                    None => match rx.recv().await {
                        Some(item) => item,
                        None => break,
                    },
                };
                let latest = sequence_for_pump.snapshot_epoch();
                let barrier = sequence_for_pump.take_barrier();
                if barrier.is_some() || item.epoch() < latest {
                    while let Ok(next) = rx.try_recv() {
                        if next.epoch() >= latest {
                            deferred.push_back(next);
                        }
                    }
                    let _ = orch.release_all_modifiers().await;
                    release_flag.store(false, Ordering::Release);
                    if item.epoch() < latest {
                        continue;
                    }
                }
                if item.epoch() < sequence_for_pump.snapshot_epoch() {
                    continue;
                }
                match item {
                    ReliableInputQueueItem::Input {
                        event, pre_paste, ..
                    } => {
                        if pre_paste
                            && let Some(bridge) = bridge_slot_for_pump.get().and_then(Weak::upgrade)
                        {
                            bridge.paste_sync_now().await;
                        }
                        if let Err(err) = orch.send_reliable_input(event).await {
                            warn!(
                                "The serial FIFO pump failed to send a reliable input event: {err}"
                            );
                        }
                    }
                    ReliableInputQueueItem::ReleaseAllModifiers { .. } => {
                        release_flag.store(false, Ordering::Release);
                        let _ = orch.release_all_modifiers().await;
                    }
                }
                if release_flag.swap(false, Ordering::AcqRel) {
                    let _ = orch.release_all_modifiers().await;
                }
            }
            if sequence_for_pump.barrier_pending() || release_flag.swap(false, Ordering::AcqRel) {
                let _ = orch.release_all_modifiers().await;
            }
        });

        let mouse_coalescer = Arc::new(MouseMoveCoalescer::new());
        let coalescer_for_pump = Arc::clone(&mouse_coalescer);
        let mouse_orch = Arc::clone(&session.orchestrator);
        session.runtime.spawn(async move {
            while let Some(item) = coalescer_for_pump.recv().await {
                match item {
                    CoalescedMouseEvent::Absolute {
                        display_id,
                        x_norm,
                        y_norm,
                    } => {
                        let _ = mouse_orch.send_mouse_move(display_id, x_norm, y_norm).await;
                    }
                    CoalescedMouseEvent::Relative { dx, dy } => {
                        let _ = mouse_orch.send_mouse_relative(dx, dy).await;
                    }
                }
            }
        });

        let hook_input_tx = tx.clone();
        let sess_for_hook = Arc::clone(&session);
        let sequence_for_hook = Arc::clone(&input_sequence);
        let hook_modifier_policy = Arc::new(HookModifierPolicySnapshot::new(
            session_modifier_policy(&session),
        ));
        let policy_for_hook = Arc::clone(&hook_modifier_policy);
        let hook_sender: Arc<dyn Fn(ReliableInputEvent) + Send + Sync> = Arc::new(move |ev| {
            sess_for_hook.record_user_interaction();
            let (event, pre_paste) = prepare_hook_event_for_policy(ev, policy_for_hook.load());
            let mut item = ReliableInputQueueItem::Input {
                pre_paste,
                event,
                epoch: sequence_for_hook.snapshot_epoch(),
            };
            let mut attempts = 0;
            loop {
                match hook_input_tx.try_send(item) {
                    Ok(()) => break,
                    Err(mpsc::error::TrySendError::Full(returned)) => {
                        let epoch = sequence_for_hook.mark_overflow();
                        item = match returned {
                            ReliableInputQueueItem::Input {
                                event, pre_paste, ..
                            } => ReliableInputQueueItem::Input {
                                event,
                                pre_paste,
                                epoch,
                            },
                            other => other,
                        };
                        attempts += 1;
                        if attempts > 1 {
                            break;
                        }
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
        });
        let hook_window_tx = window_cmd_tx.clone();
        let hook_session_id = session.session_id();
        let hook_local_action: Arc<dyn Fn(HookLocalAction) + Send + Sync> =
            Arc::new(move |action| {
                let Some(tx) = &hook_window_tx else {
                    return;
                };
                let action = match action {
                    HookLocalAction::LocalShortcut(action) => action,
                    HookLocalAction::ToggleAppMenu
                    | HookLocalAction::DetachWindow
                    | HookLocalAction::ToggleAppFullscreen => return,
                };
                let _ = tx.send(WindowCommand::SessionLocalShortcut {
                    session_id: hook_session_id,
                    secondary_display_id,
                    action,
                });
            });
        let keyboard_hook = register_keyboard_capture_hook(
            session.session_id(),
            KeyboardCaptureMode::Desktop,
            hook_sender,
            hook_local_action,
        );

        let raw_mouse_coalescer = Arc::clone(&mouse_coalescer);
        let sess_for_raw = Arc::clone(&session);
        let pointer_lock = new_pointer_lock_handle_with_callback(Arc::new(move |dx, dy| {
            if sess_for_raw.snapshot().access_mode != AccessMode::FullControl {
                return;
            }
            sess_for_raw.record_user_interaction();
            raw_mouse_coalescer.push_relative(dx, dy);
        }));

        let initial_ack_seq = session.latest_system_control_ack_seq();
        let initial_security_feedback_seq = session.latest_security_feedback_seq();
        let native_cursor_visibility = match cursor_runtime {
            Some((runtime, coordinator)) => {
                NativeCursorVisibilityState::with_coordinator(runtime, coordinator)
            }
            None => {
                register_production_cursor_binding(&window_cmd_tx, &session.runtime);
                NativeCursorVisibilityState::with_coordinator(
                    Arc::new(ProductionNativeCursorRuntime),
                    shared_native_cursor_restore_coordinator(),
                )
            }
        };
        let wheel_system_scroll_scale = query_local_wheel_system_scroll_scale();
        let bridge = Arc::new(Self {
            session,
            secondary_display_id,
            window_cmd_tx,
            transfer_manager,
            port_forward_runtime,
            ui_bridge,
            window_target: Mutex::new(None),
            reliable_input_tx: tx,
            input_sequence,
            mouse_coalescer,
            pending_release_all,
            pending_pre_paste: AtomicBool::new(false),
            hook_generation: AtomicU64::new(1),
            hook_modifier_policy,
            wheel_system_scroll_scale,
            keyboard_hook,
            pointer_lock,
            native_cursor_visibility,
            local_display_probed: AtomicBool::new(false),
            last_seen_ack_seq: AtomicU64::new(initial_ack_seq),
            last_seen_tracked_ack_seq: AtomicU64::new(initial_ack_seq),
            last_seen_security_feedback_seq: AtomicU64::new(initial_security_feedback_seq),
            reconnect_error: Arc::new(Mutex::new(None)),
        });
        let _ = bridge_slot.set(Arc::downgrade(&bridge));
        bridge
    }

    pub fn is_local_cursor_hidden(&self) -> bool {
        self.native_cursor_visibility.is_local_cursor_hidden()
    }

    pub(super) fn enqueue_reliable_input(
        &self,
        event: ReliableInputEvent,
        pre_paste: bool,
    ) -> Result<(), String> {
        let mut item = ReliableInputQueueItem::Input {
            event,
            epoch: self.input_sequence.snapshot_epoch(),
            pre_paste,
        };
        for attempt in 0..2 {
            match self.reliable_input_tx.try_send(item) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    let epoch = self.input_sequence.mark_overflow();
                    item = match returned {
                        ReliableInputQueueItem::Input {
                            event, pre_paste, ..
                        } => ReliableInputQueueItem::Input {
                            event,
                            pre_paste,
                            epoch,
                        },
                        other => other,
                    };
                    if attempt == 1 {
                        return Err(
                            "The reliable input send queue is full or the session is closed"
                                .to_owned(),
                        );
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return Err(
                        "The reliable input send queue is full or the session is closed".to_owned(),
                    );
                }
            }
        }
        Err("The reliable input send queue is full or the session is closed".to_owned())
    }

    pub(super) fn spawn_control(
        &self,
        message: ControlMessage,
        label: &'static str,
    ) -> Result<(), String> {
        let transport = self
            .session
            .active_transport()
            .ok_or_else(|| "The current session is not connected yet".to_owned())?;
        let ack_kind = control_message_to_system_kind(&message);
        let tracked_failure = match &message {
            ControlMessage::TrackedSetPrivacyMode { request_seq, .. } => Some((
                ghostdesk_application::SystemControlKind::PrivacyScreen,
                *request_seq,
            )),
            ControlMessage::TrackedLockRemoteInput { request_seq, .. } => Some((
                ghostdesk_application::SystemControlKind::LockRemoteInput,
                *request_seq,
            )),
            _ => None,
        };
        let session = Arc::clone(&self.session);
        self.session.runtime.spawn(async move {
            if let Err(err) = transport.send_control(&message).await {
                warn!(
                    action = label,
                    "Failed to send the session control message: {err}"
                );
                if let Some((action, request_seq)) = tracked_failure {
                    session.push_local_tracked_send_failure(action, request_seq, &err.to_string());
                } else if let Some(action) = ack_kind {
                    session.push_system_control_ack(SystemControlAck {
                        action,
                        accepted: false,
                        detail: Some(format!("Failed to send the command: {err}")),
                    });
                }
            }
        });
        Ok(())
    }
}

impl Drop for DesktopSessionBridge {
    fn drop(&mut self) {
        self.pointer_lock.set_active(false);
        self.mouse_coalescer.close();
        self.keyboard_hook.update_state(false, false);
        if let Some(ref target) = *self.window_target.lock().unwrap_or_else(|p| p.into_inner()) {
            clear_session_window_taskbar_identity(target);
            clear_saved_mini_window_rect(target);
        }
        self.native_cursor_visibility
            .release_hidden_cursor_owner_on_drop();
    }
}
