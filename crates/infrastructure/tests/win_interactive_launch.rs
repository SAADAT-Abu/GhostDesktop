//! @author kongweiguang

#[cfg(windows)]
use std::time::{Duration, Instant};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use ghostdesk_infrastructure::platform::win_user_process::InteractiveUserContext;
use ghostdesk_infrastructure::platform::{
    win_apps::{AppScanDirInputs, decide_app_scan_dirs, decide_user_local_appdata, lnk},
    win_session::{SessionLockState, parse_session_lock_state},
    win_user_process::{self, InteractiveTokenChoice},
};

type TestResult = Result<(), Box<dyn Error>>;

fn build_lnk_with_string_data(
    target: &str,
    working_dir: Option<&str>,
    arguments: Option<&str>,
    unicode: bool,
) -> Vec<u8> {
    let mut flags = 0x2u32;
    if working_dir.is_some() {
        flags |= 0x10;
    }
    if arguments.is_some() {
        flags |= 0x20;
    }
    if unicode {
        flags |= 0x80;
    }
    let mut out = vec![0u8; 0x4C];
    let put = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut out, 0, 0x4C);
    put(&mut out, 0x14, flags);
    let header_size = if unicode { 0x24 } else { 0x1C };
    let mut info = vec![0u8; header_size as usize];
    let vol_off = info.len() as u32;
    info.extend_from_slice(&[16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let base_off = info.len() as u32;
    info.extend_from_slice(target.as_bytes());
    info.push(0);
    let suffix_off = info.len() as u32;
    info.push(0);
    if unicode {
        let push_u16 = |buf: &mut Vec<u8>, s: &str| -> u32 {
            let off = buf.len() as u32;
            s.encode_utf16()
                .chain(std::iter::once(0))
                .for_each(|u| buf.extend_from_slice(&u.to_le_bytes()));
            off
        };
        let (u_base, u_suffix) = (push_u16(&mut info, target), push_u16(&mut info, ""));
        put(&mut info, 28, u_base);
        put(&mut info, 32, u_suffix);
    }
    for (o, v) in [
        (0, info.len() as u32),
        (4, header_size),
        (8, 1),
        (12, vol_off),
        (16, base_off),
        (24, suffix_off),
    ] {
        put(&mut info, o, v);
    }
    out.extend_from_slice(&info);
    let append_string = |buf: &mut Vec<u8>, value: &str| {
        if unicode {
            let units: Vec<u16> = value.encode_utf16().collect();
            buf.extend_from_slice(&(units.len() as u16).to_le_bytes());
            units
                .iter()
                .for_each(|u| buf.extend_from_slice(&u.to_le_bytes()));
        } else {
            buf.extend_from_slice(&(value.len() as u16).to_le_bytes());
            buf.extend_from_slice(value.as_bytes());
        }
    };
    if let Some(dir) = working_dir {
        append_string(&mut out, dir);
    }
    if let Some(args) = arguments {
        append_string(&mut out, args);
    }
    out
}

#[test]
fn session_lock_unknown_is_never_treated_as_unlocked_for_launch() {
    assert_eq!(parse_session_lock_state(1, 0), SessionLockState::Locked);
    assert_eq!(parse_session_lock_state(1, 1), SessionLockState::Unlocked);
    assert_eq!(parse_session_lock_state(0, 0), SessionLockState::Unknown);
    assert_eq!(parse_session_lock_state(0, 1), SessionLockState::Unknown);
    assert_eq!(parse_session_lock_state(1, 2), SessionLockState::Unknown);
    assert_eq!(parse_session_lock_state(1, -1), SessionLockState::Unknown);

    assert!(
        win_user_process::ensure_session_unlocked_for_launch(SessionLockState::Unlocked).is_ok()
    );
    let locked = win_user_process::ensure_session_unlocked_for_launch(SessionLockState::Locked)
        .expect_err("locked session must reject launch");
    assert_eq!(
        locked.kind(),
        win_user_process::UserLaunchErrorKind::DesktopLocked
    );
    let unknown = win_user_process::ensure_session_unlocked_for_launch(SessionLockState::Unknown)
        .expect_err("unknown lock state must reject launch");
    assert_eq!(
        unknown.kind(),
        win_user_process::UserLaunchErrorKind::SessionLockUnknown
    );
}

#[test]
fn token_selection_prefers_linked_limited_and_rejects_identity_drift() {
    let sid = "S-1-5-21-111-222-333-1001";
    assert_eq!(
        win_user_process::choose_interactive_user_token(
            win_user_process::UserElevationType::Full,
            sid,
            Some(sid),
            Some(2),
            2,
            Some(sid),
        ),
        Ok(InteractiveTokenChoice::UseLinkedLimited)
    );
    assert_eq!(
        win_user_process::choose_interactive_user_token(
            win_user_process::UserElevationType::Limited,
            sid,
            None,
            None,
            2,
            None,
        ),
        Ok(InteractiveTokenChoice::UseDirect)
    );
    assert_eq!(
        win_user_process::choose_interactive_user_token(
            win_user_process::UserElevationType::Default,
            sid,
            None,
            None,
            2,
            None,
        ),
        Ok(InteractiveTokenChoice::UseDirect)
    );

    let missing_linked = win_user_process::choose_interactive_user_token(
        win_user_process::UserElevationType::Full,
        sid,
        None,
        None,
        2,
        None,
    )
    .expect_err("elevated token without linked limited token must be rejected");
    assert_eq!(
        missing_linked.kind(),
        win_user_process::UserLaunchErrorKind::ElevationRequired
    );

    let wrong_session = win_user_process::choose_interactive_user_token(
        win_user_process::UserElevationType::Full,
        sid,
        Some(sid),
        Some(9),
        2,
        None,
    )
    .expect_err("linked token session drift must be rejected");
    assert_eq!(
        wrong_session.kind(),
        win_user_process::UserLaunchErrorKind::IdentityMismatch
    );

    let system_sid = win_user_process::choose_interactive_user_token(
        win_user_process::UserElevationType::Default,
        "S-1-5-18",
        None,
        None,
        2,
        None,
    )
    .expect_err("SYSTEM SID must never be launched as a normal interactive user");
    assert_eq!(
        system_sid.kind(),
        win_user_process::UserLaunchErrorKind::UserTokenUnavailable
    );

    let expected_mismatch = win_user_process::choose_interactive_user_token(
        win_user_process::UserElevationType::Limited,
        sid,
        None,
        None,
        2,
        Some("S-1-5-21-111-222-333-1002"),
    )
    .expect_err("mismatched expected SID must be rejected");
    assert_eq!(
        expected_mismatch.kind(),
        win_user_process::UserLaunchErrorKind::IdentityMismatch
    );

    let unknown_elevation = win_user_process::choose_interactive_user_token(
        win_user_process::UserElevationType::Unknown,
        sid,
        None,
        None,
        2,
        None,
    )
    .expect_err("unknown elevation type must fail-closed");
    assert_eq!(
        unknown_elevation.kind(),
        win_user_process::UserLaunchErrorKind::ElevationUnknown
    );

    assert!(win_user_process::is_interactive_user_sid(
        "S-1-12-1-24819283-99182736-11223344-1001"
    ));
    assert!(!win_user_process::is_interactive_user_sid("S-1-5-18"));
}

#[test]
fn user_environment_block_rejects_systemprofile_and_expands_variables() {
    let raw = [
        "USERPROFILE=C:\\Users\\alice\0",
        "APPDATA=C:\\Users\\alice\\AppData\\Roaming\0",
        "LOCALAPPDATA=C:\\Users\\alice\\AppData\\Local\0",
        "TEMP=C:\\Users\\alice\\AppData\\Local\\Temp\0",
        "TMP=C:\\Users\\alice\\AppData\\Local\\Temp\0",
        "USERNAME=alice\0\0",
    ]
    .concat()
    .encode_utf16()
    .collect::<Vec<_>>();
    let env = win_user_process::UserEnvironmentSnapshot::parse_unicode_block(&raw);
    assert_eq!(env.get("userprofile"), Some(r"C:\Users\alice"));
    assert_eq!(
        env.expand_template(r"%USERPROFILE%\AppData\Roaming"),
        r"C:\Users\alice\AppData\Roaming"
    );
    assert_eq!(env.expand_template(r"%UNKNOWN%\x"), r"%UNKNOWN%\x");
    assert!(win_user_process::validate_user_environment(&env).is_ok());

    let bad = win_user_process::UserEnvironmentSnapshot::from_entries(vec![
        (
            "USERPROFILE".to_owned(),
            r"C:\Windows\System32\config\systemprofile".to_owned(),
        ),
        (
            "APPDATA".to_owned(),
            r"C:\Users\alice\AppData\Roaming".to_owned(),
        ),
        (
            "LOCALAPPDATA".to_owned(),
            r"C:\Users\alice\AppData\Local".to_owned(),
        ),
    ]);
    let err =
        win_user_process::validate_user_environment(&bad).expect_err("must reject systemprofile");
    assert_eq!(
        err.kind(),
        win_user_process::UserLaunchErrorKind::UserEnvironmentUnavailable
    );

    let missing_appdata = win_user_process::UserEnvironmentSnapshot::from_entries(vec![
        ("USERPROFILE".to_owned(), r"C:\Users\alice".to_owned()),
        (
            "LOCALAPPDATA".to_owned(),
            r"C:\Users\alice\AppData\Local".to_owned(),
        ),
    ]);
    assert!(win_user_process::validate_user_environment(&missing_appdata).is_err());
}

#[test]
fn working_directory_prefers_shortcut_then_executable_parent_then_profile() -> TestResult {
    let env = win_user_process::UserEnvironmentSnapshot::from_entries(vec![
        ("USERPROFILE".to_owned(), r"C:\Users\alice".to_owned()),
        (
            "APPDATA".to_owned(),
            r"C:\Users\alice\AppData\Roaming".to_owned(),
        ),
        (
            "LOCALAPPDATA".to_owned(),
            r"C:\Users\alice\AppData\Local".to_owned(),
        ),
    ]);
    let temp = tempfile::tempdir()?;
    let live_dir = temp.path().join("Café Project");
    fs::create_dir_all(&live_dir)?;
    let exe = temp.path().join("Demo App").join("demo.exe");
    fs::create_dir_all(exe.parent().ok_or("exe parent")?)?;

    assert_eq!(
        win_user_process::resolve_user_working_directory(Some(&live_dir), &exe, &env)?,
        live_dir
    );
    assert_eq!(
        win_user_process::resolve_user_working_directory(
            Some(Path::new(r"C:\Removed\Old Start In")),
            &exe,
            &env
        )?,
        temp.path().join("Demo App")
    );
    assert_eq!(
        win_user_process::resolve_user_working_directory(
            Some(Path::new("relative dir")),
            &exe,
            &env
        )?,
        temp.path().join("Demo App")
    );
    assert_eq!(
        win_user_process::resolve_user_working_directory(
            Some(Path::new(r"C:\Windows\System32")),
            &exe,
            &env
        )?,
        temp.path().join("Demo App")
    );
    assert_eq!(
        win_user_process::resolve_user_working_directory(
            None,
            Path::new(r"C:\Windows\System32\notepad.exe"),
            &env
        )?,
        PathBuf::from(r"C:\Users\alice")
    );
    let bad_env = win_user_process::UserEnvironmentSnapshot::from_entries(vec![(
        "USERPROFILE".to_owned(),
        r"C:\Windows\System32\config\systemprofile".to_owned(),
    )]);
    assert!(
        win_user_process::resolve_user_working_directory(
            None,
            Path::new(r"C:\Windows\System32\cmd.exe"),
            &bad_env
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn command_line_quoting_and_shell_activation_quote_safely() -> TestResult {
    let args = vec![
        "plain".to_owned(),
        "with space".to_owned(),
        "café arg".to_owned(),
        r#"quote"inside"#.to_owned(),
        r"C:\trailing\slash\".to_owned(),
    ];
    let cmd = ghostdesk_infrastructure::build_worker_command_line(
        Path::new(r"C:\Program Files\My App\app.exe"),
        &args,
    )?;
    assert!(cmd.starts_with(r#""C:\Program Files\My App\app.exe""#));
    assert!(cmd.contains(r#""with space""#));
    assert!(cmd.contains(r#""café arg""#));
    assert!(cmd.contains(r#""quote\"inside""#));

    let fragment = r#""first arg" "C:\Program Files\x.exe" plain"#;
    assert_eq!(
        win_user_process::split_windows_command_line(fragment),
        vec![
            "first arg".to_owned(),
            r"C:\Program Files\x.exe".to_owned(),
            "plain".to_owned()
        ]
    );
    let parsed = win_user_process::split_windows_command_line(&cmd);
    assert_eq!(
        parsed.first().map(String::as_str),
        Some(r"C:\Program Files\My App\app.exe")
    );
    assert_eq!(&parsed[1..], args.as_slice());

    let command_line = win_user_process::build_shell_activation_command_line(
        r"C:\Windows\System32\cmd.exe",
        r"C:\My Apps\Demo.lnk",
        &["arg one".to_owned(), "plain".to_owned()],
        Some(Path::new(r"C:\Work\Dir With Space")),
    )?;
    assert!(
        !command_line.contains(r#"\""#),
        "actual command line: {command_line}"
    );
    let expected = format!(
        r#""{}" /d /s /c "start "" /D "{}" "{}" "arg one" plain""#,
        r"C:\Windows\System32\cmd.exe", r"C:\Work\Dir With Space", r"C:\My Apps\Demo.lnk",
    );
    assert_eq!(command_line, expected);
    let tail = command_line
        .split_once(" /d /s /c ")
        .map(|(_, tail)| tail)
        .ok_or("missing /c tail")?;
    assert!(
        tail.starts_with('"') && tail.ends_with('"'),
        "`/s` requires outermost paired quotes to strip cleanly: {tail}"
    );
    assert_eq!(
        &tail[1..tail.len() - 1],
        r#"start "" /D "C:\Work\Dir With Space" "C:\My Apps\Demo.lnk" "arg one" plain"#
    );
    assert!(
        command_line.contains(" /c "),
        "actual command line: {command_line}"
    );

    for bad_target in [
        r#"C:\Apps\bad"quote.lnk"#,
        r"C:\Apps\%TEMP%\x.lnk",
        "C:\\Apps\\line\nbreak.lnk",
    ] {
        assert!(
            win_user_process::build_shell_activation_command_line(
                r"C:\Windows\System32\cmd.exe",
                bad_target,
                &[],
                None,
            )
            .is_err(),
            "must reject target containing quotes, percent signs, or control chars: {bad_target}"
        );
    }

    for bad_comspec in [
        "",
        "cmd.exe",
        r"C:Windows\System32\cmd.exe",
        r"C:foo",
        r"\Windows\System32\cmd.exe",
        r"\\server",
    ] {
        assert!(
            win_user_process::build_shell_activation_command_line(
                bad_comspec,
                r"C:\My Apps\Demo.lnk",
                &[],
                None,
            )
            .is_err(),
            "must reject non-Windows-absolute ComSpec: {bad_comspec}"
        );
    }
    for valid_comspec in [r"C:\foo", r"\\server\share\cmd.exe"] {
        assert!(
            win_user_process::build_shell_activation_command_line(
                valid_comspec,
                r"C:\My Apps\Demo.lnk",
                &[],
                None,
            )
            .is_ok(),
            "Windows absolute path must remain accepted: {valid_comspec}"
        );
    }
    Ok(())
}

#[test]
fn windows_command_line_parser_matches_crt_argument_rules() {
    let cases: &[(&str, &[&str])] = &[
        ("", &[]),
        (" \t ", &[]),
        ("\"\"", &[""]),
        ("\"\"\"\"", &["\""]),
        (
            r#""first arg" "C:\Program Files\x.exe" plain"#,
            &["first arg", r"C:\Program Files\x.exe", "plain"],
        ),
        (r#""café arg" über"#, &["café arg", "über"]),
        (r"\\server\share\x.exe", &[r"\\server\share\x.exe"]),
        (r#""quote\"inside" plain"#, &[r#"quote"inside"#, "plain"]),
        (r#""a""b" plain"#, &[r#"a"b plain"#]),
        (r#""a\\\"b""#, &[r#"a\"b"#]),
        (r#""C:\trailing\\""#, &[r#"C:\trailing\"#]),
        (r#"C:\plain\"#, &[r#"C:\plain\"#]),
        ("\"\" \"x\" \"\"", &["", "x", ""]),
        (" \t\"first arg\" \t", &["first arg"]),
        ("\"unterminated ", &["unterminated "]),
        ("\u{3000}", &["\u{3000}"]),
        ("one\ntwo", &["one\ntwo"]),
    ];

    for &(command_line, expected) in cases {
        let expected: Vec<String> = expected.iter().map(|value| (*value).to_owned()).collect();
        assert_eq!(
            win_user_process::parse_windows_command_line_args(command_line),
            expected,
            "pure Rust CRT parser failed: {command_line}"
        );
        assert_eq!(
            win_user_process::split_windows_command_line(command_line),
            expected,
            "public command-line parser disagrees with CRT expectation: {command_line}"
        );
    }

    #[cfg(windows)]
    {
        let alphabet = ['a', ' ', '\t', '"', '\\'];
        for len in 0..=5u32 {
            for mut case in 0..alphabet.len().pow(len) {
                let mut command_line = String::with_capacity(len as usize);
                for _ in 0..len {
                    let digit = case % alphabet.len();
                    case /= alphabet.len();
                    command_line.push(alphabet[digit]);
                }
                assert_eq!(
                    win_user_process::parse_windows_command_line_args(&command_line),
                    win_user_process::split_windows_command_line(&command_line),
                    "pure Rust parser disagrees with CommandLineToArgvW: {command_line:?}"
                );
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn shell_activation_runs_target_in_dir_with_spaces_and_unicode() -> TestResult {
    if ghostdesk_infrastructure::platform::win_session::current_process_non_system_user_sid()
        .is_none()
    {
        return Ok(());
    }
    let context = InteractiveUserContext::resolve(None, None)?;
    let temp = tempfile::tempdir()?;
    let work_dir = temp.path().join("Café Work Dir With Space");
    fs::create_dir_all(&work_dir)?;
    let comspec = context
        .environment()
        .get("ComSpec")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(r"C:\Windows\System32\cmd.exe")
        .to_owned();

    let args = vec!["/c".to_owned(), "> marker.txt echo ok".to_owned()];
    let launched = context.launch_shell_activation(&comspec, &args, Some(&work_dir))?;

    let marker = work_dir.join("marker.txt");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        marker.is_file(),
        "shell activation failed to write marker file into /D working directory (cmd pid={})",
        launched.pid()
    );
    Ok(())
}

#[test]
fn lnk_parser_resolves_target_arguments_and_working_directory() -> TestResult {
    let ansi = build_lnk_with_string_data(
        r"C:\Apps\Demo\demo.exe",
        Some(r"C:\Work\Project"),
        Some(r#"--profile "C:\Users\alice\Profile" -n"#),
        false,
    );
    let parsed = lnk::parse_lnk(&ansi).ok_or("ANSI lnk parse")?;
    assert_eq!(
        parsed.target_path.as_deref(),
        Some(r"C:\Apps\Demo\demo.exe")
    );
    assert_eq!(
        parsed.working_directory.as_deref(),
        Some(r"C:\Work\Project")
    );
    assert_eq!(
        parsed.arguments.as_deref(),
        Some(r#"--profile "C:\Users\alice\Profile" -n"#)
    );

    let unicode = build_lnk_with_string_data(
        r"C:\Café\Über\WeChat.exe",
        Some(r"C:\Users\CaféWork"),
        Some("--name CaféChat"),
        true,
    );
    let parsed = lnk::parse_lnk(&unicode).ok_or("Unicode lnk parse")?;
    assert_eq!(
        parsed.target_path.as_deref(),
        Some(r"C:\Café\Über\WeChat.exe")
    );
    assert_eq!(
        parsed.working_directory.as_deref(),
        Some(r"C:\Users\CaféWork")
    );
    assert_eq!(parsed.arguments.as_deref(), Some("--name CaféChat"));

    let temp = tempfile::tempdir()?;
    let file = temp.path().join("demo.lnk");
    fs::write(&file, &ansi)?;
    assert_eq!(
        lnk::read_lnk(&file)
            .and_then(|p| p.working_directory)
            .as_deref(),
        Some(r"C:\Work\Project")
    );
    Ok(())
}

#[test]
fn catalog_profile_fallback_is_limited_to_expected_user() {
    let pb = PathBuf::from;
    let base = AppScanDirInputs {
        program_data: Some(pb(r"C:\ProgramData")),
        public_dir: Some(pb(r"C:\Users\Public")),
        expected_user_sid: Some("S-1-5-21-100-200-300-1001".to_owned()),
        profile_sid_entries: vec![
            ("S-1-5-21-100-200-300-1002".to_owned(), pb(r"C:\Users\bob")),
            (
                "S-1-5-21-100-200-300-1001".to_owned(),
                pb(r"C:\Users\alice"),
            ),
        ],
        ..Default::default()
    };
    let dirs = decide_app_scan_dirs(&base);
    assert_eq!(
        dirs,
        [
            r"C:\Users\alice\AppData\Roaming\Microsoft\Windows\Start Menu\Programs",
            r"C:\Users\alice\Desktop",
            r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs",
            r"C:\Users\Public\Desktop",
        ]
        .map(pb)
    );
    assert_eq!(
        decide_user_local_appdata(&base),
        Some(pb(r"C:\Users\alice\AppData\Local"))
    );

    let mut unknown_expected = base.clone();
    unknown_expected.expected_user_sid = None;
    let dirs = decide_app_scan_dirs(&unknown_expected);
    assert_eq!(
        dirs,
        [
            r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs",
            r"C:\Users\Public\Desktop",
        ]
        .map(pb)
    );
    assert_eq!(decide_user_local_appdata(&unknown_expected), None);
}

#[cfg(windows)]
#[test]
fn interactive_launch_probe_child_receives_real_user_environment() -> TestResult {
    if ghostdesk_infrastructure::platform::win_session::current_process_non_system_user_sid()
        .is_none()
    {
        return Ok(());
    }
    let context = InteractiveUserContext::resolve(None, None)?;
    let temp = tempfile::tempdir()?;
    let script = temp.path().join("probe.cmd");
    let output = temp.path().join("probe.txt");
    let expected_profile = context
        .environment()
        .get("USERPROFILE")
        .ok_or("probe context missing USERPROFILE")?
        .to_owned();
    fs::write(
        &script,
        format!(
            "@echo off\r\necho USERPROFILE=%USERPROFILE%>\"{}\"\r\necho APPDATA=%APPDATA%>>\"{}\"\r\necho LOCALAPPDATA=%LOCALAPPDATA%>>\"{}\"\r\necho TEMP=%TEMP%>>\"{}\"\r\necho TMP=%TMP%>>\"{}\"\r\necho USERNAME=%USERNAME%>>\"{}\"\r\necho CWD=%CD%>>\"{}\"\r\n",
            output.display(),
            output.display(),
            output.display(),
            output.display(),
            output.display(),
            output.display(),
            output.display(),
        ),
    )?;
    let cmd_exe = Path::new(r"C:\Windows\System32\cmd.exe");
    let args = vec![
        "/d".to_owned(),
        "/c".to_owned(),
        script.to_string_lossy().into_owned(),
    ];
    let launched = context.launch(cmd_exe, &args, Some(temp.path()), true, true)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while !output.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        output.is_file(),
        "interactive user child process did not write environment probe within timeout (pid={})",
        launched.pid()
    );
    let report = fs::read_to_string(&output)?;
    let lower = report.to_ascii_lowercase();
    assert!(
        !lower.contains("systemprofile"),
        "child process environment fell into systemprofile: {report}"
    );
    assert!(
        report.contains(&format!("USERPROFILE={expected_profile}")),
        "USERPROFILE did not inherit real user environment: {report}"
    );
    assert!(
        report.to_ascii_lowercase().contains("appdata=c:\\users\\"),
        "APPDATA did not point to real user directory: {report}"
    );
    assert!(
        lower.contains(&format!(
            "cwd={}",
            temp.path().to_string_lossy().to_ascii_lowercase()
        )) || report.contains(&format!("CWD={}", temp.path().display())),
        "child process working directory did not use explicit user directory: {report}"
    );
    Ok(())
}
