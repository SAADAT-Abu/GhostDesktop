//! @author kongweiguang

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    ghostdesk_infrastructure::run_state_watchdog_and_exit_if_matched();
    ghostdesk_media::run_codec_probe_child_and_exit_if_matched();
    ghostdesk_infrastructure::enable_per_monitor_dpi_awareness();

    let args: Vec<String> = std::env::args().skip(1).collect();
    for arg in &args {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("GhostDesk {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                println!(
                    "GhostDesk {} - cross-platform low-latency peer-to-peer remote desktop client and host\n\nUsage:\n  GhostDesk [options]\n\nOptions:\n  -V, --version        Print the version and exit\n  -h, --help           Print help and exit\n  --disable-hw-codec   Disable GPU hardware codec probing and acceleration, forcing software encoding\n\nEnvironment variables:\n  GHOSTDESK_DISABLE_HW_CODEC=1  Same as --disable-hw-codec",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            "--disable-hw-codec" => {
                ghostdesk_media::set_hardware_codec_disabled_by_cli(true);
            }
            _ => {}
        }
    }
    ghostdesk_desktop::run();
}
