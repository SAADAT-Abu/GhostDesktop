//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use ghostdesk_domain::SessionId;
use ghostdesk_protocol::{KeyState, ModifierFlags, ReliableInputEvent};
use ghostdesk_ui::app_window::StandaloneCapturePolicy;

#[path = "win_key_hook_capture.rs"]
mod capture;

pub use capture::{
    HookCaptureDecision, HookCaptureState, HookKeyDelivery, HookKeyRoute, HookLocalAction,
    KeyboardCaptureMode, KeyboardCaptureTarget, classify_captured_key, is_modifier_hid,
    is_paste_forward_event, is_paste_forward_event_for_policy, is_paste_key_hid, is_win_modifier,
    modifier_flags_from_phys, normalize_hook_scancode, prepare_hook_event_for_policy,
    remap_hook_event_for_policy, vk_code_to_hid_usage,
};

type InputSender = Arc<dyn Fn(ReliableInputEvent) + Send + Sync>;

type LocalActionHandler = Arc<dyn Fn(HookLocalAction) + Send + Sync>;

struct HookSessionEntry {
    target: KeyboardCaptureTarget,
    send_input: InputSender,
    local_action: LocalActionHandler,
}

struct HookRegistry {
    sessions: HashMap<u64, HookSessionEntry>,
    capture: HookCaptureState,
}

static NEXT_HOOK_REGISTRATION_ID: AtomicU64 = AtomicU64::new(1);

static REGISTRY: OnceLock<Mutex<HookRegistry>> = OnceLock::new();
static ANY_ACTIVE_CAPTURE: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_HOOK_STATE: AtomicBool = AtomicBool::new(false);

fn registry() -> &'static Mutex<HookRegistry> {
    REGISTRY.get_or_init(|| {
        Mutex::new(HookRegistry {
            sessions: HashMap::new(),
            capture: HookCaptureState::default(),
        })
    })
}

fn refresh_active_flag(reg: &HookRegistry) {
    let any_active = reg.sessions.values().any(|entry| entry.target.enabled);
    ANY_ACTIVE_CAPTURE.store(any_active, Ordering::Release);
}

fn refresh_pending_flag(reg: &HookRegistry) {
    HAS_PENDING_HOOK_STATE.store(reg.capture.has_pending_hook_state(), Ordering::Release);
}

pub fn hook_processing_required() -> bool {
    ANY_ACTIVE_CAPTURE.load(Ordering::Acquire) || HAS_PENDING_HOOK_STATE.load(Ordering::Acquire)
}

struct PendingHookDispatch {
    events: Vec<(InputSender, ReliableInputEvent)>,
    local_action: Option<(LocalActionHandler, HookLocalAction)>,
}

impl PendingHookDispatch {
    fn from_deliveries(
        reg: &HookRegistry,
        deliveries: &[HookKeyDelivery],
        local_action_owner: Option<u64>,
        local_action: Option<HookLocalAction>,
    ) -> Self {
        let mut events = Vec::with_capacity(deliveries.len());
        for delivery in deliveries {
            if let Some(entry) = reg.sessions.get(&delivery.owner) {
                events.push((Arc::clone(&entry.send_input), delivery.event.clone()));
            }
        }
        let local_action = local_action.and_then(|action| {
            local_action_owner
                .and_then(|owner| reg.sessions.get(&owner))
                .map(|entry| (Arc::clone(&entry.local_action), action))
        });
        Self {
            events,
            local_action,
        }
    }

    fn dispatch(self) {
        for (sender, event) in self.events {
            sender(event);
        }
        if let Some((handler, action)) = self.local_action {
            handler(action);
        }
    }
}

pub fn route_physical_key(
    vk_code: u32,
    scan_code: u32,
    extended: bool,
    is_key_down: bool,
    phys: HookPhysicalModifiers,
    foreground_hwnd: Option<isize>,
) -> Option<bool> {
    let mut reg = lock_registry_bounded()?;
    let target = foreground_hwnd.and_then(|hwnd| {
        reg.sessions
            .values()
            .find(|entry| entry.target.matches_foreground(hwnd))
            .map(|entry| entry.target)
    });
    let route = reg.capture.route(
        target.as_ref(),
        vk_code,
        scan_code,
        extended,
        is_key_down,
        phys,
    );
    refresh_pending_flag(&reg);
    if !route.suppress_local && route.deliveries.is_empty() && route.local_action.is_none() {
        return None;
    }
    let dispatch = PendingHookDispatch::from_deliveries(
        &reg,
        &route.deliveries,
        route.local_action_owner,
        route.local_action,
    );
    let suppress_local = route.suppress_local;
    drop(reg);
    dispatch.dispatch();
    Some(suppress_local)
}

fn lock_registry_bounded() -> Option<std::sync::MutexGuard<'static, HookRegistry>> {
    const SPIN_ATTEMPTS: u32 = 64;
    for attempt in 0..SPIN_ATTEMPTS {
        if let Ok(guard) = registry().try_lock() {
            return Some(guard);
        }
        if attempt % 8 == 7 {
            std::thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
    registry().lock().ok()
}

pub fn build_non_modifier_release_events(
    intercepted_down: &[(u32, u16)],
) -> Vec<ReliableInputEvent> {
    intercepted_down
        .iter()
        .copied()
        .filter(|&(_vk_code, hid_usage)| !(0xE0..=0xE7).contains(&hid_usage))
        .map(|(_vk_code, hid_usage)| ReliableInputEvent::Key {
            scancode: 0,
            hid_usage: Some(hid_usage),
            state: KeyState::Released,
            modifiers: ModifierFlags::default(),
        })
        .collect()
}

pub struct KeyboardHookHandle {
    registration_id: u64,
}

impl KeyboardHookHandle {
    pub fn update_state(&self, canvas_active: bool, capture_system_combos: bool) {
        let policy = if canvas_active {
            StandaloneCapturePolicy::Active
        } else {
            StandaloneCapturePolicy::Inactive
        };
        self.update_target_internal(None, None, None, policy, capture_system_combos);
    }

    pub fn update_capture_target(
        &self,
        foreground_hwnd: isize,
        mode: KeyboardCaptureMode,
        generation: u64,
        canvas_active: bool,
        capture_system_combos: bool,
    ) {
        let policy = if canvas_active {
            StandaloneCapturePolicy::Active
        } else {
            StandaloneCapturePolicy::Inactive
        };
        self.update_target_internal(
            Some(foreground_hwnd),
            Some(mode),
            Some(generation),
            policy,
            capture_system_combos,
        );
    }

    pub fn update_capture_policy(
        &self,
        foreground_hwnd: isize,
        mode: KeyboardCaptureMode,
        generation: u64,
        policy: StandaloneCapturePolicy,
        capture_system_combos: bool,
    ) {
        self.update_target_internal(
            Some(foreground_hwnd),
            Some(mode),
            Some(generation),
            policy,
            capture_system_combos,
        );
    }

    fn update_target_internal(
        &self,
        foreground_hwnd: Option<isize>,
        mode: Option<KeyboardCaptureMode>,
        generation: Option<u64>,
        policy: StandaloneCapturePolicy,
        capture_system_combos: bool,
    ) {
        let mut pending: Vec<PendingHookDispatch> = Vec::new();
        if let Ok(mut reg) = registry().lock() {
            let canvas_active = policy == StandaloneCapturePolicy::Active;
            if canvas_active {
                let drained = reg.capture.release_owners_except(self.registration_id);
                if !drained.is_empty() {
                    pending.push(PendingHookDispatch::from_deliveries(
                        &reg, &drained, None, None,
                    ));
                }
            }
            let release_self = if let Some(entry) = reg.sessions.get_mut(&self.registration_id) {
                if let Some(hwnd) = foreground_hwnd {
                    entry.target.foreground_hwnd = hwnd;
                }
                if let Some(mode) = mode {
                    entry.target.mode = mode;
                }
                if let Some(generation) = generation {
                    entry.target.generation = generation;
                }
                let was_enabled = entry.target.enabled;
                entry.target.enabled = canvas_active;
                entry.target.capture_system_combos = capture_system_combos;
                policy == StandaloneCapturePolicy::Inactive && was_enabled
            } else {
                false
            };
            if policy == StandaloneCapturePolicy::Inactive
                && (release_self || reg.capture.has_owned_for(self.registration_id))
            {
                let drained = reg.capture.release_owner(self.registration_id);
                if !drained.is_empty() {
                    pending.push(PendingHookDispatch::from_deliveries(
                        &reg, &drained, None, None,
                    ));
                }
            }
            refresh_active_flag(&reg);
            refresh_pending_flag(&reg);
        }
        for dispatch in pending {
            dispatch.dispatch();
        }
    }
}

impl Drop for KeyboardHookHandle {
    fn drop(&mut self) {
        let mut pending: Vec<PendingHookDispatch> = Vec::new();
        if let Ok(mut reg) = registry().lock() {
            let drained = reg.capture.release_owner(self.registration_id);
            if !drained.is_empty() {
                pending.push(PendingHookDispatch::from_deliveries(
                    &reg, &drained, None, None,
                ));
            }
            reg.sessions.remove(&self.registration_id);
            refresh_active_flag(&reg);
            refresh_pending_flag(&reg);
        }
        for dispatch in pending {
            dispatch.dispatch();
        }
    }
}

pub fn register_session_keyboard_hook(
    session_id: SessionId,
    send_input: Arc<dyn Fn(ReliableInputEvent) + Send + Sync>,
) -> KeyboardHookHandle {
    register_keyboard_capture_hook(
        session_id,
        KeyboardCaptureMode::Desktop,
        send_input,
        Arc::new(|_| {}),
    )
}

pub fn register_keyboard_capture_hook(
    session_id: SessionId,
    mode: KeyboardCaptureMode,
    send_input: Arc<dyn Fn(ReliableInputEvent) + Send + Sync>,
    local_action: LocalActionHandler,
) -> KeyboardHookHandle {
    let _ = session_id;
    #[cfg(windows)]
    ensure_windows_hook_thread();

    let registration_id = NEXT_HOOK_REGISTRATION_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut reg) = registry().lock() {
        reg.sessions.insert(
            registration_id,
            HookSessionEntry {
                target: KeyboardCaptureTarget {
                    registration_id,
                    foreground_hwnd: 0,
                    generation: 0,
                    mode,
                    enabled: false,
                    capture_system_combos: false,
                },
                send_input,
                local_action,
            },
        );
        refresh_active_flag(&reg);
        refresh_pending_flag(&reg);
    }

    KeyboardHookHandle { registration_id }
}

pub fn classify_system_hook_key(vk_code: u32, ctrl: bool, alt: bool, shift: bool) -> Option<u16> {
    let _ = shift;

    if ctrl && alt && is_local_reserved_ctrl_alt_vk(vk_code) {
        return None;
    }

    match vk_code {
        // VK_LWIN -> HID Keyboard Left GUI (0xE3)
        0x5B => Some(0xE3),
        // VK_RWIN -> HID Keyboard Right GUI (0xE7)
        0x5C => Some(0xE7),
        // VK_TAB while Alt is held (Alt+Tab / Alt+Shift+Tab) -> HID Tab (0x2B)
        0x09 if alt => Some(0x2B),
        // VK_ESCAPE while Alt or Ctrl is held (Alt+Esc / Ctrl+Esc / Ctrl+Shift+Esc) -> HID Escape (0x29)
        0x1B if alt || ctrl => Some(0x29),
        // VK_F4 while Alt is held (Alt+F4) -> HID F4 (0x3D)
        0x73 if alt => Some(0x3D),
        // VK_SNAPSHOT (PrintScreen) -> HID PrintScreen (0x46)
        0x2C => Some(0x46),
        _ => None,
    }
}

pub fn is_local_reserved_ctrl_alt_vk(vk_code: u32) -> bool {
    let usage = match vk_code {
        0x41..=0x5A => 0x04 + (vk_code - 0x41) as u16,
        0x70..=0x7B => 0x3A + (vk_code - 0x70) as u16,
        0x0D => 0x28, // Enter
        0x13 => 0x48, // Pause
        0x23 => 0x4D, // End
        0x2E => 0x4C, // Delete
        0x08 => 0x2A, // Backspace
        0x25 => 0x50, // Left
        0x27 => 0x4F, // Right
        0xDB => 0x2F, // [
        0xDD => 0x30, // ]
        _ => return false,
    };
    ghostdesk_ui::InputBridge::ctrl_alt_action_for_hid(usage).is_some()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HookPhysicalModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub lwin: bool,
    pub rwin: bool,
    pub lctrl: bool,
    pub rctrl: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub lshift: bool,
    pub rshift: bool,
}

pub fn build_hook_modifiers(
    vk_code: u32,
    is_key_down: bool,
    phys: HookPhysicalModifiers,
    intercepted_down: &HashMap<u32, u16>,
) -> ModifierFlags {
    let mut flags = ModifierFlags::default();
    if phys.shift || phys.lshift || phys.rshift {
        flags = flags.with(ModifierFlags::SHIFT);
    }
    if phys.ctrl || phys.lctrl || phys.rctrl {
        flags = flags.with(ModifierFlags::CTRL);
    }
    if phys.alt || phys.lalt || phys.ralt {
        flags = flags.with(ModifierFlags::ALT);
    }
    let meta_down = match vk_code {
        0x5B => is_key_down || phys.rwin || intercepted_down.contains_key(&0x5C),
        0x5C => is_key_down || phys.lwin || intercepted_down.contains_key(&0x5B),
        _ => {
            phys.lwin
                || phys.rwin
                || intercepted_down.contains_key(&0x5B)
                || intercepted_down.contains_key(&0x5C)
        }
    };
    if meta_down {
        flags = flags.with(ModifierFlags::META);
    }
    flags
}

pub fn resolve_intercepted_hook_events(
    intercepted_down: &mut HashMap<u32, u16>,
    vk_code: u32,
    scancode: u32,
    is_key_down: bool,
    phys: HookPhysicalModifiers,
) -> Option<Vec<ReliableInputEvent>> {
    let hid_usage = if is_key_down {
        let hid = classify_system_hook_key(vk_code, phys.ctrl, phys.alt, phys.shift)?;
        intercepted_down.insert(vk_code, hid);
        hid
    } else {
        intercepted_down.remove(&vk_code)?
    };

    let modifiers = build_hook_modifiers(vk_code, is_key_down, phys, intercepted_down);
    let mut events = Vec::with_capacity(3);

    if is_key_down {
        let requires_ctrl = vk_code == 0x1B && phys.ctrl;
        let requires_alt = matches!(vk_code, 0x09 | 0x73 | 0x1B) && phys.alt;
        if requires_ctrl {
            events.push(ReliableInputEvent::Key {
                scancode: 0x1D,
                hid_usage: Some(0xE0),
                state: KeyState::Pressed,
                modifiers,
            });
        }
        if requires_alt {
            events.push(ReliableInputEvent::Key {
                scancode: 0x38,
                hid_usage: Some(0xE2),
                state: KeyState::Pressed,
                modifiers,
            });
        }
    }

    events.push(ReliableInputEvent::Key {
        scancode,
        hid_usage: Some(hid_usage),
        state: if is_key_down {
            KeyState::Pressed
        } else {
            KeyState::Released
        },
        modifiers,
    });
    Some(events)
}

#[cfg(windows)]
#[path = "win_key_hook_ll.rs"]
mod win_impl;

#[cfg(windows)]
use win_impl::ensure_windows_hook_thread;
