//! @author kongweiguang

use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use ghostdesk_host::fs_browser::{
    create_directory_with_guard_blocking, list_directory_with_guard_blocking,
    list_roots_with_guard_blocking,
};
use ghostdesk_infrastructure::{
    ActiveConsoleUserDirs, ConsoleIdentityProbe, FileSessionTrust, HostFileAccessGuard,
    HostFileAccessPolicy, canonical_compare_key,
};
use ghostdesk_protocol::{FileBrowserFrame, RemoteFsEntry, RemoteFsEntryKind};

const TEST_SID: &str = "S-1-5-21-111-222-333-1001";
type TestResult = Result<(), Box<dyn Error>>;

fn console_dirs(profile: PathBuf) -> ActiveConsoleUserDirs {
    ActiveConsoleUserDirs {
        session_id: Some(1),
        user_sid: Some(TEST_SID.to_owned()),
        profile: Some(profile),
        desktop: None,
        downloads: None,
        documents: None,
        pictures: None,
        videos: None,
        music: None,
    }
}

fn fixed_identity_probe() -> ConsoleIdentityProbe {
    Arc::new(|| Some((1, TEST_SID.to_owned())))
}

fn restricted_guard(
    allowed_roots: Vec<PathBuf>,
    user_dirs: ActiveConsoleUserDirs,
) -> HostFileAccessGuard {
    HostFileAccessGuard::with_policy(HostFileAccessPolicy {
        forbidden_roots: Vec::new(),
        allowed_roots: Some(allowed_roots),
        session_trust: FileSessionTrust::TrustedOwner,
        allow_assist_file_transfer: true,
    })
    .with_system_user_dirs(user_dirs)
    .with_console_identity_probe(fixed_identity_probe())
}

fn into_listing(frame: FileBrowserFrame) -> (Vec<RemoteFsEntry>, Option<String>) {
    match frame {
        FileBrowserFrame::DirListing { entries, error, .. } => (entries, error),
        other => panic!("expected DirListing, got {other:?}"),
    }
}

#[test]
fn service_roots_fall_back_to_authorized_profile_and_public() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    let public = temp.path().join("Public");
    let outside = temp.path().join("redirected");
    fs::create_dir_all(&profile)?;
    fs::create_dir_all(&public)?;
    let outside_dirs: Vec<_> = [
        "Desktop",
        "Documents",
        "Downloads",
        "Pictures",
        "Videos",
        "Music",
    ]
    .into_iter()
    .map(|name| outside.join(name))
    .collect();
    for dir in &outside_dirs {
        fs::create_dir_all(dir)?;
    }

    let mut user_dirs = console_dirs(profile.clone());
    user_dirs.desktop = Some(outside_dirs[0].clone());
    user_dirs.documents = Some(outside_dirs[1].clone());
    user_dirs.downloads = Some(outside_dirs[2].clone());
    user_dirs.pictures = Some(outside_dirs[3].clone());
    user_dirs.videos = Some(outside_dirs[4].clone());
    user_dirs.music = Some(outside_dirs[5].clone());

    let canonical_profile = fs::canonicalize(&profile)?;
    let canonical_public = fs::canonicalize(&public)?;
    #[cfg(windows)]
    let allowed = vec![
        canonical_profile.clone(),
        canonical_public.clone(),
        canonical_profile.clone(),
        PathBuf::from(canonical_profile.to_string_lossy().to_uppercase()),
    ];
    #[cfg(not(windows))]
    let allowed = vec![
        canonical_profile.clone(),
        canonical_public.clone(),
        canonical_profile.clone(),
    ];
    let guard = restricted_guard(allowed, user_dirs);
    let (entries, error) = into_listing(list_roots_with_guard_blocking(Some(&guard)));

    assert_eq!(error, None);
    assert_eq!(
        entries.len(),
        2,
        "should deduplicate case-insensitively by canonical path"
    );
    assert_eq!(entries[0].name, "Home");
    assert_eq!(entries[1].name, "Public");
    assert_eq!(
        canonical_compare_key(Path::new(&entries[0].path)),
        canonical_compare_key(&canonical_profile)
    );
    assert_eq!(
        canonical_compare_key(Path::new(&entries[1].path)),
        canonical_compare_key(&canonical_public)
    );
    assert!(
        entries.iter().all(|entry| {
            entry.kind == RemoteFsEntryKind::Directory && !entry.path.starts_with(r"\\?\")
        }),
        "service mode must not return drive letters or Windows extended prefixes: {entries:?}"
    );
    Ok(())
}

#[test]
fn service_roots_recognize_profile_through_dot_path_alias() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    fs::create_dir_all(&profile)?;
    let raw_profile = profile.join(".");
    let canonical_profile = fs::canonicalize(&profile)?;
    let guard = restricted_guard(vec![canonical_profile.clone()], console_dirs(raw_profile));

    let (entries, error) = into_listing(list_roots_with_guard_blocking(Some(&guard)));
    assert_eq!(error, None);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "Home");
    assert_eq!(
        canonical_compare_key(Path::new(&entries[0].path)),
        canonical_compare_key(&canonical_profile)
    );
    Ok(())
}

#[test]
fn service_roots_use_only_real_known_folder_snapshot_fields() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    let pictures = profile.join("Pictures");
    let videos = profile.join("Videos");
    let unreported_music = profile.join("Music");
    for dir in [&profile, &pictures, &videos, &unreported_music] {
        fs::create_dir_all(dir)?;
    }
    let mut user_dirs = console_dirs(profile.clone());
    user_dirs.pictures = Some(pictures);
    user_dirs.videos = Some(videos);
    user_dirs.music = None;
    let guard = restricted_guard(vec![fs::canonicalize(&profile)?], user_dirs);

    let (entries, error) = into_listing(list_roots_with_guard_blocking(Some(&guard)));
    assert_eq!(error, None);
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["Pictures", "Videos", "Home"]);
    assert!(!names.contains(&"Music"));
    assert!(entries.iter().all(|entry| !entry.path.starts_with(r"\\?\")));
    Ok(())
}

#[test]
fn service_roots_missing_everything_returns_error_without_creating_dirs() -> TestResult {
    let temp = tempfile::tempdir()?;
    let missing_profile = temp.path().join("missing-profile");
    let missing_public = temp.path().join("missing-public");
    let missing_downloads = missing_profile.join("Downloads");
    let mut user_dirs = console_dirs(missing_profile.clone());
    user_dirs.downloads = Some(missing_downloads.clone());
    let guard = restricted_guard(
        vec![missing_profile.clone(), missing_public.clone()],
        user_dirs,
    );

    let (entries, error) = into_listing(list_roots_with_guard_blocking(Some(&guard)));
    assert!(entries.is_empty());
    assert!(error.is_some_and(|message| message.contains("authorized root directory")));
    assert!(!missing_profile.exists());
    assert!(!missing_public.exists());
    assert!(!missing_downloads.exists());
    Ok(())
}

#[test]
fn service_roots_identity_change_mid_enumeration_aborts_entire_listing() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    let desktop = profile.join("Desktop");
    let documents = profile.join("Documents");
    for dir in [&profile, &desktop, &documents] {
        fs::create_dir_all(dir)?;
    }
    let mut user_dirs = console_dirs(profile.clone());
    user_dirs.desktop = Some(desktop);
    user_dirs.documents = Some(documents);

    let calls = Arc::new(AtomicUsize::new(0));
    let probe_calls = Arc::clone(&calls);
    let probe: ConsoleIdentityProbe = Arc::new(move || {
        let call = probe_calls.fetch_add(1, Ordering::SeqCst) + 1;
        (call < 4).then(|| (1, TEST_SID.to_owned()))
    });
    let guard = restricted_guard(vec![fs::canonicalize(&profile)?], user_dirs)
        .with_console_identity_probe(probe);
    let (entries, error) = into_listing(list_roots_with_guard_blocking(Some(&guard)));

    assert!(
        entries.is_empty(),
        "must not return partial entries from the previous user: {entries:?}"
    );
    let message = error.expect("identity drift must return an error");
    assert!(message.contains("user switched or signed out"));
    assert!(!message.contains("file_access_identity"));
    assert!(!message.contains("S-1-"));
    assert!(calls.load(Ordering::SeqCst) >= 4);
    Ok(())
}

#[test]
fn create_directory_verifies_identity_before_parent_io() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    fs::create_dir_all(&profile)?;
    let missing_parent = profile.join("missing");
    let probe: ConsoleIdentityProbe = Arc::new(|| None);
    let guard = restricted_guard(vec![fs::canonicalize(&profile)?], console_dirs(profile))
        .with_console_identity_probe(probe);

    let frame = create_directory_with_guard_blocking(
        &missing_parent.to_string_lossy(),
        "child",
        Some(&guard),
    );
    match frame {
        FileBrowserFrame::OpResult { ok, error, .. } => {
            assert!(!ok);
            let message = error.expect("invalidated identity must return an error");
            assert!(message.contains("user switched or signed out"));
            assert!(!message.contains("The target parent directory does not exist"));
            assert!(!message.contains("file_access_identity"));
        }
        other => panic!("expected OpResult, got {other:?}"),
    }
    assert!(!missing_parent.exists());
    Ok(())
}

#[test]
fn ordinary_empty_directory_remains_empty_success() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    let empty = profile.join("empty");
    fs::create_dir_all(&empty)?;
    let guard = restricted_guard(vec![fs::canonicalize(&profile)?], console_dirs(profile));

    let (entries, error) = into_listing(list_directory_with_guard_blocking(
        &empty.to_string_lossy(),
        Some(&guard),
    ));
    assert!(entries.is_empty());
    assert_eq!(error, None);
    Ok(())
}

#[cfg(windows)]
#[test]
fn service_roots_never_enumerate_misconfigured_drive_roots() -> TestResult {
    let temp = tempfile::tempdir()?;
    let profile = temp.path().join("profile");
    fs::create_dir_all(&profile)?;
    let canonical_profile = fs::canonicalize(&profile)?;
    let guard = restricted_guard(
        vec![
            canonical_profile.clone(),
            PathBuf::from(r"C:\"),
            PathBuf::from(r"D:\"),
        ],
        console_dirs(profile),
    );

    let (entries, error) = into_listing(list_roots_with_guard_blocking(Some(&guard)));
    assert_eq!(error, None);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        canonical_compare_key(Path::new(&entries[0].path)),
        canonical_compare_key(&canonical_profile)
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry.kind != RemoteFsEntryKind::Drive)
    );
    Ok(())
}
