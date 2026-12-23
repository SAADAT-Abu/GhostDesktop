//! @author kongweiguang

use ghostdesk_application::{
    CursorRenderDecision, ViewerCursorDecisionInput, resolve_viewer_cursor_decision,
};
use ghostdesk_domain::{CursorCaptureMode, CursorFallbackReason, CursorMode, CursorPresentation};

use crate::bridge::ViewerCursorSnapshot;

#[derive(Clone, Copy, Debug)]
pub struct LocalCursorContext {
    pub is_streaming: bool,
    pub window_active: bool,
    pub pointer_in_video: bool,
    pub pointer_over_local_ui: bool,
    pub view_only: bool,
    pub requested_mode: CursorMode,
    pub native_hide_supported: bool,
    pub native_hide_failed: bool,
    pub pointer_lock_active: bool,
}

impl Default for LocalCursorContext {
    fn default() -> Self {
        Self {
            is_streaming: false,
            window_active: false,
            pointer_in_video: false,
            pointer_over_local_ui: false,
            view_only: false,
            requested_mode: CursorMode::DesktopLocal,
            native_hide_supported: false,
            native_hide_failed: false,
            pointer_lock_active: false,
        }
    }
}

pub fn resolve_cursor_decision(
    local: &LocalCursorContext,
    remote: &ViewerCursorSnapshot,
) -> CursorRenderDecision {
    resolve_viewer_cursor_decision(ViewerCursorDecisionInput {
        is_streaming: local.is_streaming,
        window_active: local.window_active,
        pointer_in_video: local.pointer_in_video,
        pointer_over_local_ui: local.pointer_over_local_ui,
        view_only: local.view_only,
        requested_mode: local.requested_mode,
        effective_capture_mode: remote.capture_mode,
        remote_cursor_visible: remote.remote_visible,
        has_active_shape: remote.active_shape.is_some(),
        remote_position_norm: remote.remote_position_norm,
        native_hide_supported: local.native_hide_supported,
        native_hide_failed: local.native_hide_failed,
        pointer_lock_active: local.pointer_lock_active,
    })
}

pub fn format_cursor_fallback_note(
    requested_mode: CursorMode,
    fallback_reason: Option<CursorFallbackReason>,
    capture_mode: CursorCaptureMode,
) -> Option<&'static str> {
    match fallback_reason {
        Some(CursorFallbackReason::BackendEmbeddedOnly)
            if matches!(requested_mode, CursorMode::DesktopLocal | CursorMode::Smart) =>
        {
            Some(
                "This host only supports an in-video cursor; the remote cursor is used automatically",
            )
        }
        Some(CursorFallbackReason::NativeHideUnavailable)
            if capture_mode == CursorCaptureMode::Separate =>
        {
            Some(
                "This platform cannot hide the local cursor; fell back to the native system pointer",
            )
        }
        Some(CursorFallbackReason::ShapeUnavailable) => {
            Some("The host did not provide a cursor shape; fell back to the native system pointer")
        }
        Some(CursorFallbackReason::LegacyPeer) => {
            Some("The host version is older; cursor rendering was downgraded to compatibility mode")
        }
        _ => None,
    }
}

pub const fn decision_has_overlay(decision: &CursorRenderDecision) -> bool {
    decision.overlay.is_some()
}

pub const fn decision_hides_native(decision: &CursorRenderDecision) -> bool {
    decision.hide_native
}

pub const fn decision_presentation(decision: &CursorRenderDecision) -> CursorPresentation {
    decision.presentation
}
