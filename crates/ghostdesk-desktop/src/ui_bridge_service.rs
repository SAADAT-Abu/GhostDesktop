//! @author kongweiguang

use std::{
    future::Future,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use ghostdesk_domain::DeviceId;
use ghostdesk_infrastructure::{
    CONFIG_ROOT_ENV_VAR, DriverSetupAction, GHOSTDESK_SERVICE_NAME, HostServiceRuntimeState,
    launch_elevated_host_driver_setup, query_windows_service_status,
};
use ghostdesk_ui::{
    HardwareCodecMode, HardwareCodecStatusSnapshot, HostServiceStatusSnapshot,
    bridge::HardwareCodecSettingError,
};
use tracing::warn;

use super::DesktopUiBridge;
use crate::{
    runtime::WindowCommand, service_host_client::ServiceHostClient,
    session_bridge::is_real_gui_thread,
};

const HARDWARE_CODEC_COORDINATION_TIMEOUT: Duration = Duration::from_secs(45);

pub(crate) fn await_off_gui<T, E, Fut>(
    runtime_handle: &tokio::runtime::Handle,
    timeout: Duration,
    fut: Fut,
) -> Result<T, E>
where
    T: Send + 'static,
    E: Send + From<String> + 'static,
    Fut: Future<Output = Result<T, E>> + Send + 'static,
{
    if is_real_gui_thread() {
        return Err(E::from(
            "Internal safety block: synchronously waiting on network or disk I/O on the GPUI main render thread is forbidden".to_owned(),
        ));
    }
    let (tx, rx) = mpsc::sync_channel(1);
    runtime_handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(E::from(
            "Timed out waiting for the background async operation response".to_owned(),
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(E::from("The background async runtime is closed".to_owned()))
        }
    }
}

fn wait_and_retry_service_ipc(
    svc: &Arc<ServiceHostClient>,
    runtime_handle: &tokio::runtime::Handle,
    budget: Duration,
) -> Result<bool, String> {
    if svc.is_online() {
        return Ok(true);
    }
    let deadline = Instant::now() + budget;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let svc_attempt = Arc::clone(svc);
        match await_off_gui(runtime_handle, remaining, async move {
            svc_attempt.retry_connect_await().await.map(|_| ())
        }) {
            Ok(()) => return Ok(svc.is_online()),
            Err(err) if err.starts_with("Internal safety block: ") => {
                return Err(err);
            }
            Err(_) => {
                if svc.is_online() {
                    return Ok(true);
                }
                let sleep_for = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(250));
                if sleep_for.is_zero() {
                    break;
                }
                std::thread::sleep(sleep_for);
            }
        }
    }
    Ok(svc.is_online())
}

pub fn map_host_service_state_to_snapshot_with_ipc(
    state: HostServiceRuntimeState,
    delegated_active: bool,
    ipc_online: bool,
) -> HostServiceStatusSnapshot {
    match state {
        HostServiceRuntimeState::Unsupported => HostServiceStatusSnapshot {
            supported: false,
            installed: false,
            running: false,
            delegated_active: false,
            ipc_online: false,
            starting: false,
            stopping: false,
            ipc_connection_failed: false,
            desired_config_revision: 0,
            synced_config_revision: 0,
        },
        HostServiceRuntimeState::NotInstalled => HostServiceStatusSnapshot {
            supported: true,
            installed: false,
            running: false,
            delegated_active,
            ipc_online: false,
            starting: false,
            stopping: false,
            ipc_connection_failed: false,
            desired_config_revision: 0,
            synced_config_revision: 0,
        },
        HostServiceRuntimeState::Stopped | HostServiceRuntimeState::StopPending => {
            HostServiceStatusSnapshot {
                supported: true,
                installed: true,
                running: false,
                delegated_active,
                ipc_online: false,
                starting: false,
                stopping: matches!(state, HostServiceRuntimeState::StopPending),
                ipc_connection_failed: false,
                desired_config_revision: 0,
                synced_config_revision: 0,
            }
        }
        HostServiceRuntimeState::Running => HostServiceStatusSnapshot {
            supported: true,
            installed: true,
            running: true,
            delegated_active,
            ipc_online,
            starting: false,
            stopping: false,
            ipc_connection_failed: false,
            desired_config_revision: 0,
            synced_config_revision: 0,
        },
        HostServiceRuntimeState::StartPending => HostServiceStatusSnapshot {
            supported: true,
            installed: true,
            running: true,
            delegated_active,
            ipc_online: false,
            starting: true,
            stopping: false,
            ipc_connection_failed: false,
            desired_config_revision: 0,
            synced_config_revision: 0,
        },
    }
}

pub fn map_host_service_state_to_snapshot(
    state: HostServiceRuntimeState,
    delegated_active: bool,
) -> HostServiceStatusSnapshot {
    map_host_service_state_to_snapshot_with_ipc(state, delegated_active, delegated_active)
}

pub fn probe_host_service_snapshot_with_ipc(
    delegated_active: bool,
    ipc_online: bool,
) -> Result<HostServiceStatusSnapshot, String> {
    if !cfg!(windows) {
        return Ok(HostServiceStatusSnapshot::default());
    }
    let state = query_windows_service_status(GHOSTDESK_SERVICE_NAME).map_err(|err| {
        format!("Failed to query the Windows background system service status: {err}")
    })?;
    Ok(map_host_service_state_to_snapshot_with_ipc(
        state,
        delegated_active,
        ipc_online,
    ))
}

pub fn probe_host_service_snapshot(delegated_active: bool) -> HostServiceStatusSnapshot {
    match probe_host_service_snapshot_with_ipc(delegated_active, delegated_active) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            warn!("{err}");
            HostServiceStatusSnapshot {
                supported: true,
                installed: true,
                running: false,
                delegated_active,
                ipc_online: false,
                starting: false,
                stopping: false,
                ipc_connection_failed: false,
                desired_config_revision: 0,
                synced_config_revision: 0,
            }
        }
    }
}

impl DesktopUiBridge {
    pub(super) fn refresh_temporary_pin_impl(&self) -> Result<String, String> {
        if let Some(ref svc) = self.runtime.service_host {
            if is_real_gui_thread() {
                let svc_bg = Arc::clone(svc);
                self.runtime.runtime_handle.spawn(async move {
                    let _ = svc_bg.rotate_pin().await;
                });
                return Ok(svc.temporary_pin());
            }
            let svc_bg = Arc::clone(svc);
            return await_off_gui(
                &self.runtime.runtime_handle,
                Duration::from_secs(4),
                async move { svc_bg.rotate_pin().await },
            );
        }
        self.runtime.rotate_pin().map_err(|err| err.to_string())
    }

    pub(super) fn open_port_forward_impl(&self, device_id: DeviceId) -> Result<(), String> {
        self.runtime
            .window_command_sender()
            .send(WindowCommand::OpenConsolePortForwardDrawer {
                device_id: Some(device_id),
            })
            .map_err(|err| {
                format!("Failed to send the command to open the port forwarding drawer: {err}")
            })
    }

    pub(super) fn open_file_transfer_window_impl(&self, device_id: DeviceId) -> Result<(), String> {
        self.runtime
            .window_command_sender()
            .send(WindowCommand::OpenFileTransferWindow { device_id })
            .map_err(|err| {
                format!("Failed to send the command to open the file transfer window: {err}")
            })
    }

    pub(super) fn enable_host_service_impl(&self) -> Result<String, String> {
        let delegated = self.runtime.is_service_delegated();
        let initial_ipc_online = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.is_online());
        let initial_ipc_failed = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.connection_failed());
        let mut current = probe_host_service_snapshot_with_ipc(delegated, initial_ipc_online)?;
        let current_scm_running = current.running && !current.starting && !current.stopping;
        current.ipc_online = current.ipc_online && current_scm_running;
        current.ipc_connection_failed =
            !current.ipc_online && current_scm_running && initial_ipc_failed;

        if current.stopping {
            *self
                .runtime
                .cached_host_service_status
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = current;
            return Ok("The background system service is being disabled, please wait…".to_owned());
        }
        if current.starting {
            *self
                .runtime
                .cached_host_service_status
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = current;
            return Ok("The background system service is starting, please wait…".to_owned());
        }
        if current.running && !delegated && !is_isolated_runtime() {
            *self
                .runtime
                .cached_host_service_status
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = current;
            if schedule_self_relaunch_and_quit(&self.runtime.window_cmd_tx) {
                return Ok("The background system service is ready; restarting the app to switch to service hosting mode…".to_owned());
            }
            return Err(
                "The background system service is already running, but the automatic restart did not succeed. Please restart GhostDesk manually to switch to service hosting mode"
                    .to_owned(),
            );
        }
        if current.running && delegated {
            if !current.ipc_online {
                if let Some(svc) = self.runtime.service_host.as_ref() {
                    wait_and_retry_service_ipc(
                        svc,
                        &self.runtime.runtime_handle,
                        Duration::from_secs(5),
                    )?;
                }
                let retry_ipc_online = self
                    .runtime
                    .service_host
                    .as_ref()
                    .is_some_and(|svc| svc.is_online());
                let retry_ipc_failed = self
                    .runtime
                    .service_host
                    .as_ref()
                    .is_some_and(|svc| svc.connection_failed());
                current.ipc_online = retry_ipc_online;
                current.ipc_connection_failed = !retry_ipc_online && retry_ipc_failed;
                *self
                    .runtime
                    .cached_host_service_status
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = current.clone();
                if retry_ipc_online {
                    return Ok("The background system service is enabled and running".to_owned());
                }
                return Err(
                    "The background system service is running, but the control pipe connection is not ready yet. Click “Retry connection” or try again later"
                        .to_owned(),
                );
            }
            *self
                .runtime
                .cached_host_service_status
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = current;
            return Ok("The background system service is enabled and running".to_owned());
        }
        launch_elevated_host_driver_setup(DriverSetupAction::InstallHostService)
            .map_err(|err| format!("Failed to enable the background system service: {err}"))?;
        let ipc_online = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.is_online());
        let mut fresh =
            probe_host_service_snapshot_with_ipc(delegated, ipc_online).map_err(|err| {
                format!(
                    "Failed to query the background system service status after enabling: {err}"
                )
            })?;
        if delegated
            && fresh.running
            && !fresh.starting
            && !fresh.stopping
            && let Some(svc) = self.runtime.service_host.as_ref()
        {
            wait_and_retry_service_ipc(svc, &self.runtime.runtime_handle, Duration::from_secs(5))?;
        }
        let ipc_online = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.is_online());
        let ipc_connection_failed = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.connection_failed());
        let scm_confirmed_running = fresh.running && !fresh.starting && !fresh.stopping;
        fresh.ipc_online = ipc_online && scm_confirmed_running;
        fresh.ipc_connection_failed =
            !fresh.ipc_online && scm_confirmed_running && ipc_connection_failed;
        *self
            .runtime
            .cached_host_service_status
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = fresh.clone();

        if !fresh.running {
            return Err(
                "The background system service did not reach the running state. Please check the system event log or retry as an administrator".to_owned(),
            );
        }
        if fresh.starting {
            return Ok("The background system service is starting, please wait…".to_owned());
        }
        if !delegated && !is_isolated_runtime() {
            if schedule_self_relaunch_and_quit(&self.runtime.window_cmd_tx) {
                return Ok("The background system service is enabled; restarting the app to switch to service hosting mode…".to_owned());
            }
            return Err(
                "The background system service is enabled, but the automatic restart did not succeed. Please restart GhostDesk manually to switch to service hosting mode"
                    .to_owned(),
            );
        }
        Ok("The background system service is enabled and running".to_owned())
    }

    pub(super) fn set_hardware_codec_enabled_impl(
        &self,
        enabled: bool,
    ) -> Result<HardwareCodecStatusSnapshot, HardwareCodecSettingError> {
        let current = self.runtime.hardware_codec_status();
        if enabled && current.mode == HardwareCodecMode::PlatformUnsupported {
            return Ok(current);
        }
        self.runtime
            .persist_hardware_codec_preference(enabled)
            .map_err(|err| {
                HardwareCodecSettingError::local(format!(
                    "Failed to save the hardware encoding acceleration preference: {err}"
                ))
            })?;
        let _local = self.runtime.apply_local_hardware_codec_toggle(enabled);
        let service_result = if let Some(svc) = self.runtime.service_host.clone() {
            let revision = svc.record_hardware_codec_preference(enabled);
            await_off_gui(
                &self.runtime.runtime_handle,
                HARDWARE_CODEC_COORDINATION_TIMEOUT,
                async move {
                    let snap = svc.converge_hardware_codec_preference_await().await?;
                    if enabled
                        && snap.hardware_codec.as_ref().is_some_and(|dto| {
                            dto.user_enabled
                                && dto.mode
                                    == ghostdesk_infrastructure::HostHardwareCodecModeDto::SoftwareOnlyNoHardware
                                && !dto.hw_encoder
                        })
                        && let Err(err) = svc.await_hardware_codec_probe_await().await
                    {
                        tracing::warn!(
                            "Waiting for the background system service in-flight hardware codec probe to converge did not finish (keeping the converged preference): {err}"
                        );
                    }
                    Ok::<(), String>(())
                },
            )
            .map_err(|err| (revision, err))
        } else {
            Ok(())
        };
        let _ = self
            .runtime
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
        match service_result {
            Ok(()) => Ok(self.runtime.hardware_codec_status()),
            Err((revision, err)) => Err(HardwareCodecSettingError::service(
                revision,
                format!(
                    "Local settings were saved, but syncing the hardware encoding switch to the background system service failed: {err}"
                ),
            )),
        }
    }

    pub(super) fn reprobe_hardware_codecs_impl(
        &self,
    ) -> Result<HardwareCodecStatusSnapshot, String> {
        let current = self.runtime.hardware_codec_status();
        if current.mode == HardwareCodecMode::PlatformUnsupported {
            return Ok(current);
        }
        let local_status = self.runtime.reprobe_hardware_codecs(true);
        let service_result = if let Some(svc) = self.runtime.service_host.clone() {
            await_off_gui(
                &self.runtime.runtime_handle,
                HARDWARE_CODEC_COORDINATION_TIMEOUT,
                async move { svc.reprobe_hardware_codecs_await().await.map(|_| ()) },
            )
        } else {
            Ok(())
        };
        let _ = self
            .runtime
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
        match service_result {
            Ok(()) => Ok(self.runtime.hardware_codec_status()),
            Err(err) => {
                let _ = local_status;
                Err(format!(
                    "Local redetection finished, but the background system service failed to detect hardware codecs again: {err}"
                ))
            }
        }
    }

    pub(super) fn retry_host_service_connection_impl(
        &self,
    ) -> Result<HostServiceStatusSnapshot, String> {
        let Some(svc) = self.runtime.service_host.clone() else {
            return Ok(self.host_service_status_impl());
        };
        let result = await_off_gui(
            &self.runtime.runtime_handle,
            Duration::from_secs(30),
            async move { svc.retry_connect_await().await.map(|_| ()) },
        );
        let delegated = self.runtime.is_service_delegated();
        let ipc_online = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.is_online());
        let ipc_connection_failed = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.connection_failed());
        match probe_host_service_snapshot_with_ipc(delegated, ipc_online) {
            Ok(mut fresh) => {
                let scm_confirmed_running = fresh.running && !fresh.starting && !fresh.stopping;
                fresh.ipc_online = fresh.ipc_online && scm_confirmed_running;
                fresh.ipc_connection_failed =
                    !fresh.ipc_online && scm_confirmed_running && ipc_connection_failed;
                *self
                    .runtime
                    .cached_host_service_status
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = fresh.clone();
            }
            Err(err) => {
                warn!(
                    "Failed to read back the SCM service status after retrying the connection; keeping the existing status: {err}"
                );
            }
        }
        let _ = self
            .runtime
            .window_cmd_tx
            .send(WindowCommand::RefreshConsoleSnapshots);
        result?;
        Ok(self.host_service_status_impl())
    }

    pub(super) fn disable_host_service_impl(&self) -> Result<String, String> {
        let delegated = self.runtime.is_service_delegated();
        let ipc_online = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.is_online());
        let current = probe_host_service_snapshot_with_ipc(delegated, ipc_online)?;
        if current.installed {
            launch_elevated_host_driver_setup(DriverSetupAction::UninstallHostService)
                .map_err(|err| format!("Failed to disable the background system service: {err}"))?;
        }
        let ipc_online = self
            .runtime
            .service_host
            .as_ref()
            .is_some_and(|svc| svc.is_online());
        let fresh = probe_host_service_snapshot_with_ipc(delegated, ipc_online).map_err(|err| {
            format!("Failed to query the background system service status after disabling: {err}")
        })?;
        *self
            .runtime
            .cached_host_service_status
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = fresh.clone();

        if fresh.running || fresh.stopping {
            return Err("The background system service is still stopping or could not stop. Please retry later".to_owned());
        }
        if let Some(ref svc) = self.runtime.service_host {
            svc.transition_connected_online(false);
            let _ = self
                .runtime
                .window_cmd_tx
                .send(WindowCommand::RefreshConsoleSnapshots);
        }
        if self.runtime.is_service_delegated() && !is_isolated_runtime() {
            if schedule_self_relaunch_and_quit(&self.runtime.window_cmd_tx) {
                return Ok("The background system service is disabled; restarting the app to switch back to normal mode…".to_owned());
            }
            return Err(
                "The background system service is disabled, but the automatic restart did not succeed. Please restart GhostDesk manually to switch back to normal mode".to_owned(),
            );
        }
        Ok("The background system service is disabled".to_owned())
    }
}

pub(crate) fn is_isolated_runtime() -> bool {
    std::env::var_os(CONFIG_ROOT_ENV_VAR).is_some_and(|v| !v.is_empty())
}

pub(crate) fn schedule_self_relaunch_and_quit(
    window_cmd_tx: &crossbeam_channel::Sender<WindowCommand>,
) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::path::PathBuf;
        use std::process::{Command, Stdio};
        use tracing::{info, warn};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;

        let Ok(exe_path) = std::env::current_exe() else {
            return false;
        };
        let system_root = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let ps_exe = system_root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");

        let current_pid = std::process::id().to_string();
        match Command::new(&ps_exe)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "Wait-Process -Id ([int]$env:GHOSTDESK_OLD_PID) -Timeout 12 -ErrorAction SilentlyContinue; $wd = Split-Path -Parent $env:GHOSTDESK_RELAUNCH_EXE; Start-Process -FilePath $env:GHOSTDESK_RELAUNCH_EXE -WorkingDirectory $wd",
            ])
            .env("GHOSTDESK_OLD_PID", &current_pid)
            .env("GHOSTDESK_RELAUNCH_EXE", &exe_path)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => {
                if window_cmd_tx.send(WindowCommand::QuitApplication).is_ok() {
                    info!(exe = %exe_path.display(), "Scheduled a deferred desktop self-restart to finish switching to service hosting mode");
                    true
                } else {
                    warn!("The desktop window command channel is closed, so the automatic exit and restart cannot be triggered. Please restart GhostDesk manually");
                    false
                }
            }
            Err(err) => {
                warn!("Failed to schedule the desktop automatic restart. Please restart GhostDesk manually: {err}");
                false
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window_cmd_tx;
        false
    }
}
