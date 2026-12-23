//! @author kongweiguang

use ghostdesk_application::{
    IdrReason, MacKeyMapping, ReliableInputEvent, RemotePowerAction, ViewerSessionSnapshot,
    ports::media::VirtualDisplaySpec,
};
use ghostdesk_domain::{
    AccessMode, DeviceOs, EndpointIdentity, SessionGeneration, SessionId, SessionPhase,
    StreamProfile, TelemetrySnapshot,
};
use ghostdesk_ui::{
    FullscreenHudState, InputBridge, LocalShortcutAction, SessionCommandBridge,
    gpui_kit::{Keystroke, Modifiers},
    session::{
        TopbarPopover,
        capabilities::sync_input_bridge_from_snapshot_with_overlay,
        capture_policy::{
            CanvasCaptureInput, OverlayKeyDecision, can_open_session_topbar_popovers,
            clear_all_session_overlays, resolve_canvas_capture, resolve_overlay_key_decision,
            should_forward_remote_pointer_or_modifiers,
        },
        control_center::ControlCenterState,
    },
};

struct CaptureSyncBridgeStub {
    mapping: MacKeyMapping,
}

macro_rules! stub_ok_methods {
    ($(fn $name:ident(&self $(, $arg:ident : $ty:ty)*) -> $ret:ty = $val:expr;)*) => {
        $(fn $name(&self $(, $arg : $ty)*) -> $ret { $val })*
    };
}

impl SessionCommandBridge for CaptureSyncBridgeStub {
    stub_ok_methods! {
        fn send_reliable_input(&self, _e: ReliableInputEvent) -> Result<(), String> = Ok(());
        fn send_mouse_move(&self, _d: u16, _x: u16, _y: u16) -> Result<(), String> = Ok(());
        fn send_mouse_relative(&self, _dx: i16, _dy: i16) -> Result<(), String> = Ok(());
        fn release_all_modifiers(&self) -> Result<(), String> = Ok(());
        fn switch_display(&self, _id: u16) -> Result<(), String> = Ok(());
        fn request_virtual_display(&self, _s: VirtualDisplaySpec) -> Result<(), String> = Ok(());
        fn restore_physical_displays(&self) -> Result<(), String> = Ok(());
        fn update_profile(&self, _p: StreamProfile) -> Result<(), String> = Ok(());
        fn request_idr(&self, _r: IdrReason) -> Result<(), String> = Ok(());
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
        fn reconnect(&self) -> Result<(), String> = Ok(());
        fn disconnect(&self, _r: &str) -> Result<(), String> = Ok(());
    }

    fn mac_key_mapping(&self) -> MacKeyMapping {
        self.mapping
    }
}

fn make_streaming_snapshot() -> ViewerSessionSnapshot {
    ViewerSessionSnapshot {
        session_id: SessionId::new(),
        generation: SessionGeneration(1),
        phase: SessionPhase::Streaming,
        target_endpoint: EndpointIdentity::parse("b87e34129900aabbccddfaae").expect("endpoint"),
        access_mode: AccessMode::FullControl,
        profile: StreamProfile::default(),
        negotiated: None,
        displays: Vec::new(),
        active_display_id: Some(0),
        subscribed_displays: Vec::new(),
        force_relay: false,
        remote_os: Some(DeviceOs::MacOs),
        remote_host_name: None,
        remote_capabilities: None,
        telemetry: TelemetrySnapshot::default(),
        last_error: None,
    }
}

fn make_keystroke(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

#[test]
fn capture_restores_only_when_all_overlays_dismissed_in_full_control_streaming() {
    assert!(resolve_canvas_capture(CanvasCaptureInput::new(
        true, true, true, false
    )));
    assert!(!resolve_canvas_capture(CanvasCaptureInput::new(
        true, true, true, true
    )));
    assert!(!resolve_canvas_capture(CanvasCaptureInput::new(
        true, true, false, false
    )));
    assert!(!resolve_canvas_capture(CanvasCaptureInput::new(
        true, false, true, false
    )));
    assert!(!resolve_canvas_capture(CanvasCaptureInput::new(
        false, true, true, false
    )));
}

#[test]
fn default_input_is_conservative_and_never_captures() {
    assert!(!resolve_canvas_capture(CanvasCaptureInput::default()));
}

#[test]
fn input_bridge_capture_round_trips_after_popover_pause() {
    let mut bridge = InputBridge::default();
    let open = CanvasCaptureInput::new(true, true, true, true);
    bridge.set_capturing(resolve_canvas_capture(open));
    assert!(
        !bridge.is_capturing(),
        "capture must pause while popover is open"
    );

    let dismissed = CanvasCaptureInput::new(true, true, true, false);
    bridge.set_capturing(resolve_canvas_capture(dismissed));
    assert!(
        bridge.is_capturing(),
        "capture must resume after popover is dismissed and never remain false"
    );
}

#[test]
fn blocking_overlays_isolate_pointer_scroll_and_modifiers() {
    assert!(should_forward_remote_pointer_or_modifiers(true, false));
    assert!(!should_forward_remote_pointer_or_modifiers(true, true));
    assert!(!should_forward_remote_pointer_or_modifiers(false, false));
    assert!(!should_forward_remote_pointer_or_modifiers(false, true));
}

#[test]
fn local_shortcuts_work_while_blocking_overlay_is_open_and_non_shortcuts_stay_blocked() {
    let ctrl_alt = Modifiers {
        control: true,
        alt: true,
        ..Modifiers::none()
    };
    for (key, expected) in [
        ("m", LocalShortcutAction::ToggleControlCenter),
        ("f", LocalShortcutAction::ToggleFullscreen),
        ("h", LocalShortcutAction::ToggleTelemetryHud),
        ("u", LocalShortcutAction::ToggleMiniWindow),
    ] {
        assert_eq!(
            resolve_overlay_key_decision(&make_keystroke(key, ctrl_alt), true, false),
            OverlayKeyDecision::ExecuteLocalShortcut(expected),
            "local shortcut Ctrl+Alt+{key} must remain active while a non-modal popover is open"
        );
        assert_eq!(
            resolve_overlay_key_decision(&make_keystroke(key, ctrl_alt), true, true),
            OverlayKeyDecision::BlockRemoteInOverlay,
            "Ctrl+Alt+{key} must be isolated and blocked while a modal dialog is open"
        );
    }

    assert_eq!(
        resolve_overlay_key_decision(&make_keystroke("a", Modifiers::none()), true, false),
        OverlayKeyDecision::BlockRemoteInOverlay
    );
    assert_eq!(
        resolve_overlay_key_decision(
            &make_keystroke(
                "c",
                Modifiers {
                    control: true,
                    ..Modifiers::none()
                }
            ),
            true,
            false
        ),
        OverlayKeyDecision::BlockRemoteInOverlay
    );

    assert_eq!(
        resolve_overlay_key_decision(&make_keystroke("a", Modifiers::none()), false, false),
        OverlayKeyDecision::ForwardToInputBridge
    );
}

#[test]
fn snapshot_poll_never_restores_capture_while_blocking_overlay_is_open() {
    let swapped = MacKeyMapping::ctrl_command_swap();
    let bridge = CaptureSyncBridgeStub { mapping: swapped };
    let mut input_bridge = InputBridge::with_local_os(DeviceOs::Windows);
    let snapshot = make_streaming_snapshot();

    sync_input_bridge_from_snapshot_with_overlay(
        &mut input_bridge,
        &bridge,
        &snapshot,
        AccessMode::FullControl,
        true,
        true,
    );
    assert!(
        !input_bridge.is_capturing(),
        "periodic snapshot sync must never flip capturing back to true while a blocking overlay is open"
    );
    assert_eq!(
        input_bridge.mac_key_mapping(),
        swapped,
        "modifier key mapping hot-update is unaffected by blocking overlays"
    );

    sync_input_bridge_from_snapshot_with_overlay(
        &mut input_bridge,
        &bridge,
        &snapshot,
        AccessMode::FullControl,
        true,
        false,
    );
    assert!(input_bridge.is_capturing());
}

#[test]
fn terminal_phases_block_session_topbar_popovers() {
    assert!(!can_open_session_topbar_popovers(SessionPhase::Failed));
    assert!(!can_open_session_topbar_popovers(SessionPhase::Closed));
    assert!(can_open_session_topbar_popovers(SessionPhase::Streaming));
    assert!(can_open_session_topbar_popovers(
        SessionPhase::ConnectingTransport
    ));
    assert!(can_open_session_topbar_popovers(
        SessionPhase::Reconnecting { attempt: 1 }
    ));
}

#[test]
fn terminal_phase_clears_all_session_overlays_and_modals() {
    let mut cc = ControlCenterState::default();
    cc.open_menu();
    cc.show_more_resolutions = true;
    let mut fs_hud = FullscreenHudState::default();
    let _ = fs_hud.set_active(true);
    fs_hud.set_menu_open(true);
    let mut topbar_pop = Some(TopbarPopover::Security);
    let mut power_confirm = Some(RemotePowerAction::Restart);
    let mut pf_open = true;
    let mut pf_err = Some("Port conflict".to_owned());

    let cleared = clear_all_session_overlays(
        &mut cc,
        &mut fs_hud,
        &mut topbar_pop,
        &mut power_confirm,
        &mut pf_open,
        &mut pf_err,
    );
    assert!(cleared);
    assert!(!cc.open && !cc.show_more_resolutions);
    assert_eq!(topbar_pop, None);
    assert_eq!(power_confirm, None);
    assert!(!pf_open && pf_err.is_none());

    assert!(!clear_all_session_overlays(
        &mut cc,
        &mut fs_hud,
        &mut topbar_pop,
        &mut power_confirm,
        &mut pf_open,
        &mut pf_err,
    ));
}
