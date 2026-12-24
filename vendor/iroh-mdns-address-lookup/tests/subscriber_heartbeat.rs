// @author kongweiguang

use super::*;

/// Builds a fixed node record for the passive discovery state machine tests.
fn make_item(seed: u8, port: u16, last_updated: Option<u64>) -> (PublicKey, AddressLookupItem) {
    let id = iroh_base::SecretKey::from_bytes(&[seed; 32]).public();
    let data = EndpointData::from_iter([iroh_base::TransportAddr::Ip(
        ([192, 168, 1, seed], port).into(),
    )]);
    (
        id,
        AddressLookupItem::new(EndpointInfo::from_parts(id, data), NAME, last_updated),
    )
}

/// Builds the discovery event for a node record, so the assertions stay short.
fn discovered_event(item: &AddressLookupItem) -> DiscoveryEvent {
    DiscoveryEvent::Discovered {
        endpoint_info: item.endpoint_info().clone(),
        last_updated: item.last_updated(),
    }
}

/// Checks that changes go out first and that keepalives for unchanged nodes are throttled.
#[test]
fn subscriber_discovery_heartbeat_is_throttled_and_refreshes_stable_peers() {
    let t0 = std::time::Instant::now();
    let interval = Duration::from_secs(5);

    // A change must be announced at once, even right after the last broadcast.
    assert!(should_emit_subscriber_discovery(true, None, t0, interval));
    assert!(should_emit_subscriber_discovery(
        true,
        Some(t0),
        t0 + Duration::from_millis(700),
        interval
    ));

    // The first unchanged event has no earlier timestamp and must pass.
    assert!(should_emit_subscriber_discovery(false, None, t0, interval));

    // Repeats within the refresh period must be throttled (the usual 700ms and the edge at 4999ms).
    assert!(!should_emit_subscriber_discovery(
        false,
        Some(t0),
        t0 + Duration::from_millis(700),
        interval
    ));
    assert!(!should_emit_subscriber_discovery(
        false,
        Some(t0),
        t0 + Duration::from_millis(4999),
        interval
    ));

    // One keepalive must pass once the refresh period is reached.
    assert!(should_emit_subscriber_discovery(
        false,
        Some(t0),
        t0 + Duration::from_secs(5),
        interval
    ));
}

/// Checks with the real state machine that replaying a snapshot to a new subscriber does not starve the others of keepalives; also covers full and closed channels.
#[test]
fn subscribe_snapshot_replay_does_not_starve_existing_subscriber_heartbeat() {
    let (id_a, item_a) = make_item(11, 1234, Some(42));
    let (_, item_b) = make_item(12, 5678, Some(42));
    let expected_a = discovered_event(&item_a);
    let t0 = std::time::Instant::now();

    let mut state = MdnsPassiveState::new();

    // t0: register sub_a and send the first passive discovery broadcast.
    let (sub_a_tx, mut sub_a_rx) = mpsc::channel(4);
    assert!(state.on_subscribe(sub_a_tx));
    assert!(sub_a_rx.try_recv().is_err());

    assert!(state.cache_discovered(item_a.clone()));
    assert!(state.emit_passive_discovered(id_a, &item_a, true, t0, SUBSCRIBER_REFRESH_INTERVAL));
    assert_eq!(sub_a_rx.try_recv().unwrap(), expected_a);
    assert!(sub_a_rx.try_recv().is_err());

    // t0 + 2s: sub_b joins; only sub_b gets the snapshot, and sub_a must not get extra events.
    let (sub_b_tx, mut sub_b_rx) = mpsc::channel(4);
    assert!(state.on_subscribe(sub_b_tx));
    assert_eq!(sub_b_rx.try_recv().unwrap(), expected_a);
    assert!(sub_b_rx.try_recv().is_err());
    assert!(sub_a_rx.try_recv().is_err());
    assert_eq!(state.last_subscriber_emit.get(&id_a).copied(), Some(t0));

    // t0 + 4s: sub_c joins; only sub_c gets the snapshot, the others stay quiet and the throttle timestamp does not move.
    let (sub_c_tx, mut sub_c_rx) = mpsc::channel(4);
    assert!(state.on_subscribe(sub_c_tx));
    assert_eq!(sub_c_rx.try_recv().unwrap(), expected_a);
    assert!(sub_c_rx.try_recv().is_err());
    assert!(sub_a_rx.try_recv().is_err());
    assert!(sub_b_rx.try_recv().is_err());
    assert_eq!(state.last_subscriber_emit.get(&id_a).copied(), Some(t0));

    // t0 + 4.9s: the unchanged node is still throttled and must not be broadcast.
    let changed = state.cache_discovered(item_a.clone());
    assert!(!changed);
    assert!(!state.emit_passive_discovered(
        id_a,
        &item_a,
        changed,
        t0 + Duration::from_millis(4900),
        SUBSCRIBER_REFRESH_INTERVAL
    ));
    assert!(sub_a_rx.try_recv().is_err());
    assert!(sub_b_rx.try_recv().is_err());
    assert!(sub_c_rx.try_recv().is_err());

    // t0 + 5s: throttling ends and every existing subscriber must get the keepalive.
    let changed = state.cache_discovered(item_a.clone());
    assert!(!changed);
    assert!(state.emit_passive_discovered(
        id_a,
        &item_a,
        changed,
        t0 + SUBSCRIBER_REFRESH_INTERVAL,
        SUBSCRIBER_REFRESH_INTERVAL
    ));
    assert_eq!(sub_a_rx.try_recv().unwrap(), expected_a);
    assert_eq!(sub_b_rx.try_recv().unwrap(), expected_a);
    assert_eq!(sub_c_rx.try_recv().unwrap(), expected_a);
    assert!(sub_a_rx.try_recv().is_err());
    assert!(sub_b_rx.try_recv().is_err());
    assert!(sub_c_rx.try_recv().is_err());

    // On a full channel only the extra replay events are dropped; the subscriber stays registered.
    assert!(state.cache_discovered(item_b));
    let (full_tx, mut full_rx) = mpsc::channel(1);
    assert!(state.on_subscribe(full_tx));
    assert!(full_rx.try_recv().is_ok());
    assert!(full_rx.try_recv().is_err());
    assert!(state.emit_passive_discovered(
        id_a,
        &item_a,
        false,
        t0 + SUBSCRIBER_REFRESH_INTERVAL * 2,
        SUBSCRIBER_REFRESH_INTERVAL
    ));
    assert_eq!(full_rx.try_recv().unwrap(), expected_a);

    // On a closed channel it must return false and not register the subscriber.
    let (closed_tx, closed_rx) = mpsc::channel(4);
    drop(closed_rx);
    let subscribers_before = state.subscribers.0.len();
    assert!(!state.on_subscribe(closed_tx));
    assert_eq!(state.subscribers.0.len(), subscribers_before);
}

/// Checks that an expiry clears both the cache and the throttle record, so a node found again soon after is not throttled.
#[test]
fn expiry_clears_throttle_state_and_allows_immediate_rediscovery() {
    let (id, item) = make_item(13, 2345, None);
    let expected = discovered_event(&item);
    let t0 = std::time::Instant::now();

    let mut state = MdnsPassiveState::new();
    let (sub_tx, mut sub_rx) = mpsc::channel(4);
    assert!(state.on_subscribe(sub_tx));

    assert!(state.cache_discovered(item.clone()));
    assert!(state.emit_passive_discovered(id, &item, true, t0, SUBSCRIBER_REFRESH_INTERVAL));
    assert_eq!(sub_rx.try_recv().unwrap(), expected);

    state.on_expire(&id);
    assert!(!state.endpoint_addrs.contains_key(&id));
    assert!(!state.last_subscriber_emit.contains_key(&id));
    assert_eq!(
        sub_rx.try_recv().unwrap(),
        DiscoveryEvent::Expired { endpoint_id: id }
    );
    assert!(sub_rx.try_recv().is_err());

    // 100ms after the expiry, even the `changed = false` path must not be throttled by the old timestamp.
    assert!(state.cache_discovered(item.clone()));
    assert!(state.emit_passive_discovered(
        id,
        &item,
        false,
        t0 + Duration::from_millis(100),
        SUBSCRIBER_REFRESH_INTERVAL
    ));
    assert_eq!(sub_rx.try_recv().unwrap(), expected);
    assert!(sub_rx.try_recv().is_err());
}
