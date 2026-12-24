//! @author kongweiguang

use std::process::ExitCode;

use tracing::error;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    if let Some(code) = ghostdesk_infrastructure::maybe_run_state_watchdog_from_args() {
        return code;
    }
    if let Some(code) = ghostdesk_infrastructure::maybe_run_clipboard_files_probe_from_args() {
        return code;
    }
    if let Some(code) = ghostdesk_media::maybe_run_codec_probe_child_from_args() {
        return code;
    }
    ghostdesk_infrastructure::enable_per_monitor_dpi_awareness();

    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("ghostdesk-host {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    init_tracing();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match ghostdesk_host::parse_cli_args(args) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!(
                "Argument parsing failed: {err}\n\n{}",
                ghostdesk_host::format_usage()
            );
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = ghostdesk_host::execute_cli(options) {
        error!("ghostdesk-host exited: {err}");
        eprintln!("ghostdesk-host failed to start or run: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}
