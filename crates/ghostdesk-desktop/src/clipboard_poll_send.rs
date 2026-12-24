//! Sends the text or image that a timed clipboard poll found, without overwriting newer content.
//!
//! @author kongweiguang

use ghostdesk_application::{
    ClipboardDelivery, ControlMessage, deliver_clipboard_control_once,
    ports::{system::ClipboardPayload, transport::PeerTransport},
};
use tokio_util::sync::CancellationToken;

/// Makes one attempt to send polled clipboard content.
///
/// Design: the sync before a paste sends the newest content on its own path and shares `arbiter`
/// with this one. If the lock is taken, or `still_current` says the clipboard has moved on, the
/// payload may already be older than what the other path sends, so it is dropped. There is no retry
/// here for the same reason. `Failed` means the caller keeps its cursor and reads the clipboard
/// again on the next tick.
pub(crate) async fn send_polled_clipboard(
    arbiter: &tokio::sync::Mutex<()>,
    transport: &dyn PeerTransport,
    cancel: &CancellationToken,
    payload: ClipboardPayload,
    still_current: impl Fn() -> bool,
) -> ClipboardDelivery {
    let Ok(_send_guard) = arbiter.try_lock() else {
        return ClipboardDelivery::Failed;
    };
    if !still_current() {
        return ClipboardDelivery::Failed;
    }
    let message = ControlMessage::ClipboardUpdate(payload);
    let (outcome, error) = deliver_clipboard_control_once(transport, cancel, &message).await;
    if let Some(error) = error {
        tracing::warn!(%error, "Could not send the clipboard; reading it again on the next tick");
    }
    outcome
}
