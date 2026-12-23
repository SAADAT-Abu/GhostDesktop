//! @author kongweiguang

use ghostdesk_application::ports::transport::PeerAddress;
use ghostdesk_desktop::{
    shared_peer::enrich_peer_address_with_hints,
    viewer_pumps::{resolve_measured_rtt_ms, update_telemetry_ewma_ms},
};
use ghostdesk_domain::EndpointIdentity;
use ghostdesk_transport::has_lan_direct_addr;

fn sample_endpoint() -> EndpointIdentity {
    EndpointIdentity::parse("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        .expect("valid sample endpoint id")
}

#[test]
fn enrich_peer_address_always_prioritizes_fresh_mdns_lan_addrs_over_cloud_and_stale_addrs() {
    let ep = sample_endpoint();
    let mut target = PeerAddress {
        endpoint_id: ep.clone(),
        direct_addrs: vec![
            "203.0.113.10:51820".to_owned(),
            "192.168.1.20:40001".to_owned(),
        ],
        relay_url: None,
    };
    let cloud_hint = PeerAddress {
        endpoint_id: ep,
        direct_addrs: vec![
            "203.0.113.10:51820".to_owned(),
            "198.51.100.8:51821".to_owned(),
        ],
        relay_url: Some("https://relay.example.com/".to_owned()),
    };
    let mdns_lan = vec![
        "192.168.1.20:54321".to_owned(),
        "192.168.1.20:40001".to_owned(),
    ];

    enrich_peer_address_with_hints(&mut target, Some(&cloud_hint), &mdns_lan);

    assert_eq!(
        target.direct_addrs,
        vec![
            "192.168.1.20:54321".to_owned(),
            "192.168.1.20:40001".to_owned(),
            "203.0.113.10:51820".to_owned(),
            "198.51.100.8:51821".to_owned(),
        ]
    );
    assert_eq!(
        target.relay_url.as_deref(),
        Some("https://relay.example.com/")
    );

    let mut no_mdns_target = PeerAddress {
        endpoint_id: sample_endpoint(),
        direct_addrs: vec!["203.0.113.10:51820".to_owned()],
        relay_url: None,
    };
    let mixed_cloud = PeerAddress {
        endpoint_id: sample_endpoint(),
        direct_addrs: vec![
            "198.51.100.8:51821".to_owned(),
            "192.168.50.18:51821".to_owned(),
        ],
        relay_url: Some("https://relay.example.com/".to_owned()),
    };
    enrich_peer_address_with_hints(&mut no_mdns_target, Some(&mixed_cloud), &[]);
    assert_eq!(
        no_mdns_target.direct_addrs,
        vec![
            "192.168.50.18:51821".to_owned(),
            "203.0.113.10:51820".to_owned(),
            "198.51.100.8:51821".to_owned(),
        ]
    );
}

#[test]
fn resolve_measured_rtt_ms_prefers_authoritative_quic_srtt_over_stale_ping_spike() {
    assert_eq!(resolve_measured_rtt_ms(2, 82), 2);
    assert_eq!(resolve_measured_rtt_ms(0, 14), 14);
    assert_eq!(resolve_measured_rtt_ms(0, 0), 0);
}

#[test]
fn has_lan_direct_addr_accurately_distinguishes_private_and_public_candidates() {
    assert!(has_lan_direct_addr(&["192.168.10.8:4433".to_owned()]));
    assert!(has_lan_direct_addr(&["10.0.0.5:4433".to_owned()]));
    assert!(has_lan_direct_addr(&["127.0.0.1:4433".to_owned()]));
    assert!(has_lan_direct_addr(&[
        "203.0.113.1:4433".to_owned(),
        "172.16.0.12:4433".to_owned()
    ]));
    assert!(!has_lan_direct_addr(&["203.0.113.1:4433".to_owned()]));
    assert!(!has_lan_direct_addr(&["not-a-socket-addr".to_owned()]));
    assert!(!has_lan_direct_addr(&[]));
}

#[test]
fn telemetry_ewma_damps_single_idr_spike_and_holds_during_idle() {
    let mut ewma = None;
    assert!((update_telemetry_ewma_ms(&mut ewma, 4.0, true) - 4.0).abs() < 1e-4);
    assert!((update_telemetry_ewma_ms(&mut ewma, 4.0, true) - 4.0).abs() < 1e-4);

    let after_spike = update_telemetry_ewma_ms(&mut ewma, 28.0, true);
    assert!((after_spike - 10.0).abs() < 1e-4);

    assert!((update_telemetry_ewma_ms(&mut ewma, 28.0, false) - 10.0).abs() < 1e-4);
    assert!((update_telemetry_ewma_ms(&mut ewma, 28.0, false) - 10.0).abs() < 1e-4);

    let recovered = update_telemetry_ewma_ms(&mut ewma, 4.0, true);
    assert!((recovered - 8.5).abs() < 1e-4);
}
