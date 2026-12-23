//! @author kongweiguang

use std::sync::Mutex;

use ghostdesk_application::{
    AppError,
    ports::{
        storage::AppSettings,
        transport::{DiscoveredLanPeer, LanDiscovery},
    },
};
use ghostdesk_desktop::runtime::{
    initialize_lan_advertising, should_advertise_lan, sync_lan_advertising,
};
use ghostdesk_domain::{AccessPolicy, DeviceOs};

#[derive(Default)]
struct RecordingLanDiscovery {
    calls: Mutex<Vec<String>>,
}

impl RecordingLanDiscovery {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls mutex poisoned").clone()
    }
}

#[async_trait::async_trait]
impl LanDiscovery for RecordingLanDiscovery {
    async fn start_advertising(&self, device_name: &str, _os: DeviceOs) -> Result<(), AppError> {
        self.calls
            .lock()
            .expect("calls mutex poisoned")
            .push(format!("start:{device_name}"));
        Ok(())
    }

    async fn stop_advertising(&self) -> Result<(), AppError> {
        self.calls
            .lock()
            .expect("calls mutex poisoned")
            .push("stop".to_owned());
        Ok(())
    }

    async fn discovered_peers(&self) -> Result<Vec<DiscoveredLanPeer>, AppError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn desktop_advertising_policy_covers_full_matrix() {
    for enable_lan_discovery in [false, true] {
        for allow_incoming in [false, true] {
            for service_delegated in [false, true] {
                let discovery = RecordingLanDiscovery::default();
                let expected_start = enable_lan_discovery && allow_incoming && !service_delegated;
                assert_eq!(
                    should_advertise_lan(enable_lan_discovery, allow_incoming, service_delegated),
                    expected_start
                );

                sync_lan_advertising(
                    &discovery,
                    "matrix-peer",
                    enable_lan_discovery,
                    allow_incoming,
                    service_delegated,
                )
                .await
                .expect("sync advertising");
                assert_eq!(
                    discovery.calls(),
                    vec![if expected_start {
                        "start:matrix-peer".to_owned()
                    } else {
                        "stop".to_owned()
                    }],
                    "enable={enable_lan_discovery}, allow={allow_incoming}, delegated={service_delegated}"
                );
            }
        }
    }
}

#[tokio::test]
async fn cold_start_never_restarts_passive_session_when_advertising_is_disabled() {
    for enable_lan_discovery in [false, true] {
        for allow_incoming in [false, true] {
            for service_delegated in [false, true] {
                let discovery = RecordingLanDiscovery::default();
                let settings = AppSettings {
                    enable_lan_discovery,
                    access_policy: AccessPolicy {
                        allow_incoming,
                        ..AccessPolicy::default()
                    },
                    device_name: "cold-start-peer".to_owned(),
                    ..AppSettings::default()
                };
                initialize_lan_advertising(&discovery, &settings, service_delegated)
                    .await
                    .expect("initialize advertising");

                let expected_start = enable_lan_discovery && allow_incoming && !service_delegated;
                let expected_calls: Vec<String> = if expected_start {
                    vec!["start:cold-start-peer".to_owned()]
                } else {
                    Vec::new()
                };
                assert_eq!(
                    discovery.calls(),
                    expected_calls,
                    "enable={enable_lan_discovery}, allow={allow_incoming}, delegated={service_delegated}"
                );
            }
        }
    }
}

#[tokio::test]
async fn allow_incoming_transition_stops_and_restores_advertising() {
    let discovery = RecordingLanDiscovery::default();
    for (allow_incoming, service_delegated) in
        [(true, false), (false, false), (true, false), (true, true)]
    {
        sync_lan_advertising(
            &discovery,
            "transition-peer",
            true,
            allow_incoming,
            service_delegated,
        )
        .await
        .expect("sync transition");
    }

    assert_eq!(
        discovery.calls(),
        vec![
            "start:transition-peer",
            "stop",
            "start:transition-peer",
            "stop",
        ]
    );
}
