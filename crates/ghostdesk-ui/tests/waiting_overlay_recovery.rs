//! @author kongweiguang

use std::{sync::Mutex, time::Duration};

use ghostdesk_application::{IdrReason, RemotePowerAction, ports::media::VirtualDisplaySpec};
use ghostdesk_domain::{DeviceOs, SessionPhase, StreamProfile};
use ghostdesk_ui::{
    SessionCommandBridge,
    gpui_kit::{Keystroke, Modifiers},
    session::{
        RECONNECT_UI_GUARD_TIMEOUT, WAITING_FIRST_FRAME_CALM_COPY, WAITING_FIRST_FRAME_COPY,
        WAITING_FIRST_FRAME_DELAYED_AFTER, WAITING_FIRST_FRAME_DISCONNECT_REASON,
        WAITING_FIRST_FRAME_GUIDANCE, WAITING_RECONNECT_LABEL, WAITING_RECONNECT_PENDING_LABEL,
        WAITING_REFRESH_COOLDOWN, WAITING_REQUEST_ELEVATION_PENDING_LABEL,
        WAITING_REQUEST_FRAME_LABEL, WAITING_REQUEST_FRAME_PENDING_LABEL, WaitingFrameOverlayModel,
        WaitingFrameRecoveryAction, WaitingFrameStage, WaitingOverlayKeyAction,
        apply_reconnect_bridge_feedback,
        capture_policy::{
            OverlayKeyDecision, is_waiting_first_frame_blocking_input, resolve_overlay_key_decision,
        },
        dispatch_waiting_frame_recovery_action, resolve_waiting_overlay_key_action,
        should_clear_frame_store_for_snapshot, should_finish_reconnect_guard,
        should_reset_waiting_refresh_cooldown, should_show_waiting_frame_elevation_button,
    },
};

fn make_keystroke(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

#[derive(Default)]
struct RecordingState {
    idr_reasons: Vec<IdrReason>,
    reconnect_calls: usize,
    disconnect_reasons: Vec<String>,
    elevation_calls: usize,
}

#[derive(Default)]
struct RecordingBridge {
    state: Mutex<RecordingState>,
}

macro_rules! stub_ok_methods {
    ($(fn $name:ident(&self $(, $arg:ident : $ty:ty)*) -> $ret:ty = $val:expr;)*) => {
        $(fn $name(&self $(, $arg : $ty)*) -> $ret { $val })*
    };
}

impl SessionCommandBridge for RecordingBridge {
    stub_ok_methods! {
        fn send_reliable_input(&self, _e: ghostdesk_application::ReliableInputEvent) -> Result<(), String> = Ok(());
        fn send_mouse_move(&self, _d: u16, _x: u16, _y: u16) -> Result<(), String> = Ok(());
        fn send_mouse_relative(&self, _dx: i16, _dy: i16) -> Result<(), String> = Ok(());
        fn release_all_modifiers(&self) -> Result<(), String> = Ok(());
        fn switch_display(&self, _id: u16) -> Result<(), String> = Ok(());
        fn request_virtual_display(&self, _s: VirtualDisplaySpec) -> Result<(), String> = Ok(());
        fn restore_physical_displays(&self) -> Result<(), String> = Ok(());
        fn update_profile(&self, _p: StreamProfile) -> Result<(), String> = Ok(());
        fn set_privacy_screen(&self, _e: bool) -> Result<(), String> = Ok(());
        fn set_lock_remote_input(&self, _l: bool) -> Result<(), String> = Ok(());
        fn set_host_muted(&self, _m: bool) -> Result<(), String> = Ok(());
        fn set_mic_passthrough(&self, _e: bool) -> Result<(), String> = Ok(());
        fn set_always_on_top(&self, _e: bool) -> Result<(), String> = Ok(());
        fn send_power_action(&self, _a: RemotePowerAction) -> Result<(), String> = Ok(());
        fn capture_screenshot(&self) -> Result<String, String> = Ok(String::new());
        fn export_diagnostics(&self) -> Result<String, String> = Ok(String::new());
        fn upload_dropped_files(&self, _p: Vec<String>) -> Result<(), String> = Ok(());
        fn open_file_transfer(&self) -> Result<(), String> = Ok(());
        fn open_port_forward(&self) -> Result<(), String> = Ok(());
    }

    fn request_idr(&self, reason: IdrReason) -> Result<(), String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .idr_reasons
            .push(reason);
        Ok(())
    }

    fn reconnect(&self) -> Result<(), String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reconnect_calls += 1;
        Ok(())
    }

    fn disconnect(&self, reason: &str) -> Result<(), String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .disconnect_reasons
            .push(reason.to_owned());
        Ok(())
    }

    fn request_input_elevation(&self) -> Result<(), String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elevation_calls += 1;
        Ok(())
    }
}

#[test]
fn waiting_overlay_transitions_calm_to_delayed_and_clears_on_first_frame() {
    assert_eq!(WAITING_FIRST_FRAME_DELAYED_AFTER, Duration::from_secs(8));

    let calm = WaitingFrameOverlayModel::resolve(
        SessionPhase::Streaming,
        false,
        Duration::from_millis(7_999),
    );
    assert_eq!(calm.stage, WaitingFrameStage::Calm);
    assert!(calm.is_visible());
    assert!(!calm.is_delayed());

    let delayed =
        WaitingFrameOverlayModel::resolve(SessionPhase::Streaming, false, Duration::from_secs(8));
    assert_eq!(delayed.stage, WaitingFrameStage::Delayed);
    assert!(delayed.is_visible());
    assert!(delayed.is_delayed());

    let cleared =
        WaitingFrameOverlayModel::resolve(SessionPhase::Streaming, true, Duration::from_secs(30));
    assert_eq!(cleared.stage, WaitingFrameStage::Hidden);
    assert!(!cleared.is_visible());
    assert!(!cleared.is_delayed());

    let closed =
        WaitingFrameOverlayModel::resolve(SessionPhase::Closed, false, Duration::from_secs(30));
    assert_eq!(closed.stage, WaitingFrameStage::Hidden);
    assert!(!closed.is_visible());
}

#[test]
fn waiting_overlay_copy_and_recovery_labels_match_user_guidance() {
    assert_eq!(
        WAITING_FIRST_FRAME_CALM_COPY,
        "Waiting for the remote video…"
    );
    assert!(
        WAITING_FIRST_FRAME_COPY.contains("lock screen"),
        "{}",
        WAITING_FIRST_FRAME_COPY
    );
    assert!(WAITING_FIRST_FRAME_COPY.contains("video appears automatically after unlocking"));
    assert!(WAITING_FIRST_FRAME_COPY.contains("Background system service"));
    assert!(!WAITING_FIRST_FRAME_COPY.contains("8 seconds"));
    assert_eq!(WAITING_FIRST_FRAME_GUIDANCE.len(), 2);
    assert_eq!(
        WAITING_FIRST_FRAME_GUIDANCE[0],
        "When the remote is locked, screen-off or on the secure desktop, video appears automatically after unlocking"
    );
    assert_eq!(
        WAITING_FIRST_FRAME_GUIDANCE[1],
        "Windows lock screen control requires enabling the “Background system service” in “Settings → General” on the host"
    );
    assert_eq!(WAITING_REQUEST_FRAME_LABEL, "Request video again");
    assert_eq!(WAITING_REQUEST_FRAME_PENDING_LABEL, "Requesting video…");
    assert_eq!(WAITING_RECONNECT_LABEL, "Reconnect");
    assert_eq!(WAITING_RECONNECT_PENDING_LABEL, "Reconnecting…");
    assert_eq!(WAITING_REQUEST_ELEVATION_PENDING_LABEL, "Requesting…");
    assert!(WAITING_REFRESH_COOLDOWN > Duration::ZERO);
    assert!(WAITING_REFRESH_COOLDOWN < WAITING_FIRST_FRAME_DELAYED_AFTER);

    assert!(should_show_waiting_frame_elevation_button(
        Some(DeviceOs::Windows),
        ghostdesk_domain::AccessMode::FullControl,
        false
    ));
    assert!(should_show_waiting_frame_elevation_button(
        Some(DeviceOs::Windows),
        ghostdesk_domain::AccessMode::FullControl,
        true
    ));
    assert!(!should_show_waiting_frame_elevation_button(
        Some(DeviceOs::Windows),
        ghostdesk_domain::AccessMode::ViewOnly,
        false
    ));
    assert!(!should_show_waiting_frame_elevation_button(
        Some(DeviceOs::MacOs),
        ghostdesk_domain::AccessMode::FullControl,
        false
    ));
}

#[test]
fn waiting_refresh_cooldown_and_reconnecting_frame_retention_rules_are_generation_safe() {
    assert!(should_reset_waiting_refresh_cooldown(true, true));
    assert!(!should_reset_waiting_refresh_cooldown(true, false));
    assert!(!should_reset_waiting_refresh_cooldown(false, true));
    assert!(!should_reset_waiting_refresh_cooldown(false, false));

    let reconnecting = SessionPhase::Reconnecting { attempt: 1 };
    assert!(!should_clear_frame_store_for_snapshot(
        true,
        SessionPhase::Streaming,
        reconnecting
    ));
    assert!(!should_clear_frame_store_for_snapshot(
        false,
        SessionPhase::Streaming,
        reconnecting
    ));
    assert!(should_clear_frame_store_for_snapshot(
        false,
        reconnecting,
        SessionPhase::Streaming
    ));
    assert!(should_clear_frame_store_for_snapshot(
        true,
        SessionPhase::Streaming,
        SessionPhase::Streaming
    ));
    assert!(!should_clear_frame_store_for_snapshot(
        false,
        SessionPhase::Streaming,
        SessionPhase::Streaming
    ));
    assert!(!should_clear_frame_store_for_snapshot(
        false,
        reconnecting,
        SessionPhase::Failed
    ));
    assert!(!should_clear_frame_store_for_snapshot(
        false,
        reconnecting,
        SessionPhase::ConnectingTransport
    ));

    let mut previous = reconnecting;
    for next in [
        SessionPhase::ConnectingTransport,
        SessionPhase::Authenticating,
        SessionPhase::NegotiatingStream,
        SessionPhase::Streaming,
    ] {
        let expected_clear = matches!(next, SessionPhase::Streaming);
        assert_eq!(
            should_clear_frame_store_for_snapshot(false, previous, next),
            expected_clear,
            "reconnect chain {previous:?} -> {next:?} clear decision mismatch"
        );
        previous = next;
    }

    let mut store = ghostdesk_ui::VideoFrameStore::default();
    store
        .push_decoded_frame(&ghostdesk_application::ports::media::DecodedFrame {
            frame_seq: 1,
            capture_timestamp_us: 1,
            decode_time_us: 1,
            width: 2,
            height: 2,
            stride: 8,
            pixel_format: ghostdesk_application::ports::media::PixelFormat::Bgra8,
            data: vec![1; 16],
        })
        .expect("push old frame");
    assert!(!store.current_image().is_none());
    assert!(should_clear_frame_store_for_snapshot(
        false,
        SessionPhase::NegotiatingStream,
        SessionPhase::Streaming
    ));
    store.clear();
    store
        .push_decoded_frame_owned(ghostdesk_application::ports::media::DecodedFrame {
            frame_seq: 2,
            capture_timestamp_us: 2,
            decode_time_us: 1,
            width: 2,
            height: 2,
            stride: 8,
            pixel_format: ghostdesk_application::ports::media::PixelFormat::Bgra8,
            data: vec![2; 16],
        })
        .expect("push fresh frame after snapshot clear");
    assert_eq!(store.last_frame_seq(), 2);
    assert!(store.current_image().is_some());
}

#[test]
fn waiting_overlay_actions_dispatch_to_session_bridge_without_unexpected_teardown() {
    let bridge = RecordingBridge::default();

    dispatch_waiting_frame_recovery_action(WaitingFrameRecoveryAction::RequestFrame, &bridge)
        .expect("request frame dispatch");
    {
        let state = bridge.state.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(state.idr_reasons.len(), 1);
        assert!(matches!(state.idr_reasons[0], IdrReason::ManualRefresh));
        assert_eq!(state.reconnect_calls, 0);
        assert!(state.disconnect_reasons.is_empty());
    }

    dispatch_waiting_frame_recovery_action(WaitingFrameRecoveryAction::Reconnect, &bridge)
        .expect("reconnect dispatch");
    dispatch_waiting_frame_recovery_action(WaitingFrameRecoveryAction::RequestElevation, &bridge)
        .expect("elevation dispatch");
    dispatch_waiting_frame_recovery_action(WaitingFrameRecoveryAction::Disconnect, &bridge)
        .expect("disconnect dispatch");
    {
        let state = bridge.state.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(state.reconnect_calls, 1);
        assert_eq!(state.elevation_calls, 1);
        assert_eq!(
            state.disconnect_reasons,
            vec![WAITING_FIRST_FRAME_DISCONNECT_REASON.to_owned()]
        );
        assert_eq!(state.idr_reasons.len(), 1);
    }
}

#[test]
fn waiting_overlay_blocks_remote_keyboard_and_maps_local_escape_enter_tab() {
    assert!(is_waiting_first_frame_blocking_input(true, false));
    assert!(!is_waiting_first_frame_blocking_input(true, true));
    assert!(!is_waiting_first_frame_blocking_input(false, false));

    let none = Modifiers::none();
    let shift = Modifiers {
        shift: true,
        ..Modifiers::none()
    };
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::none()
    };

    for stage in [WaitingFrameStage::Calm, WaitingFrameStage::Delayed] {
        assert_eq!(
            resolve_waiting_overlay_key_action(stage, &make_keystroke("escape", none), false),
            WaitingOverlayKeyAction::Disconnect
        );
    }
    assert_eq!(
        resolve_waiting_overlay_key_action(
            WaitingFrameStage::Delayed,
            &make_keystroke("enter", none),
            false
        ),
        WaitingOverlayKeyAction::RequestFrame
    );
    assert_eq!(
        resolve_waiting_overlay_key_action(
            WaitingFrameStage::Calm,
            &make_keystroke("enter", none),
            false
        ),
        WaitingOverlayKeyAction::BlockRemote
    );
    assert_eq!(
        resolve_waiting_overlay_key_action(
            WaitingFrameStage::Delayed,
            &make_keystroke("enter", none),
            true
        ),
        WaitingOverlayKeyAction::BlockRemote
    );
    assert_eq!(
        resolve_waiting_overlay_key_action(
            WaitingFrameStage::Delayed,
            &make_keystroke("tab", none),
            false
        ),
        WaitingOverlayKeyAction::AllowFocusTraversal
    );
    assert_eq!(
        resolve_waiting_overlay_key_action(
            WaitingFrameStage::Delayed,
            &make_keystroke("tab", shift),
            false
        ),
        WaitingOverlayKeyAction::AllowFocusTraversal
    );
    for keystroke in [
        make_keystroke("a", none),
        make_keystroke("tab", ctrl),
        make_keystroke("escape", ctrl),
    ] {
        assert_eq!(
            resolve_waiting_overlay_key_action(WaitingFrameStage::Delayed, &keystroke, false),
            WaitingOverlayKeyAction::BlockRemote
        );
    }
    assert_eq!(
        resolve_overlay_key_decision(&make_keystroke("a", none), true, false),
        OverlayKeyDecision::BlockRemoteInOverlay
    );

    let bridge = RecordingBridge::default();
    let esc_action = resolve_waiting_overlay_key_action(
        WaitingFrameStage::Delayed,
        &make_keystroke("escape", none),
        false,
    );
    if esc_action == WaitingOverlayKeyAction::Disconnect {
        dispatch_waiting_frame_recovery_action(WaitingFrameRecoveryAction::Disconnect, &bridge)
            .expect("esc disconnect dispatch");
    }
    let enter_action = resolve_waiting_overlay_key_action(
        WaitingFrameStage::Delayed,
        &make_keystroke("enter", none),
        false,
    );
    if enter_action == WaitingOverlayKeyAction::RequestFrame {
        dispatch_waiting_frame_recovery_action(WaitingFrameRecoveryAction::RequestFrame, &bridge)
            .expect("enter refresh dispatch");
    }
    let state = bridge.state.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(
        state.disconnect_reasons,
        vec![WAITING_FIRST_FRAME_DISCONNECT_REASON.to_owned()]
    );
    assert_eq!(state.idr_reasons, vec![IdrReason::ManualRefresh]);
    assert_eq!(state.reconnect_calls, 0);
}

#[test]
fn early_reconnect_failure_resets_in_flight_and_surfaces_error() {
    let mut in_flight = true;
    let error = apply_reconnect_bridge_feedback(
        &mut in_flight,
        Some("This computer is not connected to the relay server yet; cannot switch to encrypted relay".to_owned()),
    );
    assert!(
        !in_flight,
        "early reconnect failure must immediately clear the in-flight loading state"
    );
    assert_eq!(
        error.as_deref(),
        Some(
            "This computer is not connected to the relay server yet; cannot switch to encrypted relay"
        )
    );

    let mut still_in_flight = true;
    assert!(apply_reconnect_bridge_feedback(&mut still_in_flight, None).is_none());
    assert!(
        still_in_flight,
        "must not clear in-flight state when no error receipt is present"
    );

    assert!(should_finish_reconnect_guard(true, true, true));
    assert!(!should_finish_reconnect_guard(false, true, true));
    assert!(!should_finish_reconnect_guard(true, false, true));
    assert!(!should_finish_reconnect_guard(true, true, false));
    assert!(RECONNECT_UI_GUARD_TIMEOUT > Duration::from_secs(25));
}
