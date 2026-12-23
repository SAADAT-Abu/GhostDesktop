//! @author kongweiguang

use ghostdesk_application::{ViewerCursorCoordinator, ViewerDecisionContext};
use ghostdesk_domain::{CursorCaptureMode, CursorFallbackReason, CursorMode, CursorPresentation};
use ghostdesk_protocol::{
    CursorBitmap, CursorPresentationUpdate, CursorShapeUpdate, CursorStateUpdate, CursorStreamScope,
};

fn display_scope(display_id: u16, binding_generation: u64) -> CursorStreamScope {
    CursorStreamScope::Display {
        display_id,
        binding_generation,
    }
}

fn make_bitmap() -> CursorBitmap {
    CursorBitmap {
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0xFF; 16],
    }
}

fn active_context() -> ViewerDecisionContext {
    ViewerDecisionContext {
        is_streaming: true,
        window_active: true,
        pointer_in_video: true,
        pointer_over_local_ui: false,
        view_only: false,
        requested_mode: CursorMode::DesktopLocal,
        native_hide_supported: true,
        native_hide_failed: false,
        pointer_lock_active: false,
    }
}

#[test]
fn connection_reset_clears_all_display_state_and_shape_cache() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.set_peer_capabilities(true, Some("DXGI"));

    coord.reset_for_connection(1);
    let update = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update, 0));
    let state = CursorStateUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        sequence: 1,
        visible: true,
        x_norm: 100,
        y_norm: 200,
        shape_id: 42,
        shape: Some(make_bitmap()),
    };
    assert!(coord.on_cursor_state(state));
    assert!(coord.current_shape(0).is_some());
    assert_eq!(coord.effective_capture_mode(0), CursorCaptureMode::Separate);

    coord.reset_for_connection(2);
    assert_eq!(coord.connection_generation(), 2);
    assert!(
        coord.current_shape(0).is_none(),
        "old generation shape cache must not remain after reconnect"
    );
    assert_eq!(
        coord.remote_visibility(0),
        None,
        "old generation visibility must not remain after reconnect"
    );
    assert_eq!(
        coord.remote_position_norm(0),
        None,
        "old generation coordinates must not remain after reconnect"
    );
    assert_eq!(coord.effective_capture_mode(0), CursorCaptureMode::Excluded);
}

#[test]
fn legacy_backend_inference_enables_embedded_for_sck_and_pipewire() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(false, Some("SCK"));
    assert_eq!(
        coord.effective_capture_mode(0),
        CursorCaptureMode::Embedded,
        "legacy SCK host must be inferred as Embedded capture mode"
    );

    let mut coord_pw = ViewerCursorCoordinator::new();
    coord_pw.reset_for_connection(1);
    coord_pw.set_peer_capabilities(false, Some("PipeWire"));
    assert_eq!(
        coord_pw.effective_capture_mode(0),
        CursorCaptureMode::Embedded,
        "legacy PipeWire host must be inferred as Embedded capture mode"
    );

    let mut coord_dxgi = ViewerCursorCoordinator::new();
    coord_dxgi.reset_for_connection(1);
    coord_dxgi.set_peer_capabilities(false, Some("DXGI"));
    assert_eq!(
        coord_dxgi.effective_capture_mode(0),
        CursorCaptureMode::Separate
    );

    let mut coord_unknown = ViewerCursorCoordinator::new();
    coord_unknown.reset_for_connection(1);
    coord_unknown.set_peer_capabilities(false, Some("UnknownBackend"));
    assert_eq!(
        coord_unknown.effective_capture_mode(0),
        CursorCaptureMode::Excluded
    );
}

#[test]
fn legacy_cursor_shape_feeds_coordinator_when_modern_not_negotiated() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(false, Some("DXGI"));

    let shape = CursorShapeUpdate {
        shape_id: 7,
        visible: true,
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0xFF; 16],
    };
    assert!(
        coord.on_legacy_cursor_shape(0, shape),
        "legacy host shape message must be accepted by coordinator"
    );
    assert!(coord.current_shape(0).is_some());
    assert_eq!(coord.remote_visibility(0), Some(true));
    assert_eq!(coord.effective_capture_mode(0), CursorCaptureMode::Separate);

    let mut coord_modern = ViewerCursorCoordinator::new();
    coord_modern.reset_for_connection(1);
    coord_modern.set_peer_capabilities(true, Some("DXGI"));
    let shape2 = CursorShapeUpdate {
        shape_id: 8,
        visible: true,
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0xFF; 16],
    };
    assert!(
        !coord_modern.on_legacy_cursor_shape(0, shape2),
        "legacy shape message must be rejected after modern protocol negotiation"
    );
}

#[test]
fn presentation_update_waits_for_frame_boundary_before_commit() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let update = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 100,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update, 50));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::NativeLocal,
        "must not commit presentation transition before frame gate is reached"
    );

    assert!(!coord.on_frame_presented(0, 99));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::NativeLocal
    );

    assert!(coord.on_frame_presented(0, 100));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::RemoteOverlay
    );
    assert_eq!(coord.effective_capture_mode(0), CursorCaptureMode::Separate);
}

#[test]
fn clear_display_removes_all_cursor_state_for_that_display() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let update = CursorPresentationUpdate {
        stream: display_scope(1, 0),
        epoch: 1,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update, 0));
    let state = CursorStateUpdate {
        stream: display_scope(1, 0),
        epoch: 1,
        sequence: 1,
        visible: true,
        x_norm: 100,
        y_norm: 200,
        shape_id: 42,
        shape: Some(make_bitmap()),
    };
    assert!(coord.on_cursor_state(state));
    assert!(coord.current_shape(1).is_some());

    coord.clear_display(1);
    assert!(coord.current_shape(1).is_none());
    assert_eq!(coord.remote_visibility(1), None);
    assert_eq!(
        coord.confirmed_presentation(1),
        CursorPresentation::NativeLocal
    );
}

#[test]
fn coordinator_decide_combines_local_context_with_confirmed_remote_state() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let update = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update, 0));
    let state = CursorStateUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        sequence: 1,
        visible: true,
        x_norm: 100,
        y_norm: 200,
        shape_id: 42,
        shape: Some(make_bitmap()),
    };
    assert!(coord.on_cursor_state(state));

    let decision = coord.decide(0, active_context());
    assert_eq!(decision.presentation, CursorPresentation::LocalOverlay);
    assert!(decision.hide_native);
    assert!(decision.overlay.is_some());

    let mut failed_ctx = active_context();
    failed_ctx.native_hide_failed = true;
    let decision_failed = coord.decide(0, failed_ctx);
    assert_eq!(
        decision_failed.presentation,
        CursorPresentation::NativeLocal
    );
    assert!(decision_failed.overlay.is_none());

    let mut inactive_ctx = active_context();
    inactive_ctx.window_active = false;
    let decision_inactive = coord.decide(0, inactive_ctx);
    assert_eq!(
        decision_inactive.presentation,
        CursorPresentation::NativeLocal
    );
}

#[test]
fn fallback_reason_is_exposed_for_ui_status_note() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("SCK"));

    let update = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Embedded,
        effective_mode: CursorPresentation::EmbeddedVideo,
        effective_from_frame_seq: 0,
        fallback_reason: Some(CursorFallbackReason::BackendEmbeddedOnly),
    };
    assert!(coord.on_presentation_update(update, 0));
    assert_eq!(
        coord.fallback_reason(0),
        Some(CursorFallbackReason::BackendEmbeddedOnly),
        "fallback reason must be forwarded for UI status display"
    );
}

#[test]
fn stale_epoch_updates_are_rejected_after_newer_commit() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let update_v2 = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update_v2, 0));

    let update_v1 = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Embedded,
        effective_mode: CursorPresentation::EmbeddedVideo,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(
        !coord.on_presentation_update(update_v1, 0),
        "lower epoch transition must not overwrite already confirmed newer epoch"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::RemoteOverlay
    );
}

#[test]
fn binding_generation_change_replaces_display_state() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let update_old = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update_old, 0));

    let update_new = CursorPresentationUpdate {
        stream: display_scope(0, 1),
        epoch: 1,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(
        coord.on_presentation_update(update_new, 0),
        "higher binding_generation must replace old stream state"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::RemoteOverlay
    );

    let update_stale = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Embedded,
        effective_mode: CursorPresentation::EmbeddedVideo,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(
        !coord.on_presentation_update(update_stale, 0),
        "late message with lower binding_generation must be rejected"
    );
}

#[test]
fn generation_reset_prevents_stale_frame_seq_premature_commit() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.set_peer_capabilities(true, Some("DXGI"));

    coord.reset_for_connection(1);
    let update_gen1 = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update_gen1, 50_000));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::LocalOverlay
    );

    coord.reset_for_connection(2);
    assert_eq!(coord.connection_generation(), 2);
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::NativeLocal,
        "confirmed presentation must reset to NativeLocal after reconnect"
    );

    let current_frame_seq_gen2 = 0u64;
    let update_gen2 = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 1,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_update(update_gen2, current_frame_seq_gen2));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::NativeLocal,
        "new generation frame 0 must not prematurely satisfy effective_from_frame_seq=1 gate"
    );

    assert!(coord.on_frame_presented(0, 1));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::RemoteOverlay,
        "transition must commit after new generation frame 1 is presented"
    );
}

#[test]
fn windows_show_cursor_exact_arithmetic_zero_drift_over_100_cycles() {
    use ghostdesk_desktop::session_bridge::run_show_cursor_visibility_op;
    use std::cell::Cell;

    let counter = Cell::new(0i32);
    let mut show_cursor = |b_show: bool| -> i32 {
        let current = counter.get();
        let next = if b_show { current + 1 } else { current - 1 };
        counter.set(next);
        next
    };

    counter.set(2);
    let (decrements, hidden) = run_show_cursor_visibility_op(false, 0, 64, &mut show_cursor);
    assert!(hidden, "must succeed hiding when initial count is +2");
    assert_eq!(decrements, 3, "initial +2 requires exactly 3 decrements");
    assert_eq!(counter.get(), -1, "counter must be -1 after hiding");

    let (_, restored) = run_show_cursor_visibility_op(true, decrements, 64, &mut show_cursor);
    assert!(restored, "restore must confirm success");
    assert_eq!(
        counter.get(),
        2,
        "counter must return to exactly +2 after restore with zero drift"
    );

    counter.set(5);
    let calls_before = Cell::new(0u32);
    let mut counting_show = |b_show: bool| -> i32 {
        calls_before.set(calls_before.get() + 1);
        show_cursor(b_show)
    };
    let (increments, restored2) = run_show_cursor_visibility_op(true, 0, 64, &mut counting_show);
    assert!(restored2);
    assert_eq!(
        increments, 0,
        "must not perform any increments when owned=0"
    );
    assert_eq!(
        calls_before.get(),
        0,
        "must never call ShowCursor when owned<=0"
    );
    assert_eq!(counter.get(), 5, "counter must not change when owned<=0");

    for initial in [0i32, 1, 5, -3] {
        counter.set(initial);
        for _ in 0..100 {
            let (dec, hid) = run_show_cursor_visibility_op(false, 0, 64, &mut show_cursor);
            assert!(hid, "hide must succeed for initial {initial}");
            let (_, _res) = run_show_cursor_visibility_op(true, dec, 64, &mut show_cursor);
            assert_eq!(
                counter.get(),
                initial,
                "initial {initial} must have zero drift after hide/restore"
            );
        }
    }

    counter.set(i32::MAX);
    let (dec4, hidden4) = run_show_cursor_visibility_op(false, 0, 2, &mut show_cursor);
    assert!(
        !hidden4,
        "must return failure when hitting iteration cap on huge counter"
    );
    assert_eq!(dec4, 0, "returns 0 on failure (rolled back)");
    assert_eq!(
        counter.get(),
        i32::MAX,
        "counter must restore original value after failure rollback"
    );
}

#[test]
fn macos_cursor_depth_state_machine_failed_hide_show_recovery() {
    use ghostdesk_desktop::session_bridge::run_macos_cursor_depth_op;
    use std::cell::Cell;

    let hide_calls = Cell::new(0u32);
    let mut hide_fail_once = || -> i32 {
        hide_calls.set(hide_calls.get() + 1);
        if hide_calls.get() == 1 { 1 } else { 0 }
    };
    let mut show_ok = || -> i32 { 0 };

    let (depth, ok) = run_macos_cursor_depth_op(false, 0, &mut hide_fail_once, &mut show_ok);
    assert!(!ok, "first hide failure must return false");
    assert_eq!(depth, 0, "failed hide must not increment depth");

    let (depth2, ok2) = run_macos_cursor_depth_op(false, depth, &mut hide_fail_once, &mut show_ok);
    assert!(ok2, "retry hide must succeed");
    assert_eq!(depth2, 1, "depth must be 1 after successful hide");

    let show_calls = Cell::new(0u32);
    let mut show_fail_once = || -> i32 {
        show_calls.set(show_calls.get() + 1);
        if show_calls.get() == 1 { 1 } else { 0 }
    };
    let mut hide_ok = || -> i32 { 0 };

    let (depth3, ok3) = run_macos_cursor_depth_op(true, depth2, &mut hide_ok, &mut show_fail_once);
    assert!(!ok3, "first show failure must return false");
    assert_eq!(depth3, 1, "failed show must retain remaining depth");

    let (depth4, ok4) = run_macos_cursor_depth_op(true, depth3, &mut hide_ok, &mut show_fail_once);
    assert!(ok4, "retry show must succeed");
    assert_eq!(depth4, 0, "depth must return to 0 after retry");

    let show_remaining = Cell::new(3u32);
    let mut show_fail_third = || -> i32 {
        let remaining = show_remaining.get();
        show_remaining.set(remaining.saturating_sub(1));
        if remaining == 1 { 1 } else { 0 }
    };
    let (depth5, ok5) = run_macos_cursor_depth_op(true, 3, &mut hide_ok, &mut show_fail_third);
    assert!(!ok5, "partial show failure must return false");
    assert_eq!(
        depth5, 1,
        "must accurately retain remaining unsettled depth 1"
    );

    let mut show_always_ok = || -> i32 { 0 };
    let (depth6, ok6) = run_macos_cursor_depth_op(true, depth5, &mut hide_ok, &mut show_always_ok);
    assert!(ok6);
    assert_eq!(
        depth6, 0,
        "retry must settle depth to exactly zero with zero unmatched show calls"
    );

    let show_call_count = Cell::new(0u32);
    let mut show_counting = || -> i32 {
        show_call_count.set(show_call_count.get() + 1);
        0
    };
    let (depth7, ok7) = run_macos_cursor_depth_op(true, 0, &mut hide_ok, &mut show_counting);
    assert!(ok7);
    assert_eq!(depth7, 0);
    assert_eq!(
        show_call_count.get(),
        0,
        "must not call show_fn when depth is already 0"
    );
}

#[test]
fn presentation_uses_internal_frame_watermark_without_lost_wakeup() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    assert!(!coord.on_frame_presented(0, 100));

    let update = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::RemoteRendered,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::RemoteOverlay,
        effective_from_frame_seq: 100,
        fallback_reason: None,
    };
    assert!(
        coord.on_presentation_changed(update, None),
        "transition must be accepted"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::RemoteOverlay,
        "internal frame watermark already meets gate; transition must commit immediately without lost wakeup"
    );

    let update2 = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Embedded,
        effective_mode: CursorPresentation::EmbeddedVideo,
        effective_from_frame_seq: 200,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(update2, None));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::RemoteOverlay,
        "frame watermark 100 < gate 200; transition must wait in pending queue"
    );

    assert!(coord.on_frame_presented(0, 200));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::EmbeddedVideo,
        "transition must commit immediately after frame 200 is presented"
    );
}

#[test]
fn host_rollback_reannouncement_with_retained_requested_mode() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let initial = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(initial, Some(0)));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::LocalOverlay
    );

    let rollback = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: Some(CursorFallbackReason::ShapeUnavailable),
    };
    assert!(
        coord.on_presentation_changed(rollback, Some(0)),
        "host rollback re-announcement must be accepted"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::LocalOverlay,
        "confirmed presentation must still be LocalOverlay after rollback"
    );
    assert_eq!(
        coord.fallback_reason(0),
        Some(CursorFallbackReason::ShapeUnavailable),
        "rollback reason must be forwarded for UI display"
    );

    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::LocalOverlay,
        "confirmed presentation must still be LocalOverlay after rollback"
    );
}

#[test]
fn legacy_sck_pipewire_embedded_persists_across_frames_without_metadata() {
    for backend in ["SCK", "PipeWire"] {
        let mut coord = ViewerCursorCoordinator::new();
        coord.reset_for_connection(1);
        coord.set_peer_capabilities(false, Some(backend));

        assert_eq!(
            coord.effective_capture_mode(0),
            CursorCaptureMode::Embedded,
            "{backend} legacy host must be inferred as Embedded"
        );

        for frame_seq in 1..=5u64 {
            coord.on_frame_presented(0, frame_seq);
            assert_eq!(
                coord.effective_capture_mode(0),
                CursorCaptureMode::Embedded,
                "{backend} capture mode must remain Embedded after frame {frame_seq}"
            );

            let decision = coord.decide(0, active_context());
            assert!(
                decision.hide_native,
                "{backend} decide() at frame {frame_seq} must set hide_native = true"
            );
            assert!(
                decision.overlay.is_none(),
                "{backend} Embedded capture must never allow custom overlay"
            );
        }
    }
}

#[test]
fn secondary_display_announcement_does_not_overwrite_primary_mode() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let primary = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::GameRelativeLocked,
        capture_mode: CursorCaptureMode::Excluded,
        effective_mode: CursorPresentation::Hidden,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(primary, Some(0)));
    assert_eq!(
        coord.confirmed_presentation_epoch(0),
        Some(1),
        "primary display must have a committed epoch"
    );

    let secondary = CursorPresentationUpdate {
        stream: display_scope(1, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(secondary, Some(0)));

    assert_eq!(
        coord.confirmed_presentation_epoch(0),
        Some(1),
        "secondary display announcement must not change primary display confirmed epoch"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::Hidden,
        "secondary display announcement must not overwrite primary display confirmed presentation"
    );
    assert_eq!(coord.confirmed_presentation_epoch(1), Some(1));
}

#[test]
fn pending_future_frame_primary_update_does_not_commit_until_frame_arrives() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let initial = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(initial, Some(0)));
    assert_eq!(coord.confirmed_presentation_epoch(0), Some(1));

    let pending = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 100,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(pending, None));
    assert_eq!(
        coord.confirmed_presentation_epoch(0),
        Some(1),
        "pending future-frame update must not advance confirmed epoch early"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::LocalOverlay,
        "confirmed presentation must not change while pending"
    );

    assert!(coord.on_frame_presented(0, 100));
    assert_eq!(
        coord.confirmed_presentation_epoch(0),
        Some(2),
        "confirmed epoch must advance to 2 after frame 100 is presented"
    );
}

#[test]
fn stale_epoch_announcement_rejected_before_reconciliation_gate() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let committed = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 5,
        requested_mode: CursorMode::GameRelativeLocked,
        capture_mode: CursorCaptureMode::Excluded,
        effective_mode: CursorPresentation::Hidden,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(coord.on_presentation_changed(committed, Some(0)));
    assert_eq!(coord.confirmed_presentation_epoch(0), Some(5));

    let stale = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 3,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    assert!(
        !coord.on_presentation_changed(stale, Some(0)),
        "late announcement with lower epoch must be rejected by coordinator"
    );
    assert_eq!(
        coord.confirmed_presentation_epoch(0),
        Some(5),
        "late announcement must not regress confirmed epoch"
    );
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::Hidden,
        "late announcement must not overwrite confirmed presentation"
    );

    let rollback = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 6,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: Some(CursorFallbackReason::ShapeUnavailable),
    };
    assert!(
        coord.on_presentation_changed(rollback, Some(0)),
        "strictly newer rollback announcement must be accepted"
    );
    assert_eq!(coord.confirmed_presentation_epoch(0), Some(6));
    assert_eq!(
        coord.confirmed_presentation(0),
        CursorPresentation::LocalOverlay,
        "confirmed presentation must update to LocalOverlay after rollback"
    );
}

#[test]
fn committed_presentation_drives_reconciliation_on_both_paths() {
    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(1);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let epoch1 = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    let (accepted, committed) = coord.on_presentation_changed_committed(epoch1, Some(0));
    assert!(accepted);
    let committed1 =
        committed.expect("immediate commit of Epoch 1 must return CommittedCursorPresentation");
    assert_eq!(committed1.display_id, 0);
    assert_eq!(committed1.epoch, 1);
    assert_eq!(committed1.requested_mode, CursorMode::DesktopLocal);

    let request_floor: u64 = committed1.epoch; // = 1

    let epoch2_pending = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 100,
        fallback_reason: Some(CursorFallbackReason::ShapeUnavailable),
    };
    let (accepted2, committed2) = coord.on_presentation_changed_committed(epoch2_pending, None);
    assert!(accepted2, "Epoch 2 must be accepted");
    assert!(
        committed2.is_none(),
        "Epoch 2 must stay Pending before frame 100 arrives and not return CommittedCursorPresentation"
    );
    assert_eq!(coord.confirmed_presentation_epoch(0), Some(1));

    let committed_at_frame = coord.on_frame_presented_committed(0, 100);
    let committed2 = committed_at_frame
        .expect("Epoch 2 must commit and return exact transition after frame 100 is presented");
    assert_eq!(committed2.display_id, 0);
    assert_eq!(committed2.epoch, 2);
    assert_eq!(
        committed2.requested_mode,
        CursorMode::DesktopLocal,
        "committed transition must carry host-preserved requested_mode"
    );
    assert!(
        committed2.epoch > request_floor,
        "committed epoch must be strictly greater than request floor to trigger reconciliation"
    );
    assert_eq!(coord.confirmed_presentation_epoch(0), Some(2));

    let mut coord_no_floor = ViewerCursorCoordinator::new();
    coord_no_floor.reset_for_connection(1);
    coord_no_floor.set_peer_capabilities(true, Some("DXGI"));

    let initial = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 1,
        requested_mode: CursorMode::DesktopLocal,
        capture_mode: CursorCaptureMode::Separate,
        effective_mode: CursorPresentation::LocalOverlay,
        effective_from_frame_seq: 0,
        fallback_reason: None,
    };
    let (_, committed_initial) = coord_no_floor.on_presentation_changed_committed(initial, Some(0));
    assert!(committed_initial.is_some());

    let future = CursorPresentationUpdate {
        stream: display_scope(0, 0),
        epoch: 2,
        requested_mode: CursorMode::GameRelativeLocked,
        capture_mode: CursorCaptureMode::Excluded,
        effective_mode: CursorPresentation::Hidden,
        effective_from_frame_seq: 50,
        fallback_reason: None,
    };
    let (accepted_future, committed_future) =
        coord_no_floor.on_presentation_changed_committed(future, None);
    assert!(accepted_future);
    assert!(
        committed_future.is_none(),
        "pending future-frame announcement without request floor must not return committed early"
    );
    assert_eq!(
        coord_no_floor.confirmed_presentation(0),
        CursorPresentation::LocalOverlay,
        "confirmed presentation must not change while Pending"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_superseded_committed_presentation_rejected_on_live_session() {
    use ghostdesk_application::{
        AuthMethod, CodecCapabilities, FileTransferService, ViewerConnectRequest,
        ports::transport::TransportEndpoint,
    };
    use ghostdesk_desktop::{
        shared_peer::current_device_os,
        viewer_session::{LiveViewerSession, ViewerSessionInit},
    };
    use ghostdesk_domain::{AccessMode, StreamProfile, VideoCodecKind};

    let temp = tempfile::TempDir::new().expect("temp dir");
    let endpoint = std::sync::Arc::new(
        ghostdesk_transport::IrohTransportEndpoint::bind(
            ghostdesk_transport::EndpointConfig::loopback(),
        )
        .await
        .expect("loopback endpoint"),
    );
    let peer_addr = endpoint.local_peer_address().expect("peer addr");
    let session = LiveViewerSession::create(ViewerSessionInit {
        device_name: "p1-05-reconcile".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: std::sync::Arc::clone(&endpoint) as std::sync::Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: peer_addr,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile {
                cursor_mode: CursorMode::GameRelativeLocked,
                ..StreamProfile::balanced()
            },
            auth_method: AuthMethod::TrustedPeerKey,
            credential: b"test".to_vec(),
            capabilities: CodecCapabilities {
                supported_codecs: vec![VideoCodecKind::H264],
                supports_yuv444: false,
                supports_hdr10: false,
                max_width: 1920,
                max_height: 1080,
                max_fps: 60,
                supports_virtual_display: false,
                supports_opus_audio: false,
                prefers_constrained_baseline: true,
                ..CodecCapabilities::default()
            },
            client_name: "p1-05-reconcile".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: std::sync::Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create live viewer session");

    let mut coord = ViewerCursorCoordinator::new();
    coord.reset_for_connection(0);
    coord.set_peer_capabilities(true, Some("DXGI"));

    let (accepted2, committed2) = coord.on_presentation_changed_committed(
        CursorPresentationUpdate {
            stream: display_scope(0, 0),
            epoch: 2,
            requested_mode: CursorMode::GameRelativeLocked,
            capture_mode: CursorCaptureMode::Excluded,
            effective_mode: CursorPresentation::Hidden,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        },
        Some(0),
    );
    assert!(accepted2);
    let committed2 = committed2.expect("epoch 2 must commit immediately");

    let (accepted3, committed3) = coord.on_presentation_changed_committed(
        CursorPresentationUpdate {
            stream: display_scope(0, 0),
            epoch: 3,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        },
        Some(0),
    );
    assert!(accepted3);
    let committed3 = committed3.expect("epoch 3 must commit immediately");

    assert!(
        session.reconcile_committed_cursor_presentation(&committed3),
        "epoch 3 must be accepted by production reconciliation entry and durably reconcile profile"
    );
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::DesktopLocal,
        "requested profile must be DesktopLocal after epoch 3 reconciliation"
    );
    assert_eq!(
        session.snapshot().profile.cursor_mode,
        CursorMode::DesktopLocal,
        "live session snapshot profile must be DesktopLocal after epoch 3 reconciliation"
    );

    assert!(
        !session.reconcile_committed_cursor_presentation(&committed2),
        "late superseded epoch 2 must be rejected by production reconciliation entry"
    );
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::DesktopLocal,
        "rejected epoch 2 must never overwrite profile back to GameRelativeLocked"
    );
    assert_eq!(
        session.snapshot().profile.cursor_mode,
        CursorMode::DesktopLocal,
        "rejected epoch 2 must never overwrite live session snapshot profile back to GameRelativeLocked"
    );
}

#[derive(Clone)]
struct MockRetryJob {
    generation: u64,
    cancel: tokio_util::sync::CancellationToken,
    min_result_seq: u64,
}

struct MockCursorRuntime {
    state: std::sync::Mutex<MockCursorRuntimeState>,
    retry_jobs: std::sync::Mutex<Vec<MockRetryJob>>,
}

struct MockCursorRuntimeState {
    owners: usize,
    applied_hidden: bool,
    hide_failed: bool,
    last_result: Option<(bool, bool, u64)>,
    replay_result: Option<(bool, bool, u64)>,
    sequence: u64,
    direct_thread: bool,
    direct_script: std::collections::VecDeque<bool>,
    gui_script: std::collections::VecDeque<bool>,
    gui_pending: usize,
    direct_executions: u32,
    gui_dispatches: u32,
    gui_executions: u32,
}

impl MockCursorRuntime {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            state: std::sync::Mutex::new(MockCursorRuntimeState {
                owners: 0,
                applied_hidden: false,
                hide_failed: false,
                last_result: None,
                replay_result: None,
                sequence: 0,
                direct_thread: true,
                direct_script: std::collections::VecDeque::new(),
                gui_script: std::collections::VecDeque::new(),
                gui_pending: 0,
                direct_executions: 0,
                gui_dispatches: 0,
                gui_executions: 0,
            }),
            retry_jobs: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn apply_sync(state: &mut MockCursorRuntimeState, scripted: bool) -> bool {
        let should_hide = state.owners > 0;
        let succeeded = if state.applied_hidden == should_hide {
            !should_hide || !state.hide_failed
        } else {
            let confirmed = scripted;
            if confirmed {
                state.applied_hidden = should_hide;
            }
            state.hide_failed = should_hide && !confirmed;
            confirmed
        };
        state.sequence += 1;
        state.last_result = Some((should_hide, succeeded, state.sequence));
        succeeded
    }

    fn push_direct_script(&self, outcome: bool) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .direct_script
            .push_back(outcome);
    }

    fn run_gui_thread_once(&self) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            st.gui_pending > 0,
            "GUI queue must already have pending sync command"
        );
        st.gui_pending -= 1;
        st.gui_executions += 1;
        let scripted = st.gui_script.pop_front().unwrap_or(true);
        Self::apply_sync(&mut st, scripted);
    }

    fn replay_result(&self, result: Option<(bool, bool, u64)>) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replay_result = result;
    }

    fn take_retry_job(&self) -> Option<MockRetryJob> {
        let mut jobs = self.retry_jobs.lock().unwrap_or_else(|p| p.into_inner());
        if jobs.is_empty() {
            None
        } else {
            Some(jobs.remove(0))
        }
    }

    fn retry_job_count(&self) -> usize {
        self.retry_jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    fn last_result(&self) -> Option<(bool, bool, u64)> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.replay_result.or(st.last_result)
    }

    fn owners(&self) -> usize {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).owners
    }

    fn gui_dispatches(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .gui_dispatches
    }

    fn gui_executions(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .gui_executions
    }

    fn applied_hidden(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .applied_hidden
    }
}

impl ghostdesk_desktop::session_bridge::NativeCursorRestoreRuntime for MockCursorRuntime {
    fn is_direct_thread(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .direct_thread
    }

    fn increment_owners(&self) -> usize {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let prev = st.owners;
        st.owners += 1;
        prev
    }

    fn decrement_owners(&self) -> usize {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let prev = st.owners;
        st.owners = st.owners.saturating_sub(1);
        prev
    }

    fn owner_count(&self) -> usize {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).owners
    }

    fn hide_failed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .hide_failed
    }

    fn execute_sync_direct(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let scripted = st.direct_script.pop_front().unwrap_or(true);
        st.direct_executions += 1;
        Self::apply_sync(&mut st, scripted)
    }

    fn dispatch_gui_sync(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.gui_dispatches += 1;
        st.gui_pending += 1;
        true
    }

    fn last_result(&self) -> Option<(bool, bool, u64)> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.replay_result.or(st.last_result)
    }

    fn next_sequence(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.sequence += 1;
        st.sequence
    }

    fn spawn_restore_retry(
        &self,
        _coordinator: std::sync::Arc<
            ghostdesk_desktop::session_bridge::SharedNativeCursorRestoreCoordinator,
        >,
        generation: u64,
        cancel: tokio_util::sync::CancellationToken,
        min_result_seq: u64,
    ) {
        self.retry_jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(MockRetryJob {
                generation,
                cancel,
                min_result_seq,
            });
    }
}

#[test]
fn native_cursor_restore_retry_state_machine_two_cycles_rejects_stale_results() {
    use ghostdesk_desktop::session_bridge::{
        NativeCursorRestoreRuntime, NativeCursorVisibilityState, NativeRestoreRetrySlotGuard,
        RestoreRetryStep,
    };
    use std::sync::Arc;

    let mock = MockCursorRuntime::new();
    let runtime: Arc<dyn NativeCursorRestoreRuntime> = mock.clone();
    let state = NativeCursorVisibilityState::new(runtime);

    mock.push_direct_script(true);
    assert!(state.set_local_cursor_hidden(true));
    assert!(state.is_local_cursor_hidden());
    assert_eq!(mock.owners(), 1);

    mock.push_direct_script(false);
    assert!(
        !state.set_local_cursor_hidden(false),
        "restore failure must genuinely return false"
    );
    assert!(!state.is_local_cursor_hidden());
    assert!(
        state.has_pending_native_cursor_restore(),
        "restore failure must set pending flag"
    );
    assert!(
        state.has_active_retry_slot(),
        "restore failure must occupy retry slot"
    );

    let job1 = mock
        .take_retry_job()
        .expect("Cycle 1 must schedule retry job");
    let failed_seq1 = mock.last_result().expect("must record failure result").2;
    assert!(
        failed_seq1 <= job1.min_result_seq,
        "min_result_seq must be captured after failed synchronous restore"
    );
    let guard1 = NativeRestoreRetrySlotGuard::new(Arc::clone(&state), job1.generation);

    assert_eq!(
        state.retry_step(job1.min_result_seq, job1.generation, &job1.cancel, 0),
        RestoreRetryStep::Dispatched
    );
    assert!(state.has_pending_native_cursor_restore());
    assert_eq!(mock.gui_dispatches(), 1);

    mock.run_gui_thread_once();
    let (should_hide1, succeeded1, seq1) = mock
        .last_result()
        .expect("GUI execution must record result");
    assert!(!should_hide1 && succeeded1);
    assert!(seq1 > job1.min_result_seq);
    assert_eq!(
        state.retry_step(job1.min_result_seq, job1.generation, &job1.cancel, 1),
        RestoreRetryStep::Restored
    );
    assert!(
        !state.has_pending_native_cursor_restore(),
        "must clear pending after accepting a result newer than baseline"
    );
    drop(guard1);
    assert!(
        !state.has_active_retry_slot(),
        "RAII guard must clear retry slot"
    );

    mock.push_direct_script(true);
    assert!(state.set_local_cursor_hidden(true));
    assert!(state.is_local_cursor_hidden());
    assert_eq!(mock.owners(), 1);

    mock.push_direct_script(false);
    assert!(!state.set_local_cursor_hidden(false));
    assert!(!state.is_local_cursor_hidden());
    assert!(state.has_pending_native_cursor_restore());
    assert!(state.has_active_retry_slot());

    let job2 = mock
        .take_retry_job()
        .expect("Cycle 2 must schedule a fresh retry job");
    let failed_seq2 = mock
        .last_result()
        .expect("must record Cycle 2 failure result")
        .2;
    assert!(
        failed_seq2 <= job2.min_result_seq,
        "min_result_seq must be captured after failed synchronous restore"
    );
    assert!(
        seq1 <= job2.min_result_seq,
        "Cycle 1's success result seq1 must precede Cycle 2's retry baseline"
    );
    assert!(job2.generation > job1.generation);

    drop(NativeRestoreRetrySlotGuard::new(
        Arc::clone(&state),
        job1.generation,
    ));
    assert!(
        state.has_active_retry_slot(),
        "retired generation guard must not clear new job slot"
    );
    let guard2 = NativeRestoreRetrySlotGuard::new(Arc::clone(&state), job2.generation);

    mock.push_direct_script(false);
    assert!(
        !state.set_local_cursor_hidden(false),
        "repeated release while restore is pending must return false rather than falsely succeeding via equal fast-path"
    );
    assert!(state.has_pending_native_cursor_restore());
    assert_eq!(
        mock.gui_dispatches(),
        1,
        "repeated restore attempt on direct-execution thread does not dispatch extra GUI command"
    );
    assert_eq!(
        mock.retry_job_count(),
        0,
        "must not schedule a second retry job while slot is occupied"
    );

    mock.replay_result(Some((false, true, seq1)));
    assert!(
        !state.poll_restore_completion(job2.min_result_seq),
        "stale success result with seq <= min_result_seq must never be accepted"
    );
    assert!(
        state.has_pending_native_cursor_restore(),
        "stale success result must never clear Cycle 2's pending flag"
    );
    mock.replay_result(None);

    assert_eq!(
        state.retry_step(job2.min_result_seq, job2.generation, &job2.cancel, 0),
        RestoreRetryStep::Dispatched
    );
    assert!(state.has_pending_native_cursor_restore());
    assert_eq!(
        mock.gui_dispatches(),
        2,
        "Cycle 2 must dispatch a new GUI restore"
    );

    mock.run_gui_thread_once();
    let (should_hide2, succeeded2, seq2) = mock
        .last_result()
        .expect("GUI execution must record result");
    assert!(!should_hide2 && succeeded2);
    assert!(
        seq2 > job2.min_result_seq && seq2 > seq1,
        "Cycle 2's new success result must be strictly newer than baseline and Cycle 1's stale result"
    );
    assert_eq!(mock.gui_executions(), 2);
    assert_eq!(
        state.retry_step(job2.min_result_seq, job2.generation, &job2.cancel, 1),
        RestoreRetryStep::Restored
    );
    assert!(
        !state.has_pending_native_cursor_restore(),
        "Cycle 2 must clear pending only after new GUI restore succeeds"
    );
    drop(guard2);
    assert!(
        !state.has_active_retry_slot(),
        "Cycle 2's RAII guard must clear the slot"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn display_switch_superseded_floor_accepts_new_binding_epoch_two_rollback() {
    use ghostdesk_application::{
        AuthMethod, CodecCapabilities, FileTransferService, ViewerConnectRequest,
        ports::transport::TransportEndpoint,
    };
    use ghostdesk_desktop::{
        shared_peer::current_device_os,
        viewer_session::{LiveViewerSession, ViewerSessionInit},
    };
    use ghostdesk_domain::{
        AccessMode, ChromaSubsampling, ColorDepth, StreamProfile, VideoCodecKind,
    };
    use ghostdesk_protocol::StreamNegotiation;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let endpoint = std::sync::Arc::new(
        ghostdesk_transport::IrohTransportEndpoint::bind(
            ghostdesk_transport::EndpointConfig::loopback(),
        )
        .await
        .expect("loopback endpoint"),
    );
    let peer_addr = endpoint.local_peer_address().expect("peer addr");
    let make_negotiation = |display_id: u16| StreamNegotiation {
        selected_codec: VideoCodecKind::H264,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        width: 1920,
        height: 1080,
        target_fps: 60,
        initial_bitrate_kbps: 4000,
        display_id,
        audio_enabled: false,
        true_opus_enabled: false,
        adjustment_reasons: Vec::new(),
    };
    let session = LiveViewerSession::create(ViewerSessionInit {
        device_name: "p1-04-floor-scope".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: std::sync::Arc::clone(&endpoint) as std::sync::Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: peer_addr,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile {
                cursor_mode: CursorMode::DesktopLocal,
                ..StreamProfile::balanced()
            },
            auth_method: AuthMethod::TrustedPeerKey,
            credential: b"test".to_vec(),
            capabilities: CodecCapabilities {
                supported_codecs: vec![VideoCodecKind::H264],
                supports_yuv444: false,
                supports_hdr10: false,
                max_width: 1920,
                max_height: 1080,
                max_fps: 60,
                supports_virtual_display: false,
                supports_opus_audio: false,
                prefers_constrained_baseline: true,
                ..CodecCapabilities::default()
            },
            client_name: "p1-04-floor-scope".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: std::sync::Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create live viewer session");

    session.apply_negotiated_stream(make_negotiation(0));
    assert_eq!(session.snapshot().active_display_id, Some(0));

    assert!(
        !session.apply_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(0, 10),
            epoch: 12,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        }),
        "A's DesktopLocal commit matches current mode and does not trigger mode reconciliation"
    );

    session.remember_profile(StreamProfile {
        cursor_mode: CursorMode::GameRelativeLocked,
        ..session.current_profile()
    });
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::GameRelativeLocked
    );
    assert!(
        session.has_cursor_mode_request_floor(),
        "must record full transition identity floor after user requests cursor_mode"
    );

    session.apply_negotiated_stream(make_negotiation(1));
    assert_eq!(
        session.snapshot().active_display_id,
        Some(1),
        "active primary display must be Display B after switch"
    );

    assert!(
        session.apply_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(1, 11),
            epoch: 2,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        }),
        "epoch 2 rollback on new binding (B, 11) must be accepted and trigger reconciliation without being falsely rejected by old binding's 12"
    );
    assert_eq!(
        session.snapshot().profile.cursor_mode,
        CursorMode::DesktopLocal,
        "live session snapshot profile must revert to DesktopLocal after reconciliation"
    );
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::DesktopLocal
    );
    assert!(
        !session.has_cursor_mode_request_floor(),
        "old request floor superseded by new binding must be cleared"
    );
}

#[test]
fn hide_overlap_supersedes_pending_restore_and_release_retires_claim_first() {
    use ghostdesk_desktop::session_bridge::{
        NativeCursorRestoreRuntime, NativeCursorVisibilityState, NativeRestoreRetrySlotGuard,
        RestoreRetryStep,
    };
    use std::sync::Arc;

    let mock = MockCursorRuntime::new();
    let runtime: Arc<dyn NativeCursorRestoreRuntime> = mock.clone();
    let state = NativeCursorVisibilityState::new(runtime);

    mock.push_direct_script(true);
    assert!(state.set_local_cursor_hidden(true));
    assert_eq!(mock.owners(), 1);
    assert!(state.is_local_cursor_hidden());
    assert!(mock.applied_hidden());

    mock.push_direct_script(false);
    assert!(!state.set_local_cursor_hidden(false));
    assert_eq!(
        mock.owners(),
        0,
        "release must return all ownership counts first"
    );
    assert!(!state.is_local_cursor_hidden());
    assert!(state.has_pending_native_cursor_restore());
    assert!(state.has_active_retry_slot());
    let stale_job = mock
        .take_retry_job()
        .expect("release failure must schedule retry");
    let _stale_guard = NativeRestoreRetrySlotGuard::new(Arc::clone(&state), stale_job.generation);

    mock.push_direct_script(true);
    assert!(
        state.set_local_cursor_hidden(true),
        "re-hiding while restore is still pending must succeed and establish a new claim"
    );
    assert_eq!(
        mock.owners(),
        1,
        "re-hiding must add exactly one ownership count"
    );
    assert!(state.is_local_cursor_hidden());
    assert!(
        !state.has_pending_native_cursor_restore(),
        "re-hiding must clear pending-restore flag first"
    );
    assert!(
        !state.has_active_retry_slot(),
        "re-hiding must cancel and clear old retry slot first"
    );
    assert!(
        stale_job.cancel.is_cancelled(),
        "old retry token must be cancelled"
    );

    let dispatches_before = mock.gui_dispatches();
    let seq_before = mock.last_result().map(|result| result.2);
    assert_eq!(
        state.retry_step(
            stale_job.min_result_seq,
            stale_job.generation,
            &stale_job.cancel,
            0
        ),
        RestoreRetryStep::Stop,
        "old retry job superseded by new hide claim must stop immediately"
    );
    assert_eq!(
        mock.gui_dispatches(),
        dispatches_before,
        "old retry must not dispatch new GUI restore commands"
    );
    assert_eq!(
        mock.last_result().map(|result| result.2),
        seq_before,
        "old retry must not perform any native sync"
    );
    assert!(
        mock.applied_hidden(),
        "native cursor must stay hidden after old retry stops and never become visible"
    );
    assert_eq!(mock.owners(), 1);
    assert!(state.is_local_cursor_hidden());

    mock.push_direct_script(true);
    assert!(
        state.set_local_cursor_hidden(false),
        "release must return true when native show succeeds"
    );
    assert_eq!(
        mock.owners(),
        0,
        "release must retire active claim first so count returns to zero"
    );
    assert!(!state.is_local_cursor_hidden());
    assert!(!state.has_pending_native_cursor_restore());
    assert!(
        !mock.applied_hidden(),
        "final native visibility must be confirmed restored to visible"
    );
    let (should_hide, succeeded, _seq) = mock
        .last_result()
        .expect("must record native execution result");
    assert!(
        !should_hide && succeeded,
        "final native result must be confirmed visible state"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subordinate_display_announcement_must_not_clear_primary_request_floor() {
    use ghostdesk_application::{
        AuthMethod, CodecCapabilities, FileTransferService, ViewerConnectRequest,
        ports::transport::TransportEndpoint,
    };
    use ghostdesk_desktop::{
        shared_peer::current_device_os,
        viewer_session::{LiveViewerSession, ViewerSessionInit},
    };
    use ghostdesk_domain::{
        AccessMode, ChromaSubsampling, ColorDepth, StreamProfile, VideoCodecKind,
    };
    use ghostdesk_protocol::StreamNegotiation;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let endpoint = std::sync::Arc::new(
        ghostdesk_transport::IrohTransportEndpoint::bind(
            ghostdesk_transport::EndpointConfig::loopback(),
        )
        .await
        .expect("loopback endpoint"),
    );
    let peer_addr = endpoint.local_peer_address().expect("peer addr");
    let make_negotiation = |display_id: u16| StreamNegotiation {
        selected_codec: VideoCodecKind::H264,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        width: 1920,
        height: 1080,
        target_fps: 60,
        initial_bitrate_kbps: 4000,
        display_id,
        audio_enabled: false,
        true_opus_enabled: false,
        adjustment_reasons: Vec::new(),
    };
    let session = LiveViewerSession::create(ViewerSessionInit {
        device_name: "p2-01-floor-primary-gate".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: std::sync::Arc::clone(&endpoint) as std::sync::Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: peer_addr,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile {
                cursor_mode: CursorMode::DesktopLocal,
                ..StreamProfile::balanced()
            },
            auth_method: AuthMethod::TrustedPeerKey,
            credential: b"test".to_vec(),
            capabilities: CodecCapabilities {
                supported_codecs: vec![VideoCodecKind::H264],
                supports_yuv444: false,
                supports_hdr10: false,
                max_width: 1920,
                max_height: 1080,
                max_fps: 60,
                supports_virtual_display: false,
                supports_opus_audio: false,
                prefers_constrained_baseline: true,
                ..CodecCapabilities::default()
            },
            client_name: "p2-01-floor-primary-gate".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: std::sync::Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create live viewer session");

    session.apply_negotiated_stream(make_negotiation(0));
    assert_eq!(session.snapshot().active_display_id, Some(0));

    assert!(
        !session.apply_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(0, 10),
            epoch: 11,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        }),
        "A's epoch 11 matches current mode and does not trigger reconciliation"
    );

    let delayed_a12 = session
        .commit_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(0, 10),
            epoch: 12,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        })
        .expect("A's epoch 12 must already be promoted and committed in coordinator");
    assert_eq!(delayed_a12.display_id, 0);
    assert_eq!(delayed_a12.stream_binding_generation, 10);
    assert_eq!(delayed_a12.epoch, 12);

    session.remember_profile(StreamProfile {
        cursor_mode: CursorMode::GameRelativeLocked,
        ..session.current_profile()
    });
    assert!(
        session.has_cursor_mode_request_floor(),
        "must record A's full transition identity floor after user requests cursor_mode"
    );
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::GameRelativeLocked
    );

    let subordinate_reconciled =
        session.apply_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(1, 11),
            epoch: 1,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        });
    assert!(
        !subordinate_reconciled,
        "secondary display announcement must not trigger primary session-level reconciliation"
    );
    assert!(
        session.has_cursor_mode_request_floor(),
        "secondary display new-binding announcement must never clear primary display A's request floor"
    );

    assert!(
        !session.reconcile_committed_cursor_presentation(&delayed_a12),
        "late A epoch-12 callback must be rejected by intact A floor via epoch <= floor.epoch"
    );
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::GameRelativeLocked
    );
    assert_eq!(
        session.snapshot().profile.cursor_mode,
        CursorMode::GameRelativeLocked,
        "rejected late A callback must never override user's GameRelativeLocked choice"
    );
    assert!(
        session.has_cursor_mode_request_floor(),
        "rejected late callback must not consume request floor"
    );
}

#[test]
fn bridge_drop_does_not_cancel_process_level_pending_native_cursor_restore() {
    use ghostdesk_desktop::session_bridge::{
        NativeCursorRestoreRuntime, NativeCursorVisibilityState, NativeRestoreRetrySlotGuard,
        RestoreRetryStep, SharedNativeCursorRestoreCoordinator,
    };
    use std::sync::Arc;

    let mock = MockCursorRuntime::new();
    let runtime: Arc<dyn NativeCursorRestoreRuntime> = mock.clone();
    let coordinator = SharedNativeCursorRestoreCoordinator::new(Arc::clone(&runtime));
    let bridge_state = NativeCursorVisibilityState::with_coordinator(
        Arc::clone(&runtime),
        Arc::clone(&coordinator),
    );

    mock.push_direct_script(true);
    assert!(bridge_state.set_local_cursor_hidden(true));
    assert_eq!(mock.owners(), 1);
    assert!(mock.applied_hidden());

    mock.push_direct_script(false);
    assert!(!bridge_state.set_local_cursor_hidden(false));
    assert_eq!(mock.owners(), 0);
    assert!(!bridge_state.is_local_cursor_hidden());
    assert!(coordinator.has_pending_native_cursor_restore());
    assert!(coordinator.has_active_retry_slot());
    let job = mock
        .take_retry_job()
        .expect("failed restore must schedule coordinator retry job");

    drop(bridge_state);
    assert!(
        coordinator.has_pending_native_cursor_restore(),
        "process-level pending restore must remain after bridge is dropped"
    );
    assert!(
        coordinator.has_active_retry_slot(),
        "dropping bridge must never cancel coordinator retry job slot"
    );
    assert!(
        !job.cancel.is_cancelled(),
        "dropping bridge must never cancel coordinator retry token"
    );
    assert!(
        mock.applied_hidden(),
        "physical cursor stays hidden when bridge drops while waiting for coordinator retry recovery"
    );

    assert_eq!(
        coordinator.retry_step(job.min_result_seq, job.generation, &job.cancel, 0),
        RestoreRetryStep::Dispatched,
        "coordinator retry job must still advance and dispatch recovery after bridge drops"
    );
    assert!(coordinator.has_pending_native_cursor_restore());

    mock.run_gui_thread_once();
    let (should_hide, succeeded, seq) = mock
        .last_result()
        .expect("GUI execution must record result");
    assert!(!should_hide && succeeded);
    assert!(seq > job.min_result_seq);

    assert_eq!(
        coordinator.retry_step(job.min_result_seq, job.generation, &job.cancel, 1),
        RestoreRetryStep::Restored,
        "coordinator retry job must accept success result and clear pending"
    );
    assert!(
        !coordinator.has_pending_native_cursor_restore(),
        "pending flag must clear after OS confirms cursor is visible again"
    );
    assert!(
        !mock.applied_hidden(),
        "final native visibility must be confirmed restored to visible"
    );
    drop(NativeRestoreRetrySlotGuard::from_coordinator(
        Arc::clone(&coordinator),
        job.generation,
    ));
    assert!(
        !coordinator.has_active_retry_slot(),
        "retry job exit must clear coordinator slot"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remember_profile_captures_new_binding_identity_atomically_for_delayed_callback() {
    use ghostdesk_application::{
        AuthMethod, CodecCapabilities, FileTransferService, ViewerConnectRequest,
        ports::transport::TransportEndpoint,
    };
    use ghostdesk_desktop::{
        shared_peer::current_device_os,
        viewer_session::{LiveViewerSession, ViewerSessionInit},
    };
    use ghostdesk_domain::{
        AccessMode, ChromaSubsampling, ColorDepth, StreamProfile, VideoCodecKind,
    };
    use ghostdesk_protocol::StreamNegotiation;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let endpoint = std::sync::Arc::new(
        ghostdesk_transport::IrohTransportEndpoint::bind(
            ghostdesk_transport::EndpointConfig::loopback(),
        )
        .await
        .expect("loopback endpoint"),
    );
    let peer_addr = endpoint.local_peer_address().expect("peer addr");
    let negotiation = StreamNegotiation {
        selected_codec: VideoCodecKind::H264,
        chroma: ChromaSubsampling::Yuv420,
        color_depth: ColorDepth::Bit8,
        width: 1920,
        height: 1080,
        target_fps: 60,
        initial_bitrate_kbps: 4000,
        display_id: 0,
        audio_enabled: false,
        true_opus_enabled: false,
        adjustment_reasons: Vec::new(),
    };
    let session = LiveViewerSession::create(ViewerSessionInit {
        device_name: "p2-01-atomic-floor".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: std::sync::Arc::clone(&endpoint) as std::sync::Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: peer_addr,
            device_id: None,
            access_mode: AccessMode::FullControl,
            profile: StreamProfile {
                cursor_mode: CursorMode::DesktopLocal,
                ..StreamProfile::balanced()
            },
            auth_method: AuthMethod::TrustedPeerKey,
            credential: b"test".to_vec(),
            capabilities: CodecCapabilities {
                supported_codecs: vec![VideoCodecKind::H264],
                supports_yuv444: false,
                supports_hdr10: false,
                max_width: 1920,
                max_height: 1080,
                max_fps: 60,
                supports_virtual_display: false,
                supports_opus_audio: false,
                prefers_constrained_baseline: true,
                ..CodecCapabilities::default()
            },
            client_name: "p2-01-atomic-floor".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: std::sync::Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create live viewer session");

    session.apply_negotiated_stream(negotiation);
    assert_eq!(session.snapshot().active_display_id, Some(0));

    assert!(
        !session.apply_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(0, 10),
            epoch: 12,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        }),
        "A's DesktopLocal commit matches current mode and does not trigger mode reconciliation"
    );

    let delayed_new_binding = session
        .commit_cursor_presentation_update(CursorPresentationUpdate {
            stream: display_scope(0, 11),
            epoch: 1,
            requested_mode: CursorMode::DesktopLocal,
            capture_mode: CursorCaptureMode::Separate,
            effective_mode: CursorPresentation::LocalOverlay,
            effective_from_frame_seq: 0,
            fallback_reason: None,
        })
        .expect("new binding (A, 11, epoch 1) must be promoted and committed in coordinator");
    assert_eq!(delayed_new_binding.display_id, 0);
    assert_eq!(delayed_new_binding.stream_binding_generation, 11);
    assert_eq!(delayed_new_binding.epoch, 1);

    session.remember_profile(StreamProfile {
        cursor_mode: CursorMode::GameRelativeLocked,
        ..session.current_profile()
    });
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::GameRelativeLocked
    );
    assert!(
        session.has_cursor_mode_request_floor(),
        "coordinator must atomically record full request floor for new binding (A, 11, 1)"
    );

    assert!(
        !session.reconcile_committed_cursor_presentation(&delayed_new_binding),
        "delayed pre-request (A, binding=11, epoch=1) must be rejected by atomically captured matching floor (A, 11, 1)"
    );
    assert_eq!(
        session.current_profile().cursor_mode,
        CursorMode::GameRelativeLocked,
        "rejected delayed callback must never override user-requested GameRelativeLocked"
    );
    assert_eq!(
        session.snapshot().profile.cursor_mode,
        CursorMode::GameRelativeLocked,
        "live session snapshot profile must remain GameRelativeLocked"
    );
    assert!(
        session.has_cursor_mode_request_floor(),
        "rejected delayed callback must not consume full request floor"
    );
}
