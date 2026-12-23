//! @author kongweiguang

use super::*;

use std::sync::atomic::{AtomicU64, AtomicUsize};

use ghostdesk_desktop::session_bridge::{
    NativeCursorRestoreRuntime, SharedNativeCursorRestoreCoordinator,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_forward_persistence_auth_mode_hot_sync_and_pref_error_propagation() {
    let temp = TempDir::new().expect("temp dir");

    let prefs_err_mgr = DesktopPrefsManager::load_with_ports(
        temp.path(),
        false,
        Arc::new(FailingAutoStartAndSleep),
        Arc::new(FailingAutoStartAndSleep),
    );
    if std::env::var_os(ghostdesk_infrastructure::CONFIG_ROOT_ENV_VAR).is_none() {
        let auto_err = prefs_err_mgr.apply_auto_start(true).expect_err(
            "autostart write failure must return real error to UI, never silently swallow",
        );
        assert!(auto_err.contains("LaunchAgent"));
        let sleep_err = prefs_err_mgr
            .apply_prevent_sleep(true)
            .expect_err("prevent-sleep failure must return real error to UI, never silently return Ok(()) on non-Windows");
        assert!(sleep_err.contains("D-Bus"));
    }

    let layout1 = DataDirLayout::from_root(temp.path().join("desktop-rt")).expect("layout");
    let rt1 = DesktopRuntime::start(tokio::runtime::Handle::current(), layout1.clone(), true)
        .await
        .expect("rt1");
    let bridge1 = rt1.ui_bridge();

    let dev = Device::new(
        "linux-box",
        rt1.endpoint.local_endpoint_id(),
        DeviceOs::Linux,
        Utc::now(),
    )
    .expect("dev");
    rt1.device_repo.save_device(&dev).await.expect("save dev");

    let b1 = Arc::clone(&bridge1);
    let dev_id = dev.id;
    let added = tokio::task::spawn_blocking(move || {
        b1.add_port_forward_rule(dev_id, 18080, "127.0.0.1".to_owned(), 8080)
    })
    .await
    .expect("join add")
    .expect("add port forward rule");
    assert_eq!(added.rule.bind_port, 18080);
    assert_eq!(added.rule.target_port, 8080);

    let b1 = Arc::clone(&bridge1);
    tokio::task::spawn_blocking(move || {
        let mut ui_prefs = b1.ui_preferences();
        ui_prefs.assist_auth_mode = UiAssistAuthMode::UnattendedOnly;
        b1.save_ui_preferences(ui_prefs)
    })
    .await
    .expect("join save prefs")
    .expect("save ui prefs");
    assert_eq!(
        rt1.host_orchestrator.assist_auth_mode(),
        AppAssistAuthMode::UnattendedOnly
    );

    let _perm = bridge1.platform_permission_state();

    rt1.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown rt1");
    drop(bridge1);
    drop(rt1);

    let rt2 = DesktopRuntime::start(tokio::runtime::Handle::current(), layout1, true)
        .await
        .expect("rt2");
    assert_eq!(
        rt2.host_orchestrator.assist_auth_mode(),
        AppAssistAuthMode::UnattendedOnly
    );
    let bridge2 = rt2.ui_bridge();
    let b2 = Arc::clone(&bridge2);
    let restored_rules = tokio::task::spawn_blocking(move || b2.port_forward_rules())
        .await
        .expect("join list rules");
    assert_eq!(restored_rules.len(), 1);
    assert_eq!(restored_rules[0].rule.id, added.rule.id);
    assert_eq!(restored_rules[0].rule.bind_port, 18080);
    assert_eq!(restored_rules[0].rule.target_port, 8080);
    assert!(
        !restored_rules[0].rule.enabled && restored_rules[0].active_local_addr.is_none(),
        "rules restored on cold start should not fake active listening state before a session is established"
    );

    let b2 = Arc::clone(&bridge2);
    let rule_id = added.rule.id;
    tokio::task::spawn_blocking(move || b2.remove_port_forward_rule(rule_id))
        .await
        .expect("join remove rule")
        .expect("remove rule");
    assert!(rt2.prefs.persisted_port_forward_rules().is_empty());

    rt2.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(5)))
        .await
        .expect("shutdown rt2");
}

#[test]
fn brand_2b_tray_icon_png_decodes_and_scales_to_32x32_rgba() {
    assert!(
        BRAND_TRAY_ICON_PNG.starts_with(b"\x89PNG\r\n\x1a\n"),
        "embedded tray icon bytes must have a valid PNG header"
    );

    let rgba = decode_tray_icon_rgba(BRAND_TRAY_ICON_PNG, TRAY_ICON_SIZE)
        .expect("brand 2B PNG must decode via Lanczos3 scaling into 32x32 RGBA");
    assert_eq!(
        rgba.len(),
        (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize,
        "scaled RGBA buffer length must be exactly 32x32x4"
    );

    let opaque_pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 200)
        .count();
    let blue_accent_pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 200 && px[2] > px[0].saturating_add(40))
        .count();
    assert!(
        opaque_pixels > 200,
        "scaled tray icon must retain enough opaque pixels: {opaque_pixels}"
    );
    assert!(
        blue_accent_pixels > 20,
        "scaled brand 2B icon must preserve core Apple-blue accent gamut: {blue_accent_pixels}"
    );

    assert!(
        build_brand_tray_icon().is_ok(),
        "constructing tray_icon::Icon from embedded brand 2B PNG must succeed"
    );
    assert!(
        decode_tray_icon_rgba(b"not-a-valid-png", TRAY_ICON_SIZE).is_err(),
        "corrupted PNG bytes must return a clear error to trigger fallback logic"
    );
    assert!(
        decode_tray_icon_rgba(BRAND_TRAY_ICON_PNG, 0).is_err(),
        "target edge length of 0 must be explicitly rejected"
    );
}

struct SuccessfulCursorRuntime {
    owners: AtomicUsize,
    sequence: AtomicU64,
    last_result: Mutex<Option<(bool, bool, u64)>>,
    gui_thread_id: Mutex<Option<std::thread::ThreadId>>,
    command_tx: crossbeam_channel::Sender<WindowCommand>,
}

impl SuccessfulCursorRuntime {
    fn new(command_tx: crossbeam_channel::Sender<WindowCommand>) -> Self {
        Self {
            owners: AtomicUsize::new(0),
            sequence: AtomicU64::new(0),
            last_result: Mutex::new(None),
            gui_thread_id: Mutex::new(None),
            command_tx,
        }
    }

    fn owners(&self) -> usize {
        self.owners.load(Ordering::Acquire)
    }

    fn record_test_gui_thread(&self) {
        *self
            .gui_thread_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(std::thread::current().id());
    }

    fn is_test_gui_thread(&self) -> bool {
        *self
            .gui_thread_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            == Some(std::thread::current().id())
    }
}

impl NativeCursorRestoreRuntime for SuccessfulCursorRuntime {
    fn is_direct_thread(&self) -> bool {
        self.is_test_gui_thread()
    }

    fn increment_owners(&self) -> usize {
        self.owners.fetch_add(1, Ordering::AcqRel)
    }

    fn decrement_owners(&self) -> usize {
        self.owners
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(1))
            })
            .unwrap_or(0)
    }

    fn owner_count(&self) -> usize {
        self.owners()
    }

    fn hide_failed(&self) -> bool {
        false
    }

    fn execute_sync_direct(&self) -> bool {
        let should_hide = self.owner_count() > 0;
        let sequence = self.next_sequence();
        *self
            .last_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((should_hide, true, sequence));
        true
    }

    fn dispatch_gui_sync(&self) -> bool {
        self.command_tx
            .send(WindowCommand::SyncSystemCursorVisibility)
            .is_ok()
    }

    fn last_result(&self) -> Option<(bool, bool, u64)> {
        *self
            .last_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn next_sequence(&self) -> u64 {
        self.sequence.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn spawn_restore_retry(
        &self,
        _coordinator: Arc<SharedNativeCursorRestoreCoordinator>,
        _generation: u64,
        _cancel: tokio_util::sync::CancellationToken,
        _min_result_seq: u64,
    ) {
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_session_cursor_refcount_cross_thread_drop_and_display_spec_cache() {
    let temp = TempDir::new().expect("temp dir");
    let endpoint = Arc::new(
        IrohTransportEndpoint::bind(EndpointConfig::loopback())
            .await
            .expect("loopback ep"),
    );
    let peer_addr = endpoint.local_peer_address().expect("peer addr");

    let build_session = |name: &str| {
        LiveViewerSession::create(ViewerSessionInit {
            device_name: name.to_owned(),
            runtime: tokio::runtime::Handle::current(),
            endpoint: Arc::clone(&endpoint) as Arc<dyn TransportEndpoint>,
            request: ViewerConnectRequest {
                target: peer_addr.clone(),
                device_id: None,
                access_mode: AccessMode::FullControl,
                profile: StreamProfile::balanced(),
                auth_method: AuthMethod::TrustedPeerKey,
                credential: b"test".to_vec(),
                capabilities: h264_software_caps(),
                client_name: "cursor-test".to_owned(),
                client_os: current_device_os(),
            },
            file_transfer: Arc::new(FileTransferService::new()),
            clipboard: None,
            diagnostics_dir: temp.path().to_path_buf(),
            prefer_hardware_decoder: false,
            enable_audio_playback: false,
        })
        .expect("create session")
    };

    let session_a = build_session("cursor-a");
    let session_b = build_session("cursor-b");
    let (cmd_tx, cmd_rx) = unbounded::<WindowCommand>();
    let transfer_mgr = TransferManager::new(Arc::new(FileTransferService::new()));

    let cursor_runtime = Arc::new(SuccessfulCursorRuntime::new(cmd_tx.clone()));
    let cursor_coordinator = SharedNativeCursorRestoreCoordinator::new(cursor_runtime.clone());
    let cursor_runtime_trait: Arc<dyn NativeCursorRestoreRuntime> = cursor_runtime.clone();
    let bridge_a = DesktopSessionBridge::with_desktop_hooks_and_cursor_runtime_for_test(
        Arc::clone(&session_a),
        cmd_tx.clone(),
        Arc::clone(&transfer_mgr),
        cursor_runtime_trait.clone(),
        cursor_coordinator.clone(),
    );
    let bridge_b = DesktopSessionBridge::with_desktop_hooks_and_cursor_runtime_for_test(
        Arc::clone(&session_b),
        cmd_tx.clone(),
        Arc::clone(&transfer_mgr),
        cursor_runtime_trait,
        cursor_coordinator.clone(),
    );
    let _runtime_cmd_tx = cmd_tx;

    let first_spec = bridge_a.local_display_spec();
    if let Some(spec) = first_spec {
        assert_eq!(
            session_a.local_display_spec(),
            Some(spec),
            "local resolutions must be written back to session cache after initial enumeration"
        );
    }
    let custom_spec = VirtualDisplaySpec {
        slot: 0,
        width: 2560,
        height: 1440,
        refresh_hz: 120,
        make_primary: true,
        mode: ghostdesk_domain::VirtualDisplayMode::SuperScreenExclusive,
    };
    session_b.set_local_display_spec(Some(custom_spec));
    assert_eq!(bridge_b.local_display_spec(), Some(custom_spec));

    let (gui_done_tx, gui_done_rx) = unbounded::<()>();
    let cursor_runtime_for_assert = Arc::clone(&cursor_runtime);
    let gui_coordinator = Arc::clone(&cursor_coordinator);
    let gui_thread = std::thread::spawn(move || {
        cursor_runtime.record_test_gui_thread();
        assert!(
            cursor_runtime.is_test_gui_thread(),
            "registered mock main thread should be recognized as test GUI thread"
        );
        assert_eq!(cursor_runtime.owners(), 0);

        bridge_a.set_local_cursor_hidden(true);
        assert!(bridge_a.is_local_cursor_hidden());
        assert_eq!(cursor_runtime.owners(), 1);
        bridge_a.set_local_cursor_hidden(true);
        assert_eq!(cursor_runtime.owners(), 1);

        bridge_b.set_local_cursor_hidden(true);
        assert!(bridge_b.is_local_cursor_hidden());
        assert_eq!(cursor_runtime.owners(), 2);

        let drop_a_runtime = Arc::clone(&cursor_runtime);
        std::thread::spawn(move || {
            assert!(
                !drop_a_runtime.is_test_gui_thread(),
                "background Drop thread must not be misidentified as test GUI main thread"
            );
            drop(bridge_a);
        })
        .join()
        .expect("join drop bridge_a");
        assert_eq!(cursor_runtime.owners(), 1);
        assert!(
            matches!(cmd_rx.try_recv(), Err(TryRecvError::Empty)),
            "must not dispatch SyncSystemCursorVisibility early while another session is still hiding the cursor"
        );

        let drop_b_runtime = Arc::clone(&cursor_runtime);
        std::thread::spawn(move || {
            assert!(!drop_b_runtime.is_test_gui_thread());
            drop(bridge_b);
        })
        .join()
        .expect("join drop bridge_b");
        assert_eq!(cursor_runtime.owners(), 0);
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(WindowCommand::SyncSystemCursorVisibility)
            ),
            "when a non-GUI-thread Drop brings cursor hide count to zero, WindowCommand::SyncSystemCursorVisibility must be dispatched"
        );
        assert!(
            matches!(cmd_rx.try_recv(), Err(TryRecvError::Empty)),
            "must not dispatch duplicate cursor sync commands"
        );

        assert!(cursor_runtime.execute_sync_direct());
        assert!(gui_coordinator.poll_restore_completion(0));
        gui_coordinator.cancel_native_restore_retry();
        let _ = gui_done_tx.send(());
    });
    gui_thread.join().expect("join gui thread");
    gui_done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("gui thread completed");
    assert_eq!(cursor_runtime_for_assert.owners(), 0);

    let stop = ShutdownDeadline::from_timeout(Duration::from_secs(3));
    let _ = endpoint.shutdown(stop.as_instant()).await;
}
