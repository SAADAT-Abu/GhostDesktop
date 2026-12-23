//! @author kongweiguang

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    thread,
    time::Duration,
};

use crossbeam_channel::unbounded;
use ghostdesk_desktop::{
    runtime::WindowCommand,
    single_instance::{SingleInstanceGuard, SingleInstanceOutcome, instance_scope_key},
};
use tempfile::TempDir;

#[test]
fn duplicate_launch_in_same_data_dir_activates_existing_primary_and_delivers_focus_command() {
    let dir = TempDir::new().expect("create temp data dir");
    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("initial single-instance lock acquisition must not fail")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!("first launch must become Primary, got: {other:?}"),
    };

    let (tx, rx) = unbounded();
    primary.attach_window_command_sender(tx);

    let second =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir.path(), Duration::from_secs(2))
            .expect("second launch probe must not return IO error");

    match second {
        SingleInstanceOutcome::ActivatedExisting { primary_pid } => {
            assert_eq!(primary_pid, std::process::id());
        }
        other => {
            panic!("duplicate launch in same dir should wake existing instance, got: {other:?}")
        }
    }

    let cmd = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("primary instance window channel should receive focus console command");
    assert!(
        matches!(cmd, WindowCommand::FocusConsoleWindow),
        "wakeup command must be FocusConsoleWindow"
    );

    drop(primary);
    assert!(
        !dir.path().join("ghostdesk-desktop.instance.ipc").exists(),
        "primary instance should clean up leftover .ipc endpoint file after releasing guard"
    );
}

#[test]
fn early_wakeup_before_window_channel_attached_is_buffered_and_replayed() {
    let dir = TempDir::new().expect("create temp data dir");
    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("acquire initial single-instance lock")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!("first launch must become Primary, got: {other:?}"),
    };

    let second =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir.path(), Duration::from_secs(2))
            .expect("second launch wakeup during initialization must not fail");
    assert!(matches!(
        second,
        SingleInstanceOutcome::ActivatedExisting { .. }
    ));

    let (tx, rx) = unbounded();
    primary.attach_window_command_sender(tx);

    let replayed = rx.recv_timeout(Duration::from_millis(500)).expect(
        "binding window command channel should immediately replay buffered FocusConsoleWindow",
    );
    assert!(matches!(replayed, WindowCommand::FocusConsoleWindow));
}

#[test]
fn shutdown_handoff_allows_relaunch_to_take_over_after_primary_exits() {
    let dir = TempDir::new().expect("create temp data dir");
    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("acquire initial single-instance lock")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!("first launch must become Primary, got: {other:?}"),
    };

    primary.begin_shutdown();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        drop(primary);
    });

    let relaunched =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir.path(), Duration::from_secs(3))
            .expect("relaunch probe during shutdown handoff must not fail");

    releaser
        .join()
        .expect("old instance releaser thread should finish cleanly");

    match relaunched {
        SingleInstanceOutcome::Primary(new_guard) => {
            assert!(new_guard.listen_port() > 0);
        }
        other => panic!(
            "new instance should seamlessly take over as Primary after old instance exits, got: {other:?}"
        ),
    }
}

#[test]
fn distinct_data_directories_do_not_collide_for_isolated_acceptance_runs() {
    let dir_a = TempDir::new().expect("create isolated dir A");
    let dir_b = TempDir::new().expect("create isolated dir B");

    let guard_a =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir_a.path(), Duration::from_secs(2))
            .expect("acquire single-instance lock for dir A");
    let guard_b =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir_b.path(), Duration::from_secs(2))
            .expect("acquire single-instance lock for dir B");

    assert!(matches!(guard_a, SingleInstanceOutcome::Primary(_)));
    assert!(matches!(guard_b, SingleInstanceOutcome::Primary(_)));
    assert_ne!(
        instance_scope_key(dir_a.path()),
        instance_scope_key(dir_b.path())
    );
}

#[test]
fn stale_ipc_file_is_replaced_cleanly_by_new_primary() {
    let dir = TempDir::new().expect("create temp data dir");
    let ipc_path = dir.path().join("ghostdesk-desktop.instance.ipc");
    fs::write(&ipc_path, "999999 65530 deadbeefdeadbeefdeadbeefdeadbeef\n")
        .expect("write simulated stale crash .ipc file");

    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("should still acquire lock when stale .ipc file exists")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!(
            "should overwrite stale .ipc and become Primary when no live primary exists, got: {other:?}"
        ),
    };

    let (tx, rx) = unbounded();
    primary.attach_window_command_sender(tx);

    let second =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir.path(), Duration::from_secs(2))
            .expect("second launch should wake primary using newly written valid .ipc");
    assert!(matches!(
        second,
        SingleInstanceOutcome::ActivatedExisting { .. }
    ));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(1)),
        Ok(WindowCommand::FocusConsoleWindow)
    ));
}

#[test]
fn forged_token_over_loopback_is_rejected_without_focusing_window() {
    let dir = TempDir::new().expect("create temp data dir");
    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("acquire primary instance lock")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!("first launch must become Primary, got: {other:?}"),
    };

    let (tx, rx) = unbounded();
    primary.attach_window_command_sender(tx);

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), primary.listen_port());
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .expect("connect to local listener port");
    stream
        .set_read_timeout(Some(Duration::from_millis(400)))
        .expect("set read timeout");
    writeln!(stream, "FOCUS 00000000000000000000000000000000").expect("send forged token");
    stream.flush().expect("flush write buffer");

    let mut reply = String::new();
    let _ = BufReader::new(&stream).read_line(&mut reply);
    assert!(
        reply.trim().is_empty(),
        "forged token must not receive OK response, got: {reply:?}"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(150)).is_err(),
        "forged token must never trigger FocusConsoleWindow command"
    );
}

#[test]
fn dropped_window_receiver_auto_transitions_to_shutting_down_and_hands_off_cleanly() {
    let dir = TempDir::new().expect("create temp data dir");
    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("acquire initial single-instance lock")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!("first launch must become Primary, got: {other:?}"),
    };

    let (tx, rx) = unbounded();
    primary.attach_window_command_sender(tx);
    drop(rx);

    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(180));
        drop(primary);
    });

    let relaunched =
        SingleInstanceGuard::acquire_or_activate_with_timeout(dir.path(), Duration::from_secs(3))
            .expect("second launch probe during critical shutdown window must not fail");
    releaser
        .join()
        .expect("old instance releaser thread should finish cleanly");

    assert!(
        matches!(relaunched, SingleInstanceOutcome::Primary(_)),
        "must not falsely report ActivatedExisting when receiver is dropped; should wait for old instance to exit and become Primary, got: {relaunched:?}"
    );
}

#[test]
fn shutting_down_primary_reads_authenticated_request_and_replies_without_reset() {
    let dir = TempDir::new().expect("create temp data dir");
    let primary = match SingleInstanceGuard::acquire_or_activate_with_timeout(
        dir.path(),
        Duration::from_secs(2),
    )
    .expect("acquire primary instance lock")
    {
        SingleInstanceOutcome::Primary(guard) => guard,
        other => panic!("first launch must become Primary, got: {other:?}"),
    };

    let ipc_raw =
        fs::read_to_string(dir.path().join("ghostdesk-desktop.instance.ipc")).expect("read .ipc");
    let token = ipc_raw
        .split_whitespace()
        .nth(2)
        .expect("parse wakeup token")
        .to_owned();

    primary.begin_shutdown();

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), primary.listen_port());

    let mut authed = TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .expect("connect to listener port");
    authed
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("set read timeout");
    writeln!(authed, "FOCUS {token}").expect("send valid token");
    authed.flush().expect("flush write buffer");
    let mut reply = String::new();
    BufReader::new(&authed)
        .read_line(&mut reply)
        .expect("valid token must receive SHUTTING_DOWN rather than connection reset");
    assert_eq!(reply.trim(), "SHUTTING_DOWN");

    let mut forged = TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .expect("connect to listener port");
    forged
        .set_read_timeout(Some(Duration::from_millis(400)))
        .expect("set read timeout");
    writeln!(forged, "FOCUS 11111111111111111111111111111111").expect("send forged token");
    forged.flush().expect("flush write buffer");
    let mut forged_reply = String::new();
    let _ = BufReader::new(&forged).read_line(&mut forged_reply);
    assert!(
        forged_reply.trim().is_empty(),
        "forged token must not receive any status response during shutdown either, got: {forged_reply:?}"
    );
}

#[test]
fn scope_key_is_stable_and_normalizes_trailing_separators() {
    let dir = TempDir::new().expect("create temp dir");
    let base = dir.path();
    let with_sep = base.join(".");
    assert_eq!(instance_scope_key(base), instance_scope_key(&with_sep));

    #[cfg(windows)]
    {
        let upper = std::path::PathBuf::from(base.to_string_lossy().to_uppercase());
        assert_eq!(instance_scope_key(base), instance_scope_key(&upper));
    }
}
