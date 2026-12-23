//! @author kongweiguang

mod common;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::Utc;
use crossbeam_channel::unbounded;
use ghostdesk_application::{
    AuthMethod, FileTransferService, ShutdownDeadline, ViewerConnectRequest,
    ports::{storage::DeviceRepository, transport::TransportEndpoint},
};
use ghostdesk_desktop::{
    runtime::{DesktopRuntime, WindowCommand},
    session_bridge::DesktopSessionBridge,
    shared_peer::current_device_os,
    transfer_manager::TransferManager,
    viewer_session::{LiveViewerSession, ViewerSessionInit},
};
use ghostdesk_domain::{
    AccessMode, AccessPolicy, Device, DeviceId, DeviceOs, SessionPhase, StreamProfile,
};
use ghostdesk_infrastructure::DataDirLayout;
use ghostdesk_transport::build_share_ticket;
use ghostdesk_ui::{SessionCommandBridge, SessionLaunchRequest};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::common::{h264_software_caps, setup_real_host};

#[tokio::test]
async fn host_mute_audio_end_to_end_restores_on_exit_and_drawer_commands_route_device_id() {
    let temp = TempDir::new().expect("temp");
    let harness = setup_real_host(temp.path().join("downloads"), AccessPolicy::default()).await;
    let host_addr = harness.host_ep.local_peer_address().expect("host addr");
    let dev_id = DeviceId::new();

    let viewer = LiveViewerSession::create(ViewerSessionInit {
        device_name: "mute-host".to_owned(),
        runtime: tokio::runtime::Handle::current(),
        endpoint: Arc::clone(&harness.viewer_ep) as Arc<dyn TransportEndpoint>,
        request: ViewerConnectRequest {
            target: host_addr,
            device_id: Some(dev_id),
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            auth_method: AuthMethod::TemporaryPin,
            credential: harness.pin.as_bytes().to_vec(),
            capabilities: h264_software_caps(),
            client_name: "mute-viewer".to_owned(),
            client_os: current_device_os(),
        },
        file_transfer: Arc::new(FileTransferService::new()),
        clipboard: None,
        diagnostics_dir: temp.path().to_path_buf(),
        prefer_hardware_decoder: false,
        enable_audio_playback: false,
    })
    .expect("create viewer");
    let snap = viewer
        .connect_and_start(ShutdownDeadline::from_timeout(Duration::from_secs(8)))
        .await
        .expect("connect");
    assert_eq!(snap.phase, SessionPhase::Streaming);

    let (cmd_tx, cmd_rx) = unbounded();
    let tm = TransferManager::new(Arc::new(FileTransferService::new()));
    let bridge = DesktopSessionBridge::with_desktop_hooks(Arc::clone(&viewer), cmd_tx, tm);

    bridge.open_file_transfer().expect("open file transfer");
    bridge.open_port_forward().expect("open port forward");
    assert!(matches!(
        cmd_rx.try_recv().expect("file transfer window cmd"),
        WindowCommand::OpenFileTransferWindow { device_id } if device_id == dev_id
    ));
    assert!(matches!(
        cmd_rx.try_recv().expect("port forward drawer cmd"),
        WindowCommand::OpenConsolePortForwardDrawer { device_id: Some(id) } if id == dev_id
    ));

    bridge.set_host_muted(true).expect("mute host speaker");
    assert!(viewer.is_host_muted());
    let mute_deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let evs = harness
            .system_control_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if evs.iter().any(|e| e == "host_audio_muted:true") {
            break;
        }
        assert!(
            Instant::now() < mute_deadline,
            "host did not receive real MuteHostAudio(true) command: {evs:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = viewer.disconnect_and_stop("mute done", sd).await;
    let restore_deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let evs = harness
            .system_control_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if evs.iter().any(|e| e == "host_audio_muted:false") {
            break;
        }
        assert!(
            Instant::now() < restore_deadline,
            "host did not automatically restore original speaker mute state after session disconnect: {evs:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = harness.shutdown().await;
}

#[test]
fn ui_bridge_port_forward_crud_toggle_and_remove_lifecycle() {
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let temp = TempDir::new().expect("temp");
    let layout = DataDirLayout::from_root(temp.path().join("desktop")).expect("layout");

    let desktop_rt = tokio_rt
        .block_on(DesktopRuntime::start(
            tokio_rt.handle().clone(),
            layout,
            true,
        ))
        .expect("start desktop runtime");
    let peer_harness = tokio_rt.block_on(setup_real_host(
        temp.path().join("peer-dl"),
        AccessPolicy::default(),
    ));

    let (echo_port, echo_task) = tokio_rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
        let port = listener.local_addr().expect("echo addr").port();
        let task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = sock.read(&mut buf).await {
                        if n == 0 || sock.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (port, task)
    });

    let peer_ep = peer_harness.host_ep.local_endpoint_id();
    let peer_dev = Device::new("pf-peer", peer_ep, DeviceOs::Windows, Utc::now()).expect("device");
    let dev_id = peer_dev.id;
    tokio_rt
        .block_on(desktop_rt.device_repo.save_device(&peer_dev))
        .expect("save device");

    let ui_bridge = desktop_rt.ui_bridge();
    let free_port_1 = tokio_rt.block_on(async {
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("probe port 1")
            .local_addr()
            .expect("addr 1")
            .port()
    });

    let saved_offline = ui_bridge
        .add_port_forward_rule(dev_id, free_port_1, "127.0.0.1".to_owned(), echo_port)
        .expect("add offline rule");
    assert!(!saved_offline.rule.enabled);
    assert!(saved_offline.active_local_addr.is_none());
    let rule1_id = saved_offline.rule.id;
    assert!(
        ui_bridge
            .toggle_port_forward_rule(dev_id, rule1_id, true)
            .is_err(),
        "enabling port forwarding while disconnected must return a readable error"
    );

    let peer_addr = peer_harness
        .host_ep
        .local_peer_address()
        .expect("peer addr");
    let ticket = build_share_ticket(
        peer_addr,
        Some("pf-peer".to_owned()),
        Some(DeviceOs::Windows),
    )
    .expect("ticket");
    let session = desktop_rt
        .launch_viewer_session(SessionLaunchRequest {
            device_id: Some(dev_id),
            target_input: ticket,
            credential: Some(peer_harness.pin.clone()),
            access_mode: AccessMode::FullControl,
            profile: StreamProfile::balanced(),
            preferred_display_id: Some(0),
        })
        .expect("launch session");
    let wait_conn = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = session.snapshot();
        if snap.phase == SessionPhase::Streaming {
            break;
        }
        assert!(
            snap.phase != SessionPhase::Failed && Instant::now() < wait_conn,
            "waiting for session connect failed or timed out: {snap:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let enabled_view = ui_bridge
        .toggle_port_forward_rule(dev_id, rule1_id, true)
        .expect("enable rule 1");
    assert!(enabled_view.rule.enabled);
    let bound_str = enabled_view
        .active_local_addr
        .clone()
        .expect("active local addr present");
    assert!(
        ui_bridge
            .port_forward_rules()
            .iter()
            .any(|v| v.rule.id == rule1_id && v.active_local_addr.as_deref() == Some(&bound_str))
    );

    tokio_rt.block_on(async {
        let mut client = TcpStream::connect(&bound_str)
            .await
            .expect("connect forwarded port");
        let payload = b"wave7b-ui-bridge-tunnel";
        client.write_all(payload).await.expect("write");
        let mut resp = vec![0u8; payload.len()];
        tokio::time::timeout(Duration::from_secs(4), client.read_exact(&mut resp))
            .await
            .expect("read timeout")
            .expect("read bytes");
        assert_eq!(resp, payload);
    });

    let disabled_view = ui_bridge
        .toggle_port_forward_rule(dev_id, rule1_id, false)
        .expect("disable rule 1");
    assert!(!disabled_view.rule.enabled);
    assert!(disabled_view.active_local_addr.is_none());

    let free_port_2 = tokio_rt.block_on(async {
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("probe port 2")
            .local_addr()
            .expect("addr 2")
            .port()
    });
    let added_online = ui_bridge
        .add_port_forward_rule(dev_id, free_port_2, String::new(), echo_port)
        .expect("add online rule");
    assert!(added_online.rule.enabled);
    assert_eq!(added_online.rule.target_host, "127.0.0.1");
    assert!(added_online.active_local_addr.is_some());

    ui_bridge
        .remove_port_forward_rule(added_online.rule.id)
        .expect("remove rule 2");
    ui_bridge
        .remove_port_forward_rule(rule1_id)
        .expect("remove rule 1");
    assert!(ui_bridge.port_forward_rules().is_empty());

    let sd = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = tokio_rt.block_on(session.disconnect_and_stop("pf crud done", sd));
    echo_task.abort();
    let _ = tokio_rt.block_on(peer_harness.shutdown());
    tokio_rt
        .block_on(desktop_rt.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5))))
        .expect("shutdown desktop runtime");
}

#[test]
fn host_power_session_guard_discards_audio_when_restore_disabled_and_retains_on_failure() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use ghostdesk_application::{
        AppError, RemotePowerAction,
        ports::system::{HostPlatformCapabilities, HostPowerControlPort},
    };
    use ghostdesk_desktop::host_control::HostPowerSessionGuard;

    #[derive(Default)]
    struct TrackingPower {
        restore_calls: AtomicUsize,
        discard_calls: AtomicUsize,
        fail_restore: AtomicBool,
        fail_discard: AtomicBool,
        fail_mute: AtomicBool,
        baseline_retained: AtomicBool,
    }

    impl HostPowerControlPort for TrackingPower {
        fn capabilities(&self) -> HostPlatformCapabilities {
            HostPlatformCapabilities::default()
        }

        fn execute_power_action(&self, _action: RemotePowerAction) -> Result<(), AppError> {
            Ok(())
        }

        fn set_privacy_screen(&self, _enabled: bool) -> Result<(), AppError> {
            Ok(())
        }

        fn set_input_locked(&self, _locked: bool) -> Result<(), AppError> {
            Ok(())
        }

        fn set_host_audio_muted(&self, _muted: bool) -> Result<(), AppError> {
            if self.fail_mute.load(Ordering::SeqCst) {
                self.baseline_retained.store(true, Ordering::SeqCst);
                return Err(AppError::InvalidState(
                    "simulated partial mute failure".to_owned(),
                ));
            }
            Ok(())
        }

        fn restore_host_audio_state(&self) -> Result<(), AppError> {
            self.restore_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_restore.load(Ordering::SeqCst) {
                Err(AppError::InvalidState(
                    "simulated restore failure".to_owned(),
                ))
            } else {
                Ok(())
            }
        }

        fn discard_saved_audio_state(&self) -> Result<(), AppError> {
            self.discard_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_discard.load(Ordering::SeqCst) {
                Err(AppError::InvalidState(
                    "simulated discard failure".to_owned(),
                ))
            } else {
                Ok(())
            }
        }
    }

    // 1. Restore disabled: disconnect discards baseline, never calls restore, clears touched on success.
    let keep_power = Arc::new(TrackingPower::default());
    let keep_guard =
        HostPowerSessionGuard::new(Arc::clone(&keep_power) as Arc<dyn HostPowerControlPort>);
    keep_guard.set_host_audio_muted_state(true);
    keep_guard.set_restore_host_audio_on_disconnect(false);
    keep_guard.restore_safe_defaults();
    assert_eq!(keep_power.restore_calls.load(Ordering::SeqCst), 0);
    assert_eq!(keep_power.discard_calls.load(Ordering::SeqCst), 1);
    assert!(!keep_guard.has_pending_restore());
    assert!(
        keep_guard.is_host_audio_muted(),
        "discard only releases baseline and must not falsely report that the device was unmuted"
    );
    keep_guard.restore_safe_defaults();
    assert_eq!(keep_power.discard_calls.load(Ordering::SeqCst), 1);

    // 2. Restore failure retains touched flag for retry and clears only after subsequent success.
    let retry_power = Arc::new(TrackingPower::default());
    let retry_guard =
        HostPowerSessionGuard::new(Arc::clone(&retry_power) as Arc<dyn HostPowerControlPort>);
    retry_guard.set_host_audio_muted_state(true);
    retry_power.fail_restore.store(true, Ordering::SeqCst);
    retry_guard.restore_safe_defaults();
    assert_eq!(retry_power.restore_calls.load(Ordering::SeqCst), 1);
    assert!(retry_guard.has_pending_restore());
    retry_power.fail_restore.store(false, Ordering::SeqCst);
    retry_guard.restore_safe_defaults();
    assert_eq!(retry_power.restore_calls.load(Ordering::SeqCst), 2);
    assert!(!retry_guard.has_pending_restore());
    assert!(!retry_guard.is_host_audio_muted());

    // 3. Discard failure retains touched flag so Drop/retry can still discard before unmuting.
    let discard_power = Arc::new(TrackingPower::default());
    let discard_guard =
        HostPowerSessionGuard::new(Arc::clone(&discard_power) as Arc<dyn HostPowerControlPort>);
    discard_guard.set_host_audio_muted_state(true);
    discard_guard.set_restore_host_audio_on_disconnect(false);
    discard_power.fail_discard.store(true, Ordering::SeqCst);
    discard_guard.restore_safe_defaults();
    assert_eq!(discard_power.discard_calls.load(Ordering::SeqCst), 1);
    assert_eq!(discard_power.restore_calls.load(Ordering::SeqCst), 0);
    discard_power.fail_discard.store(false, Ordering::SeqCst);
    discard_guard.restore_safe_defaults();
    assert_eq!(discard_power.discard_calls.load(Ordering::SeqCst), 2);

    // 4. Failed mute with a retained adapter baseline must still clean up under either policy.
    for restore_enabled in [true, false] {
        let power = Arc::new(TrackingPower::default());
        power.fail_mute.store(true, Ordering::SeqCst);
        let guard = HostPowerSessionGuard::new(Arc::clone(&power) as Arc<dyn HostPowerControlPort>);
        guard.set_restore_host_audio_on_disconnect(restore_enabled);
        assert!(guard.run_host_mute_operation(true).is_err());
        assert!(power.baseline_retained.load(Ordering::SeqCst));

        guard.restore_safe_defaults();
        assert_eq!(
            power.restore_calls.load(Ordering::SeqCst),
            usize::from(restore_enabled),
            "restore-enabled cleanup must restore a retained baseline"
        );
        assert_eq!(
            power.discard_calls.load(Ordering::SeqCst),
            usize::from(!restore_enabled),
            "restore-disabled cleanup must discard a retained baseline"
        );
    }
}
