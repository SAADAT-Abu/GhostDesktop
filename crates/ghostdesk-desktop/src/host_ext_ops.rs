//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_application::{BulkChannelKind, ControlMessage, ports::system::HostPowerControlPort};
use ghostdesk_protocol::{
    BulkFrame, FileBrowserFrame, FileTransferFrame, MobileViewportFitParams, PortForwardFrame,
    RemoteTerminalFrame,
};
use ghostdesk_transport::IrohPeerTransport;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::{host_control::HostPowerSessionGuard, host_ext_handlers::WebRtcSessionSlot};

const EXT_OS_OP_TIMEOUT: Duration = Duration::from_secs(6);

#[path = "host_standalone_catalog.rs"]
mod standalone_catalog;
pub(crate) use standalone_catalog::spawn_list_standalone_apps_op;

pub(crate) fn is_valid_bulk_opening_frame(kind: BulkChannelKind, frame: &BulkFrame) -> bool {
    matches!(
        (kind, frame),
        (
            BulkChannelKind::FileTransfer,
            BulkFrame::FileTransfer(
                FileTransferFrame::Offer { .. }
                    | FileTransferFrame::DownloadRequest { .. }
                    | FileTransferFrame::StreamRangeRequest { .. },
            ),
        ) | (
            BulkChannelKind::FileBrowser,
            BulkFrame::FileBrowser(
                FileBrowserFrame::ListRoots
                    | FileBrowserFrame::ListDir { .. }
                    | FileBrowserFrame::CreateDir { .. },
            ),
        ) | (
            BulkChannelKind::PortForward,
            BulkFrame::PortForward(PortForwardFrame::Open { .. }),
        ) | (
            BulkChannelKind::RemoteTerminal,
            BulkFrame::RemoteTerminal(
                RemoteTerminalFrame::Open { .. }
                    | RemoteTerminalFrame::Attach { .. }
                    | RemoteTerminalFrame::ListSessions
                    | RemoteTerminalFrame::Rename { .. }
                    | RemoteTerminalFrame::Kill { .. },
            ),
        )
    )
}

pub(crate) use crate::host_pumps::app::icons as spawn_icons;

pub(crate) fn spawn_list_apps_catalog_v2_op(
    peer: Arc<IrohPeerTransport>,
    webrtc_slot: WebRtcSessionSlot,
    system_control: Arc<dyn HostPowerControlPort>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let task = tokio::task::spawn_blocking(move || system_control.list_apps_catalog_v2());
        let apps = tokio::select! {
            _ = cancel.cancelled() => return,
            res = tokio::time::timeout(EXT_OS_OP_TIMEOUT, task) => match res {
                Ok(Ok(Ok(list))) => list,
                Ok(Ok(Err(err))) => {
                    warn!("Failed to enumerate the host enhanced app directory V2: {err}");
                    return;
                }
                Ok(Err(err)) => {
                    warn!("The enhanced app directory V2 task failed: {err}");
                    return;
                }
                Err(_) => {
                    warn!("Enhanced app directory V2 enumeration timed out (6s)");
                    return;
                }
            }
        };
        if let Err(err) = webrtc_slot
            .send_control_prefer_p2p(&peer, &ControlMessage::AppsCatalogV2 { apps })
            .await
        {
            warn!("Failed to send back the app directory: {err}");
        }
    });
}

pub(crate) fn spawn_mobile_viewport_fit_op(
    peer: Arc<IrohPeerTransport>,
    webrtc_slot: WebRtcSessionSlot,
    system_control: Arc<dyn HostPowerControlPort>,
    power_guard: HostPowerSessionGuard,
    params: MobileViewportFitParams,
    cancel: CancellationToken,
) {
    if params.enabled || params.font_zoom_delta != 0 {
        power_guard.mark_viewport_fit_touched();
    }
    tokio::spawn(async move {
        let task =
            tokio::task::spawn_blocking(move || system_control.apply_mobile_viewport_fit(params));
        let ack = tokio::select! {
            _ = cancel.cancelled() => return,
            res = tokio::time::timeout(EXT_OS_OP_TIMEOUT, task) => match res {
                Ok(Ok(Ok(outcome))) => outcome.into_ack_message(),
                Ok(Ok(Err(err))) => ControlMessage::MobileViewportFitAck {
                    active: false,
                    user_overridden: false,
                    detail: Some(err.to_string()),
                },
                Ok(Err(err)) => ControlMessage::MobileViewportFitAck {
                    active: false,
                    user_overridden: false,
                    detail: Some(format!("The window viewport adaptation task failed: {err}")),
                },
                Err(_) => ControlMessage::MobileViewportFitAck {
                    active: false,
                    user_overridden: false,
                    detail: Some("Timed out adjusting the host active window viewport".to_owned()),
                },
            }
        };
        let _ = webrtc_slot.send_control_prefer_p2p(&peer, &ack).await;
    });
}
