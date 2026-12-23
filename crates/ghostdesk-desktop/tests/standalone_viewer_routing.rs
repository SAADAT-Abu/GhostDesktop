//! @author kongweiguang

#[path = "../src/standalone_viewer/routing.rs"]
mod routing;

use ghostdesk_protocol::{RemoteAppWindowDescriptor, RemoteAppWindowKind, RemoteAppWindowState};
use routing::{Binding, Router};

fn window(id: u64, app: &str) -> RemoteAppWindowDescriptor {
    RemoteAppWindowDescriptor {
        window_id: id,
        parent_window_id: None,
        app_id: app.into(),
        title: String::new(),
        kind: RemoteAppWindowKind::Main,
        x: 0,
        y: 0,
        width: 640,
        height: 480,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: true,
        stream_slot: Some(3),
        generation: 1,
        state: RemoteAppWindowState::Streaming,
    }
}

#[test]
fn reconnect_invalidates_old_bindings_but_keeps_shell() {
    let mut router = Router::default();
    let shell = router.create_shell("app".into());
    assert!(router.begin_connection(1));
    assert!(router.attach(shell, 10));
    router.reconcile(&[window(10, "app")]);
    let old = Binding {
        connection_generation: 1,
        window_id: 10,
        stream_slot: 3,
        generation: 1,
    };
    assert_eq!(router.bind(old), Some(shell));
    assert!(router.begin_connection(2));
    assert_eq!(router.find_app("app"), Some(shell));
    assert_eq!(router.frame_binding(1, 3), None);
    assert_eq!(router.bind(old), None);
    assert!(router.shell(shell).unwrap().remote_id.is_none());
    assert!(router.attach(shell, 10));
}

#[test]
fn full_catalog_removes_only_missing_shells() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let (created, _) = router.reconcile(&[window(1, "a"), window(2, "b")]);
    assert_eq!(created.len(), 2);
    let binding = Binding {
        connection_generation: 1,
        window_id: 2,
        stream_slot: 3,
        generation: 1,
    };
    let second = router.bind(binding).unwrap();
    assert_eq!(router.shell_for_window(2), Some(second));
    let (_, removed) = router.reconcile(&[window(2, "b")]);
    assert_eq!(removed.len(), 1);
    assert_eq!(router.frame_binding(1, 3), Some((second, binding)));
    router.remove(second);
    assert!(router.is_empty());
}

#[test]
fn slot_revocation_and_conflict_are_isolated() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let mut second_window = window(2, "b");
    second_window.generation = 2;
    router.reconcile(&[window(1, "a"), second_window]);
    let binding = Binding {
        connection_generation: 1,
        window_id: 1,
        stream_slot: 3,
        generation: 1,
    };
    assert!(router.bind(binding).is_some());
    assert!(
        router
            .bind(Binding {
                window_id: 2,
                ..binding
            })
            .is_none()
    );
    router.unbind(1);
    assert_eq!(router.frame_binding(1, 3), None);
    assert!(
        router
            .bind(Binding {
                window_id: 2,
                generation: 2,
                ..binding
            })
            .is_none()
    );
}

#[test]
fn reconnect_reuses_surviving_app_shells() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let (shells, _) = router.reconcile(&[window(1, "a"), window(2, "a")]);
    assert_eq!(shells.len(), 2);
    router.remove(shells[0]);
    assert!(router.begin_connection(2));
    assert_eq!(router.find_app("a"), Some(shells[1]));
    assert!(router.attach(shells[1], 30));
    let (created, removed) = router.reconcile(&[window(30, "a"), window(31, "a")]);
    assert_eq!(created.len(), 1);
    assert!(removed.is_empty());
    assert_eq!(router.shell_for_window(30), Some(shells[1]));
}

#[test]
fn retired_slot_is_reusable_only_after_reconnect() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    router.reconcile(&[window(1, "a")]);
    let first = Binding {
        connection_generation: 1,
        window_id: 1,
        stream_slot: 3,
        generation: 1,
    };
    assert!(router.bind(first).is_some());
    router.unbind(1);
    assert!(router.bind(first).is_none());
    assert!(router.begin_connection(2));
    let shell = router.find_app("a").unwrap();
    assert!(router.attach(shell, 1));
    router.reconcile(&[window(1, "a")]);
    assert!(
        router
            .bind(Binding {
                connection_generation: 2,
                ..first
            })
            .is_some()
    );
}

#[test]
fn relaunch_keeps_shell_and_revokes_old_window() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let (shells, _) = router.reconcile(&[window(1, "a")]);
    let shell = shells[0];
    assert_eq!(router.detach(shell), Some(1));
    assert_eq!(router.shell_for_window(1), None);
    assert!(router.attach(shell, 2));
    assert_eq!(router.shell_for_window(2), Some(shell));
}

#[test]
fn repeated_app_focus_and_last_window_cleanup() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let first = router.create_shell("same-app".into());
    assert_eq!(router.find_app("same-app"), Some(first));
    let second = router.create_shell("another-app".into());
    router.remove(first);
    assert!(!router.is_empty());
    router.remove(second);
    assert!(router.is_empty());
}

#[test]
fn failed_root_identifies_only_unattached_siblings() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let (shells, _) = router.reconcile(&[window(1, "a"), window(2, "a"), window(3, "b")]);
    let root = router.shell_for_window(1).unwrap();
    let sibling = router.shell_for_window(2).unwrap();
    let other = router.shell_for_window(3).unwrap();
    assert_eq!(shells.len(), 3);
    assert!(router.begin_connection(2));
    assert_eq!(router.unattached_siblings(root), vec![sibling]);
    for shell in router.unattached_siblings(root) {
        router.remove(shell);
    }
    assert!(router.shell(root).is_some());
    assert!(router.shell(other).is_some());
    router.remove(root);
    assert!(!router.is_empty());
}

#[test]
fn reconnect_never_reuses_an_unselected_old_shell() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    router.reconcile(&[window(1, "a"), window(2, "a"), window(3, "b")]);
    let root = router.shell_for_window(1).unwrap();
    let old_child = router.shell_for_window(2).unwrap();
    let other = router.shell_for_window(3).unwrap();
    assert!(router.begin_connection(2));
    assert!(router.attach(root, 1));
    let (created, removed) = router.reconcile(&[window(1, "a"), window(2, "a")]);
    assert!(removed.contains(&old_child));
    assert!(created.contains(&router.shell_for_window(2).unwrap()));
    assert_ne!(router.shell_for_window(2), Some(old_child));
    assert!(router.shell(other).is_some());
}

#[derive(Default)]
struct HookBridgeRecorder {
    events: std::sync::Mutex<Vec<ghostdesk_ui::AppWindowInputEvent>>,
}

impl HookBridgeRecorder {
    fn take(&self) -> Vec<ghostdesk_ui::AppWindowInputEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl ghostdesk_ui::StandaloneAppWindowBridge for HookBridgeRecorder {
    fn send_input(&self, event: ghostdesk_ui::AppWindowInputEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn request_resize(&self, _: u32, _: u32, _: bool) {}
    fn request_focus(&self) {}
    fn request_keyframe(&self) {}
    fn request_restore_window(&self) {}
    fn request_restore_original_bounds(&self) {}
    fn set_quality_preset(&self, _: ghostdesk_ui::AppWindowQualityPreset) {}
    fn set_clipboard_enabled(&self, _: bool) {}
    fn reconnect(&self) {}
    fn relaunch(&self) {}
    fn select_candidate(&self, _: u64) {}
    fn cancel_launch(&self) {}
    fn detach_and_close(&self) {}
}

fn hook_snapshot(
    status: ghostdesk_ui::StandaloneAppWindowStatus,
    generation: u64,
    slot: u16,
    input_epoch: u64,
) -> ghostdesk_ui::StandaloneAppWindowSnapshot {
    ghostdesk_ui::StandaloneAppWindowSnapshot {
        status,
        window_id: 77,
        stream_slot: Some(slot),
        generation,
        input_epoch,
        control_state: ghostdesk_ui::AppWindowControlState::Ready,
        ..Default::default()
    }
}

#[test]
fn standalone_keyboard_hook_preserves_held_ctrl_across_same_epoch_rebind_and_releases_on_inactive()
{
    use ghostdesk_desktop::win_key_hook::{
        HookPhysicalModifiers, KeyboardCaptureMode, hook_processing_required,
        register_keyboard_capture_hook, route_physical_key,
    };
    use ghostdesk_domain::SessionId;
    use ghostdesk_protocol::{
        KeyState, MouseButton, NormalizedCoord, ReliableInputEvent, hid::usage,
    };
    use ghostdesk_ui::{
        AppWindowInputEvent, AppWindowPauseReason, StandaloneAppWindowBridge,
        StandaloneAppWindowStatus as Status, app_window::WindowInteraction,
    };
    use std::{
        rc::Rc,
        sync::{
            Arc, Mutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());
    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());

    const HWND_APP: isize = 0x7001;
    let initial_bridge = Arc::new(HookBridgeRecorder::default());
    let shared_bridge: Arc<Mutex<Arc<dyn StandaloneAppWindowBridge>>> =
        Arc::new(Mutex::new(initial_bridge.clone()));
    let hook_bridge = Arc::clone(&shared_bridge);
    let local_actions = Arc::new(Mutex::new(Vec::new()));
    let action_sink = Arc::clone(&local_actions);

    let hook = Arc::new(register_keyboard_capture_hook(
        SessionId::new(),
        KeyboardCaptureMode::RemoteApp,
        Arc::new(move |ev| {
            let mapped = match ev {
                ReliableInputEvent::Key {
                    scancode,
                    hid_usage,
                    state,
                    modifiers,
                } => AppWindowInputEvent::Key {
                    scancode,
                    hid_usage,
                    state,
                    modifiers,
                },
                ReliableInputEvent::UnicodeText { text } => AppWindowInputEvent::Text { text },
                ReliableInputEvent::ReleaseAllModifiers => AppWindowInputEvent::ReleaseAllModifiers,
                _ => return,
            };
            hook_bridge.lock().unwrap().send_input(mapped);
        }),
        Arc::new(move |action| action_sink.lock().unwrap().push(action)),
    ));

    let generation = Arc::new(AtomicU64::new(1));
    let mut interaction = WindowInteraction::new(
        hook_snapshot(Status::Streaming, 1, 3, 41),
        initial_bridge.clone(),
    );
    let hook_for_observer = Arc::clone(&hook);
    let gen_for_observer = Arc::clone(&generation);
    interaction.set_capture_policy_observer(Rc::new(move |policy| {
        hook_for_observer.update_capture_policy(
            HWND_APP,
            KeyboardCaptureMode::RemoteApp,
            gen_for_observer.load(Ordering::Acquire),
            policy,
            false,
        );
    }));
    interaction.set_focused(true);
    interaction.presentation().unwrap().mark_painted();
    interaction.sync_capture_observer();
    let _ = initial_bridge.take();

    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(HWND_APP)
        ),
        Some(true)
    );
    let pos = NormalizedCoord::from_unit_f32(0.4, 0.4);
    assert!(interaction.press_button(pos, MouseButton::Left));
    let init_events = initial_bridge.take();
    assert!(init_events.iter().any(|ev| matches!(
        ev,
        AppWindowInputEvent::Key {
            hid_usage: Some(usage::CONTROL_LEFT),
            state: KeyState::Pressed,
            ..
        }
    )));
    assert!(!init_events.contains(&AppWindowInputEvent::ReleaseAllModifiers));

    let catalog_bridge = Arc::new(HookBridgeRecorder::default());
    generation.store(2, Ordering::Release);
    let transition = interaction.apply_binding(
        hook_snapshot(
            Status::Launching {
                app_name: "App".into(),
                can_cancel: false,
            },
            2,
            4,
            41,
        ),
        catalog_bridge.clone(),
        false,
        false,
    );
    *shared_bridge.lock().unwrap() = catalog_bridge.clone();
    assert!(!transition.input_reset);
    assert!(
        initial_bridge.take().is_empty(),
        "Catalog rebind must never release Ctrl"
    );
    assert!(
        hook_processing_required(),
        "owned_down must remain set to wait for physical KeyUp"
    );
    assert_eq!(
        route_physical_key(
            0x70,
            0x3B,
            false,
            true,
            HookPhysicalModifiers {
                ctrl: true,
                lctrl: true,
                ..Default::default()
            },
            Some(HWND_APP)
        ),
        None
    );
    assert!(local_actions.lock().unwrap().is_empty());

    let bound_bridge = Arc::new(HookBridgeRecorder::default());
    let transition = interaction.apply_binding(
        hook_snapshot(Status::Streaming, 2, 4, 41),
        bound_bridge.clone(),
        false,
        false,
    );
    *shared_bridge.lock().unwrap() = bound_bridge.clone();
    assert!(!transition.input_reset);
    assert!(
        catalog_bridge.take().is_empty(),
        "Bound waiting for first frame must not release early either"
    );

    interaction.presentation().unwrap().mark_painted();
    interaction.sync_capture_observer();
    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            false,
            HookPhysicalModifiers::default(),
            Some(HWND_APP)
        ),
        Some(true)
    );
    let released_events = bound_bridge.take();
    assert_eq!(released_events.len(), 1);
    assert!(matches!(
        released_events[0],
        AppWindowInputEvent::Key {
            hid_usage: Some(usage::CONTROL_LEFT),
            state: KeyState::Released,
            ..
        }
    ));

    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(HWND_APP)
        ),
        Some(true)
    );
    let _ = bound_bridge.take();
    let rebind3_bridge = Arc::new(HookBridgeRecorder::default());
    generation.store(3, Ordering::Release);
    let _ = interaction.apply_binding(
        hook_snapshot(Status::Streaming, 3, 5, 41),
        rebind3_bridge.clone(),
        false,
        false,
    );
    *shared_bridge.lock().unwrap() = rebind3_bridge.clone();
    assert!(bound_bridge.take().is_empty());
    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            false,
            HookPhysicalModifiers::default(),
            Some(HWND_APP)
        ),
        Some(true)
    );
    let rebind3_events = rebind3_bridge.take();
    assert!(matches!(
        rebind3_events.as_slice(),
        [AppWindowInputEvent::Key {
            hid_usage: Some(usage::CONTROL_LEFT),
            state: KeyState::Released,
            ..
        }]
    ));

    interaction.presentation().unwrap().mark_painted();
    interaction.sync_capture_observer();
    assert_eq!(
        route_physical_key(
            0xA2,
            0x1D,
            false,
            true,
            HookPhysicalModifiers::default(),
            Some(HWND_APP)
        ),
        Some(true)
    );
    let _ = rebind3_bridge.take();
    let rebind4_bridge = Arc::new(HookBridgeRecorder::default());
    generation.store(4, Ordering::Release);
    let _ = interaction.apply_binding(
        hook_snapshot(Status::Streaming, 4, 6, 41),
        rebind4_bridge.clone(),
        false,
        false,
    );
    *shared_bridge.lock().unwrap() = rebind4_bridge.clone();
    assert!(rebind3_bridge.take().is_empty());

    let paused_bridge = Arc::new(HookBridgeRecorder::default());
    let _ = interaction.apply_binding(
        hook_snapshot(
            Status::Paused {
                reason: AppWindowPauseReason::Minimized,
                can_restore: true,
            },
            4,
            6,
            41,
        ),
        paused_bridge.clone(),
        false,
        false,
    );
    let pause_release = rebind4_bridge.take();
    assert!(pause_release.iter().any(|ev| matches!(
        ev,
        AppWindowInputEvent::Key {
            hid_usage: Some(usage::CONTROL_LEFT),
            state: KeyState::Released,
            ..
        }
    )));
    assert!(pause_release.contains(&AppWindowInputEvent::ReleaseAllModifiers));

    let _ = route_physical_key(
        0xA2,
        0x1D,
        false,
        false,
        HookPhysicalModifiers::default(),
        None,
    );
    drop(interaction);
    drop(hook);
    assert!(!hook_processing_required());
}
