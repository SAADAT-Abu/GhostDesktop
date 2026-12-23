//! @author kongweiguang

use std::{
    collections::HashSet,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::Utc;
use ghostdesk_application::{
    ShutdownDeadline,
    ports::{
        storage::{AppSettings, DeviceRepository, SettingsStore},
        transport::RelayPolicy,
    },
};
use ghostdesk_desktop::{
    device_hygiene::{
        extract_local_physical_unicast_ips, is_ghost_local_device, is_global_unicast_ip,
    },
    runtime::DesktopRuntime,
    shared_peer::{current_device_os, detect_os_hostname},
};
use ghostdesk_domain::{Device, EndpointIdentity};
use ghostdesk_infrastructure::{DataDirLayout, TomlSettingsStore};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_toml_placeholder_migrates_on_startup_when_revision_positive() {
    let Some(expected_host) = detect_os_hostname() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(tmp.path()).expect("layout");
    let store = TomlSettingsStore::from_layout(&layout);

    let legacy = AppSettings {
        device_name: "GhostDesk-Host".to_owned(),
        ..AppSettings::default()
    };
    let saved_legacy = store
        .save_if_revision_matches(&legacy, 0)
        .await
        .expect("persist legacy GhostDesk-Host");
    assert_eq!(saved_legacy.revision, 1);
    assert_eq!(saved_legacy.device_name, "GhostDesk-Host");

    let rt = DesktopRuntime::start(tokio::runtime::Handle::current(), layout.clone(), true)
        .await
        .expect("start desktop runtime");
    assert_eq!(rt.cached_settings().device_name, expected_host);
    assert_eq!(rt.cached_settings().revision, 2);

    let on_disk = store.load().await.expect("reload settings.toml");
    assert_eq!(
        on_disk.device_name, expected_host,
        "startup should migrate on-disk GhostDesk-Host in place to the real computer name"
    );
    assert_eq!(on_disk.revision, 2);

    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(3)))
        .await
        .expect("shutdown runtime");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ghost_old_key_self_device_zero_false_positive_and_sqlite_purge() {
    let raw_addrs = vec![
        "127.0.0.1:51066".to_owned(),
        "169.254.12.34:51066".to_owned(),
        "172.18.0.1:51066".to_owned(),
        "192.168.56.1:51066".to_owned(),
        "192.168.122.1:51066".to_owned(),
        "198.18.0.2:51066".to_owned(),
        "192.168.1.2:51066".to_owned(),
        "10.20.30.40:51066".to_owned(),
    ];
    let extracted = extract_local_physical_unicast_ips(&raw_addrs);
    let expected: HashSet<IpAddr> = [
        "192.168.1.2".parse().expect("ip1"),
        "10.20.30.40".parse().expect("ip2"),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        extracted, expected,
        "should accurately strip loopback, link-local, TUN ranges, and .1 virtual gateways while keeping real host unicast IPs"
    );
    assert!(!is_global_unicast_ip("192.168.1.2".parse().expect("priv")));
    assert!(!is_global_unicast_ip("100.64.12.8".parse().expect("cgnat")));
    assert!(!is_global_unicast_ip("fd12:3456::8".parse().expect("ula")));
    assert!(is_global_unicast_ip("8.8.8.8".parse().expect("pub v4")));
    assert!(is_global_unicast_ip(
        "2408:8207:1234::88".parse().expect("pub v6")
    ));

    let local_id =
        EndpointIdentity::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .expect("local_id");
    let ghost_ep =
        EndpointIdentity::parse("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
            .expect("ghost_ep");
    let remote_default_ep =
        EndpointIdentity::parse("cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc")
            .expect("remote_default_ep");
    let bare_fav_ep =
        EndpointIdentity::parse("dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd")
            .expect("bare_fav_ep");

    let mut single_priv_remote = Device::new(
        "GhostDesk-Host",
        remote_default_ep.clone(),
        current_device_os(),
        Utc::now(),
    )
    .expect("single priv remote");
    single_priv_remote.lan_addresses = vec!["192.168.1.2:51066".to_owned()];
    assert!(
        !is_ghost_local_device(
            &single_priv_remote,
            &local_id,
            current_device_os(),
            "KONG-WORKSTATION",
            &extracted
        ),
        "single private IP 192.168.1.2 + GhostDesk-Host must never be misclassified as a local ghost record"
    );

    let mut bare_short_label = Device::new(
        bare_fav_ep.short_label(),
        bare_fav_ep,
        current_device_os(),
        Utc::now(),
    )
    .expect("bare short label");
    bare_short_label.lan_addresses = vec![
        "192.168.1.2:51066".to_owned(),
        "10.20.30.40:51066".to_owned(),
    ];
    assert!(!is_ghost_local_device(
        &bare_short_label,
        &local_id,
        current_device_os(),
        "KONG-WORKSTATION",
        &extracted
    ));

    let mut online_overlap = Device::new(
        "GhostDesk-Host",
        ghost_ep.clone(),
        current_device_os(),
        Utc::now(),
    )
    .expect("online overlap");
    online_overlap.mark_online(
        vec![
            "192.168.1.2:60111".to_owned(),
            "10.20.30.40:60111".to_owned(),
        ],
        Utc::now(),
    );
    assert!(
        !is_ghost_local_device(
            &online_overlap,
            &local_id,
            current_device_os(),
            "KONG-WORKSTATION",
            &extracted
        ),
        "online device proves another independent process is alive and must never be treated as a stale ghost"
    );

    let mut favorited_overlap = Device::new(
        "KONG-WORKSTATION",
        ghost_ep.clone(),
        current_device_os(),
        Utc::now(),
    )
    .expect("favorited overlap");
    favorited_overlap.favorite = true;
    favorited_overlap.lan_addresses = vec![
        "192.168.1.2:60112".to_owned(),
        "10.20.30.40:60112".to_owned(),
    ];
    assert!(
        !is_ghost_local_device(
            &favorited_overlap,
            &local_id,
            current_device_os(),
            "KONG-WORKSTATION",
            &extracted
        ),
        "user-favorited devices must never be auto-cleaned"
    );

    let mut multi_ip_ghost = Device::new(
        "GhostDesk-Host",
        ghost_ep.clone(),
        current_device_os(),
        Utc::now(),
    )
    .expect("multi ip ghost");
    multi_ip_ghost.lan_addresses = vec![
        "192.168.1.2:60123".to_owned(),
        "10.20.30.40:60123".to_owned(),
    ];
    assert!(is_ghost_local_device(
        &multi_ip_ghost,
        &local_id,
        current_device_os(),
        "KONG-WORKSTATION",
        &extracted
    ));

    let mut same_real_name_ghost = Device::new(
        "kong-workstation",
        ghost_ep.clone(),
        current_device_os(),
        Utc::now(),
    )
    .expect("same real name ghost");
    same_real_name_ghost.lan_addresses = vec!["192.168.1.2:60124".to_owned()];
    assert!(is_ghost_local_device(
        &same_real_name_ghost,
        &local_id,
        current_device_os(),
        "KONG-WORKSTATION",
        &extracted
    ));

    let tmp = tempfile::tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(tmp.path()).expect("layout");
    let store = TomlSettingsStore::from_layout(&layout);
    let offline_cfg = AppSettings {
        device_name: "MY-DEV-RIG".to_owned(),
        relay_policy: RelayPolicy::Disabled,
        enable_lan_discovery: false,
        ..AppSettings::default()
    };
    store
        .save_if_revision_matches(&offline_cfg, 0)
        .await
        .expect("save offline settings");

    let rt = DesktopRuntime::start_with_isolation(
        tokio::runtime::Handle::current(),
        layout,
        false,
        true,
    )
    .await
    .expect("start non-loopback isolated offline runtime");
    let runtime_ips = extract_local_physical_unicast_ips(
        &rt.endpoint
            .local_peer_address()
            .expect("local peer addr")
            .direct_addrs,
    );
    if let Some(&host_ip) = runtime_ips
        .iter()
        .find(|ip| !is_global_unicast_ip(**ip))
        .or_else(|| runtime_ips.iter().next())
    {
        let mut sqlite_ghost = Device::new("MY-DEV-RIG", ghost_ep, current_device_os(), Utc::now())
            .expect("sqlite ghost");
        sqlite_ghost.lan_addresses = vec![std::net::SocketAddr::new(host_ip, 55111).to_string()];
        let ghost_id = sqlite_ghost.id;
        rt.device_repo
            .save_device(&sqlite_ghost)
            .await
            .expect("save ghost to sqlite");

        let mut safe_remote = Device::new(
            "GhostDesk-Host",
            remote_default_ep.clone(),
            current_device_os(),
            Utc::now(),
        )
        .expect("safe remote");
        safe_remote.lan_addresses = if is_global_unicast_ip(host_ip) {
            vec!["192.168.1.2:51066".to_owned()]
        } else {
            vec![std::net::SocketAddr::new(host_ip, 55222).to_string()]
        };
        let safe_id = safe_remote.id;
        rt.device_repo
            .save_device(&safe_remote)
            .await
            .expect("save safe remote");

        let bridge = rt.ui_bridge();
        let visible = tokio::task::spawn_blocking({
            let b = Arc::clone(&bridge);
            move || b.devices()
        })
        .await
        .expect("list devices");
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].endpoint_id, remote_default_ep);

        let wait_until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < wait_until {
            if rt
                .device_repo
                .get_device(ghost_id)
                .await
                .expect("query ghost")
                .is_none()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(
            rt.device_repo
                .get_device(ghost_id)
                .await
                .expect("verify ghost deleted")
                .is_none(),
            "stale ghost record matching real hostname + local unicast IP should be deleted from local SQLite"
        );
        assert!(
            rt.device_repo
                .get_device(safe_id)
                .await
                .expect("verify safe remote retained")
                .is_some(),
            "remote device with a single private IP and default name must remain intact in SQLite"
        );
    }

    rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(3)))
        .await
        .expect("shutdown non-loopback runtime");
}
