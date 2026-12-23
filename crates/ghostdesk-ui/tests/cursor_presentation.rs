//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::{CursorBitmap, resolve_viewer_cursor_decision};
use ghostdesk_domain::{
    CursorCaptureMode, CursorFallbackReason, CursorMode, CursorOverlayPlacement,
    CursorPresentation, ViewerCursorDecisionInput,
};
use ghostdesk_ui::bridge::ViewerCursorSnapshot;
use ghostdesk_ui::session::cursor_presentation::{
    LocalCursorContext, decision_has_overlay, decision_hides_native, format_cursor_fallback_note,
    resolve_cursor_decision,
};

fn base_local() -> LocalCursorContext {
    LocalCursorContext {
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

fn separate_snapshot_with_shape() -> ViewerCursorSnapshot {
    ViewerCursorSnapshot {
        capture_mode: CursorCaptureMode::Separate,
        confirmed_presentation: CursorPresentation::LocalOverlay,
        remote_visible: Some(true),
        remote_position_norm: Some((32768, 32768)),
        active_shape: Some(Arc::new(CursorBitmap {
            width: 2,
            height: 2,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba_pixels: vec![0xFF; 16],
        })),
        fallback_reason: None,
        generation: 1,
    }
}

#[test]
fn embedded_capture_hides_native_without_overlay_regardless_of_shape() {
    let mut remote = separate_snapshot_with_shape();
    remote.capture_mode = CursorCaptureMode::Embedded;
    remote.confirmed_presentation = CursorPresentation::EmbeddedVideo;

    let decision = resolve_cursor_decision(&base_local(), &remote);
    assert_eq!(
        decision.presentation,
        CursorPresentation::EmbeddedVideo,
        "Embedded capture must present as EmbeddedVideo"
    );
    assert!(
        decision.hide_native,
        "Embedded capture must hide local native cursor"
    );
    assert!(
        decision.overlay.is_none(),
        "Embedded capture must never allow a custom overlay, regardless of shape cache"
    );

    remote.active_shape = None;
    let decision_no_shape = resolve_cursor_decision(&base_local(), &remote);
    assert_eq!(decision_no_shape, decision);
}

#[test]
fn game_relative_locked_hides_native_without_overlay() {
    let mut local = base_local();
    local.requested_mode = CursorMode::GameRelativeLocked;
    let decision = resolve_cursor_decision(&local, &separate_snapshot_with_shape());
    assert_eq!(decision.presentation, CursorPresentation::Hidden);
    assert!(decision.hide_native);
    assert!(decision.overlay.is_none());

    let mut local_locked = base_local();
    local_locked.pointer_lock_active = true;
    let decision_locked = resolve_cursor_decision(&local_locked, &separate_snapshot_with_shape());
    assert_eq!(decision_locked.presentation, CursorPresentation::Hidden);
    assert!(decision_locked.hide_native);
    assert!(decision_locked.overlay.is_none());
}

#[test]
fn separate_host_explicit_invisible_never_pops_native_cursor() {
    let mut remote = separate_snapshot_with_shape();
    remote.remote_visible = Some(false);

    let decision = resolve_cursor_decision(&base_local(), &remote);
    assert_eq!(decision.presentation, CursorPresentation::Hidden);
    assert!(decision.hide_native);
    assert!(decision.overlay.is_none());
}

#[test]
fn remote_rendered_uses_authoritative_normalized_position() {
    let mut local = base_local();
    local.requested_mode = CursorMode::RemoteRendered;

    let decision = resolve_cursor_decision(&local, &separate_snapshot_with_shape());
    assert_eq!(decision.presentation, CursorPresentation::RemoteOverlay);
    assert!(decision.hide_native);
    assert_eq!(
        decision.overlay,
        Some(CursorOverlayPlacement::RemoteNormalized {
            x_norm: 32768,
            y_norm: 32768,
        })
    );

    let mut remote_no_pos = separate_snapshot_with_shape();
    remote_no_pos.remote_position_norm = None;
    let decision_no_pos = resolve_cursor_decision(&local, &remote_no_pos);
    assert_eq!(
        decision_no_pos.presentation,
        CursorPresentation::LocalOverlay
    );
    assert_eq!(
        decision_no_pos.overlay,
        Some(CursorOverlayPlacement::LocalPointer)
    );
}

#[test]
fn native_hide_failed_forbids_every_custom_overlay() {
    let mut local = base_local();
    local.native_hide_failed = true;

    for mode in [
        CursorMode::DesktopLocal,
        CursorMode::Smart,
        CursorMode::RemoteRendered,
    ] {
        local.requested_mode = mode;
        let decision = resolve_cursor_decision(&local, &separate_snapshot_with_shape());
        assert_eq!(
            decision.presentation,
            CursorPresentation::NativeLocal,
            "{mode:?} must fall back to NativeLocal when native_hide_failed"
        );
        assert!(!decision.hide_native);
        assert!(decision.overlay.is_none());
    }
}

#[test]
fn native_hide_unsupported_forbids_overlay() {
    let mut local = base_local();
    local.native_hide_supported = false;
    local.requested_mode = CursorMode::RemoteRendered;

    let decision = resolve_cursor_decision(&local, &separate_snapshot_with_shape());
    assert_eq!(decision.presentation, CursorPresentation::NativeLocal);
    assert!(!decision.hide_native);
    assert!(decision.overlay.is_none());
}

#[test]
fn local_ui_and_inactive_window_always_restore_native() {
    let remote = separate_snapshot_with_shape();

    let mut local_ui = base_local();
    local_ui.pointer_over_local_ui = true;
    let decision_ui = resolve_cursor_decision(&local_ui, &remote);
    assert_eq!(decision_ui.presentation, CursorPresentation::NativeLocal);
    assert!(!decision_ui.hide_native);

    let mut local_inactive = base_local();
    local_inactive.window_active = false;
    let decision_inactive = resolve_cursor_decision(&local_inactive, &remote);
    assert_eq!(
        decision_inactive.presentation,
        CursorPresentation::NativeLocal
    );

    let mut local_idle = base_local();
    local_idle.is_streaming = false;
    let decision_idle = resolve_cursor_decision(&local_idle, &remote);
    assert_eq!(decision_idle.presentation, CursorPresentation::NativeLocal);

    let mut local_outside = base_local();
    local_outside.pointer_in_video = false;
    let decision_outside = resolve_cursor_decision(&local_outside, &remote);
    assert_eq!(
        decision_outside.presentation,
        CursorPresentation::NativeLocal
    );
}

#[test]
fn excluded_capture_uses_native_local_even_with_stale_shape() {
    let mut remote = separate_snapshot_with_shape();
    remote.capture_mode = CursorCaptureMode::Excluded;
    remote.confirmed_presentation = CursorPresentation::NativeLocal;

    let decision = resolve_cursor_decision(&base_local(), &remote);
    assert_eq!(decision.presentation, CursorPresentation::NativeLocal);
    assert!(!decision.hide_native);
    assert!(decision.overlay.is_none());
}

#[test]
fn domain_layer_final_gate_rejects_overlay_when_hide_not_confirmed() {
    let input = ViewerCursorDecisionInput {
        is_streaming: true,
        window_active: true,
        pointer_in_video: true,
        pointer_over_local_ui: false,
        view_only: false,
        requested_mode: CursorMode::RemoteRendered,
        effective_capture_mode: CursorCaptureMode::Separate,
        remote_cursor_visible: Some(true),
        has_active_shape: true,
        remote_position_norm: Some((1000, 1000)),
        native_hide_supported: true,
        native_hide_failed: true,
        pointer_lock_active: false,
    };
    let decision = resolve_viewer_cursor_decision(input);
    assert!(
        decision.overlay.is_none(),
        "domain layer must never return an overlay when native_hide_failed=true"
    );
    assert!(!decision.hide_native);
}

#[test]
fn fallback_note_surfaces_backend_embedded_only_for_local_request() {
    let note = format_cursor_fallback_note(
        CursorMode::DesktopLocal,
        Some(CursorFallbackReason::BackendEmbeddedOnly),
        CursorCaptureMode::Embedded,
    );
    assert_eq!(
        note,
        Some("This host only supports an in-video cursor; the remote cursor is used automatically")
    );

    assert_eq!(
        format_cursor_fallback_note(
            CursorMode::RemoteRendered,
            Some(CursorFallbackReason::BackendEmbeddedOnly),
            CursorCaptureMode::Embedded,
        ),
        None
    );

    assert_eq!(
        format_cursor_fallback_note(CursorMode::DesktopLocal, None, CursorCaptureMode::Separate,),
        None
    );
}

#[test]
fn decision_helper_predicates_are_consistent() {
    let local = base_local();
    let remote = separate_snapshot_with_shape();
    let decision = resolve_cursor_decision(&local, &remote);

    assert_eq!(decision.presentation, CursorPresentation::LocalOverlay);
    assert!(decision_hides_native(&decision));
    assert!(decision_has_overlay(&decision));

    assert_eq!(decision_hides_native(&decision), decision.hide_native);
    assert_eq!(decision_has_overlay(&decision), decision.overlay.is_some());
}

#[test]
fn generation_change_snapshot_default_is_safe() {
    let default_snapshot = ViewerCursorSnapshot::default();
    assert_eq!(default_snapshot.capture_mode, CursorCaptureMode::Excluded);
    assert_eq!(
        default_snapshot.confirmed_presentation,
        CursorPresentation::NativeLocal
    );
    assert!(default_snapshot.active_shape.is_none());
    assert_eq!(default_snapshot.generation, 0);

    let decision = resolve_cursor_decision(&base_local(), &default_snapshot);
    assert_eq!(decision.presentation, CursorPresentation::NativeLocal);
    assert!(!decision.hide_native);
    assert!(decision.overlay.is_none());
}

#[test]
fn view_only_focused_window_renders_authoritative_remote_overlay() {
    let mut local = base_local();
    local.view_only = true;
    local.window_active = true;

    let mut remote = separate_snapshot_with_shape();
    remote.remote_position_norm = Some((12345, 54321));

    let decision = resolve_cursor_decision(&local, &remote);
    assert_eq!(
        decision.presentation,
        CursorPresentation::RemoteOverlay,
        "view-only + focused window + Separate host must render authoritative remote overlay"
    );
    assert!(
        !decision.hide_native,
        "under view-only semantics the native pointer is kept for local navigation, so hide_native must be false"
    );
    assert_eq!(
        decision.overlay,
        Some(CursorOverlayPlacement::RemoteNormalized {
            x_norm: 12345,
            y_norm: 54321,
        }),
        "must use host-authoritative normalized coordinates instead of local pointer position"
    );

    local.window_active = false;
    let decision_inactive = resolve_cursor_decision(&local, &remote);
    assert_eq!(
        decision_inactive.presentation,
        CursorPresentation::NativeLocal,
        "view-only must fall back to native cursor when window is inactive"
    );
    assert!(decision_inactive.overlay.is_none());

    local.window_active = true;
    local.native_hide_failed = true;
    let decision_hide_failed = resolve_cursor_decision(&local, &remote);
    assert_eq!(
        decision_hide_failed.presentation,
        CursorPresentation::RemoteOverlay,
        "view-only semantics do not depend on native hiding, so native_hide_failed must not block authoritative overlay"
    );
    assert!(!decision_hide_failed.hide_native);

    local.native_hide_failed = false;
    local.pointer_over_local_ui = true;
    let decision_ui = resolve_cursor_decision(&local, &remote);
    assert_eq!(
        decision_ui.presentation,
        CursorPresentation::NativeLocal,
        "view-only must fall back to native cursor when covered by local UI"
    );
}

#[test]
fn view_only_remote_invisible_never_overlays() {
    let mut local = base_local();
    local.view_only = true;

    let mut remote = separate_snapshot_with_shape();
    remote.remote_visible = Some(false);

    let decision = resolve_cursor_decision(&local, &remote);
    assert!(
        decision.overlay.is_none(),
        "view-only must never render an overlay when remote cursor is invisible"
    );
    assert_eq!(
        decision.presentation,
        CursorPresentation::Hidden,
        "view-only presents Hidden when remote cursor is invisible"
    );
    assert!(
        !decision.hide_native,
        "hide_native is always false in view-only mode"
    );
}

#[test]
fn same_arc_bitmap_preserves_render_image_no_rebuild_per_frame() {
    use ghostdesk_ui::session::video_canvas::CursorOverlayStore;

    let bitmap = Arc::new(CursorBitmap {
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0xFF; 16],
    });

    let mut store = CursorOverlayStore::default();

    store
        .apply_bitmap(1, 100, Arc::clone(&bitmap))
        .expect("first apply");
    assert_eq!(
        store.rebuild_count(),
        1,
        "initial apply must rebuild texture once"
    );

    for _ in 0..100 {
        store
            .apply_bitmap(1, 100, Arc::clone(&bitmap))
            .expect("repeated apply");
    }
    assert_eq!(
        store.rebuild_count(),
        1,
        "repeatedly applying the same Arc bitmap must not trigger texture rebuild"
    );

    let same_content = Arc::new(CursorBitmap {
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0xFF; 16],
    });
    assert!(!Arc::ptr_eq(&bitmap, &same_content));
    store
        .apply_bitmap(1, 100, Arc::clone(&same_content))
        .expect("same content apply");
    assert_eq!(
        store.rebuild_count(),
        1,
        "must not rebuild texture when content and cache key match"
    );

    let different = Arc::new(CursorBitmap {
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 0,
        rgba_pixels: vec![0x00; 16],
    });
    store
        .apply_bitmap(1, 101, different)
        .expect("different content apply");
    assert_eq!(
        store.rebuild_count(),
        2,
        "content change must trigger texture rebuild"
    );

    store
        .apply_bitmap(2, 101, Arc::clone(&same_content))
        .expect("generation change apply");
    assert_eq!(
        store.rebuild_count(),
        3,
        "binding_generation change must trigger texture rebuild"
    );
}
