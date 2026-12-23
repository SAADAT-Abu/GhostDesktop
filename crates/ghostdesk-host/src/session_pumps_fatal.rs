//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::{
    ControlMessage, HostSessionOrchestrator, ShutdownDeadline, ports::transport::PeerTransport,
};
use ghostdesk_domain::SessionId;
use ghostdesk_media::HostFatalExitReceiver;
use ghostdesk_transport::IrohPeerTransport;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

pub(crate) fn spawn_host_media_fatal_watcher(
    mut fatal_exit_rx: HostFatalExitReceiver,
    peer: Arc<IrohPeerTransport>,
    orchestrator: Arc<HostSessionOrchestrator>,
    session_id: SessionId,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Some(reason) = wait_for_host_media_fatal_exit(&mut fatal_exit_rx, &cancel).await else {
            return;
        };
        if cancel.is_cancelled() {
            return;
        }
        warn!(
            %session_id,
            %reason,
            "The headless host media thread hit an unrecoverable error; sending SessionClosing to the controller and reclaiming the session"
        );
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            peer.send_control(&ControlMessage::SessionClosing {
                reason: reason.clone(),
            }),
        )
        .await;
        let _ = orchestrator
            .disconnect_session(
                session_id,
                &reason,
                ShutdownDeadline::from_timeout(Duration::from_secs(2)),
            )
            .await;
        cancel.cancel();
        debug!(%session_id, "The headless host fatal media exit triggered session cancellation");
    })
}

async fn wait_for_host_media_fatal_exit(
    fatal_exit_rx: &mut HostFatalExitReceiver,
    cancel: &CancellationToken,
) -> Option<String> {
    loop {
        if let Some(reason) = fatal_exit_rx.borrow().clone() {
            return Some(reason);
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return None,
            changed = fatal_exit_rx.changed() => {
                if changed.is_err() {
                    return None;
                }
            }
        }
    }
}
