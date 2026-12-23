//! @author kongweiguang

use super::*;

fn catalog(title: &str) -> ghostdesk_application::ControlMessage {
    ghostdesk_application::ControlMessage::AppWindowCatalogUpdate {
        windows: vec![ghostdesk_protocol::RemoteAppWindowDescriptor {
            window_id: 1,
            parent_window_id: None,
            app_id: "dbx".to_owned(),
            title: title.to_owned(),
            kind: ghostdesk_protocol::RemoteAppWindowKind::Main,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            dpi_scale_percent: 100,
            minimized: false,
            maximized: false,
            focused: true,
            stream_slot: Some(1),
            generation: 1,
            state: ghostdesk_protocol::RemoteAppWindowState::Streaming,
        }],
    }
}

fn bound() -> ghostdesk_application::ControlMessage {
    ghostdesk_application::ControlMessage::AppWindowStreamBound {
        window_id: 1,
        stream_slot: 1,
        generation: 1,
        width: 800,
        height: 600,
        dpi_scale_percent: 100,
    }
}

#[test]
fn catalog_update_stays_before_binding_after_coalescing() {
    let mut queue = VecDeque::new();
    coalesce_pending_control(&mut queue, catalog("Old Title"));
    coalesce_pending_control(&mut queue, bound());
    coalesce_pending_control(&mut queue, catalog("New Title"));

    let kinds: Vec<&'static str> = queue
        .iter()
        .map(|message| match message {
            ghostdesk_application::ControlMessage::AppWindowCatalogUpdate { .. } => "catalog",
            ghostdesk_application::ControlMessage::AppWindowStreamBound { .. } => "bound",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["catalog", "bound"],
        "catalog must be replaced in place and stay before stream binding"
    );
    match &queue[0] {
        ghostdesk_application::ControlMessage::AppWindowCatalogUpdate { windows } => {
            assert_eq!(windows[0].title, "New Title");
        }
        other => panic!("first entry must be the refreshed catalog snapshot, got {other:?}"),
    }
}

#[test]
fn pause_notice_replaces_in_place() {
    let mut queue = VecDeque::new();
    coalesce_pending_control(
        &mut queue,
        ghostdesk_application::ControlMessage::AppWindowPauseNotice {
            window_id: 7,
            generation: 1,
            reason: ghostdesk_protocol::AppWindowPauseReason::FocusLost,
        },
    );
    coalesce_pending_control(&mut queue, bound());
    coalesce_pending_control(
        &mut queue,
        ghostdesk_application::ControlMessage::AppWindowPauseNotice {
            window_id: 7,
            generation: 1,
            reason: ghostdesk_protocol::AppWindowPauseReason::Minimized,
        },
    );
    assert_eq!(queue.len(), 2);
    assert!(matches!(
        queue[0],
        ghostdesk_application::ControlMessage::AppWindowPauseNotice {
            reason: ghostdesk_protocol::AppWindowPauseReason::Minimized,
            ..
        }
    ));
}

#[test]
fn pause_notice_coalesces_only_within_same_generation() {
    let mut queue = VecDeque::new();
    let notice = |generation, reason| ghostdesk_application::ControlMessage::AppWindowPauseNotice {
        window_id: 7,
        generation,
        reason,
    };
    coalesce_pending_control(
        &mut queue,
        notice(1, ghostdesk_protocol::AppWindowPauseReason::Locked),
    );
    coalesce_pending_control(&mut queue, catalog("Old Title"));
    coalesce_pending_control(
        &mut queue,
        notice(2, ghostdesk_protocol::AppWindowPauseReason::FocusLost),
    );
    assert_eq!(queue.len(), 3);
    assert!(matches!(
        &queue[0],
        ghostdesk_application::ControlMessage::AppWindowPauseNotice { generation: 1, .. }
    ));
    assert!(matches!(
        &queue[1],
        ghostdesk_application::ControlMessage::AppWindowCatalogUpdate { .. }
    ));
    assert!(matches!(
        &queue[2],
        ghostdesk_application::ControlMessage::AppWindowPauseNotice { generation: 2, .. }
    ));
}

#[test]
fn soft_notice_never_overwrites_hard_notice() {
    let mut queue = VecDeque::new();
    coalesce_pending_control(
        &mut queue,
        ghostdesk_application::ControlMessage::AppWindowPauseNotice {
            window_id: 7,
            generation: 1,
            reason: ghostdesk_protocol::AppWindowPauseReason::UacOrSecureDesktop,
        },
    );
    coalesce_pending_control(
        &mut queue,
        ghostdesk_application::ControlMessage::AppWindowPauseNotice {
            window_id: 7,
            generation: 1,
            reason: ghostdesk_protocol::AppWindowPauseReason::FocusLost,
        },
    );
    assert!(matches!(
        queue[0],
        ghostdesk_application::ControlMessage::AppWindowPauseNotice {
            reason: ghostdesk_protocol::AppWindowPauseReason::UacOrSecureDesktop,
            ..
        }
    ));
}

#[test]
fn invalidated_binding_keeps_sibling_clicks_and_release_barriers() {
    let press = |window_id: u64, stream_slot: u16, generation: u64| {
        ghostdesk_application::ControlMessage::AppWindowInput {
            window_id,
            stream_slot,
            generation,
            event: ghostdesk_protocol::AppWindowInputEvent::Button {
                pos: ghostdesk_protocol::NormalizedCoord::default(),
                button: ghostdesk_protocol::MouseButton::Left,
                state: ghostdesk_protocol::KeyState::Pressed,
            },
        }
    };
    let release = |window_id: u64, stream_slot: u16, generation: u64| {
        ghostdesk_application::ControlMessage::AppWindowInput {
            window_id,
            stream_slot,
            generation,
            event: ghostdesk_protocol::AppWindowInputEvent::ReleaseAll,
        }
    };
    let queued = [
        press(1, 1, 1),
        press(2, 2, 2),
        release(1, 1, 1),
        release(2, 2, 2),
    ];
    let retained: Vec<_> = queued
        .into_iter()
        .filter(|message| {
            !ghostdesk_application::host::standalone_app::input_matches_binding(message, 1, 1, 1)
        })
        .collect();
    assert_eq!(retained.len(), 2);
    assert!(retained.iter().all(|message| matches!(
        message,
        ghostdesk_application::ControlMessage::AppWindowInput { window_id: 2, .. }
    )));
    assert!(matches!(
        &retained[1],
        ghostdesk_application::ControlMessage::AppWindowInput {
            event: ghostdesk_protocol::AppWindowInputEvent::ReleaseAll,
            ..
        }
    ));
}

#[test]
fn media_denied_separates_interactive_capture_failure_from_desktop_barriers() {
    assert_eq!(media_denied_pause(Ok(())), Pause::CaptureError);
    assert_eq!(media_denied_pause(Err(Pause::Locked)), Pause::Locked);
    assert_eq!(
        media_denied_pause(Err(Pause::UacOrSecureDesktop)),
        Pause::UacOrSecureDesktop
    );
}

#[test]
fn held_input_rebind_plan_preserves_resize_and_releases_terminal_states() {
    let rect = ghostdesk_application::DiscoveredWindowRect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    let window = ghostdesk_application::DiscoveredWindow {
        window_id: 7,
        parent_window_id: None,
        token: ghostdesk_application::WindowInstanceToken {
            handle: ghostdesk_application::NativeWindowHandle(1007),
            pid: 30,
            process_create_time_100ns: 20,
            class_name: "App".into(),
        },
        app_id: "app".into(),
        title: "Window".into(),
        kind: ghostdesk_application::DiscoveredWindowKind::Main,
        rect,
        client_rect: rect,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: false,
        z_order: 0,
    };
    let mut session = WindowSession::default();
    session.reconcile([window.clone()]);
    let held = (7, 1, 1);
    assert_eq!(
        held_binding_action(&session, held, Some((&window, true))),
        HeldBindingAction::Keep
    );
    assert_eq!(
        held_binding_action(&session, held, Some((&window, false))),
        HeldBindingAction::Release,
        "invalidated token must release held keys"
    );

    let mut resized = window.clone();
    resized.rect.width += 200;
    session.reconcile([resized.clone()]);
    let item = session
        .catalog()
        .find(|item| item.window_id == 7)
        .expect("window still in catalog");
    assert_eq!(
        held_binding_action(&session, held, Some((&resized, true))),
        HeldBindingAction::Rebind {
            stream_slot: item.stream_slot.unwrap(),
            generation: item.generation,
            handle: 1007,
        }
    );

    for reason in [Pause::Minimized, Pause::Locked, Pause::UacOrSecureDesktop] {
        let mut paused = WindowSession::default();
        let mut snapshot_window = window.clone();
        if reason == Pause::Minimized {
            snapshot_window.minimized = true;
        }
        paused.reconcile([snapshot_window.clone()]);
        paused.pause(7, reason);
        paused.reconcile([snapshot_window.clone()]);
        assert_eq!(
            held_binding_action(&paused, held, Some((&snapshot_window, true))),
            HeldBindingAction::Release,
            "paused state must release held keys"
        );
    }
    let mut budget = WindowSession::default();
    budget.reconcile([window.clone()]);
    let others: Vec<_> = (8..=11)
        .map(|id| {
            let mut extra = window.clone();
            extra.window_id = id;
            extra.title = format!("Window {id}");
            extra.token.handle = ghostdesk_application::NativeWindowHandle(1000 + id);
            extra
        })
        .collect();
    let mut all = vec![window.clone()];
    all.extend(others.iter().cloned());
    for id in 8..=11 {
        budget.focus(id);
    }
    budget.reconcile(all);
    let after = budget
        .catalog()
        .find(|item| item.window_id == 7)
        .expect("window catalog");
    assert_eq!(
        after.state,
        ghostdesk_protocol::RemoteAppWindowState::PausedBudget
    );
    assert!(after.stream_slot.is_none());
    assert_eq!(
        held_binding_action(&budget, held, Some((&window, true))),
        HeldBindingAction::Release,
        "budget pause losing stream slot must release held keys"
    );
    session.reconcile([]);
    assert_eq!(
        held_binding_action(&session, held, None),
        HeldBindingAction::Release,
        "closed window must release held keys"
    );
    assert_eq!(
        held_binding_action(&session, held, Some((&window, true))),
        HeldBindingAction::Release,
        "closed window must not be rebound"
    );
}

#[test]
fn activation_catalog_fallback_prevents_duplicate_catalog_updates() {
    assert!(!activation_catalog_fallback(true, false));
    assert!(!activation_catalog_fallback(true, true));
    assert!(activation_catalog_fallback(false, false));
    assert!(!activation_catalog_fallback(false, true));
}

#[test]
fn budget_suspended_focus_allocates_stream_before_activation_result() {
    fn window(id: u64) -> ghostdesk_application::DiscoveredWindow {
        let rect = ghostdesk_application::DiscoveredWindowRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        ghostdesk_application::DiscoveredWindow {
            window_id: id,
            parent_window_id: None,
            token: ghostdesk_application::WindowInstanceToken {
                handle: ghostdesk_application::NativeWindowHandle(1000 + id),
                pid: 30,
                process_create_time_100ns: 20,
                class_name: "App".into(),
            },
            app_id: format!("app-{id}"),
            title: format!("Window {id}"),
            kind: ghostdesk_application::DiscoveredWindowKind::Main,
            rect,
            client_rect: rect,
            dpi_scale_percent: 100,
            minimized: false,
            maximized: false,
            focused: false,
            z_order: 0,
        }
    }

    let windows: Vec<_> = (1..=5).map(window).collect();
    let suspended = windows[4].clone();
    let mut session = WindowSession::default();
    session.reconcile(windows.clone());
    let before = session
        .catalog()
        .find(|item| item.window_id == suspended.window_id)
        .expect("budget-paused window in catalog");
    assert!(before.stream_slot.is_none());
    let old_generation = before.generation;
    assert!(activation_needs_scan(&session, &suspended, false));
    session.prioritize(suspended.window_id);
    session.reconcile(windows);
    let after = session
        .catalog()
        .find(|item| item.window_id == suspended.window_id)
        .expect("prioritized window in catalog")
        .clone();
    let slot = after
        .stream_slot
        .expect("budget-paused window should immediately allocate a stream slot");
    assert_ne!(after.generation, old_generation);
    assert!(
        session
            .bound(suspended.window_id, slot, after.generation)
            .is_some()
    );
    assert!(!activation_needs_scan(&session, &suspended, false));
    assert!(activation_needs_scan(&session, &suspended, true));
    for request_result in [false, true] {
        let hooks = activation::ActivationHooks {
            is_foreground: Box::new(|_| false),
            is_iconic: Box::new(|_| false),
            show_restore: Box::new(|_| {}),
            set_foreground: Box::new(move |_, _| request_result),
            occluded: Box::new(|_| false),
        };
        let mut controller = activation::ActivationController::default();
        let request = activation::ActivationRequest {
            request_id: 1,
            window_id: suspended.window_id,
            generation: after.generation,
            handle: 1005,
            window_instance: activation::ActivationWindowInstance {
                handle: 1005,
                pid: 30,
                process_create_time_100ns: 20,
            },
            command: activation::ActivationCommand::Focus,
        };
        let effects = controller.begin(request, &hooks, Instant::now());
        if request_result {
            assert!(effects.is_empty());
            assert!(controller.pending().is_some());
        } else {
            assert!(matches!(
                effects.as_slice(),
                [activation::ActivationEffect::Failed { .. }]
            ));
        }
        assert!(
            session
                .bound(suspended.window_id, slot, after.generation)
                .is_some()
        );
    }
}

fn recovery_window() -> ghostdesk_application::DiscoveredWindow {
    let rect = ghostdesk_application::DiscoveredWindowRect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    ghostdesk_application::DiscoveredWindow {
        window_id: 7,
        parent_window_id: None,
        token: ghostdesk_application::WindowInstanceToken {
            handle: ghostdesk_application::NativeWindowHandle(1007),
            pid: 30,
            process_create_time_100ns: 20,
            class_name: "App".into(),
        },
        app_id: "app".into(),
        title: "Window".into(),
        kind: ghostdesk_application::DiscoveredWindowKind::Main,
        rect,
        client_rect: rect,
        dpi_scale_percent: 100,
        minimized: false,
        maximized: false,
        focused: true,
        z_order: 0,
    }
}

#[test]
fn stale_binding_press_is_rejected_but_same_epoch_release_rebinds() {
    let mut session = WindowSession::default();
    let original = recovery_window();
    session.reconcile([original.clone()]);
    let first = session.catalog().next().unwrap().clone();
    let first_slot = first.stream_slot.unwrap();
    let epoch = 17;
    assert!(session.adopt_input_epoch(7, first_slot, first.generation, epoch, &original));

    let mut resized = original.clone();
    resized.rect.width += 200;
    session.reconcile([resized.clone()]);
    let second = session.catalog().next().unwrap().clone();
    let second_slot = second.stream_slot.unwrap();
    assert_ne!(
        (first_slot, first.generation),
        (second_slot, second.generation)
    );

    let old_binding = InputBindingRef {
        window_id: 7,
        stream_slot: first_slot,
        generation: first.generation,
        input_epoch: Some(epoch),
    };
    let press = ghostdesk_protocol::AppWindowInputEvent::Button {
        pos: ghostdesk_protocol::NormalizedCoord::default(),
        button: ghostdesk_protocol::MouseButton::Left,
        state: ghostdesk_protocol::KeyState::Pressed,
    };
    assert!(
        resolve_input_binding(&mut session, old_binding, false, &press, &resized).is_none(),
        "stale binding press must not bypass binding verification and inject into new window"
    );
    let key_press = ghostdesk_protocol::AppWindowInputEvent::Key {
        scancode: 0x1e,
        hid_usage: Some(0x04),
        state: ghostdesk_protocol::KeyState::Pressed,
        modifiers: ghostdesk_protocol::ModifierFlags::default(),
    };
    assert!(
        resolve_input_binding(&mut session, old_binding, false, &key_press, &resized).is_none(),
        "stale binding key press must not inject across bindings either"
    );

    let release = ghostdesk_protocol::AppWindowInputEvent::Button {
        pos: ghostdesk_protocol::NormalizedCoord::default(),
        button: ghostdesk_protocol::MouseButton::Left,
        state: ghostdesk_protocol::KeyState::Released,
    };
    assert_eq!(
        resolve_input_binding(&mut session, old_binding, true, &release, &resized),
        Some((second_slot, second.generation, epoch))
    );
    let key_release = ghostdesk_protocol::AppWindowInputEvent::Key {
        scancode: 0x1e,
        hid_usage: Some(0x04),
        state: ghostdesk_protocol::KeyState::Released,
        modifiers: ghostdesk_protocol::ModifierFlags::default(),
    };
    assert_eq!(
        resolve_input_binding(&mut session, old_binding, true, &key_release, &resized),
        Some((second_slot, second.generation, epoch))
    );
}

#[test]
fn minimized_restore_retires_terminal_binding_even_with_identical_geometry() {
    let mut session = WindowSession::default();
    let window = recovery_window();
    session.reconcile([window.clone()]);
    let old = session.catalog().next().unwrap().clone();
    session.pause(7, Pause::Minimized);
    let messages = session.reconcile([window]);
    let current = session.catalog().next().unwrap().clone();
    assert_ne!(current.generation, old.generation);
    assert_ne!(current.stream_slot, old.stream_slot);
    assert!(
        session
            .bound(7, old.stream_slot.unwrap(), old.generation)
            .is_none()
    );
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, Message::AppWindowStreamBound { window_id: 7, .. }))
    );
}

#[test]
fn capture_success_streak_is_driven_only_by_real_frames_and_faults_reset() {
    let mut success = streams::CaptureSuccess::default();
    for _ in 0..streams::CAPTURE_SUCCESS_STREAK_RESET_THRESHOLD - 1 {
        assert!(!success.on_frame(7, 3));
    }
    success.on_fault(7);
    for _ in 0..streams::CAPTURE_SUCCESS_STREAK_RESET_THRESHOLD - 1 {
        assert!(
            !success.on_frame(7, 3),
            "must not retain previous success streak after fault"
        );
    }
    assert!(success.on_frame(7, 3));
    assert!(
        !success.on_frame(7, 3),
        "must restart counting after reaching threshold"
    );
    success.on_fault(7);
    assert!(
        !success.on_frame(7, 4),
        "new generation fault cleanup must not falsely increment success count"
    );
}

#[test]
fn closed_rescan_distinguishes_removed_window_from_bounded_rebuild() {
    assert_eq!(
        streams::plan_closed_recovery(false, 0),
        streams::ClosedRecovery::Remove
    );
    assert_eq!(
        streams::plan_closed_recovery(true, 0),
        streams::ClosedRecovery::Rebuild {
            attempts: 1,
            delay: Some(Duration::from_secs(1)),
        }
    );
    assert_eq!(
        streams::plan_closed_recovery(true, 1),
        streams::ClosedRecovery::Rebuild {
            attempts: 2,
            delay: Some(Duration::from_secs(2)),
        }
    );
    assert_eq!(
        streams::plan_closed_recovery(true, MAX_WINDOW_MEDIA_RETRIES),
        streams::ClosedRecovery::Rebuild {
            attempts: MAX_WINDOW_MEDIA_RETRIES + 1,
            delay: None,
        }
    );
}
