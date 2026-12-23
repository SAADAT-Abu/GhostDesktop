//! Rules that keep the root-owned login screen service harmless.
//!
//! @author kongweiguang

use std::path::Path;

use ghostdesk_application::AssistAuthMode;
use ghostdesk_domain::AccessMode;
use ghostdesk_host::{
    RemoteTerminalBackend,
    bulk_handler::bulk_refusal,
    linux_login_service::{
        LOGIN_SERVICE_PROGRAM, login_host_config, render_login_service_unit,
        validate_login_password,
    },
    parse_cli_args,
};
use ghostdesk_infrastructure::DataDirLayout;
use ghostdesk_protocol::RemotePowerAction;

#[test]
fn login_access_offers_only_screen_and_input() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = login_host_config(DataDirLayout::from_root(dir.path())?, true);
    assert!(config.screen_only);
    assert!(!config.allow_file_transfer);
    assert!(!config.enable_audio_capture);
    assert_eq!(
        config.assist_auth_mode,
        Some(AssistAuthMode::UnattendedOnly)
    );
    assert!(matches!(
        config.terminal_backend,
        RemoteTerminalBackend::Disabled { .. }
    ));
    let power = config.power_control_override.ok_or("no power control")?;
    assert!(
        power
            .execute_power_action(RemotePowerAction::Restart)
            .is_err()
    );

    // Full control must not open files, terminal or port forwarding here.
    assert!(bulk_refusal(true, AccessMode::FullControl).is_some());
    assert!(bulk_refusal(false, AccessMode::FullControl).is_none());
    assert!(bulk_refusal(false, AccessMode::ViewOnly).is_some());
    Ok(())
}

#[test]
fn unit_runs_the_protected_program_with_few_rights() {
    let unit = render_login_service_unit(Path::new(LOGIN_SERVICE_PROGRAM));
    for line in [
        "ExecStart=/usr/local/bin/ghostdesk-host --run-service",
        "Environment=GHOSTDESK_LINUX_CAPTURE=kms",
        "CapabilityBoundingSet=CAP_SYS_ADMIN",
        "NoNewPrivileges=true",
        "ProtectHome=true",
        "ProtectSystem=strict",
        "StateDirectoryMode=0700",
        "WantedBy=multi-user.target",
    ] {
        assert!(unit.lines().any(|found| found == line), "missing: {line}");
    }
}

#[test]
fn short_or_ambiguous_passwords_are_refused() {
    assert!(validate_login_password("123456789").is_err());
    assert!(validate_login_password(" 1234567890").is_err());
    assert!(validate_login_password("12345\t67890").is_err());
    assert!(validate_login_password("correct horse").is_ok());
}

#[test]
fn relay_address_belongs_to_the_installation() -> Result<(), String> {
    let options = parse_cli_args(["--install-service", "--relay-url", "https://relay.example/"])?;
    assert_eq!(options.relay_url.as_deref(), Some("https://relay.example"));
    assert!(parse_cli_args(["--install-service", "--relay-url", "http://relay.example"]).is_err());
    assert!(parse_cli_args(["--run-service", "--relay-url", "https://relay.example"]).is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn installing_without_admin_rights_changes_nothing() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;

    if std::fs::metadata("/proc/self")?.uid() == 0 {
        // As root this would really install the service.
        return Ok(());
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let err = ghostdesk_host::linux_login_service::install(&runtime, None)
        .err()
        .ok_or("installation should be refused")?;
    assert!(err.to_string().contains("sudo"));
    Ok(())
}
