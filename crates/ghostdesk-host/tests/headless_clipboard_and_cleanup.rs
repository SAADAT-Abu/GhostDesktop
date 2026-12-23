//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::ports::system::{ClipboardPayload, ClipboardPort};
use ghostdesk_infrastructure::{
    ClipboardBackend, ClipboardOutboundGuard, InfraError, MemoryClipboardBackend,
    SystemClipboardPort,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn retired_session_write_cannot_overwrite_live_clipboard() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());
    let token = ghostdesk_infrastructure::acquire_clipboard_write_token();
    assert!(
        port.write_fenced(&ClipboardPayload::Text("live-session".to_owned()), token)
            .await?
    );
    ghostdesk_infrastructure::retire_clipboard_write_token(token);
    assert!(
        !port
            .write_fenced(
                &ClipboardPayload::Text("late-dead-session".to_owned()),
                token
            )
            .await?
    );
    assert_eq!(
        backend.read_raw()?,
        Some(ClipboardPayload::Text("live-session".to_owned()))
    );
    Ok(())
}

#[tokio::test]
async fn outbound_dedup_is_invalidated_by_remote_write() -> TestResult {
    let guard = ClipboardOutboundGuard::new();
    let alpha = blake3::hash(b"A:alpha");
    let first = Some((guard.generation(), alpha));
    assert!(guard.is_duplicate(first, alpha));
    guard.invalidate();
    assert!(
        !guard.is_duplicate(first, alpha),
        "must allow re-sending original content after remote overwrite"
    );
    Ok(())
}

#[test]
fn retiring_one_token_keeps_other_sessions_writable() {
    let live = ghostdesk_infrastructure::acquire_clipboard_write_token();
    let retired = ghostdesk_infrastructure::acquire_clipboard_write_token();
    ghostdesk_infrastructure::retire_clipboard_write_token(retired);
    assert!(ghostdesk_infrastructure::clipboard_write_token_is_active(
        live
    ));
    assert!(!ghostdesk_infrastructure::clipboard_write_token_is_active(
        retired
    ));
    ghostdesk_infrastructure::retire_clipboard_write_token(live);
}

fn _assert_backend_contract<T: ClipboardBackend>() {}
fn _assert_port_object_safe(_: &dyn ClipboardPort) {}
fn _assert_error(_: InfraError) {}
