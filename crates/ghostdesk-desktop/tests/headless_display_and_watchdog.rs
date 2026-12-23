//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplaySpec},
};
use ghostdesk_desktop::host_service::headless_display::HeadlessDisplayCoordinator;
use ghostdesk_domain::{SessionId, VirtualDisplayMode};
use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayTopologySnapshot, InfraError, PluggedIddSlot,
    STATE_WATCHDOG_CLI_FLAG, SystemVirtualDisplayPort, VirtualDisplayDriverBackend,
    VirtualDisplayMountMode, VirtualDisplayOwnerKind, parse_state_watchdog_args,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct FakeHeadlessBackend {
    create_calls: AtomicUsize,
    destroy_calls: AtomicUsize,
    active_handles: Mutex<Vec<VirtualDisplayHandle>>,
}

impl VirtualDisplayDriverBackend for FakeHeadlessBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(Vec::new())
    }

    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        Ok(DisplayTopologySnapshot::default())
    }

    fn create_virtual_display(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        let n = self.create_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let handle = VirtualDisplayHandle::with_slot_mode(
            n as u16,
            spec.slot,
            VirtualDisplayMode::Extend,
            format!("slot={};device=\\\\.\\DISPLAY9", spec.slot),
        );
        self.active_handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(handle.clone());
        Ok(handle)
    }

    fn create_virtual_display_in_slot(
        &self,
        slot: u8,
        spec: VirtualDisplaySpec,
        _mode: VirtualDisplayMountMode,
        _claimed_devices: &[String],
    ) -> Result<(VirtualDisplayHandle, Option<PluggedIddSlot>), InfraError> {
        let mut s = spec;
        s.slot = slot;
        Ok((self.create_virtual_display(s)?, None))
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        self.destroy_calls.fetch_add(1, Ordering::SeqCst);
        self.active_handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|h| h != handle);
        Ok(())
    }
}

#[test]
fn headless_desktop_mount_failure_message_is_clear_and_not_auth_misleading() {
    let inner = AppError::Media(
        "Virtual display operation failed: MttVDD PnP device control is not supported on non-Windows platforms".to_owned(),
    );
    let mapped =
        ghostdesk_desktop::host_service::headless_display::map_headless_mount_failure(&inner);
    let message = mapped.to_string();
    assert!(
        message.contains(
            "The headless desktop host failed to mount the virtual primary display automatically: "
        ),
        "should clearly report headless desktop host automatic virtual primary display mount failure: {message}"
    );
    assert!(
        message.contains("MttVDD PnP device control is not supported on non-Windows platforms"),
        "should preserve readable underlying diagnostic: {message}"
    );
    let friendly = ghostdesk_desktop::shared_peer::format_media_start_failure(&mapped);
    assert_eq!(
        friendly,
        "The host media pipeline failed to start: The headless desktop host failed to mount the virtual primary display automatically: Virtual display operation failed: MttVDD PnP device control is not supported on non-Windows platforms",
        "viewer-facing message should be natural and free of nested redundant media pipeline error prefixes"
    );
    assert!(
        !message.contains("Authentication")
            && !message.contains("AuthFailed")
            && !friendly.contains("Authentication")
            && !friendly.contains("AuthFailed"),
        "auto-mount failure message must not include terms misleadingly suggesting auth failure: {message} / {friendly}"
    );
}

#[tokio::test]
async fn headless_coordinator_mounts_only_when_no_displays_and_reclaims_after_grace() {
    let backend = Arc::new(FakeHeadlessBackend::default());
    let port = Arc::new(SystemVirtualDisplayPort::with_backend(backend.clone()));
    let coordinator = HeadlessDisplayCoordinator::with_reclaim_grace(Duration::from_millis(60));
    coordinator.set_port(Arc::clone(&port));

    let s1 = SessionId::new();
    let s2 = SessionId::new();

    let mounted_with_physical = coordinator
        .ensure_display_after_auth(s1, 1920, 1080, 60, true)
        .await
        .expect("has_active_displays skip");
    assert!(!mounted_with_physical);
    assert_eq!(backend.create_calls.load(Ordering::SeqCst), 0);

    assert!(
        coordinator
            .ensure_display_after_auth(s1, 1920, 1080, 60, false)
            .await
            .expect("mount s1")
    );
    assert!(
        coordinator
            .ensure_display_after_auth(s2, 1920, 1080, 60, false)
            .await
            .expect("reuse s2")
    );
    assert_eq!(backend.create_calls.load(Ordering::SeqCst), 1);
    assert_eq!(port.headless_session_ref_count().expect("refs"), 2);
    assert_eq!(
        port.slot_owner(0).expect("owner"),
        Some(VirtualDisplayOwnerKind::HeadlessPrimary)
    );

    let cancel = CancellationToken::new();
    let active_counter = Arc::new(AtomicUsize::new(1));
    let counter_for_s1 = Arc::clone(&active_counter);
    coordinator.release_session_and_schedule_reclaim(s1, cancel.clone(), move || {
        counter_for_s1.load(Ordering::SeqCst)
    });
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 0);

    active_counter.store(0, Ordering::SeqCst);
    let counter_for_s2 = Arc::clone(&active_counter);
    coordinator.release_session_and_schedule_reclaim(s2, cancel, move || {
        counter_for_s2.load(Ordering::SeqCst)
    });
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 1);
    assert!(port.active_handles().expect("handles").is_empty());
}

#[tokio::test]
async fn headless_coordinator_cancels_reclaim_when_peer_reconnects_within_grace() {
    let backend = Arc::new(FakeHeadlessBackend::default());
    let port = Arc::new(SystemVirtualDisplayPort::with_backend(backend.clone()));
    let coordinator = HeadlessDisplayCoordinator::with_reclaim_grace(Duration::from_millis(90));
    coordinator.set_port(Arc::clone(&port));

    let s1 = SessionId::new();
    let s2 = SessionId::new();
    assert!(
        coordinator
            .ensure_display_after_auth(s1, 1920, 1080, 60, false)
            .await
            .expect("mount s1")
    );

    let cancel = CancellationToken::new();
    coordinator.release_session_and_schedule_reclaim(s1, cancel, || 0);
    tokio::time::sleep(Duration::from_millis(25)).await;

    assert!(
        coordinator
            .ensure_display_after_auth(s2, 1920, 1080, 60, false)
            .await
            .expect("reconnect s2")
    );
    tokio::time::sleep(Duration::from_millis(140)).await;

    assert_eq!(backend.create_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.headless_session_ref_count().expect("refs"), 1);
}

#[tokio::test]
async fn headless_coordinator_releases_refs_when_kept_and_reclaims_when_switch_turned_off() {
    let backend = Arc::new(FakeHeadlessBackend::default());
    let port = Arc::new(SystemVirtualDisplayPort::with_backend(backend.clone()));
    let coordinator = HeadlessDisplayCoordinator::with_reclaim_grace(Duration::from_millis(50));
    coordinator.set_port(Arc::clone(&port));

    let s1 = SessionId::new();
    assert!(
        coordinator
            .ensure_display_after_auth(s1, 1920, 1080, 60, false)
            .await
            .expect("mount s1")
    );
    assert_eq!(coordinator.held_session_count(), 1);
    assert_eq!(port.headless_session_ref_count().expect("refs"), 1);

    let cancel = CancellationToken::new();
    coordinator.release_session_with_policy(s1, true, cancel.clone(), || 0);
    assert_eq!(
        coordinator.held_session_count(),
        0,
        "held_sessions must be cleared immediately on disconnect when keep-on-disconnect is enabled"
    );
    assert_eq!(
        port.headless_session_ref_count().expect("refs"),
        0,
        "underlying headless_session_ref_count must drop to zero on disconnect when keep-on-disconnect is enabled"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        backend.destroy_calls.load(Ordering::SeqCst),
        0,
        "idle headless display should stay online while keep-on-disconnect is enabled"
    );
    assert_eq!(port.active_handles().expect("handles").len(), 1);

    assert!(coordinator.schedule_deferred_reclaim_if_idle(cancel, || 0, || false));
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 1);
    assert!(port.active_handles().expect("handles").is_empty());
}

#[tokio::test]
async fn headless_coordinator_cancels_reclaim_on_reenable_and_handles_concurrent_release_toggle() {
    let backend = Arc::new(FakeHeadlessBackend::default());
    let port = Arc::new(SystemVirtualDisplayPort::with_backend(backend.clone()));
    let coordinator = HeadlessDisplayCoordinator::with_reclaim_grace(Duration::from_millis(80));
    coordinator.set_port(Arc::clone(&port));
    let keep_flag = Arc::new(AtomicBool::new(true));

    let s1 = SessionId::new();
    assert!(
        coordinator
            .ensure_display_after_auth(s1, 1920, 1080, 60, false)
            .await
            .expect("mount s1")
    );
    let cancel = CancellationToken::new();
    let keep_for_release = Arc::clone(&keep_flag);
    coordinator.release_session_with_keep_probe(
        s1,
        move || keep_for_release.load(Ordering::SeqCst),
        cancel.clone(),
        || 0,
    );
    assert_eq!(coordinator.held_session_count(), 0);

    keep_flag.store(false, Ordering::SeqCst);
    let keep_for_sched = Arc::clone(&keep_flag);
    assert!(coordinator.schedule_deferred_reclaim_if_idle(
        cancel.clone(),
        || 0,
        move || keep_for_sched.load(Ordering::SeqCst),
    ));
    tokio::time::sleep(Duration::from_millis(25)).await;
    keep_flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        backend.destroy_calls.load(Ordering::SeqCst),
        0,
        "re-enabling keep-on-disconnect within grace period must cancel headless display reclaim"
    );
    assert_eq!(port.active_handles().expect("handles").len(), 1);

    keep_flag.store(false, Ordering::SeqCst);
    let keep_for_sched2 = Arc::clone(&keep_flag);
    assert!(coordinator.schedule_deferred_reclaim_if_idle(
        cancel.clone(),
        || 0,
        move || keep_for_sched2.load(Ordering::SeqCst),
    ));
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 1);
    assert!(port.active_handles().expect("handles").is_empty());

    let s2 = SessionId::new();
    keep_flag.store(true, Ordering::SeqCst);
    assert!(
        coordinator
            .ensure_display_after_auth(s2, 1920, 1080, 60, false)
            .await
            .expect("mount s2")
    );
    keep_flag.store(false, Ordering::SeqCst);
    let keep_for_race = Arc::clone(&keep_flag);
    assert!(!coordinator.schedule_deferred_reclaim_if_idle(
        cancel.clone(),
        || 0,
        move || keep_for_race.load(Ordering::SeqCst),
    ));
    let keep_for_rel2 = Arc::clone(&keep_flag);
    coordinator.release_session_with_keep_probe(
        s2,
        move || keep_for_rel2.load(Ordering::SeqCst),
        cancel,
        || 0,
    );
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert_eq!(
        backend.destroy_calls.load(Ordering::SeqCst),
        2,
        "concurrent last-session release and toggle-off must not be missed and must reclaim normally"
    );
    assert!(port.active_handles().expect("handles").is_empty());
}

async fn assert_off_reclaims_once(
    coordinator: &HeadlessDisplayCoordinator,
    cancel: CancellationToken,
    keep: Arc<AtomicBool>,
    backend: &FakeHeadlessBackend,
    port: &SystemVirtualDisplayPort,
) {
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 0);
    let finished = CancellationToken::new();
    let completion = finished.clone().drop_guard();
    let scheduled = coordinator.schedule_deferred_reclaim_if_idle(
        cancel,
        move || {
            let _until_task_exit = &completion;
            0
        },
        move || keep.load(Ordering::SeqCst),
    );
    assert!(
        scheduled,
        "disabling keep-on-disconnect must not miss an epoch currently being checked by an expiring probe"
    );
    tokio::time::timeout(Duration::from_secs(5), finished.cancelled())
        .await
        .expect("reclaim task");
    assert_eq!(backend.destroy_calls.load(Ordering::SeqCst), 1);
    assert!(port.active_handles().expect("handles").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn off_during_expiry_probe_schedules_reclaim_without_retry() {
    use std::sync::mpsc;

    let backend = Arc::new(FakeHeadlessBackend::default());
    let port = Arc::new(SystemVirtualDisplayPort::with_backend(backend.clone()));
    let coordinator = HeadlessDisplayCoordinator::with_reclaim_grace(Duration::ZERO);
    coordinator.set_port(port.clone());
    let session = SessionId::new();
    assert!(
        coordinator
            .ensure_display_after_auth(session, 1920, 1080, 60, false)
            .await
            .expect("mount")
    );

    let cancel = CancellationToken::new();
    let keep = Arc::new(AtomicBool::new(false));
    let probe = keep.clone();
    let (read_on, expiry) = mpsc::sync_channel(0);
    coordinator.release_session_with_keep_probe(
        session,
        move || {
            let snapshot = probe.swap(true, Ordering::SeqCst);
            if snapshot {
                let (switch_off, switched_off) = mpsc::sync_channel(0);
                read_on.send(switch_off).expect("signal expiry");
                switched_off
                    .recv_timeout(Duration::from_secs(5))
                    .expect("switch off during expiry");
            }
            snapshot
        },
        cancel.clone(),
        || 0,
    );
    let switch_off = expiry.recv_timeout(Duration::from_secs(5)).expect("expiry");
    keep.store(false, Ordering::SeqCst);
    switch_off.send(()).expect("switch off");
    assert_off_reclaims_once(&coordinator, cancel, keep, &backend, &port).await;
}

#[test]
fn reconnect_keeps_latest_reclaim_epoch_in_either_expiry_order() {
    for (order, keep_when_old_expires) in [([0, 1], true), ([1, 0], true), ([1, 0], false)] {
        let backend = Arc::new(FakeHeadlessBackend::default());
        let port = Arc::new(SystemVirtualDisplayPort::with_backend(backend.clone()));
        let coordinator = HeadlessDisplayCoordinator::with_reclaim_grace(Duration::ZERO);
        coordinator.set_port(port.clone());
        let timers = [(); 2].map(|_| {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("timer runtime")
        });
        let keep = Arc::new(AtomicBool::new(false));
        let cancel = CancellationToken::new();
        let finished = [(); 2].map(|_| CancellationToken::new());
        for (timer, done) in timers.iter().zip(&finished) {
            let session = SessionId::new();
            assert!(
                timers[1]
                    .block_on(coordinator.ensure_display_after_auth(session, 1920, 1080, 60, false))
                    .expect("mount")
            );
            let _entered = timer.enter();
            let keep = keep.clone();
            let completion = done.clone().drop_guard();
            coordinator.release_session_with_keep_probe(
                session,
                move || {
                    let _until_task_exit = &completion;
                    keep.load(Ordering::SeqCst)
                },
                cancel.clone(),
                || 0,
            );
        }
        for index in order {
            keep.store(index == 1 || keep_when_old_expires, Ordering::SeqCst);
            timers[index].block_on(async {
                tokio::time::timeout(Duration::from_secs(5), finished[index].cancelled())
                    .await
                    .expect("expiry");
            });
        }
        keep.store(false, Ordering::SeqCst);
        timers[1].block_on(assert_off_reclaims_once(
            &coordinator,
            cancel,
            keep,
            &backend,
            &port,
        ));
    }
}

#[test]
fn state_watchdog_cli_contract_parses_valid_and_rejects_normal_launch() {
    assert!(parse_state_watchdog_args(["ghostdesk.exe"]).is_none());
    assert!(parse_state_watchdog_args(["ghostdesk.exe", "--version"]).is_none());
    let parsed = parse_state_watchdog_args([
        "ghostdesk.exe",
        STATE_WATCHDOG_CLI_FLAG,
        "4242",
        r"C:\Temp\ghostdesk-state",
    ])
    .expect("valid watchdog args");
    assert_eq!(parsed.parent_pid, 4242);
    assert_eq!(
        parsed.state_dir,
        std::path::PathBuf::from(r"C:\Temp\ghostdesk-state")
    );
}

#[test]
fn host_media_config_backpressure_token_reflects_shared_hub_state() {
    let hub =
        ghostdesk_transport::VideoDisplayBackpressureHub::with_threshold(Duration::from_millis(25));
    let token = hub.token_for_display(7);
    let media_cfg =
        ghostdesk_media::HostMediaConfig::default().with_backpressure_token(token.clone());
    assert!(!media_cfg.is_backpressured());

    token.set_backpressured(true);
    assert!(media_cfg.is_backpressured());
    token.set_backpressured(false);
    assert!(!media_cfg.is_backpressured());
}

#[test]
fn desktop_vclip_mount_isolates_owner_tokens_and_cancels_active_source_on_withdraw() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mount_a = ghostdesk_desktop::virtual_clip_bridge::DesktopVirtualClipboardMount::new();
    let mount_b = ghostdesk_desktop::virtual_clip_bridge::DesktopVirtualClipboardMount::new();
    assert_ne!(
        mount_a.owner_token(),
        mount_b.owner_token(),
        "different session mount controllers must be assigned distinct monotonic owner_tokens"
    );

    let (_, files) = ghostdesk_desktop::virtual_clip_bridge::build_tree_virtual_descriptors(&[
        ghostdesk_protocol::VirtualClipboardTreeEntry {
            relative_path: "demo.bin".to_owned(),
            remote_path: "/remote/demo.bin".to_owned(),
            is_dir: false,
            size_bytes: 1024,
            modified_unix_secs: None,
        },
    ]);
    let src_a = Arc::new(
        ghostdesk_desktop::virtual_clip_bridge::WindowedVirtualFileChunkSource::new(
            rt.handle().clone(),
            Arc::new(|| None),
            files,
        ),
    );
    mount_a.attach_source_for_test(Arc::clone(&src_a));

    mount_b.withdraw();
    assert!(
        matches!(
            ghostdesk_infrastructure::platform::virtual_file_source::VirtualFileChunkSource::read_chunk(
                src_a.as_ref(),
                0,
                0,
                64,
            ),
            Err(ghostdesk_infrastructure::platform::virtual_file_source::VirtualFileError::Disconnected { .. })
        ),
        "withdrawing session B must not cancel session A's stream source"
    );

    mount_a.withdraw();
    assert!(
        matches!(
            ghostdesk_infrastructure::platform::virtual_file_source::VirtualFileChunkSource::read_chunk(
                src_a.as_ref(),
                0,
                0,
                64,
            ),
            Err(ghostdesk_infrastructure::platform::virtual_file_source::VirtualFileError::Cancelled { .. })
        ),
        "withdrawing session A must immediately trigger cancel_all to abort all in-flight files"
    );
}
