//! Regression tests for mid-run DXGI failure degradation in VRAM zero-copy:
//! degradable DXGI/D3D11 failures must switch to CPU GDI without sending a fatal exit reason, and
//! only an unavailable degradation or a non-degradable error notifies the session to close.
//!
//! @author kongweiguang

use std::sync::Mutex;

use ghostdesk_application::AppError;
use tokio::sync::watch;

use super::try_degrade_vram_capture_failure;

/// Verifies deterministic DXGI unsupported errors degrade transparently to GDI: the backend label
/// is updated and no `fatal_exit` is sent,
/// making sure the media thread continues on the GDI pipeline without triggering the host
/// `SessionClosing`.
#[test]
fn vram_unsupported_dxgi_error_degrades_without_fatal_exit() {
    let (fatal_tx, fatal_rx) = watch::channel(None::<String>);
    let label = Mutex::new(Some("DXGI"));
    let mut builder_called = false;

    let degraded = try_degrade_vram_capture_failure(
        &AppError::Media("DXGI_ERROR_UNSUPPORTED (0x887A0004)".to_owned()),
        7,
        &label,
        &fatal_tx,
        |display_id| {
            assert_eq!(display_id, 7);
            builder_called = true;
            Ok(42u32)
        },
    );

    assert_eq!(
        degraded,
        Some(42),
        "degradable DXGI failure must construct GDI capturer"
    );
    assert!(builder_called);
    assert_eq!(
        *label.lock().unwrap_or_else(|p| p.into_inner()),
        Some("GDI")
    );
    assert!(
        fatal_rx.borrow().is_none(),
        "must never write fatal_exit to trigger SessionClosing on successful GDI degradation"
    );
}

/// Verifies that when the GDI degradation construction fails a friendly fatal reason is written,
/// with the raw error code going only to logs and not leaked to the controller.
#[test]
fn vram_gdi_fallback_failure_emits_friendly_fatal_reason_without_raw_error() {
    let (fatal_tx, fatal_rx) = watch::channel(None::<String>);
    let label = Mutex::new(Some("DXGI"));

    let degraded = try_degrade_vram_capture_failure(
        &AppError::Media("DXGI_ERROR_UNSUPPORTED (0x887A0004)".to_owned()),
        3,
        &label,
        &fatal_tx,
        |_| -> Result<u32, AppError> {
            Err(AppError::Media("simulated GDI unavailable".to_owned()))
        },
    );

    assert!(degraded.is_none());
    assert_eq!(
        *label.lock().unwrap_or_else(|p| p.into_inner()),
        Some("DXGI")
    );
    let reason = fatal_rx
        .borrow()
        .clone()
        .expect("GDI fallback failure must notify fatal_exit");
    assert!(
        reason.contains("reconnect"),
        "fatal reason should provide a user-facing next step: {reason}"
    );
    assert!(
        !reason.contains("0x887A0004") && !reason.contains("simulated GDI unavailable"),
        "raw error must only go to tracing and never leak to SessionClosing: {reason}"
    );
}

/// Verifies non-degradable errors such as lock screen/access denied do not wrongly degrade to GDI,
/// and directly send a friendly reason that does not leak the raw error.
#[test]
fn vram_non_degradable_error_skips_gdi_fallback_and_notifies_safely() {
    let (fatal_tx, fatal_rx) = watch::channel(None::<String>);
    let label = Mutex::new(Some("DXGI"));
    let mut builder_called = false;

    let degraded = try_degrade_vram_capture_failure(
        &AppError::Media("DXGI_ERROR_ACCESS_DENIED (0x80070005)".to_owned()),
        0,
        &label,
        &fatal_tx,
        |_| -> Result<u32, AppError> {
            builder_called = true;
            Ok(1)
        },
    );

    assert!(degraded.is_none());
    assert!(
        !builder_called,
        "non-degradable error must not attempt GDI fallback"
    );
    let reason = fatal_rx
        .borrow()
        .clone()
        .expect("non-degradable error must still notify fatal_exit");
    assert!(
        !reason.contains("0x80070005") && !reason.contains("ACCESS_DENIED"),
        "raw error must only go to tracing: {reason}"
    );
}
