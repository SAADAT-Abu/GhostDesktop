//! Uses a stand-in for `pkexec`, so no administrator window opens and no real service changes.
//!
//! @author kongweiguang
#![cfg(target_os = "linux")]

use std::{error::Error, fs, os::unix::fs::PermissionsExt, path::Path};

use ghostdesk_infrastructure::LoginAccessControl;

fn script(path: &Path, body: &str) -> Result<(), Box<dyn Error>> {
    fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn control(dir: &Path, pkexec: &str) -> Result<LoginAccessControl, Box<dyn Error>> {
    let control = LoginAccessControl {
        ticket_file: dir.join("ticket"),
        unit_file: dir.join("unit"),
        installed_program: dir.join("installed"),
        bundled_program: Some(dir.join("bundled")),
        pkexec: dir.join("pkexec"),
    };
    fs::write(dir.join("installed"), "")?;
    fs::write(dir.join("bundled"), "")?;
    script(&control.pkexec, pkexec)?;
    Ok(control)
}

#[test]
fn password_goes_through_the_pipe_and_the_ticket_is_kept() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().display();
    let control = control(
        dir.path(),
        &format!(
            "echo \"$@\" > {root}/args; cat > {root}/input; touch {root}/unit; echo log line; echo gd1:abc"
        ),
    )?;
    assert!(control.state().available);
    assert!(!control.state().installed);

    control.apply("long password", Some("https://relay.example"), true)?;
    let args = fs::read_to_string(dir.path().join("args"))?;
    assert!(args.contains("bundled --install-service --relay-url https://relay.example"));
    assert!(!args.contains("long password"));
    assert_eq!(
        fs::read_to_string(dir.path().join("input"))?,
        "long password\n"
    );
    assert_eq!(control.state().ticket.as_deref(), Some("gd1:abc"));
    let mode = fs::metadata(&control.ticket_file)?.permissions().mode();
    assert_eq!(mode & 0o077, 0);

    // A new password alone uses the copy that only root can change.
    control.apply("other password", None, false)?;
    let args = fs::read_to_string(dir.path().join("args"))?;
    assert!(args.contains("installed --install-service"));

    control.remove()?;
    assert!(!control.ticket_file.exists());
    Ok(())
}

#[test]
fn service_set_up_elsewhere_has_no_ticket_here() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let control = control(dir.path(), "exit 0")?;
    fs::write(&control.ticket_file, "gd1:old")?;
    assert_eq!(control.state().ticket, None);
    fs::remove_file(&control.ticket_file)?;
    fs::write(&control.unit_file, "")?;
    assert!(control.state().installed);
    assert_eq!(control.state().ticket, None);
    Ok(())
}

#[test]
fn cancelling_and_failing_are_told_apart() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let cancelled = control(dir.path(), "exit 126")?;
    let err = cancelled.apply("long password", None, true).err();
    assert!(err.is_some_and(|err| err.contains("Cancelled")));
    assert!(!cancelled.ticket_file.exists());

    let failing = control(
        dir.path(),
        "cat > /dev/null; echo 'ghostdesk-host failed to start or run: no systemd' >&2; exit 1",
    )?;
    let err = failing.apply("long password", None, true).err();
    assert_eq!(err.as_deref(), Some("no systemd"));
    Ok(())
}
