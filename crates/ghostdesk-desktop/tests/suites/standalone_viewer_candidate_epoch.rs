//! @author kongweiguang

use super::{
    Actor, Snapshot, Status, WindowState,
    bridge::{Bridge, InputContinuity, Intent, Ticket},
    request_roots,
    routing::{Binding, Router},
    take_unattached_siblings,
};
use ghostdesk_domain::{QuickAppLaunchMode, QuickLaunchApp, SessionId};
use ghostdesk_ui::{
    AppWindowControlState, AppWindowInputEvent, StandaloneAppWindowBridge,
    app_window::WindowInteraction,
};
use std::sync::Arc;
use tokio::sync::mpsc;

type TestFrameSlot =
    Arc<ghostdesk_media::AtomicLatestFrameSlot<ghostdesk_application::ports::media::DecodedFrame>>;

fn window_state(shell: SessionId, app_id: &str) -> WindowState {
    let (sender, _) = mpsc::unbounded_channel();
    WindowState {
        app: QuickLaunchApp {
            id: uuid::Uuid::nil(),
            launch_mode: QuickAppLaunchMode::StandaloneApp,
            app_id: Some(app_id.into()),
            name: app_id.into(),
            executable_path: "C:\\app.exe".into(),
            args: Vec::new(),
            icon_key: None,
        },
        snapshot: Snapshot::default(),
        frames: None,
        ticket: None,
        continuity: None,
        paused_slot: None,
        request: None,
        request_reattach: true,
        candidate_request: None,
        candidates: Vec::new(),
        bridge: Bridge::new(shell, None, None, None, sender),
    }
}

fn candidate(id: u64) -> ghostdesk_protocol::RemoteAppWindowDescriptor {
    ghostdesk_protocol::RemoteAppWindowDescriptor {
        window_id: id,
        parent_window_id: None,
        app_id: "a".into(),
        title: "candidate".into(),
        kind: ghostdesk_protocol::RemoteAppWindowKind::Main,
        x: 0,
        y: 0,
        width: 640,
        height: 480,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: true,
        stream_slot: None,
        generation: 1,
        state: ghostdesk_protocol::RemoteAppWindowState::PausedMinimized,
    }
}

#[test]
fn viewer_handshake_advertises_input_epoch_capability() {
    let bits = super::connection::VIEWER_FEATURE_BITS;
    assert_ne!(bits & ghostdesk_protocol::FEAT_STANDALONE_APP, 0);
    assert_ne!(bits & ghostdesk_protocol::FEAT_STANDALONE_INPUT_EPOCH, 0);
}

#[test]
fn candidate_callbacks_keep_connection_identity() {
    let shell = SessionId::new();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let ticket = Ticket {
        connection_generation: 1,
        window_id: 0,
        generation: 0,
        stream_slot: None,
        input_epoch: 1,
    };
    let old_bridge = Bridge::new(shell, Some(ticket), None, Some(10), sender.clone());
    let new_bridge = Bridge::new(
        shell,
        Some(Ticket {
            connection_generation: 2,
            ..ticket
        }),
        None,
        Some(11),
        sender,
    );
    old_bridge.select_candidate(42);
    new_bridge.select_candidate(42);

    let old = receiver
        .try_recv()
        .expect("old UI sent window-selection callback");
    let new = receiver
        .try_recv()
        .expect("new UI sent window-selection callback");
    let Intent::Select(old_shell, old_request, old_window) = old else {
        panic!("old callback must be window-selection intent");
    };
    let Intent::Select(new_shell, new_request, new_window) = new else {
        panic!("new callback must be window-selection intent");
    };
    assert_ne!(
        (old_shell, old_request, old_window),
        (new_shell, new_request, new_window),
        "candidate selection across connections must be distinguishable rather than relying only on window ID"
    );
}

#[test]
fn expired_candidates_keep_root_without_automatic_retry() {
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let root = router.create_shell("a".into());
    let child = router.create_shell("a".into());
    let other = router.create_shell("b".into());
    let mut windows = std::collections::BTreeMap::from([
        (root, window_state(root, "a")),
        (child, window_state(child, "a")),
        (other, window_state(other, "b")),
    ]);
    windows
        .get_mut(&root)
        .unwrap()
        .set_candidates(10, vec![candidate(42)]);
    assert_eq!(
        take_unattached_siblings(&mut router, &mut windows, root),
        vec![child]
    );
    assert!(windows.get_mut(&root).unwrap().expire_candidates());
    assert!(matches!(
        windows[&root].snapshot.status,
        Status::LaunchFailed { .. }
    ));
    assert_eq!(request_roots(&windows), vec![(other, true)]);
    assert!(router.shell(root).is_some());
    assert!(router.shell(other).is_some());

    windows.remove(&other);
    assert!(request_roots(&windows).is_empty());
    assert_eq!(windows.get_mut(&root).unwrap().prepare_retry(), Some(true));
    assert_eq!(request_roots(&windows), vec![(root, true)]);
    assert_eq!(windows.get_mut(&root).unwrap().prepare_retry(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_clears_connection_scoped_state_for_manual_reconnect() {
    use super::Actor;
    use ghostdesk_infrastructure::DataDirLayout;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use tokio_util::sync::CancellationToken;

    let temp = tempfile::tempdir().unwrap();
    let layout = DataDirLayout::from_root(temp.path()).unwrap();
    let runtime =
        crate::runtime::DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
            .await
            .unwrap();
    let (sender, receiver) = mpsc::unbounded_channel();
    let (done, _) = tokio::sync::watch::channel(false);
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let shell = router.create_shell("a".into());
    assert!(router.attach(shell, 42));
    let mut state = window_state(shell, "a");
    state.snapshot.window_id = 42;
    state.snapshot.generation = 3;
    state.snapshot.quality_preset = ghostdesk_ui::AppWindowQualityPreset::High;
    state.paused_slot = Some(7);
    state.request = Some(9);
    state.request_reattach = false;
    let mut actor = Actor {
        runtime,
        device: ghostdesk_domain::DeviceId::new(),
        logical_id: SessionId::new(),
        generation: 1,
        sender,
        accepting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        receiver,
        router,
        windows: BTreeMap::from([(shell, state)]),
        requests: HashMap::from([(9, shell)]),
        cancelled_requests: HashSet::from([10]),
        detached_windows: HashSet::from([42]),
        requested_icons: HashSet::from(["C:\\app.exe".into()]),
        supports_icons: true,
        supports_input_epoch: false,
        next_input_epoch: 0,
        next_request: 10,
        cancel: CancellationToken::new(),
        done,
        profile: ghostdesk_domain::StreamProfile::balanced(),
        hard_pauses: BTreeMap::new(),
        pending_activation: None,
    };

    actor.revoke_bindings();
    assert!(actor.detached_windows.is_empty());
    assert!(actor.cancelled_requests.is_empty());
    assert!(actor.requested_icons.is_empty());
    assert!(!actor.supports_icons);
    let state = &actor.windows[&shell];
    assert_eq!(state.paused_slot, None);
    assert_eq!(state.snapshot.window_id, 0);
    assert_eq!(state.snapshot.generation, 0);
    assert!(state.request_reattach);
    let mut another = window_state(SessionId::new(), "b").app;
    another.name = "another".into();
    let second_shell = actor.add(another);
    assert_eq!(
        actor.windows[&second_shell].snapshot.quality_preset,
        ghostdesk_ui::AppWindowQualityPreset::High
    );

    let queued = window_state(SessionId::new(), "c").app;
    actor.sender.send(Intent::Launch(queued.clone())).unwrap();
    actor.end_revoked("Remote revoked permission".into());
    assert!(!actor.accepting.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(actor.windows.len(), 3);
    assert!(actor.windows.values().all(|state| matches!(
        &state.snapshot.status,
        Status::SessionEnded { message } if message.contains("Remote revoked permission")
    )));
    let session = super::Session {
        sender: actor.sender.clone(),
        accepting: actor.accepting.clone(),
        cancel: CancellationToken::new(),
        done: tokio::sync::watch::channel(false).1,
    };
    assert!(session.launch(queued).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_activation_supersedes_reverts_and_retires_on_generation() {
    use ghostdesk_infrastructure::DataDirLayout;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use tokio_util::sync::CancellationToken;

    let temp = tempfile::tempdir().unwrap();
    let layout = DataDirLayout::from_root(temp.path()).unwrap();
    let runtime =
        crate::runtime::DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
            .await
            .unwrap();
    let (sender, receiver) = mpsc::unbounded_channel();
    let (done, _) = tokio::sync::watch::channel(false);
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let shell_a = router.create_shell("a".into());
    let shell_b = router.create_shell("b".into());
    assert!(router.attach(shell_a, 7));
    assert!(router.attach(shell_b, 8));
    let make_state = |shell: SessionId, window_id: u64, sender: &mpsc::UnboundedSender<Intent>| {
        let mut state = window_state(shell, "app");
        state.snapshot.status = Status::Streaming;
        state.snapshot.window_id = window_id;
        state.snapshot.stream_slot = Some(window_id as u16);
        state.snapshot.generation = 1;
        state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
        state.bridge = Bridge::new(shell, None, None, None, sender.clone());
        state
    };
    let state_a = make_state(shell_a, 7, &sender);
    let state_b = make_state(shell_b, 8, &sender);
    let mut actor = Actor {
        runtime,
        device: ghostdesk_domain::DeviceId::new(),
        logical_id: SessionId::new(),
        generation: 1,
        sender,
        accepting: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        receiver,
        router,
        windows: BTreeMap::from([(shell_a, state_a), (shell_b, state_b)]),
        requests: HashMap::new(),
        cancelled_requests: HashSet::new(),
        detached_windows: HashSet::new(),
        requested_icons: HashSet::new(),
        supports_icons: false,
        supports_input_epoch: false,
        next_input_epoch: 0,
        next_request: 0,
        cancel: CancellationToken::new(),
        done,
        profile: ghostdesk_domain::StreamProfile::balanced(),
        hard_pauses: BTreeMap::new(),
        pending_activation: None,
    };

    actor.begin_pending_activation(shell_a, 7, 1);
    assert_eq!(
        actor.windows[&shell_a].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert!(actor.pending_activation.is_some_and(|p| p.shell == shell_a));

    let transition = actor.begin_pending_activation(shell_b, 8, 1);
    assert_eq!(
        actor.windows[&shell_a].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Background,
        "old shell must leave active state when B supersedes A"
    );
    assert_eq!(
        actor.windows[&shell_b].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert!(actor.pending_activation.is_some_and(|p| p.shell == shell_b));

    actor.rollback_pending_activation(transition);
    assert_eq!(
        actor.windows[&shell_a].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert_eq!(
        actor.windows[&shell_b].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Background
    );
    assert!(actor.pending_activation.is_some_and(|p| p.shell == shell_a));

    actor.begin_pending_activation(shell_b, 8, 1);
    {
        let state = actor.windows.get_mut(&shell_b).unwrap();
        assert!(super::state::apply_soft_pause(
            &mut state.snapshot,
            1,
            ghostdesk_protocol::AppWindowPauseReason::Occluded,
            true,
        ));
        assert_eq!(
            state.snapshot.control_state,
            ghostdesk_ui::AppWindowControlState::Blocked(
                ghostdesk_ui::AppWindowInputBlock::ObstructionPersistent
            )
        );
    }
    actor.clear_pending_target(shell_b, 8, 1);
    assert!(actor.pending_activation.is_none());
    actor.begin_pending_activation(shell_a, 7, 1);
    assert_eq!(
        actor.windows[&shell_a].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Activating
    );
    assert!(actor.pending_activation.is_some_and(|p| p.shell == shell_a));

    let ticket = Ticket {
        connection_generation: 1,
        window_id: 7,
        generation: 1,
        stream_slot: Some(7),
        input_epoch: 1,
    };
    let state = actor.windows.get_mut(&shell_a).unwrap();
    state.ticket = Some(ticket);
    state.set_continuity(Some(super::bridge::InputContinuity {
        connection_generation: 1,
        window_id: 7,
        input_epoch: 1,
    }));
    {
        let state = actor.windows.get_mut(&shell_a).unwrap();
        state.snapshot.control_state = ghostdesk_ui::AppWindowControlState::Background;
    }
    actor.pending_activation = None;
    assert!(
        !actor
            .write_activation_command(
                shell_a,
                ticket,
                ghostdesk_protocol::RemoteAppWindowCommand::Focus,
                std::future::ready(Err(ghostdesk_application::AppError::Transport(
                    "write failed".into()
                ))),
            )
            .await
    );
    assert!(actor.pending_activation.is_none());
    assert_eq!(
        actor.windows[&shell_a].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Background,
        "write failure must not leave optimistic active state behind"
    );

    actor.begin_pending_activation(shell_a, 7, 1);
    actor.windows.get_mut(&shell_a).unwrap().snapshot.generation = 2;
    actor
        .windows
        .get_mut(&shell_a)
        .unwrap()
        .snapshot
        .control_state = ghostdesk_ui::AppWindowControlState::Activating;
    actor.retire_pending_generation(shell_a, 7, 2);
    assert!(actor.pending_activation.is_none());
    assert_eq!(
        actor.windows[&shell_a].snapshot.control_state,
        ghostdesk_ui::AppWindowControlState::Background
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_revokes_input_continuity_but_keeps_command_tickets() {
    use ghostdesk_infrastructure::DataDirLayout;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use tokio_util::sync::CancellationToken;

    let temp = tempfile::tempdir().unwrap();
    let layout = DataDirLayout::from_root(temp.path()).unwrap();
    let runtime =
        crate::runtime::DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
            .await
            .unwrap();
    let commands = runtime.take_window_command_receiver().unwrap();
    while commands.try_recv().is_ok() {}

    let (sender, _intents) = mpsc::unbounded_channel();
    let (_unused_sender, actor_receiver) = mpsc::unbounded_channel();
    let (done, _) = tokio::sync::watch::channel(false);
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let soft = router.create_shell("soft".into());
    let minimized = router.create_shell("minimized".into());
    let budget = router.create_shell("budget".into());
    assert!(router.attach(soft, 7));
    assert!(router.attach(minimized, 8));
    assert!(router.attach(budget, 9));

    let make_state = |shell: SessionId, app_id: &str, window_id: u64, slot: u16| {
        let mut state = window_state(shell, app_id);
        state.snapshot.status = Status::Streaming;
        state.snapshot.window_id = window_id;
        state.snapshot.stream_slot = Some(slot);
        state.snapshot.generation = 1;
        state.snapshot.control_state = AppWindowControlState::Ready;
        let ticket = Ticket {
            connection_generation: 1,
            window_id,
            generation: 1,
            stream_slot: Some(slot),
            input_epoch: 1,
        };
        state.ticket = Some(ticket);
        state.set_continuity(Some(InputContinuity {
            connection_generation: 1,
            window_id,
            input_epoch: 1,
        }));
        state.bridge = Bridge::new(shell, Some(ticket), state.continuity, None, sender.clone());
        state
    };
    let mut soft_state = make_state(soft, "soft", 7, 1);
    soft_state.frames = Some(Arc::new(ghostdesk_media::AtomicLatestFrameSlot::new()));
    let windows = BTreeMap::from([
        (soft, soft_state),
        (minimized, make_state(minimized, "minimized", 8, 2)),
        (budget, make_state(budget, "budget", 9, 3)),
    ]);
    let mut actor = Actor {
        runtime,
        device: ghostdesk_domain::DeviceId::new(),
        logical_id: SessionId::new(),
        generation: 1,
        sender,
        accepting: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        receiver: actor_receiver,
        router,
        windows,
        requests: HashMap::new(),
        cancelled_requests: HashSet::new(),
        detached_windows: HashSet::new(),
        requested_icons: HashSet::new(),
        supports_icons: false,
        supports_input_epoch: true,
        next_input_epoch: 1,
        next_request: 0,
        cancel: CancellationToken::new(),
        done,
        profile: ghostdesk_domain::StreamProfile::balanced(),
        hard_pauses: BTreeMap::new(),
        pending_activation: None,
    };

    let descriptor = |window_id: u64,
                      app_id: &str,
                      state: ghostdesk_protocol::RemoteAppWindowState,
                      slot: Option<u16>,
                      generation: u64| {
        let mut item = candidate(window_id);
        item.app_id = app_id.into();
        item.state = state;
        item.stream_slot = slot;
        item.generation = generation;
        item.focused = false;
        item
    };
    actor.catalog_with(
        vec![
            descriptor(
                7,
                "soft",
                ghostdesk_protocol::RemoteAppWindowState::Streaming,
                Some(1),
                1,
            ),
            descriptor(
                8,
                "minimized",
                ghostdesk_protocol::RemoteAppWindowState::PausedMinimized,
                None,
                2,
            ),
            descriptor(
                9,
                "budget",
                ghostdesk_protocol::RemoteAppWindowState::PausedBudget,
                None,
                2,
            ),
        ],
        |_| {},
    );

    let minimized_ticket = Ticket {
        connection_generation: 1,
        window_id: 8,
        generation: 2,
        stream_slot: None,
        input_epoch: 0,
    };
    let budget_ticket = Ticket {
        connection_generation: 1,
        window_id: 9,
        generation: 2,
        stream_slot: None,
        input_epoch: 0,
    };
    assert_eq!(actor.windows[&minimized].ticket, Some(minimized_ticket));
    assert_eq!(actor.windows[&budget].ticket, Some(budget_ticket));
    assert!(
        actor.windows[&minimized].command_ticket_matches(minimized_ticket),
        "PausedMinimized must allow Restore"
    );
    assert!(
        actor.windows[&budget].command_ticket_matches(budget_ticket),
        "PausedBudget must allow Focus"
    );
    assert!(!actor.windows[&minimized].command_ticket_matches(Ticket {
        input_epoch: 1,
        ..minimized_ticket
    }));

    let (old_ticket, old_continuity) = {
        let state = &actor.windows[&soft];
        (state.ticket.unwrap(), state.continuity.unwrap())
    };
    {
        let state = actor.windows.get_mut(&soft).unwrap();
        state.set_continuity(None);
        assert!(super::state::apply_soft_pause(
            &mut state.snapshot,
            1,
            ghostdesk_protocol::AppWindowPauseReason::FocusLost,
            false,
        ));
    }
    actor.publish(soft);
    let state = &actor.windows[&soft];
    assert!(state.continuity.is_none());
    assert_eq!(state.snapshot.input_epoch, 0);
    let current_ticket = state
        .ticket
        .expect("soft pause must not clear command ticket");
    assert_eq!(current_ticket.input_epoch, 0);
    assert_eq!(current_ticket.stream_slot, Some(1));
    assert!(state.command_ticket_matches(current_ticket));
    assert!(!state.command_ticket_matches(old_ticket));

    let press = AppWindowInputEvent::Button {
        pos: Default::default(),
        button: ghostdesk_protocol::MouseButton::Left,
        state: ghostdesk_protocol::KeyState::Pressed,
    };
    let release = || AppWindowInputEvent::Button {
        pos: Default::default(),
        button: ghostdesk_protocol::MouseButton::Left,
        state: ghostdesk_protocol::KeyState::Released,
    };
    assert!(
        actor
            .input_message(soft, Some(old_ticket), Some(old_continuity), press)
            .is_none(),
        "soft pause must reject stale press"
    );
    assert!(
        actor
            .input_message(soft, Some(old_ticket), Some(old_continuity), release())
            .is_none(),
        "soft pause must reject stale release"
    );
    assert!(
        actor
            .input_message(soft, Some(current_ticket), None, release())
            .is_none(),
        "release must not bypass when there is no continuity chain during soft pause"
    );
}

fn streaming_descriptor(
    slot: u16,
    generation: u64,
) -> ghostdesk_protocol::RemoteAppWindowDescriptor {
    let mut item = candidate(7);
    item.app_id = "app".into();
    item.stream_slot = Some(slot);
    item.generation = generation;
    item.state = ghostdesk_protocol::RemoteAppWindowState::Streaming;
    item.width = 800;
    item.height = 600;
    item
}

fn take_upsert(
    commands: &crossbeam_channel::Receiver<crate::runtime::WindowCommand>,
    shell: SessionId,
) -> (
    Snapshot,
    Arc<dyn StandaloneAppWindowBridge>,
    Option<TestFrameSlot>,
) {
    loop {
        let command = commands
            .try_recv()
            .expect("missing expected Upsert command");
        let crate::runtime::WindowCommand::Standalone(command) = command else {
            continue;
        };
        match *command {
            crate::windowing::StandaloneCommand::Upsert {
                shell_id,
                snapshot,
                bridge,
                frames,
            } if shell_id == shell => return (*snapshot, bridge, frames),
            _ => {}
        }
    }
}

fn route_intent(actor: &Actor, intent: Intent) -> Option<ghostdesk_protocol::ControlMessage> {
    let Intent::Input {
        shell,
        ticket,
        continuity,
        event,
        ..
    } = intent
    else {
        panic!("expected input Intent");
    };
    actor.input_message(shell, ticket, continuity, event)
}

fn assert_no_release_all(receiver: &mut mpsc::UnboundedReceiver<Intent>) {
    while let Ok(intent) = receiver.try_recv() {
        assert!(!matches!(
            intent,
            Intent::Input {
                event: AppWindowInputEvent::ReleaseAllModifiers,
                ..
            }
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actor_catalog_bound_path_preserves_epoch_and_atomically_replaces_presentation() {
    use ghostdesk_infrastructure::DataDirLayout;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use tokio_util::sync::CancellationToken;

    let temp = tempfile::tempdir().unwrap();
    let layout = DataDirLayout::from_root(temp.path()).unwrap();
    let runtime =
        crate::runtime::DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
            .await
            .unwrap();
    let commands = runtime.take_window_command_receiver().unwrap();
    while commands.try_recv().is_ok() {}

    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let shell = router.create_shell("app".into());
    assert!(router.attach(shell, 7));
    let initial_descriptor = streaming_descriptor(3, 1);
    let (created, removed) = router.reconcile(&[initial_descriptor]);
    assert!(created.is_empty() && removed.is_empty());
    let initial_binding = Binding {
        connection_generation: 1,
        window_id: 7,
        stream_slot: 3,
        generation: 1,
    };
    assert_eq!(router.bind(initial_binding), Some(shell));

    let (sender, mut intents) = mpsc::unbounded_channel();
    let (_unused_sender, actor_receiver) = mpsc::unbounded_channel();
    let (done, _) = tokio::sync::watch::channel(false);
    let continuity = InputContinuity {
        connection_generation: 1,
        window_id: 7,
        input_epoch: 1,
    };
    let ticket = Ticket {
        connection_generation: 1,
        window_id: 7,
        generation: 1,
        stream_slot: Some(3),
        input_epoch: 1,
    };
    let old_frames: TestFrameSlot = Arc::new(ghostdesk_media::AtomicLatestFrameSlot::new());
    let mut state = window_state(shell, "app");
    state.snapshot = Snapshot {
        status: Status::Streaming,
        window_id: 7,
        stream_slot: Some(3),
        generation: 1,
        input_epoch: 1,
        control_state: AppWindowControlState::Ready,
        remote_width: 800,
        remote_height: 600,
        dpi_scale_percent: 100,
        ..Snapshot::default()
    };
    state.frames = Some(old_frames.clone());
    state.ticket = Some(ticket);
    state.continuity = Some(continuity);
    state.bridge = Bridge::new(shell, Some(ticket), Some(continuity), None, sender.clone());
    let stale_bridge = state.bridge.clone();
    let mut actor = Actor {
        runtime,
        device: ghostdesk_domain::DeviceId::new(),
        logical_id: SessionId::new(),
        generation: 1,
        sender,
        accepting: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        receiver: actor_receiver,
        router,
        windows: BTreeMap::from([(shell, state)]),
        requests: HashMap::new(),
        cancelled_requests: HashSet::new(),
        detached_windows: HashSet::new(),
        requested_icons: HashSet::new(),
        supports_icons: false,
        supports_input_epoch: true,
        next_input_epoch: 1,
        next_request: 0,
        cancel: CancellationToken::new(),
        done,
        profile: ghostdesk_domain::StreamProfile::balanced(),
        hard_pauses: BTreeMap::new(),
        pending_activation: None,
    };

    let initial_ui_bridge: Arc<dyn StandaloneAppWindowBridge> = stale_bridge.clone();
    let mut interaction =
        WindowInteraction::new(actor.windows[&shell].snapshot.clone(), initial_ui_bridge);
    interaction.set_focused(true);
    let initial_presentation = interaction.presentation().unwrap();
    initial_presentation.mark_painted();
    assert!(interaction.accepts_input());

    let mut unbound = Vec::new();
    actor.catalog_with(vec![streaming_descriptor(4, 2)], |window_id| {
        unbound.push(window_id);
    });
    assert!(unbound.contains(&7));
    let (catalog_snapshot, catalog_bridge, catalog_frames) = take_upsert(&commands, shell);
    assert_eq!(catalog_snapshot.binding(), (7, Some(4), 2));
    assert_eq!(catalog_snapshot.input_epoch, 1);
    assert!(matches!(catalog_snapshot.status, Status::Launching { .. }));
    assert!(catalog_frames.is_none());
    assert_eq!(actor.windows[&shell].continuity, Some(continuity));
    assert_eq!(actor.next_input_epoch, 1);

    let catalog_intent_bridge = catalog_bridge.clone();
    let transition = interaction.apply_binding(catalog_snapshot, catalog_bridge, false, false);
    assert!(transition.presentation_reset);
    assert!(!transition.input_reset);
    let catalog_presentation = interaction.presentation();
    assert!(
        catalog_presentation.is_none(),
        "Catalog->Bound gap must revoke previous presentation"
    );
    initial_presentation.mark_painted();
    assert!(!interaction.accepts_input());

    catalog_intent_bridge.send_input(AppWindowInputEvent::Button {
        pos: Default::default(),
        button: ghostdesk_protocol::MouseButton::Left,
        state: ghostdesk_protocol::KeyState::Pressed,
    });
    let pressed = intents.try_recv().expect("Catalog regular press Intent");
    assert!(
        route_intent(&actor, pressed).is_none(),
        "must not send regular press during Catalog->Bound gap"
    );

    let new_frames: TestFrameSlot = Arc::new(ghostdesk_media::AtomicLatestFrameSlot::new());
    let binder_frames = new_frames.clone();
    actor
        .bound_with(
            Binding {
                connection_generation: 1,
                window_id: 7,
                stream_slot: 4,
                generation: 2,
            },
            (1024, 768, 125),
            move |window_id, slot, generation, width, height| {
                assert_eq!(
                    (window_id, slot, generation, width, height),
                    (7, 4, 2, 1024, 768)
                );
                std::future::ready(Ok::<TestFrameSlot, ghostdesk_application::AppError>(
                    binder_frames,
                ))
            },
        )
        .await;
    let (bound_snapshot, bound_bridge, bound_frames) = take_upsert(&commands, shell);
    assert_eq!(bound_snapshot.binding(), (7, Some(4), 2));
    assert_eq!(bound_snapshot.input_epoch, 1);
    assert_eq!(bound_snapshot.status, Status::Streaming);
    let bound_frames =
        bound_frames.expect("Bound must atomically publish new frame slot with snapshot");
    assert!(Arc::ptr_eq(&bound_frames, &new_frames));
    assert!(!Arc::ptr_eq(&bound_frames, &old_frames));
    assert_eq!(
        actor.windows[&shell].ticket,
        Some(Ticket {
            connection_generation: 1,
            window_id: 7,
            generation: 2,
            stream_slot: Some(4),
            input_epoch: 1,
        })
    );

    let transition = interaction.apply_binding(bound_snapshot, bound_bridge, false, false);
    assert!(transition.presentation_reset);
    assert!(!transition.input_reset);
    let bound_presentation = interaction.presentation().unwrap();
    assert!(!bound_presentation.same_generation(&initial_presentation));
    assert!(catalog_presentation.is_none());
    assert!(!bound_presentation.is_painted());
    initial_presentation.mark_painted();
    assert!(
        !interaction.accepts_input(),
        "rendering from an old generation must not authorize Bound's new first frame"
    );

    stale_bridge.send_input(AppWindowInputEvent::Button {
        pos: Default::default(),
        button: ghostdesk_protocol::MouseButton::Left,
        state: ghostdesk_protocol::KeyState::Released,
    });
    let release = intents
        .try_recv()
        .expect("old bridge paired release Intent");
    let message =
        route_intent(&actor, release).expect("continuous epoch must allow paired release");
    match message {
        ghostdesk_protocol::ControlMessage::AppWindowInputEpoch {
            window_id: 7,
            stream_slot: 4,
            generation: 2,
            input_epoch: 1,
            event:
                ghostdesk_protocol::AppWindowInputEvent::Button {
                    state: ghostdesk_protocol::KeyState::Released,
                    ..
                },
        } => {}
        other => panic!("unexpected old-bridge release route: {other:?}"),
    }

    bound_presentation.mark_painted();
    interaction.sync_capture_observer();
    interaction.send_input(AppWindowInputEvent::Text { text: "ok".into() });
    let accepted = intents
        .try_recv()
        .expect("regular input Intent after new first frame");
    assert!(
        matches!(
            route_intent(&actor, accepted),
            Some(ghostdesk_protocol::ControlMessage::AppWindowInputEpoch {
                window_id: 7,
                stream_slot: 4,
                generation: 2,
                input_epoch: 1,
                ..
            })
        ),
        "regular input may resume only after real presentation"
    );
    assert_no_release_all(&mut intents);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_rebind_blocked_catalog_and_reconnect_attempt_clamping() {
    use ghostdesk_infrastructure::DataDirLayout;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use tokio_util::sync::CancellationToken;

    let temp = tempfile::tempdir().unwrap();
    let layout = DataDirLayout::from_root(temp.path()).unwrap();
    let runtime =
        crate::runtime::DesktopRuntime::start(tokio::runtime::Handle::current(), layout, true)
            .await
            .unwrap();
    let _commands = runtime.take_window_command_receiver().unwrap();
    let (sender, _intents) = mpsc::unbounded_channel();
    let (_unused_sender, actor_receiver) = mpsc::unbounded_channel();
    let (done, _) = tokio::sync::watch::channel(false);
    let mut router = Router::default();
    assert!(router.begin_connection(1));
    let shell_legacy = router.create_shell("legacy".into());
    let shell_blocked = router.create_shell("blocked".into());
    assert!(router.attach(shell_legacy, 7));
    assert!(router.attach(shell_blocked, 8));

    let mut legacy_state = window_state(shell_legacy, "legacy");
    legacy_state.snapshot.status = Status::Streaming;
    legacy_state.snapshot.window_id = 7;
    legacy_state.snapshot.stream_slot = Some(1);
    legacy_state.snapshot.generation = 1;
    legacy_state.snapshot.input_epoch = 1;
    legacy_state.continuity = Some(InputContinuity {
        connection_generation: 1,
        window_id: 7,
        input_epoch: 1,
    });

    let mut blocked_state = window_state(shell_blocked, "blocked");
    blocked_state.snapshot.status = Status::Streaming;
    blocked_state.snapshot.window_id = 8;
    blocked_state.snapshot.stream_slot = Some(2);
    blocked_state.snapshot.generation = 1;
    blocked_state.snapshot.control_state =
        AppWindowControlState::Blocked(ghostdesk_ui::AppWindowInputBlock::FocusLost);
    blocked_state.continuity = None;
    blocked_state.snapshot.input_epoch = 0;

    let mut actor = Actor {
        runtime,
        device: ghostdesk_domain::DeviceId::new(),
        logical_id: SessionId::new(),
        generation: 1,
        sender,
        accepting: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        receiver: actor_receiver,
        router,
        windows: BTreeMap::from([(shell_legacy, legacy_state), (shell_blocked, blocked_state)]),
        requests: HashMap::new(),
        cancelled_requests: HashSet::new(),
        detached_windows: HashSet::new(),
        requested_icons: HashSet::new(),
        supports_icons: false,
        supports_input_epoch: false,
        next_input_epoch: 5,
        next_request: 0,
        cancel: CancellationToken::new(),
        done,
        profile: ghostdesk_domain::StreamProfile::balanced(),
        hard_pauses: BTreeMap::new(),
        pending_activation: None,
    };

    let mut item_legacy = candidate(7);
    item_legacy.app_id = "legacy".into();
    item_legacy.state = ghostdesk_protocol::RemoteAppWindowState::Streaming;
    item_legacy.stream_slot = Some(3);
    item_legacy.generation = 2;
    item_legacy.focused = true;

    let mut item_blocked = candidate(8);
    item_blocked.app_id = "blocked".into();
    item_blocked.state = ghostdesk_protocol::RemoteAppWindowState::Streaming;
    item_blocked.stream_slot = Some(2);
    item_blocked.generation = 1;
    item_blocked.focused = false;

    actor.catalog_with(vec![item_legacy, item_blocked], |_| {});

    assert_eq!(
        actor.windows[&shell_legacy]
            .continuity
            .map(|c| c.input_epoch),
        Some(6),
        "when legacy protocol does not support input_epoch and binding changes, old continuity must not be reused"
    );
    assert!(
        actor.windows[&shell_blocked].continuity.is_none(),
        "unfocused window still in Blocked(_) must not mint a new input_epoch on same-generation catalog refresh"
    );
    assert_eq!(actor.windows[&shell_blocked].snapshot.input_epoch, 0);
    assert_eq!(actor.next_input_epoch, 6);

    actor.disconnected(4);
    assert_eq!(
        actor.windows[&shell_legacy].snapshot.status,
        Status::Reconnecting {
            attempt: 3,
            max_attempts: 3,
        }
    );
}
