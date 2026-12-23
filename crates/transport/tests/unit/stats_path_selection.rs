//! Path selection regression: unselected candidate paths must not drive operational statistics, ABR
//! or the video send budget.
//!
//! @author kongweiguang

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use ghostdesk_domain::TransportPathKind;
use iroh::endpoint::PathId;

use crate::stats::{
    ConnectionPathSnapshot, ConnectionStatsTracker, SlidingMinRttTracker,
    active_path_kind_for_selection, identity_from_path, snapshot_for_path_selection,
};

/// Builds an unselected candidate path snapshot that looks like a low-latency LAN.
fn unselected_lan_candidate() -> ConnectionPathSnapshot {
    ConnectionPathSnapshot {
        path_id: Some(PathId::from(7u32)),
        path_kind: TransportPathKind::DirectLan,
        rtt: Duration::from_millis(1),
        rtt_ms_f32: 1.0,
        rtt_ms: 1,
        remote_addr: Some("192.168.1.20".to_owned()),
        path_stats: None,
    }
}

/// When no path is selected, the projection shared by `inspect_connection_path` / `inspect_route`
/// must discard the candidate LAN's path type, sub-millisecond RTT and remote address, so ABR and
/// video throttling are not misled by candidate paths.
#[test]
fn unselected_lan_candidate_projects_to_connecting_for_route_and_stats() {
    let candidate = unselected_lan_candidate();
    let selected_kind = active_path_kind_for_selection(false, candidate.path_kind);
    let projected = snapshot_for_path_selection(candidate.clone(), false);

    assert_eq!(selected_kind, TransportPathKind::Connecting);
    assert_eq!(projected.path_kind, TransportPathKind::Connecting);
    assert_eq!(projected.path_id, None);
    assert_eq!(projected.rtt, Duration::ZERO);
    assert_eq!(projected.rtt_ms, 0);
    assert_eq!(projected.rtt_ms_f32, 0.0);
    assert_eq!(projected.remote_addr, None);
    assert!(projected.path_stats.is_none());

    // Only once that path is really selected may the candidate details enter the operational
    // snapshot.
    let selected_kind = active_path_kind_for_selection(true, candidate.path_kind);
    let selected = snapshot_for_path_selection(candidate, true);
    assert_eq!(selected_kind, TransportPathKind::DirectLan);
    assert_eq!(selected.path_kind, TransportPathKind::DirectLan);
    assert_eq!(selected.rtt_ms, 1);
    assert_eq!(selected.remote_addr.as_deref(), Some("192.168.1.20"));
}

fn selected_path(path_id: u32) -> ConnectionPathSnapshot {
    ConnectionPathSnapshot {
        path_id: Some(PathId::from(path_id)),
        path_kind: TransportPathKind::DirectLan,
        rtt: Duration::from_millis(1),
        rtt_ms_f32: 1.0,
        rtt_ms: 1,
        remote_addr: Some("192.168.1.20".to_owned()),
        path_stats: None,
    }
}

#[test]
fn active_path_identity_distinguishes_same_kind_path_and_epoch() {
    let path_a = selected_path(7);
    let identity_a = identity_from_path(4, &path_a);
    let identity_b = identity_from_path(4, &selected_path(8));
    let next_epoch = identity_from_path(5, &path_a);

    assert_eq!(identity_a.path_kind, TransportPathKind::DirectLan);
    assert_ne!(identity_a, identity_b);
    assert_ne!(identity_a, next_epoch);
    assert_eq!(identity_a.path_id, Some(7));
    assert_eq!(identity_b.path_id, Some(8));
}

fn stats_tracker_fixture() -> ConnectionStatsTracker {
    ConnectionStatsTracker {
        last_epoch: 3,
        last_sample_at: Instant::now(),
        last_path_id: Some(PathId::from(7u32)),
        last_path_kind: TransportPathKind::DirectLan,
        last_tx_bytes: 100,
        last_rx_bytes: 200,
        last_sent_packets: 30,
        last_lost_packets: 2,
        loss_buckets: VecDeque::new(),
        last_tx_kbps: 300,
        last_rx_kbps: 400,
        last_loss_pct: 6.5,
        last_rtt_ms_f32: 0.7,
        last_window_sent_packets: 50,
        last_delta_sent_packets: 10,
        last_jitter_ms: 0.2,
        rtt_min_tracker: SlidingMinRttTracker::new(),
    }
}

#[tokio::test]
async fn iroh_peer_transport_active_path_identity_does_not_mutate_stats_tracker()
-> Result<(), Box<dyn std::error::Error>> {
    use ghostdesk_application::ports::transport::{PeerTransport, TransportEndpoint};

    use crate::{EndpointConfig, IrohTransportEndpoint};

    let host_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let viewer_ep = IrohTransportEndpoint::bind(EndpointConfig::loopback()).await?;
    let host_addr = host_ep.local_peer_address()?;
    let deadline = Instant::now() + Duration::from_secs(10);

    let (viewer_res, host_res) = tokio::join!(
        viewer_ep.connect_peer(host_addr, deadline),
        host_ep.accept_peer()
    );
    let viewer_peer = viewer_res?;
    let host_peer = host_res?;

    let baseline = viewer_peer.stats();
    let tracker_before = format!("{:?}", *viewer_peer.stats_tracker.lock().unwrap());
    tokio::time::sleep(Duration::from_millis(20)).await;

    let first_id = PeerTransport::active_path_identity(&viewer_peer);
    let second_id = PeerTransport::active_path_identity(&viewer_peer);
    let tracker_after = format!("{:?}", *viewer_peer.stats_tracker.lock().unwrap());

    assert_eq!(first_id, second_id);
    assert_eq!(first_id.path_kind, baseline.path_kind);
    assert_eq!(first_id.path_kind, TransportPathKind::DirectLan);
    assert_eq!(tracker_after, tracker_before);

    let close_deadline = Instant::now() + Duration::from_secs(5);
    let _ = viewer_peer.close("test done", close_deadline).await;
    let _ = host_peer.close("test done", close_deadline).await;
    let _ = viewer_ep.shutdown(close_deadline).await;
    let _ = host_ep.shutdown(close_deadline).await;
    Ok(())
}

#[test]
fn active_path_identity_projection_is_pure_and_preserves_tracker_snapshot() {
    let tracker = stats_tracker_fixture();
    let state_before = format!("{tracker:?}");

    let identity = identity_from_path(9, &selected_path(11));

    assert_eq!(identity.epoch, 9);
    assert_eq!(identity.path_id, Some(11));
    assert_eq!(identity.path_kind, TransportPathKind::DirectLan);
    assert_eq!(format!("{tracker:?}"), state_before);
}
