//! @author kongweiguang

pub mod bulk_handler;
pub mod cli;
pub mod cloud_sync;
pub mod control_ipc;
pub mod file_transfer_io;
pub mod fs_browser;
pub mod headless_display_guard;
pub mod headless_host;
pub(crate) mod host_ext_handlers;
pub mod host_file_security;
pub mod host_net_diag;
pub mod host_prefs;
pub mod linux_login_service;
pub mod service_runner;
pub(crate) mod session_control;
pub(crate) mod session_control_os;
pub(crate) mod session_media_reconfig;
pub mod session_pumps;
pub mod session_vclip_bridge;
pub mod shared_peer;
pub mod streaming_blake3;
pub mod supervisor;
pub mod terminal_ipc;
pub mod terminal_security;
#[cfg(not(target_os = "linux"))]
pub(crate) mod windows_service_mode;

pub use cli::{HostCliOptions, HostRunMode, format_usage, parse_cli_args};
pub use headless_host::{
    HeadlessHostConfig, HeadlessHostRuntime, UNATTENDED_CHALLENGE_SECRET_VAULT_KEY,
    detect_host_platform_capabilities,
};
pub use service_runner::{VirtualDisplayRestoreGuard, execute_cli, resolve_layout};
pub use session_media_reconfig::{
    cleanup_voice_state_on_disconnect, format_voice_intercom_opened_detail,
    open_paired_virtual_mic_with,
};
pub use supervisor::{Session0Supervisor, SupervisorConfig, SupervisorMetricsSnapshot};
pub use terminal_ipc::{RemoteTerminalBackend, run_terminal_helper_pipe_server};
pub use terminal_security::{
    TerminalHelperSpawner, TerminalPipeManifest, WindowsTerminalHelperSpawner,
    build_terminal_pipe_name, build_terminal_pipe_sddl, is_non_system_interactive_user_sid,
    sync_thread_to_active_input_desktop,
};
