//! @author kongweiguang

use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ghostdesk_application::ports::system::{
    ClipboardPayload, ClipboardPort, MobileViewportFitParams,
};
use ghostdesk_infrastructure::{
    ActiveConsoleUserDirs, ClipboardBackend, ClipboardLoopSuppressor, ClipboardReadDecision,
    ConsoleIdentityProbe, DisconnectOutcome, FileAccessOperation, FileSessionTrust,
    HostFileAccessGuard, HostFileAccessPolicy, HostViewportFitController, InfraError, OwnerKind,
    SystemClipboardPort, VirtualFileDescriptor, VirtualFileDragOutcome, WindowFitBackend,
    WindowRect, WindowState, canonical_clipboard_digest, is_path_within_root,
    spawn_virtual_file_drag_with_runner,
};

type TestResult = Result<(), Box<dyn Error>>;

struct NonPayloadClipboardBackend {
    seq: AtomicU64,
    payload: Mutex<Option<ClipboardPayload>>,
    has_non_payload: AtomicBool,
}

impl NonPayloadClipboardBackend {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(1),
            payload: Mutex::new(None),
            has_non_payload: AtomicBool::new(false),
        }
    }

    fn simulate_ole_virtual_file_place(&self) -> u64 {
        *self.payload.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.has_non_payload.store(true, Ordering::SeqCst);
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn simulate_local_payload(&self, payload: ClipboardPayload) {
        self.has_non_payload.store(false, Ordering::SeqCst);
        *self.payload.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload);
        self.seq.fetch_add(1, Ordering::SeqCst);
    }
}

impl ClipboardBackend for NonPayloadClipboardBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        Ok(self
            .payload
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone())
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        self.has_non_payload.store(false, Ordering::SeqCst);
        *self.payload.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(self.seq.load(Ordering::SeqCst))
    }

    fn has_non_empty_non_payload_format(&self) -> bool {
        self.has_non_payload.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn p1_3_non_text_clipboard_preserves_ring_pool_and_peek_is_read_only() -> TestResult {
    let backend = Arc::new(NonPayloadClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());

    let remote_a = ClipboardPayload::Text("remote-echo-a".to_owned());
    port.write(&remote_a).await?;
    let seq_after_write = port.peek_change_sequence();
    assert_eq!(port.peek_last_polled_sequence(), seq_after_write);

    let seq_after_ole = backend.simulate_ole_virtual_file_place();
    assert_eq!(port.peek_change_sequence(), Some(seq_after_ole));
    assert_eq!(port.peek_last_polled_sequence(), seq_after_write);

    assert_eq!(port.poll_changed().await?, None);
    assert_eq!(
        port.last_suppressed_digest()?,
        Some(canonical_clipboard_digest(&remote_a)?)
    );

    let seq_after_ole_2 = backend.simulate_ole_virtual_file_place();
    port.note_external_clipboard_write(Some(seq_after_ole_2));
    assert_eq!(port.peek_last_polled_sequence(), Some(seq_after_ole_2));

    backend.simulate_local_payload(remote_a);
    assert_eq!(port.poll_changed().await?, None);

    let mut sup = ClipboardLoopSuppressor::default();
    let t0 = Instant::now();
    let d1 = canonical_clipboard_digest(&ClipboardPayload::Text("hist-1".to_owned()))?;
    let d2 = canonical_clipboard_digest(&ClipboardPayload::Text("hist-2".to_owned()))?;
    sup.record_remote_write(d1, t0);
    sup.record_remote_write(d2, t0 + Duration::from_millis(10));
    sup.on_non_payload_format();
    assert_eq!(sup.fingerprint_pool_len(), 2);
    assert_eq!(
        sup.evaluate_read(d1, true, t0 + Duration::from_secs(5)),
        ClipboardReadDecision::SuppressRemoteEcho
    );
    Ok(())
}

#[test]
fn p0_5_sta_drag_wrapper_runs_off_caller_thread_and_cancels_cleanly() -> TestResult {
    let empty_err = spawn_virtual_file_drag_with_runner(
        Vec::new(),
        |_, _| Ok(VirtualFileDragOutcome::DroppedCopy),
        None,
    );
    assert!(empty_err.is_err());

    let caller_tid = thread::current().id();
    let worker_tid_slot: Arc<Mutex<Option<thread::ThreadId>>> = Arc::new(Mutex::new(None));
    let callback_called = Arc::new(AtomicBool::new(false));
    let worker_tid_clone = Arc::clone(&worker_tid_slot);
    let callback_clone = Arc::clone(&callback_called);

    let desc = VirtualFileDescriptor::new("report.pdf", 4096)?;
    let handle = spawn_virtual_file_drag_with_runner(
        vec![desc],
        move |_files, cancel_flag| {
            *worker_tid_clone.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(thread::current().id());
            let deadline = Instant::now() + Duration::from_secs(2);
            while !cancel_flag.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if cancel_flag.load(Ordering::SeqCst) {
                Ok(VirtualFileDragOutcome::Cancelled)
            } else {
                Ok(VirtualFileDragOutcome::DroppedCopy)
            }
        },
        Some(Box::new(move |res| {
            if matches!(res, Ok(VirtualFileDragOutcome::Cancelled)) {
                callback_clone.store(true, Ordering::SeqCst);
            }
        })),
    )?;

    handle.cancel();
    assert_eq!(handle.wait_outcome()?, VirtualFileDragOutcome::Cancelled);
    assert!(callback_called.load(Ordering::SeqCst));
    assert_ne!(
        worker_tid_slot
            .lock()
            .unwrap()
            .ok_or("background thread did not record thread ID")?,
        caller_tid
    );
    Ok(())
}

#[test]
fn p0_6_file_access_guard_blocks_vault_traversal_and_enforces_system_and_offer_rules() -> TestResult
{
    let root = tempfile::tempdir()?;
    let (config_dir, config_sibling, sys_dir, alice_dir, bob_dir) = (
        root.path().join("ghostdesk_cfg"),
        root.path().join("ghostdesk_cfg_backup"),
        root.path().join("fake_windows"),
        root.path().join("users/alice"),
        root.path().join("users/bob"),
    );
    for d in [&config_dir, &config_sibling, &sys_dir, &alice_dir, &bob_dir] {
        fs::create_dir_all(d)?;
    }
    let (vault_file, sibling_file, sys_file, alice_doc, bob_secret) = (
        config_dir.join("vault.toml"),
        config_sibling.join("notes.txt"),
        sys_dir.join("sam.dat"),
        alice_dir.join("doc.txt"),
        bob_dir.join("private.txt"),
    );
    for f in [
        &vault_file,
        &sibling_file,
        &sys_file,
        &alice_doc,
        &bob_secret,
    ] {
        fs::write(f, b"fixture")?;
    }

    assert!(is_path_within_root(&vault_file, &config_dir));
    assert!(!is_path_within_root(&sibling_file, &config_dir));

    let owner_guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![config_dir.clone(), sys_dir.clone()],
        allowed_roots: None,
        session_trust: FileSessionTrust::TrustedOwner,
        allow_assist_file_transfer: false,
    });
    let (read, write, list) = (
        FileAccessOperation::ReadDownload,
        FileAccessOperation::WriteUpload,
        FileAccessOperation::ListDir,
    );
    for blocked in [
        &vault_file,
        &sys_file,
        &alice_dir.join("..").join("alice").join("doc.txt"),
    ] {
        assert!(owner_guard.authorize(blocked, read).is_err());
    }
    assert!(
        owner_guard
            .authorize(&config_dir.join("new_evil.key"), write)
            .is_err()
    );
    assert!(owner_guard.authorize(&sibling_file, read).is_ok());
    assert!(
        owner_guard
            .authorize(&alice_dir.join("sub").join("upload.bin"), write)
            .is_ok()
    );

    let assist_guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![config_dir.clone(), sys_dir.clone()],
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: false,
    });
    assert!(assist_guard.authorize(&alice_doc, read).is_err());
    assert!(assist_guard.authorize(&alice_dir, list).is_err());
    assert_eq!(
        assist_guard
            .replace_clipboard_offered_files(&[vault_file.clone(), alice_doc.clone()])
            .len(),
        1
    );
    assert!(assist_guard.authorize(&alice_doc, read).is_ok());
    assert!(assist_guard.authorize(&alice_doc, write).is_err());
    assert!(assist_guard.authorize(&vault_file, read).is_err());

    let system_guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![config_dir.clone(), sys_dir.clone()],
        allowed_roots: Some(vec![alice_dir.clone()]),
        session_trust: FileSessionTrust::TrustedOwner,
        allow_assist_file_transfer: true,
    });
    assert!(system_guard.authorize(&alice_doc, read).is_ok());
    assert!(system_guard.authorize(&bob_secret, read).is_err());
    assert!(
        system_guard
            .authorize(&bob_dir.join("drop.exe"), write)
            .is_err()
    );
    system_guard.replace_clipboard_offered_files(std::slice::from_ref(&bob_secret));
    assert!(system_guard.authorize(&bob_secret, read).is_ok());

    let link_path = alice_dir.join("innocent_link.txt");
    #[cfg(unix)]
    let link_created = std::os::unix::fs::symlink(&vault_file, &link_path).is_ok();
    #[cfg(windows)]
    let link_created = std::os::windows::fs::symlink_file(&vault_file, &link_path).is_ok();
    if link_created {
        assert!(owner_guard.authorize(&link_path, read).is_err());
        assert!(owner_guard.authorize(&link_path, write).is_err());
    }
    Ok(())
}

struct FakeFitBackend {
    foreground: Mutex<Option<u64>>,
    windows: Mutex<BTreeMap<u64, WindowState>>,
}

impl FakeFitBackend {
    fn with_window(id: u64, rect: WindowRect) -> Arc<Self> {
        let mut windows = BTreeMap::new();
        windows.insert(
            id,
            WindowState {
                pid: 4242,
                rect,
                maximized: false,
                minimized: false,
            },
        );
        Arc::new(Self {
            foreground: Mutex::new(Some(id)),
            windows: Mutex::new(windows),
        })
    }

    fn rect(&self, id: u64) -> WindowRect {
        self.windows.lock().unwrap().get(&id).unwrap().rect
    }
}

impl WindowFitBackend for FakeFitBackend {
    fn foreground_window(&self) -> Result<Option<u64>, InfraError> {
        Ok(*self.foreground.lock().unwrap())
    }

    fn window_state(&self, window_id: u64) -> Result<Option<WindowState>, InfraError> {
        Ok(self.windows.lock().unwrap().get(&window_id).copied())
    }

    fn set_rect(&self, id: u64, rect: WindowRect) -> Result<(), InfraError> {
        if let Some(s) = self.windows.lock().unwrap().get_mut(&id) {
            s.rect = rect;
        }
        Ok(())
    }
    fn restore_normal(&self, id: u64) -> Result<(), InfraError> {
        if let Some(s) = self.windows.lock().unwrap().get_mut(&id) {
            (s.maximized, s.minimized) = (false, false);
        }
        Ok(())
    }
    fn set_maximized(&self, id: u64) -> Result<(), InfraError> {
        if let Some(s) = self.windows.lock().unwrap().get_mut(&id) {
            s.maximized = true;
        }
        Ok(())
    }
    fn set_minimized(&self, id: u64) -> Result<(), InfraError> {
        if let Some(s) = self.windows.lock().unwrap().get_mut(&id) {
            s.minimized = true;
        }
        Ok(())
    }
    fn send_zoom_steps(&self, _: u64, _: i32) -> Result<(), InfraError> {
        Ok(())
    }
}

fn sample_fit_params(enabled: bool) -> MobileViewportFitParams {
    MobileViewportFitParams {
        enabled,
        canvas_width_pt: 430,
        canvas_height_pt: 932,
        device_pixel_ratio_x100: 100,
        is_tablet: false,
        font_zoom_delta: 0,
        force_restore_all: false,
    }
}

#[test]
fn p0_7_8_9_viewport_controller_grace_poller_handoff_and_startup_self_heal() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger_path = dir.path().join("viewport_ledger.json");
    let orig = WindowRect::new(100, 80, 1440, 900);
    let backend = FakeFitBackend::with_window(1, orig);

    let ctrl = HostViewportFitController::with_backend_and_options(
        backend.clone(),
        OwnerKind::UserWorker,
        ledger_path.clone(),
        Duration::from_millis(20),
    );
    let fit_ack = ctrl.apply(sample_fit_params(true))?;
    assert!(fit_ack.active);
    assert_eq!(backend.rect(1).width, 430);

    let disc = ctrl.on_session_disconnected(false, Some(80))?;
    assert!(matches!(disc, DisconnectOutcome::Scheduled { .. }));
    assert_eq!(backend.rect(1).width, 430);

    let wait_until = Instant::now() + Duration::from_secs(2);
    while backend.rect(1) != orig && Instant::now() < wait_until {
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(backend.rect(1), orig);
    assert!(ctrl.apply(sample_fit_params(true))?.active);
    assert!(matches!(
        ctrl.on_session_disconnected(false, Some(500))?,
        DisconnectOutcome::Scheduled { .. }
    ));
    ctrl.on_session_reconnected()?;
    thread::sleep(Duration::from_millis(80));
    assert_eq!(backend.rect(1).width, 430);
    assert!(matches!(
        ctrl.on_session_disconnected(true, None)?,
        DisconnectOutcome::RestoredNow(_)
    ));
    assert_eq!(backend.rect(1), orig);

    assert!(ctrl.apply(sample_fit_params(true))?.active);
    assert_eq!(ctrl.active_record_count(), 1);
    assert_eq!(
        ctrl.begin_service_handoff(OwnerKind::HostService, Some(10_000))?,
        Some(ledger_path.clone())
    );
    assert_eq!(
        ctrl.on_session_disconnected(true, None)?,
        DisconnectOutcome::Nothing
    );
    assert_eq!(backend.rect(1).width, 430);

    let service_ctrl = HostViewportFitController::with_backend_and_options(
        backend.clone(),
        OwnerKind::HostService,
        ledger_path.clone(),
        Duration::from_millis(20),
    );
    assert_eq!(service_ctrl.startup_self_heal()?.adopted, 1);
    assert_eq!(backend.rect(1).width, 430);
    drop(ctrl);

    drop(service_ctrl);
    assert!(ledger_path.exists());
    let reboot_ctrl = HostViewportFitController::with_backend_and_options(
        backend.clone(),
        OwnerKind::UserWorker,
        ledger_path.clone(),
        Duration::from_millis(20),
    );
    assert_eq!(reboot_ctrl.startup_self_heal()?.adopted, 0);
    assert_eq!(backend.rect(1), orig);
    assert!(!ledger_path.exists());
    Ok(())
}

#[test]
fn file_guard_blocks_unc_ads_and_win_apps_utf8_never_panics() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ok_file = tmp.path().join("ok.txt");
    std::fs::write(&ok_file, b"ok").expect("write ok");

    let toggle = Arc::new(AtomicBool::new(false));
    let guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![tmp.path().join("vault.toml")],
        allowed_roots: None,
        session_trust: FileSessionTrust::AssistPin,
        allow_assist_file_transfer: true,
    })
    .with_dynamic_assist_toggle(Arc::clone(&toggle));

    assert!(
        guard
            .authorize(&ok_file, FileAccessOperation::ReadDownload)
            .is_err()
    );
    toggle.store(true, Ordering::Release);
    assert!(
        guard
            .authorize(&ok_file, FileAccessOperation::ReadDownload)
            .is_ok()
    );

    #[cfg(windows)]
    {
        use std::path::Path;
        for blocked in [
            r"\\192.0.2.99\share\secret.txt",
            r"\\.\PhysicalDrive0",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\Windows\win.ini",
            r"C:relative.txt",
        ] {
            assert!(
                guard
                    .authorize(Path::new(blocked), FileAccessOperation::ReadDownload)
                    .is_err(),
                "must reject dangerous Windows path: {blocked}"
            );
        }
        let ads_path = format!("{}:evil", tmp.path().join("vault.toml").display());
        assert!(
            guard
                .authorize(Path::new(&ads_path), FileAccessOperation::WriteUpload)
                .is_err(),
            "must reject NTFS ADS bypass"
        );
    }

    assert_eq!(
        ghostdesk_infrastructure::platform::win_apps::infer_windows_english_name(
            "Café",
            Some(r"C:\Apps\Caféxab")
        ),
        None
    );
}

const TEST_CONSOLE_SID: &str = "S-1-5-21-111-222-333-1001";

fn test_console_dirs(profile: Option<PathBuf>) -> ActiveConsoleUserDirs {
    ActiveConsoleUserDirs {
        session_id: Some(1),
        user_sid: Some(TEST_CONSOLE_SID.to_owned()),
        profile,
        desktop: None,
        downloads: None,
        documents: None,
        pictures: None,
        videos: None,
        music: None,
    }
}

#[test]
fn p0_6_console_identity_change_fails_closed_before_io_and_offer() -> TestResult {
    let temp = tempfile::tempdir()?;
    let alice_dir = temp.path().join("alice");
    let bob_dir = temp.path().join("bob");
    let config_dir = temp.path().join("config");
    for dir in [&alice_dir, &bob_dir, &config_dir] {
        fs::create_dir_all(dir)?;
    }
    let alice_doc = alice_dir.join("doc.txt");
    let bob_secret = bob_dir.join("private.txt");
    fs::write(&alice_doc, b"alice")?;
    fs::write(&bob_secret, b"bob")?;

    let live_identity = Arc::new(Mutex::new(Some((1, TEST_CONSOLE_SID.to_owned()))));
    let probe_identity = Arc::clone(&live_identity);
    let probe: ConsoleIdentityProbe = Arc::new(move || {
        probe_identity
            .lock()
            .ok()
            .and_then(|identity| identity.clone())
    });
    let guard = HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: vec![config_dir],
        allowed_roots: Some(vec![alice_dir.clone()]),
        session_trust: FileSessionTrust::TrustedOwner,
        allow_assist_file_transfer: true,
    })
    .with_console_identity_binding(1, TEST_CONSOLE_SID)
    .with_console_identity_probe(probe);

    *live_identity.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((1, TEST_CONSOLE_SID.to_ascii_lowercase()));
    assert!(guard.verify_console_identity().is_ok());
    assert!(guard.check_list_roots_permitted().is_ok());
    assert!(
        guard
            .authorize(&alice_dir, FileAccessOperation::ListDir)
            .is_ok()
    );
    assert!(
        guard
            .authorize(&alice_doc, FileAccessOperation::ReadDownload)
            .is_ok()
    );
    assert!(
        guard
            .authorize(&alice_dir.join("new.bin"), FileAccessOperation::WriteUpload)
            .is_ok()
    );
    assert_eq!(
        guard.replace_clipboard_offered_files(std::slice::from_ref(&bob_secret)),
        vec![fs::canonicalize(&bob_secret)?]
    );
    assert!(
        guard
            .authorize(&bob_secret, FileAccessOperation::ReadDownload)
            .is_ok()
    );

    let missing_relative = PathBuf::from("__ghostdesk_identity_missing_parent__/child.bin");
    assert!(!missing_relative.exists());
    for mismatched in [
        None,
        Some((1, "S-1-5-21-111-222-333-1002".to_owned())),
        Some((2, TEST_CONSOLE_SID.to_owned())),
    ] {
        *live_identity.lock().unwrap_or_else(|e| e.into_inner()) = mismatched;
        let results = [
            guard.check_list_roots_permitted(),
            guard
                .authorize(&alice_dir, FileAccessOperation::ListDir)
                .map(|_| ()),
            guard
                .authorize(&bob_secret, FileAccessOperation::ReadDownload)
                .map(|_| ()),
            guard
                .authorize(&missing_relative, FileAccessOperation::WriteUpload)
                .map(|_| ()),
        ];
        for result in results {
            let err = result.expect_err("identity drift must reject all file operations");
            assert!(
                HostFileAccessGuard::is_identity_mismatch_error(&err),
                "should return an identity error instead of touching the filesystem or offers: {err}"
            );
        }
        assert!(
            guard
                .replace_clipboard_offered_files(std::slice::from_ref(&bob_secret))
                .is_empty(),
            "must not register new offers when identity is invalid"
        );
        assert!(!guard.is_offered_clipboard_file(&bob_secret));
        let err = guard
            .check_list_roots_permitted()
            .expect_err("invalid identity must reject root enumeration");
        let user_message = HostFileAccessGuard::format_error_for_user(&err);
        assert!(user_message.contains("Reconnect the session"));
        assert!(!user_message.contains("file_access_identity"));
        assert!(!user_message.contains("S-1-"));
    }
    *live_identity.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((1, TEST_CONSOLE_SID.to_owned()));
    assert!(!guard.is_offered_clipboard_file(&bob_secret));
    Ok(())
}

#[test]
fn p0_6_system_service_roots_validate_profile_and_public() -> TestResult {
    let temp = tempfile::tempdir()?;
    let config_dir = temp.path().join("config");
    let profile = temp.path().join("users/alice");
    let public = temp.path().join("Public");
    let systemprofile = temp.path().join("systemprofile");
    for dir in [&config_dir, &profile, &public, &systemprofile] {
        fs::create_dir_all(dir)?;
    }
    let regular_file = temp.path().join("not-a-dir");
    fs::write(&regular_file, b"file")?;
    let missing = temp.path().join("missing");
    let traversal = public.join("..").join("alice");
    #[cfg(windows)]
    let filesystem_root = PathBuf::from(r"C:\");
    #[cfg(not(windows))]
    let filesystem_root = PathBuf::from("/");
    let canonical_profile = fs::canonicalize(&profile)?;
    let canonical_public = fs::canonicalize(&public)?;

    let invalid_candidates = vec![
        PathBuf::new(),
        missing.clone(),
        regular_file.clone(),
        config_dir.clone(),
        systemprofile.clone(),
        traversal,
        filesystem_root.clone(),
    ];
    for invalid_public in invalid_candidates.iter().cloned() {
        let guard = HostFileAccessGuard::for_system_service_with_snapshot(
            &config_dir,
            FileSessionTrust::TrustedOwner,
            true,
            Some(test_console_dirs(Some(profile.clone()))),
            Some(invalid_public),
        );
        assert_eq!(
            guard.allowed_roots().unwrap_or(&[]),
            std::slice::from_ref(&canonical_profile),
            "invalid PUBLIC path must not enter allowed roots"
        );
    }
    for invalid_profile in invalid_candidates {
        let guard = HostFileAccessGuard::for_system_service_with_snapshot(
            &config_dir,
            FileSessionTrust::TrustedOwner,
            true,
            Some(test_console_dirs(Some(invalid_profile))),
            Some(public.clone()),
        );
        assert!(
            guard.allowed_roots().is_some_and(|roots| roots.is_empty()),
            "PUBLIC must not be allowed when Profile is invalid"
        );
        assert!(guard.check_list_roots_permitted().is_err());
    }

    #[cfg(windows)]
    for invalid in [
        PathBuf::from(r"\\192.0.2.99\share\public"),
        PathBuf::from(r"\\?\C:\"),
    ] {
        let guard = HostFileAccessGuard::for_system_service_with_snapshot(
            &config_dir,
            FileSessionTrust::TrustedOwner,
            true,
            Some(test_console_dirs(Some(profile.clone()))),
            Some(invalid),
        );
        assert_eq!(
            guard.allowed_roots().unwrap_or(&[]),
            std::slice::from_ref(&canonical_profile),
            "UNC and verbatim drive roots must not enter allowed roots"
        );
    }

    let valid_guard = HostFileAccessGuard::for_system_service_with_snapshot(
        &config_dir,
        FileSessionTrust::TrustedOwner,
        true,
        Some(test_console_dirs(Some(profile))),
        Some(public),
    )
    .with_console_identity_probe(Arc::new(|| Some((1, TEST_CONSOLE_SID.to_owned()))));
    assert!(valid_guard.check_list_roots_permitted().is_ok());
    assert_eq!(
        valid_guard.allowed_roots().unwrap_or(&[]),
        &[canonical_profile, canonical_public]
    );
    Ok(())
}

#[test]
fn p0_6_system_service_without_user_never_uses_config_downloads_as_root() -> TestResult {
    let temp = tempfile::tempdir()?;
    let config_dir = temp.path().join("config");
    let downloads = config_dir.join("downloads");
    fs::create_dir_all(&downloads)?;
    fs::write(downloads.join("safe.txt"), b"safe")?;
    let guard = HostFileAccessGuard::for_system_service_with_snapshot(
        &config_dir,
        FileSessionTrust::TrustedOwner,
        true,
        None,
        Some(downloads.clone()),
    )
    .with_config_download_exception(&config_dir, &downloads);

    assert!(guard.allowed_roots().is_some_and(|roots| roots.is_empty()));
    assert!(guard.check_list_roots_permitted().is_err());
    assert!(
        guard
            .authorize(&downloads, FileAccessOperation::ListDir)
            .is_err()
    );
    assert!(
        guard
            .authorize(
                &downloads.join("safe.txt"),
                FileAccessOperation::ReadDownload
            )
            .is_err()
    );
    Ok(())
}
