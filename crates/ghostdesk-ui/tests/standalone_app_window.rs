//! @author kongweiguang

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use ghostdesk_application::{KeyState, MouseButton, NormalizedCoord};
use ghostdesk_ui::{
    AppWindowInputEvent as Input, AppWindowPauseReason as Pause, AppWindowQualityPreset, ScaleMode,
    StandaloneAppWindowBridge, StandaloneAppWindowSnapshot as Snapshot,
    StandaloneAppWindowStatus as Status, ViewportGeometry,
    app_window::{ResizeSync, WindowInteraction},
};

#[derive(Default)]
struct Recorder {
    inputs: Mutex<Vec<Input>>,
    candidates: Mutex<Vec<u64>>,
    closes: AtomicUsize,
    focus_calls: AtomicUsize,
    keyframe_calls: AtomicUsize,
}

impl Recorder {
    fn take(&self) -> Vec<Input> {
        std::mem::take(&mut *self.inputs.lock().unwrap())
    }
}

impl StandaloneAppWindowBridge for Recorder {
    fn send_input(&self, event: Input) {
        self.inputs.lock().unwrap().push(event);
    }
    fn request_resize(&self, _: u32, _: u32, _: bool) {
        panic!("unexpected resize request");
    }
    fn request_focus(&self) {
        self.focus_calls.fetch_add(1, Ordering::SeqCst);
    }
    fn request_keyframe(&self) {
        self.keyframe_calls.fetch_add(1, Ordering::SeqCst);
    }
    fn request_restore_window(&self) {
        panic!("unexpected auto restore window");
    }
    fn request_restore_original_bounds(&self) {
        panic!("unexpected auto restore original bounds");
    }
    fn set_quality_preset(&self, _: AppWindowQualityPreset) {
        panic!("unexpected auto quality preset change");
    }
    fn set_clipboard_enabled(&self, _: bool) {
        panic!("unexpected auto clipboard toggle");
    }
    fn reconnect(&self) {
        panic!("unexpected auto reconnect");
    }
    fn relaunch(&self) {
        panic!("unexpected auto relaunch");
    }
    fn select_candidate(&self, window_id: u64) {
        self.candidates.lock().unwrap().push(window_id);
    }
    fn cancel_launch(&self) {
        panic!("unexpected auto cancel launch");
    }
    fn detach_and_close(&self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn stale_candidate_callback_cannot_select_new_bridge() {
    let (mut view, old) = setup();
    let status = Status::SelectCandidate {
        app_name: "App".into(),
        candidates: vec![ghostdesk_ui::app_window::AppWindowCandidate {
            window_id: 7,
            title: "Window".into(),
        }],
    };
    view.apply_snapshot(snapshot(status.clone()));
    let old_bridge: Arc<dyn StandaloneAppWindowBridge> = old.clone();
    let next = Arc::new(Recorder::default());
    let next_bridge: Arc<dyn StandaloneAppWindowBridge> = next.clone();
    assert!(view.replace_bridge(next_bridge.clone()));
    view.apply_snapshot(snapshot(status));
    assert!(!view.select_candidate_from(&old_bridge, 7));
    assert!(old.candidates.lock().unwrap().is_empty());
    assert!(next.candidates.lock().unwrap().is_empty());
    assert!(view.select_candidate_from(&next_bridge, 7));
    assert_eq!(*next.candidates.lock().unwrap(), [7]);
}

fn snapshot(status: Status) -> Snapshot {
    let control_state = if status == Status::Streaming {
        ghostdesk_ui::AppWindowControlState::Ready
    } else {
        ghostdesk_ui::AppWindowControlState::Background
    };
    Snapshot {
        status,
        window_id: 14,
        stream_slot: Some(3),
        generation: 1,
        control_state,
        ..Snapshot::default()
    }
}

fn input() -> Input {
    Input::Text {
        text: "test".into(),
    }
}

fn setup() -> (WindowInteraction, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let mut interaction = WindowInteraction::new(Snapshot::default(), recorder.clone());
    interaction.set_focused(true);
    (interaction, recorder)
}

#[test]
fn replacing_bridge_revokes_the_old_presentation() {
    let (mut view, old) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    let old_presentation = view.presentation().unwrap();
    old_presentation.mark_painted();
    assert!(view.accepts_input());
    let next = Arc::new(Recorder::default());
    assert!(view.replace_bridge(next.clone()));
    assert_eq!(old.take(), [Input::ReleaseAllModifiers]);
    old_presentation.mark_painted();
    view.send_input(input());
    assert!(next.take().is_empty());
    view.presentation().unwrap().mark_painted();
    view.send_input(input());
    assert_eq!(next.take(), [input()]);
}

#[test]
fn presentation_is_scoped_to_the_binding() {
    let (mut view, recorder) = setup();
    view.send_input(input());
    assert!(view.presentation().is_none());
    view.apply_snapshot(snapshot(Status::Streaming));
    view.send_input(input());
    assert!(recorder.take().is_empty());
    let old = view.presentation().unwrap();
    old.mark_painted();
    let mut next = snapshot(Status::Streaming);
    next.fps = Some(61);
    assert!(!view.apply_snapshot(next.clone()));
    view.send_input(input());
    assert_eq!(recorder.take(), [input()]);
    next.generation += 1;
    assert!(view.apply_snapshot(next));
    old.mark_painted();
    view.send_input(input());
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
}

#[test]
fn blocked_states_require_a_fresh_presentation() {
    let (mut view, recorder) = setup();
    let pauses = [
        Pause::Minimized,
        Pause::Occluded,
        Pause::FocusLost,
        Pause::Locked,
        Pause::UacOrSecureDesktop,
        Pause::BudgetSuspended,
        Pause::CaptureError,
    ];
    for status in pauses
        .map(|reason| Status::Paused {
            reason,
            can_restore: true,
        })
        .into_iter()
        .chain([
            Status::Reconnecting {
                attempt: 1,
                max_attempts: 3,
            },
            Status::RemoteClosed {
                app_name: "ChatApp".into(),
            },
            Status::Conflict {
                message: "Desktop session already active".into(),
            },
            Status::UpgradeRequired {
                message: "Version not supported".into(),
            },
            Status::Failed {
                message: "Connection interrupted".into(),
            },
            Status::LaunchFailed {
                message: "Failed to open".into(),
            },
            Status::Launching {
                app_name: "ChatApp".into(),
                can_cancel: true,
            },
            Status::SelectCandidate {
                app_name: "ChatApp".into(),
                candidates: vec![],
            },
        ])
    {
        view.apply_snapshot(snapshot(Status::Streaming));
        assert!(!view.accepts_input());
        view.presentation().unwrap().mark_painted();
        assert!(view.accepts_input());
        view.apply_snapshot(snapshot(status));
        assert!(view.presentation().is_none());
        view.send_input(input());
        assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
    }
    assert_eq!(recorder.closes.load(Ordering::SeqCst), 0);
}

#[test]
fn ordinary_click_preserves_binding_without_focus_request() {
    let (mut view, recorder) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    let pos = NormalizedCoord::from_unit_f32(0.5, 0.5);
    assert!(!view.press_button(pos, MouseButton::Left));
    view.presentation().unwrap().mark_painted();
    assert!(view.press_button(pos, MouseButton::Left));
    view.send_input(Input::Button {
        pos,
        button: MouseButton::Left,
        state: KeyState::Released,
    });
    assert_eq!(
        recorder.take(),
        [
            Input::Button {
                pos,
                button: MouseButton::Left,
                state: KeyState::Pressed
            },
            Input::Button {
                pos,
                button: MouseButton::Left,
                state: KeyState::Released
            },
        ]
    );
}

#[test]
fn blur_overlay_and_close_are_input_barriers() {
    let (mut view, recorder) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    view.presentation().unwrap().mark_painted();
    view.set_menu_open(true);
    view.send_input(input());
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
    view.set_menu_open(false);
    view.send_input(input());
    view.set_focused(false);
    view.set_focused(false);
    view.send_input(input());
    assert_eq!(recorder.take(), [input(), Input::ReleaseAllModifiers]);
    view.set_focused(true);
    view.close();
    view.close();
    view.send_input(input());
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
    assert_eq!(recorder.closes.load(Ordering::SeqCst), 1);
}

#[test]
fn coalesces_drag_and_commits_once() {
    let mut resize = ResizeSync::default();
    let remote = (1024, 768);
    assert!(!resize.observe(remote, remote));
    for width in 1100..=1300 {
        assert!(resize.observe((width, 800), remote));
    }
    let last = (1300, 800);
    assert_eq!(resize.preview(), Some(last));
    assert!(!resize.observe(last, last));
    assert_eq!(resize.commit(), Some(last));
    assert_eq!(resize.commit(), None);
}

#[test]
fn suppresses_remote_echo_and_initial_layout() {
    let mut resize = ResizeSync::default();
    assert!(!resize.observe((960, 540), (1920, 1080)));
    assert!(!resize.observe((0, 0), (1920, 1080)));
    assert!(!resize.observe((1280, 720), (1280, 720)));
    assert!(!resize.observe((1280, 720), (1024, 768)));
    assert_eq!(resize.preview(), None);
    assert_eq!(resize.commit(), None);
}

#[test]
fn capture_observer_tracks_accepts_input_transitions() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let recorder = Arc::new(Recorder::default());
    let mut view = WindowInteraction::new(Snapshot::default(), recorder);
    let observed = Rc::new(RefCell::new(Vec::<bool>::new()));
    let sink = Rc::clone(&observed);
    view.set_capture_observer(Rc::new(move |allowed| {
        sink.borrow_mut().push(allowed);
    }));
    assert_eq!(&*observed.borrow(), &[false]);

    view.set_focused(true);
    view.apply_snapshot(snapshot(Status::Streaming));
    assert_eq!(
        observed.borrow().last().copied(),
        Some(false),
        "capture must be disabled before the first frame is presented"
    );
    view.presentation().unwrap().mark_painted();
    view.sync_capture_observer();
    assert_eq!(observed.borrow().last().copied(), Some(true));

    view.set_menu_open(true);
    assert_eq!(observed.borrow().last().copied(), Some(false));
    view.set_menu_open(false);
    assert_eq!(observed.borrow().last().copied(), Some(true));
    view.set_focused(false);
    assert_eq!(observed.borrow().last().copied(), Some(false));
    view.close();
    assert_eq!(observed.borrow().last().copied(), Some(false));
}

#[test]
fn soft_control_state_preserves_presentation_and_releases_once() {
    let (mut view, recorder) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    let painted = view.presentation().unwrap();
    painted.mark_painted();
    assert!(view.accepts_input());
    let mut blocked = snapshot(Status::Streaming);
    blocked.control_state =
        ghostdesk_ui::AppWindowControlState::Blocked(ghostdesk_ui::AppWindowInputBlock::FocusLost);
    assert!(!view.apply_snapshot(blocked.clone()));
    assert!(!view.accepts_input());
    assert!(
        view.presentation()
            .is_some_and(|current| current.same_generation(&painted))
    );
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
    assert!(!view.apply_snapshot(blocked));
    assert!(recorder.take().is_empty());
    let mut occluded = snapshot(Status::Streaming);
    occluded.control_state =
        ghostdesk_ui::AppWindowControlState::Blocked(ghostdesk_ui::AppWindowInputBlock::Occluded);
    assert!(!view.apply_snapshot(occluded));
    assert!(recorder.take().is_empty());
    view.apply_snapshot(snapshot(Status::Streaming));
    assert!(view.accepts_input());
    assert!(
        view.presentation()
            .is_some_and(|current| current.same_generation(&painted))
    );
}

#[test]
fn activating_click_consumes_gesture_and_ready_click_delivers_immediately() {
    let (mut view, recorder) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background);
    let _ = recorder.take();
    view.presentation().unwrap().mark_painted();
    let pos = NormalizedCoord::from_unit_f32(0.5, 0.5);
    assert_eq!(
        view.canvas_press(Some(pos), MouseButton::Left, true, true),
        ghostdesk_ui::app_window::CanvasPressOutcome::Activate
    );
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    assert!(recorder.take().is_empty());
    assert_eq!(
        view.canvas_press(Some(pos), MouseButton::Left, true, true),
        ghostdesk_ui::app_window::CanvasPressOutcome::Consumed
    );
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    view.apply_snapshot(snapshot(Status::Streaming));
    assert_eq!(
        view.canvas_press(Some(pos), MouseButton::Left, true, true),
        ghostdesk_ui::app_window::CanvasPressOutcome::Sent
    );
    assert_eq!(
        recorder.take(),
        [Input::Button {
            pos,
            button: MouseButton::Left,
            state: KeyState::Pressed,
        }]
    );
}

#[test]
fn hover_never_activates_or_injects_from_background() {
    let (mut view, recorder) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background);
    let _ = recorder.take();
    view.presentation().unwrap().mark_painted();
    view.send_input(Input::Pointer {
        pos: NormalizedCoord::from_unit_f32(0.5, 0.5),
    });
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 0);
    assert!(recorder.take().is_empty());
}

#[test]
fn soft_block_disables_capture_observer_and_releases_once() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let (mut view, recorder) = setup();
    let observed = Rc::new(RefCell::new(Vec::<bool>::new()));
    let sink = Rc::clone(&observed);
    view.set_capture_observer(Rc::new(move |allowed| {
        sink.borrow_mut().push(allowed);
    }));
    view.apply_snapshot(snapshot(Status::Streaming));
    view.presentation().unwrap().mark_painted();
    view.sync_capture_observer();
    assert_eq!(observed.borrow().last().copied(), Some(true));
    let mut blocked = snapshot(Status::Streaming);
    blocked.control_state =
        ghostdesk_ui::AppWindowControlState::Blocked(ghostdesk_ui::AppWindowInputBlock::Occluded);
    view.apply_snapshot(blocked.clone());
    assert_eq!(observed.borrow().last().copied(), Some(false));
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
    view.apply_snapshot(blocked);
    assert!(recorder.take().is_empty());
}

#[test]
fn fit_preserves_titlebar_and_excludes_padding() {
    let geometry =
        ViewportGeometry::new_with_scale_factor(800.0, 600.0, 1600, 900, ScaleMode::Fit, 1.5);
    assert_eq!(geometry.image_bounds(), (0.0, 75.0, 800.0, 450.0));
    assert_eq!(geometry.map_to_normalized(0.0, 75.0).unwrap().y, 0);
    for (left, top) in [(0.0, 74.9), (0.0, 525.0), (800.0, 100.0)] {
        assert!(geometry.map_to_normalized(left, top).is_none());
    }
}

#[test]
fn locally_active_stream_entry_auto_activates_once() {
    let (mut view, recorder) = setup();
    assert!(!view.streaming());
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background.clone());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert_eq!(view.soft_recovery_block(false, false), None);
    assert_eq!(view.soft_recovery_block(false, true), Some(None));
    let mut activating = background;
    activating.control_state = ghostdesk_ui::AppWindowControlState::Activating;
    view.apply_snapshot(activating);
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn inactive_local_stream_entry_stays_silent_background_preview() {
    let (mut view, recorder) = setup();
    view.set_focused(false);
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background);
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Background
    );
    assert_eq!(view.soft_recovery_block(false, false), None);
    assert_eq!(view.soft_recovery_block(false, true), None);
}

#[test]
fn stale_background_snapshot_does_not_clear_optimistic_activating() {
    let (mut view, recorder) = setup();
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background.clone());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert!(!view.apply_snapshot(background));
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn acknowledged_or_unfocused_optimistic_activation_accepts_authoritative_background() {
    let (mut view, recorder) = setup();
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background.clone());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Activating
    );

    let mut acknowledged = background.clone();
    acknowledged.control_state = ghostdesk_ui::AppWindowControlState::Activating;
    view.apply_snapshot(acknowledged);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Activating
    );
    view.apply_snapshot(background.clone());
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Background
    );
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    assert!(view.begin_activation());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 2);

    let (mut view, recorder) = setup();
    view.apply_snapshot(background.clone());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Activating
    );
    view.set_focused(false);
    view.apply_snapshot(background);
    assert_eq!(
        view.control_state(),
        ghostdesk_ui::AppWindowControlState::Background
    );
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    view.set_focused(true);
    assert!(view.begin_activation());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn routine_stream_rebind_never_rearms_auto_activation() {
    let (mut view, recorder) = setup();
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_snapshot(background.clone());
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
    view.apply_snapshot(snapshot(Status::Streaming));
    let launching = snapshot(Status::Launching {
        app_name: "App".into(),
        can_cancel: false,
    });
    view.apply_snapshot(launching);
    view.apply_snapshot(background);
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn explicit_recovery_rearms_auto_activation_for_next_stream() {
    let (mut view, recorder) = setup();
    view.apply_snapshot(snapshot(Status::Streaming));
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 0);
    view.apply_snapshot(snapshot(Status::Paused {
        reason: Pause::BudgetSuspended,
        can_restore: true,
    }));
    view.arm_auto_activation();
    view.apply_snapshot(background);
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn streaming_remote_focus_loss_preserves_payload_and_offers_pill() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut view, recorder) = setup();
    let observed = Rc::new(RefCell::new(Vec::<bool>::new()));
    let sink = Rc::clone(&observed);
    view.set_capture_observer(Rc::new(move |allowed| {
        sink.borrow_mut().push(allowed);
    }));
    view.apply_snapshot(snapshot(Status::Streaming));
    let painted = view.presentation().unwrap();
    painted.mark_painted();
    view.sync_capture_observer();
    assert_eq!(observed.borrow().last().copied(), Some(true));
    let _ = recorder.take();
    let mut background = snapshot(Status::Streaming);
    background.control_state = ghostdesk_ui::AppWindowControlState::Background;
    assert!(!view.apply_snapshot(background.clone()));
    assert_eq!(recorder.focus_calls.load(Ordering::SeqCst), 0);
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
    assert_eq!(observed.borrow().last().copied(), Some(false));
    assert_eq!(
        view.soft_recovery_block(false, false),
        Some(Some(ghostdesk_ui::AppWindowInputBlock::FocusLost))
    );
    assert!(
        view.presentation()
            .is_some_and(|current| current.same_generation(&painted))
    );
    assert!(!view.apply_snapshot(background));
    assert!(recorder.take().is_empty());
}

#[test]
fn same_window_rebind_detection_distinguishes_rebind_from_terminal() {
    let mut base = snapshot(Status::Streaming);
    base.input_epoch = 41;

    let mut rebound = base.clone();
    rebound.generation += 1;
    assert!(base.is_same_window_rebind(&rebound));

    let mut launching = base.clone();
    launching.status = Status::Launching {
        app_name: "app".into(),
        can_cancel: false,
    };
    launching.stream_slot = Some(99);
    assert!(base.is_same_window_rebind(&launching));

    let mut switched = base.clone();
    switched.window_id += 1;
    switched.generation += 1;
    assert!(!base.is_same_window_rebind(&switched));

    let mut paused = base.clone();
    paused.status = Status::Paused {
        reason: Pause::Minimized,
        can_restore: true,
    };
    paused.generation += 1;
    assert!(!base.is_same_window_rebind(&paused));

    let mut retired = base.clone();
    retired.input_epoch += 1;
    retired.generation += 1;
    assert!(!base.is_same_window_rebind(&retired));

    assert!(!base.is_same_window_rebind(&base.clone()));

    let unbound = Snapshot::default();
    assert!(!unbound.is_same_window_rebind(&base));
}

#[test]
fn same_window_rebind_preserves_input_ownership() {
    let (mut view, recorder) = setup();
    let mut initial = snapshot(Status::Streaming);
    initial.input_epoch = 41;
    view.apply_snapshot(initial);
    let painted = view.presentation().unwrap();
    painted.mark_painted();
    let _ = recorder.take();

    let mut base = snapshot(Status::Streaming);
    base.input_epoch = 41;
    let mut rebound = base.clone();
    rebound.generation += 1;
    rebound.remote_width += 200;
    assert!(base.is_same_window_rebind(&rebound));

    assert!(view.apply_snapshot(rebound.clone()));
    assert!(
        recorder.take().is_empty(),
        "continuous rebind must not clear the held-key ledger"
    );
    assert!(
        view.presentation()
            .is_some_and(|current| !current.same_generation(&painted))
    );
    view.send_input(input());
    assert!(
        recorder.take().is_empty(),
        "previous first frame must not authorize input for the new binding"
    );

    let mut switched = rebound;
    switched.window_id += 1;
    assert!(!base.is_same_window_rebind(&switched));
    assert!(view.apply_snapshot(switched));
    assert_eq!(recorder.take(), [Input::ReleaseAllModifiers]);
}

fn key_input(event: ghostdesk_application::ReliableInputEvent) -> Input {
    match event {
        ghostdesk_application::ReliableInputEvent::Key {
            scancode,
            hid_usage,
            state,
            modifiers,
        } => Input::Key {
            scancode,
            hid_usage,
            state,
            modifiers,
        },
        other => panic!("expected keyboard event, got {other:?}"),
    }
}

fn key_events(outcome: ghostdesk_ui::KeyDispatchOutcome) -> Vec<Input> {
    match outcome {
        ghostdesk_ui::KeyDispatchOutcome::RemoteEvents(events) => {
            events.into_iter().map(key_input).collect()
        }
        _ => panic!("Ctrl should not trigger a local shortcut"),
    }
}

#[test]
fn held_ctrl_and_mouse_survive_two_phase_rebind_without_inheriting_presentation() {
    use ghostdesk_domain::AccessMode;
    use ghostdesk_ui::InputBridge;
    use gpui_kit::Keystroke;

    let (mut view, initial_recorder) = setup();
    let mut initial = snapshot(Status::Streaming);
    initial.input_epoch = 41;
    view.apply_snapshot(initial.clone());
    let old_presentation = view.presentation().unwrap();
    old_presentation.mark_painted();

    let mut keyboard = InputBridge::new();
    let ctrl = Keystroke::parse("ctrl").expect("Ctrl  keystroke");
    let pressed =
        key_events(keyboard.on_key_down_remote_app(&ctrl, AccessMode::FullControl, true, false));
    assert_eq!(pressed.len(), 1);
    for event in pressed {
        view.send_input(event);
    }
    let pos = NormalizedCoord::from_unit_f32(0.25, 0.75);
    assert!(view.press_button(pos, MouseButton::Left));
    let initial_events = initial_recorder.take();
    assert!(initial_events.iter().any(|event| matches!(
        event,
        Input::Key {
            state: KeyState::Pressed,
            ..
        }
    )));
    assert!(initial_events.iter().any(|event| matches!(
        event,
        Input::Button {
            state: KeyState::Pressed,
            button: MouseButton::Left,
            ..
        }
    )));

    let catalog_recorder = Arc::new(Recorder::default());
    let mut catalog = initial.clone();
    catalog.status = Status::Launching {
        app_name: "App".into(),
        can_cancel: false,
    };
    catalog.generation = 2;
    catalog.stream_slot = Some(4);
    let transition = view.apply_binding(catalog.clone(), catalog_recorder.clone(), false, false);
    assert!(transition.presentation_reset);
    assert!(!transition.input_reset);
    assert!(
        initial_recorder.take().is_empty(),
        "Catalog phase must not emit ReleaseAll"
    );
    view.send_input(input());
    assert!(!view.press_button(pos, MouseButton::Right));
    assert!(
        catalog_recorder.take().is_empty(),
        "Catalog phase forbids new ordinary input"
    );
    old_presentation.mark_painted();
    view.send_input(input());
    assert!(
        catalog_recorder.take().is_empty(),
        "stale frame must not impersonate the Catalog first frame"
    );

    let bound_recorder = Arc::new(Recorder::default());
    let mut bound = catalog;
    bound.status = Status::Streaming;
    bound.control_state = ghostdesk_ui::AppWindowControlState::Ready;
    let transition = view.apply_binding(bound, bound_recorder.clone(), false, false);
    assert!(transition.presentation_reset);
    assert!(!transition.input_reset);
    assert!(
        catalog_recorder.take().is_empty(),
        "Bound phase must not send ReleaseAll to the old bridge"
    );
    let new_presentation = view.presentation().unwrap();
    assert!(!new_presentation.same_generation(&old_presentation));
    old_presentation.mark_painted();
    view.send_input(input());
    assert!(
        bound_recorder.take().is_empty(),
        "stale frame must not impersonate the Bound first frame"
    );

    let ctrl_up = keyboard
        .on_key_up(&ctrl, AccessMode::FullControl)
        .map(key_input)
        .expect("Ctrl must still be tracked in held-key ledger");
    view.send_paired_release(ctrl_up);
    view.send_paired_release(Input::Button {
        pos,
        button: MouseButton::Left,
        state: KeyState::Released,
    });
    let releases = bound_recorder.take();
    assert_eq!(releases.len(), 2);
    assert!(releases.iter().any(|event| matches!(
        event,
        Input::Key {
            state: KeyState::Released,
            ..
        }
    )));
    assert!(releases.iter().any(|event| matches!(
        event,
        Input::Button {
            state: KeyState::Released,
            button: MouseButton::Left,
            ..
        }
    )));
    assert!(!releases.contains(&Input::ReleaseAllModifiers));

    new_presentation.mark_painted();
    view.sync_capture_observer();
    view.send_input(input());
    assert_eq!(bound_recorder.take(), [input()]);
}

#[test]
fn atomic_binding_auto_activation_uses_the_new_bridge() {
    let (mut view, old) = setup();
    let next = Arc::new(Recorder::default());
    let mut streaming = snapshot(Status::Streaming);
    streaming.input_epoch = 7;
    streaming.control_state = ghostdesk_ui::AppWindowControlState::Background;
    view.apply_binding(streaming, next.clone(), false, false);
    assert_eq!(old.focus_calls.load(Ordering::SeqCst), 0);
    assert_eq!(next.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn capture_policy_observer_preserves_release_only_across_same_epoch_rebind() {
    use ghostdesk_ui::app_window::StandaloneCapturePolicy;
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut view, recorder) = setup();
    let observed = Rc::new(RefCell::new(Vec::<StandaloneCapturePolicy>::new()));
    let sink = Rc::clone(&observed);
    view.set_capture_policy_observer(Rc::new(move |policy| {
        sink.borrow_mut().push(policy);
    }));
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive)
    );

    let mut initial = snapshot(Status::Streaming);
    initial.input_epoch = 41;
    view.apply_snapshot(initial.clone());
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive),
        "must not enter ReleaseOnly before first presentation establishes an input continuity chain"
    );
    view.presentation().unwrap().mark_painted();
    view.sync_capture_observer();
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Active)
    );
    let _ = recorder.take();

    let catalog_bridge = Arc::new(Recorder::default());
    let mut catalog = initial.clone();
    catalog.status = Status::Launching {
        app_name: "App".into(),
        can_cancel: false,
    };
    catalog.generation = 2;
    catalog.stream_slot = Some(4);
    let transition = view.apply_binding(catalog.clone(), catalog_bridge.clone(), false, false);
    assert!(!transition.input_reset);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::ReleaseOnly)
    );

    let bound_bridge = Arc::new(Recorder::default());
    let mut bound = catalog;
    bound.status = Status::Streaming;
    let transition = view.apply_binding(bound.clone(), bound_bridge.clone(), false, false);
    assert!(!transition.input_reset);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::ReleaseOnly)
    );

    view.presentation().unwrap().mark_painted();
    view.sync_capture_observer();
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Active)
    );

    let mut next_epoch = bound.clone();
    next_epoch.generation = 3;
    next_epoch.input_epoch = 42;
    let transition = view.apply_binding(
        next_epoch.clone(),
        Arc::new(Recorder::default()),
        false,
        false,
    );
    assert!(transition.input_reset);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive)
    );

    view.presentation().unwrap().mark_painted();
    view.sync_capture_observer();
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Active)
    );
    view.set_menu_open(true);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive)
    );
    view.set_menu_open(false);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Active)
    );
    view.set_focused(false);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive)
    );
    view.set_focused(true);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Active)
    );
    let mut paused = next_epoch;
    paused.status = Status::Paused {
        reason: Pause::Minimized,
        can_restore: true,
    };
    view.apply_snapshot(paused);
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive)
    );
    view.close();
    assert_eq!(
        observed.borrow().last().copied(),
        Some(StandaloneCapturePolicy::Inactive)
    );
}

#[test]
fn canvas_press_on_whitespace_never_activates_remote_window() {
    use ghostdesk_ui::app_window::CanvasPressOutcome;

    let pos = NormalizedCoord::from_unit_f32(0.5, 0.5);
    for control_state in [
        ghostdesk_ui::AppWindowControlState::Background,
        ghostdesk_ui::AppWindowControlState::Blocked(ghostdesk_ui::AppWindowInputBlock::FocusLost),
        ghostdesk_ui::AppWindowControlState::Blocked(ghostdesk_ui::AppWindowInputBlock::Occluded),
    ] {
        let (mut view, recorder) = setup();
        view.apply_snapshot(snapshot(Status::Streaming));
        let mut snap = snapshot(Status::Streaming);
        snap.control_state = control_state;
        view.apply_snapshot(snap);
        view.presentation().unwrap().mark_painted();
        let initial_focus_calls = recorder.focus_calls.load(Ordering::SeqCst);
        let _ = recorder.take();

        assert_eq!(
            view.canvas_press(None, MouseButton::Left, true, true),
            CanvasPressOutcome::Consumed,
            "clicking canvas whitespace in {control_state:?} must be silently consumed"
        );
        assert_eq!(
            recorder.focus_calls.load(Ordering::SeqCst),
            initial_focus_calls,
            "clicking canvas whitespace in {control_state:?} must not trigger activation"
        );
        assert!(recorder.take().is_empty());

        assert_eq!(
            view.canvas_press(Some(pos), MouseButton::Left, true, true),
            CanvasPressOutcome::Activate,
            "clicking inside remote content in {control_state:?} must trigger one activation"
        );
        assert_eq!(
            recorder.focus_calls.load(Ordering::SeqCst),
            initial_focus_calls + 1
        );
    }
}
