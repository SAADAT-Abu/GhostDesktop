//! @author kongweiguang

use std::path::PathBuf;

use ghostdesk_infrastructure::{
    DataDirLayout, DriverSetupAction, GHOSTDESK_SERVICE_NAME, HOST_INSTALL_SERVICE_ARG,
    HOST_UNINSTALL_SERVICE_ARG, HostServiceRuntimeState, query_windows_service_status,
};

#[test]
fn windows_service_default_root_respects_override_and_program_data() {
    let custom = DataDirLayout::resolve_windows_service_with_inputs(
        Some("D:\\Isolated\\Host"),
        Some("C:\\ProgramData"),
    )
    .expect("explicit override root should resolve");
    assert_eq!(custom.root(), PathBuf::from("D:\\Isolated\\Host").as_path());

    let default_pd =
        DataDirLayout::resolve_windows_service_with_inputs(None, Some("E:\\ProgramData"))
            .expect("ProgramData default root should resolve");
    assert_eq!(
        default_pd.root(),
        PathBuf::from("E:\\ProgramData")
            .join("GhostDesk")
            .join("host")
    );

    let fallback = DataDirLayout::resolve_windows_service_with_inputs(Some("  "), None)
        .expect("blank override and missing ProgramData should fall back to C:\\ProgramData");
    assert_eq!(
        fallback.root(),
        PathBuf::from(r"C:\ProgramData")
            .join("GhostDesk")
            .join("host")
    );
}

#[test]
fn host_service_admin_actions_and_state_classification_are_strict() {
    assert_eq!(
        DriverSetupAction::InstallHostService.cli_arg(),
        HOST_INSTALL_SERVICE_ARG
    );
    assert_eq!(
        DriverSetupAction::UninstallHostService.cli_arg(),
        HOST_UNINSTALL_SERVICE_ARG
    );
    assert!(HostServiceRuntimeState::Running.is_active_or_starting());
    assert!(HostServiceRuntimeState::StartPending.is_active_or_starting());
    assert!(!HostServiceRuntimeState::Stopped.is_active_or_starting());
    assert!(!HostServiceRuntimeState::NotInstalled.is_active_or_starting());
    assert!(!HostServiceRuntimeState::StopPending.is_active_or_starting());
    assert!(!HostServiceRuntimeState::Unsupported.is_active_or_starting());

    let queried = query_windows_service_status(GHOSTDESK_SERVICE_NAME)
        .expect("read-only service status query should succeed on current platform");
    #[cfg(not(windows))]
    assert_eq!(queried, HostServiceRuntimeState::Unsupported);
    #[cfg(windows)]
    let _ = queried;
}
