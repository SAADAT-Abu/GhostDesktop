//! @author kongweiguang

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError, SECURITY_RESOURCE_PRIVACY_SCREEN, SecurityCommandTicket,
    clear_security_resource_ownership,
    ports::system::{HostPlatformCapabilities, HostPowerControlPort, RemotePowerAction},
    register_security_command, security_resource_has_owner, security_resource_owned_by,
    security_resource_recovery_pending_for_owner,
};
use ghostdesk_desktop::{
    host_control::HostPowerSessionGuard,
    host_file_transfer_io::resolve_upload_target_path,
    host_fs_browser::{create_directory_blocking, list_directory_blocking, list_roots_blocking},
    win_cursor_lock::new_pointer_lock_handle,
    win_key_hook::{
        HookPhysicalModifiers, build_hook_modifiers, build_non_modifier_release_events,
        classify_system_hook_key, register_session_keyboard_hook, resolve_intercepted_hook_events,
    },
    win_window_ops::scale_mini_window_size_for_dpi,
};
use ghostdesk_domain::{PrivacyScreenMode, SessionId};
use ghostdesk_protocol::{
    FileBrowserFrame, KeyState, ModifierFlags, ReliableInputEvent, RemoteFsEntryKind,
};
use tempfile::TempDir;

static PRIVACY_GUARD_TEST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default)]
struct RecordingPowerPort {
    unlock_input_calls: AtomicUsize,
    privacy_mode_calls: Mutex<Vec<PrivacyScreenMode>>,
    mute_calls: Mutex<Vec<bool>>,
    restore_audio_calls: AtomicUsize,
    restore_display_calls: AtomicUsize,
}

impl HostPowerControlPort for RecordingPowerPort {
    fn capabilities(&self) -> HostPlatformCapabilities {
        HostPlatformCapabilities::default()
    }

    fn execute_power_action(&self, _action: RemotePowerAction) -> Result<(), AppError> {
        Ok(())
    }

    fn set_privacy_screen(&self, _enabled: bool) -> Result<(), AppError> {
        Ok(())
    }

    fn set_privacy_mode(&self, mode: PrivacyScreenMode) -> Result<(), AppError> {
        self.privacy_mode_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(mode);
        Ok(())
    }

    fn set_input_locked(&self, locked: bool) -> Result<(), AppError> {
        if !locked {
            self.unlock_input_calls.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn set_host_audio_muted(&self, muted: bool) -> Result<(), AppError> {
        self.mute_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(muted);
        Ok(())
    }

    fn restore_host_audio_state(&self) -> Result<(), AppError> {
        self.restore_audio_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn restore_display_settings(&self) -> Result<(), AppError> {
        self.restore_display_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn classify_system_hook_key_intercepts_os_combos_and_preserves_local_shortcuts() {
    assert_eq!(
        classify_system_hook_key(0x5B, false, false, false),
        Some(0xE3)
    ); // LWin
    assert_eq!(
        classify_system_hook_key(0x5C, false, false, false),
        Some(0xE7)
    ); // RWin
    assert_eq!(
        classify_system_hook_key(0x09, false, true, false),
        Some(0x2B)
    ); // Alt+Tab
    assert_eq!(
        classify_system_hook_key(0x09, false, true, true),
        Some(0x2B)
    ); // Alt+Shift+Tab
    assert_eq!(
        classify_system_hook_key(0x1B, false, true, false),
        Some(0x29)
    ); // Alt+Esc
    assert_eq!(
        classify_system_hook_key(0x1B, true, false, false),
        Some(0x29)
    ); // Ctrl+Esc
    assert_eq!(
        classify_system_hook_key(0x1B, true, false, true),
        Some(0x29)
    ); // Ctrl+Shift+Esc
    assert_eq!(
        classify_system_hook_key(0x73, false, true, false),
        Some(0x3D)
    ); // Alt+F4
    assert_eq!(
        classify_system_hook_key(0x2C, false, false, false),
        Some(0x46)
    ); // PrintScreen

    let local_reserved = [
        0x46, // F
        0x7A, // F11
        0x0D, // Enter
        0x54, // T
        0x13, // Pause
        0x4D, // M
        0x47, // G
        0x48, // H
        0x25, // Left
        0x27, // Right
        0x55, // U
        0x23, // End
        0x2E, // Delete
        0x08, // Backspace
        0xDB, // [
        0xDD, // ]
    ];
    for vk in local_reserved {
        assert!(ghostdesk_desktop::win_key_hook::is_local_reserved_ctrl_alt_vk(vk));
        assert_eq!(
            classify_system_hook_key(vk, true, true, false),
            None,
            "Ctrl+Alt+0x{vk:02X} must pass through to GhostDesk local shortcuts"
        );
    }

    assert_eq!(classify_system_hook_key(0x09, false, false, false), None); // plain Tab
    assert_eq!(classify_system_hook_key(0x1B, false, false, false), None); // plain Esc
    assert_eq!(classify_system_hook_key(0x73, false, false, false), None); // plain F4
    assert_eq!(classify_system_hook_key(0x43, true, false, false), None); // Ctrl+C
    assert_eq!(classify_system_hook_key(0x41, false, true, false), None); // Alt+A
}

#[test]
fn hook_and_pointer_lock_handles_lifecycle_is_safe() {
    let hook = register_session_keyboard_hook(SessionId::new(), Arc::new(|_| {}));
    hook.update_state(true, true);
    hook.update_state(false, true);
    drop(hook);

    let lock = new_pointer_lock_handle();
    lock.set_active(false);
    drop(lock);
}

#[test]
fn host_fs_browser_rejects_traversal_and_lists_sorted_entries() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path();

    let traversal_list = list_directory_blocking(&format!("{}\\..\\secret", root.display()));
    match traversal_list {
        FileBrowserFrame::DirListing { entries, error, .. } => {
            assert!(entries.is_empty());
            assert!(
                error.is_some(),
                "directory listing containing `..` must return a clear error"
            );
        }
        other => panic!("expected DirListing error frame, got {other:?}"),
    }

    for bad_name in ["..", "../escape", "sub/dir", "CON", "evil:ads", "trail."] {
        match create_directory_blocking(&root.to_string_lossy(), bad_name) {
            FileBrowserFrame::OpResult { ok, error, .. } => {
                assert!(
                    !ok && error.is_some(),
                    "invalid directory name {bad_name} must be rejected"
                );
            }
            other => panic!("expected OpResult rejection frame, got {other:?}"),
        }
    }

    match create_directory_blocking(&root.to_string_lossy(), "zeta_dir") {
        FileBrowserFrame::OpResult { ok, error, .. } => {
            assert!(
                ok && error.is_none(),
                "creating a valid directory name should succeed"
            );
        }
        other => panic!("expected OpResult success frame, got {other:?}"),
    }
    std::fs::create_dir(root.join("AlphaDir")).expect("mkdir alpha");
    std::fs::write(root.join("b.txt"), b"hello").expect("write b");
    std::fs::write(root.join("a.txt"), b"hi").expect("write a");

    match list_directory_blocking(&root.to_string_lossy()) {
        FileBrowserFrame::DirListing { entries, error, .. } => {
            assert!(error.is_none());
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["AlphaDir", "zeta_dir", "a.txt", "b.txt"]);
            assert_eq!(entries[0].kind, RemoteFsEntryKind::Directory);
            assert_eq!(entries[1].kind, RemoteFsEntryKind::Directory);
            assert_eq!(entries[2].kind, RemoteFsEntryKind::File);
            assert_eq!(entries[2].size_bytes, 2);
            assert_eq!(entries[3].size_bytes, 5);
        }
        other => panic!("expected DirListing success frame, got {other:?}"),
    }

    match list_roots_blocking() {
        FileBrowserFrame::DirListing { entries, error, .. } => {
            assert!(error.is_none());
            assert!(
                !entries.is_empty(),
                "list_roots_blocking should return available root directories"
            );
        }
        other => panic!("expected DirListing root list, got {other:?}"),
    }
}

#[test]
fn host_power_session_guard_restores_only_dirty_flags_and_respects_audio_policy() {
    let _serial = PRIVACY_GUARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let port_clean = Arc::new(RecordingPowerPort::default());
    let guard_clean =
        HostPowerSessionGuard::new(Arc::clone(&port_clean) as Arc<dyn HostPowerControlPort>);
    assert!(!guard_clean.has_pending_restore());
    guard_clean.restore_safe_defaults();
    assert_eq!(port_clean.unlock_input_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port_clean.restore_audio_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port_clean.restore_display_calls.load(Ordering::SeqCst), 0);
    assert!(
        port_clean
            .privacy_mode_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    );

    let port_dirty = Arc::new(RecordingPowerPort::default());
    let guard_dirty =
        HostPowerSessionGuard::new(Arc::clone(&port_dirty) as Arc<dyn HostPowerControlPort>);
    guard_dirty.mark_privacy_screen(true);
    guard_dirty.mark_input_locked(true);
    guard_dirty.mark_host_muted(true);
    guard_dirty.mark_display_mode_modified(true);
    assert!(guard_dirty.has_pending_restore());

    guard_dirty.restore_safe_defaults();
    guard_dirty.restore_safe_defaults();
    assert!(!guard_dirty.has_pending_restore());
    assert_eq!(port_dirty.unlock_input_calls.load(Ordering::SeqCst), 1);
    assert_eq!(port_dirty.restore_audio_calls.load(Ordering::SeqCst), 1);
    assert_eq!(port_dirty.restore_display_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *port_dirty
            .privacy_mode_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner()),
        vec![PrivacyScreenMode::Off]
    );
    assert!(
        port_dirty
            .mute_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty(),
        "restoring host audio must call restore_host_audio_state instead of hardcoding set_host_audio_muted(false)"
    );

    let port_keep_mute = Arc::new(RecordingPowerPort::default());
    let guard_keep =
        HostPowerSessionGuard::new(Arc::clone(&port_keep_mute) as Arc<dyn HostPowerControlPort>);
    guard_keep.mark_host_muted(true);
    guard_keep.set_restore_host_audio_on_disconnect(false);
    assert!(!guard_keep.has_pending_restore());
    guard_keep.restore_safe_defaults();
    assert_eq!(port_keep_mute.restore_audio_calls.load(Ordering::SeqCst), 0);

    let port_restore_now = Arc::new(RecordingPowerPort::default());
    let guard_restore_now =
        HostPowerSessionGuard::new(Arc::clone(&port_restore_now) as Arc<dyn HostPowerControlPort>);
    guard_restore_now.mark_display_mode_modified(true);
    assert!(guard_restore_now.has_pending_restore());
    guard_restore_now
        .restore_display_settings_now()
        .expect("restore_display_settings_now should succeed");
    assert_eq!(
        port_restore_now
            .restore_display_calls
            .load(Ordering::SeqCst),
        1
    );
    assert!(
        !guard_restore_now.has_pending_restore(),
        "immediately restoring display settings should clear the display_mode_modified dirty flag"
    );
    guard_restore_now.restore_safe_defaults();
    assert_eq!(
        port_restore_now
            .restore_display_calls
            .load(Ordering::SeqCst),
        1,
        "subsequent disconnect cleanup must not redundantly restore already-restored display settings"
    );
}

#[test]
fn win_key_hook_builds_release_events_for_held_non_modifier_keys_only() {
    let held = [
        (0x5B, 0xE3), // LWin (modifier -> filtered)
        (0x5C, 0xE7), // RWin (modifier -> filtered)
        (0x09, 0x2B), // Tab
        (0x1B, 0x29), // Esc
        (0x73, 0x3D), // F4
        (0x2C, 0x46), // PrintScreen
    ];
    let events = build_non_modifier_release_events(&held);
    let expected: Vec<ReliableInputEvent> = [0x2B, 0x29, 0x3D, 0x46]
        .into_iter()
        .map(|hid| ReliableInputEvent::Key {
            scancode: 0,
            hid_usage: Some(hid),
            state: KeyState::Released,
            modifiers: ModifierFlags::default(),
        })
        .collect();
    assert_eq!(events, expected);
}

#[test]
fn resolve_upload_target_path_respects_explicit_dir_and_blocks_traversal() {
    let temp = TempDir::new().expect("temp dir");
    let default_dir = temp.path().join("default");
    let custom_dir = temp.path().join("custom_target");
    std::fs::create_dir_all(&default_dir).expect("mkdir default");
    std::fs::create_dir_all(&custom_dir).expect("mkdir custom");

    let (dir, file) =
        resolve_upload_target_path(&custom_dir.to_string_lossy(), "report.pdf", &default_dir)
            .expect("explicit target dir");
    assert_eq!(dir, custom_dir);
    assert_eq!(file, custom_dir.join("report.pdf"));

    let (fallback_dir, fallback_file) =
        resolve_upload_target_path("/incoming/report.pdf", "report.pdf", &default_dir)
            .expect("legacy incoming fallback");
    assert_eq!(fallback_dir, default_dir);
    assert_eq!(fallback_file, default_dir.join("report.pdf"));

    assert!(
        resolve_upload_target_path("../escape/report.pdf", "report.pdf", &default_dir).is_err(),
        "upload path containing `..` must be rejected"
    );
}

#[test]
fn stale_owner_disconnect_guard_does_not_release_new_owner_privacy_screen() {
    let _serial = PRIVACY_GUARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let owner_a = "wave3a-guard-takeover-a";
    let owner_b = "wave3a-guard-takeover-b";
    let credential_b = register_security_command(
        owner_b,
        SECURITY_RESOURCE_PRIVACY_SCREEN,
        Duration::from_secs(5),
    );
    let ticket_b = SecurityCommandTicket::effect(&credential_b);
    ticket_b
        .check()
        .expect("new owner credential ticket should be valid");
    ticket_b.record_outcome(true);
    credential_b.mark_finished();
    assert!(security_resource_owned_by(
        owner_b,
        SECURITY_RESOURCE_PRIVACY_SCREEN
    ));

    let port = Arc::new(RecordingPowerPort::default());
    let guard_a = HostPowerSessionGuard::new(Arc::clone(&port) as Arc<dyn HostPowerControlPort>)
        .with_input_lock_owner(owner_a);
    guard_a.mark_privacy_screen(true);
    guard_a.restore_for_disconnect(true);
    assert!(
        port.privacy_mode_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty(),
        "old owner disconnect must not send Off to a privacy screen already taken over by a new session"
    );
    assert!(security_resource_owned_by(
        owner_b,
        SECURITY_RESOURCE_PRIVACY_SCREEN
    ));
    clear_security_resource_ownership(owner_b, SECURITY_RESOURCE_PRIVACY_SCREEN);
}

#[test]
fn uncommitted_new_owner_does_not_block_stale_owner_disconnect_privacy_release() {
    let _serial = PRIVACY_GUARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let owner_a = "wave3a-guard-uncommitted-a";
    let owner_b = "wave3a-guard-uncommitted-b";
    let credential_a = register_security_command(
        owner_a,
        SECURITY_RESOURCE_PRIVACY_SCREEN,
        Duration::from_secs(5),
    );
    let ticket_a = SecurityCommandTicket::effect(&credential_a);
    ticket_a.record_outcome(true);
    credential_a.mark_finished();

    let credential_b = register_security_command(
        owner_b,
        SECURITY_RESOURCE_PRIVACY_SCREEN,
        Duration::from_secs(5),
    );
    let port = Arc::new(RecordingPowerPort::default());
    let guard_a = HostPowerSessionGuard::new(Arc::clone(&port) as Arc<dyn HostPowerControlPort>)
        .with_input_lock_owner(owner_a);
    guard_a.mark_privacy_screen(true);
    guard_a.restore_for_disconnect(true);
    assert_eq!(
        *port
            .privacy_mode_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner()),
        vec![PrivacyScreenMode::Off],
        "uncommitted new owner must not block old owner disconnect from sending Off to release the screen"
    );
    let _ = credential_b.cancel("B cancelled after registration without committing");
    credential_b.mark_finished();
    assert!(!security_resource_has_owner(
        SECURITY_RESOURCE_PRIVACY_SCREEN
    ));
    assert!(!security_resource_recovery_pending_for_owner(
        owner_a,
        SECURITY_RESOURCE_PRIVACY_SCREEN
    ));
    assert!(!security_resource_recovery_pending_for_owner(
        owner_b,
        SECURITY_RESOURCE_PRIVACY_SCREEN
    ));
}

#[path = "suites/wave3a_key_hook_cases.rs"]
mod wave3a_key_hook_cases;
