//! Windows service entry points: install, uninstall and the Session 0 supervisor process.
//!
//! macOS compiles this too and gets a clear "unsupported" error from the infrastructure layer; Linux
//! has its own service in `linux_login_service`.
//!
//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::{AppError, ports::media::VirtualDisplayPort};
use ghostdesk_infrastructure::{
    DataDirLayout, InfraError, ServiceDispatchHooks, SystemVirtualDisplayPort,
    WindowsServiceConfig, WindowsSessionSupervisorBackend, create_audio_endpoint_port,
    ensure_service_data_dir_acl, install_or_update_windows_service, run_windows_service_dispatcher,
    uninstall_windows_service, virtual_display_state_path,
};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::{
    cli::HostCliOptions,
    service_runner::{
        VirtualDisplayRestoreGuard, build_tokio_runtime, cleanup_service_state_for_layout,
        resolve_layout,
    },
    supervisor::{Session0Supervisor, SupervisorConfig},
    terminal_security::{TerminalHelperSpawner, WindowsTerminalHelperSpawner},
};

pub(crate) fn install(options: HostCliOptions) -> Result<(), AppError> {
    let mut config = WindowsServiceConfig::for_current_exe(&options.service_name)?;
    let resolved_root = match options.config_root {
        Some(root) => root,
        None if cfg!(windows) => DataDirLayout::resolve_windows_service_default()?
            .root()
            .to_path_buf(),
        None => DataDirLayout::resolve_default()?.root().to_path_buf(),
    };
    config.config_root = Some(resolved_root);
    install_or_update_windows_service(&config)?;
    info!(
        service = %config.service_name,
        config_root = ?config.config_root,
        "The Windows host service was installed and started"
    );
    Ok(())
}

pub(crate) fn uninstall(options: &HostCliOptions) -> Result<(), AppError> {
    uninstall_windows_service(&options.service_name)?;
    cleanup_service_state_on_uninstall(options);
    info!(service = %options.service_name, "The Windows host service was uninstalled");
    Ok(())
}

fn cleanup_service_state_on_uninstall(options: &HostCliOptions) {
    let layout = match resolve_layout(options) {
        Ok(layout) => layout,
        Err(err) => {
            warn!(
                "Failed to resolve the service directory while uninstalling the service; skipping state cleanup: {err}"
            );
            return;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            warn!(
                "Failed to initialize the async runtime to clean up state while uninstalling the service: {err}"
            );
            return;
        }
    };
    rt.block_on(cleanup_service_state_for_layout(&layout));
}

pub(crate) fn run(options: HostCliOptions) -> Result<(), AppError> {
    let layout = resolve_layout(&options)?;
    if !options.loopback_only {
        let _ = ensure_service_data_dir_acl(layout.root());
    }
    let exe_path = std::env::current_exe().map_err(|err| {
        AppError::from(InfraError::storage_io(
            "Get the service executable path",
            err,
        ))
    })?;
    let mut base_worker_args = vec![
        "--config-root".to_owned(),
        layout.root().to_string_lossy().into_owned(),
    ];
    if options.loopback_only {
        base_worker_args.push("--loopback-only".to_owned());
    }
    if options.disable_hw_codec {
        base_worker_args.push("--disable-hw-codec".to_owned());
    }

    let backend = Arc::new(WindowsSessionSupervisorBackend::new(
        exe_path.clone(),
        base_worker_args,
    ));
    let vdisp_state_path = virtual_display_state_path(layout.root());
    let sys_vdisp = Arc::new(SystemVirtualDisplayPort::with_state_file(vdisp_state_path));
    if !options.loopback_only
        && let Err(err) = sys_vdisp.startup_self_heal()
    {
        warn!(
            "The headless host failed to restore the previous virtual display state in the startup self-check: {err}"
        );
    }
    let virtual_display: Arc<dyn VirtualDisplayPort> =
        Arc::clone(&sys_vdisp) as Arc<dyn VirtualDisplayPort>;
    let audio_endpoint = create_audio_endpoint_port(layout.root());
    let _ = audio_endpoint.recover_stale_endpoint_on_startup();
    let helper_spawner: Arc<dyn TerminalHelperSpawner> = Arc::new(
        WindowsTerminalHelperSpawner::new(exe_path, layout.root().to_path_buf()),
    );

    let supervisor = Arc::new(
        Session0Supervisor::new(
            backend,
            Arc::clone(&virtual_display),
            SupervisorConfig::default(),
        )
        .with_audio_endpoint(Arc::clone(&audio_endpoint))
        .with_terminal_helper(helper_spawner, layout.root().to_path_buf()),
    );

    let stop_cancel = CancellationToken::new();
    let stop_trigger = stop_cancel.clone();
    let wake_handle = supervisor.wake_handle();
    let supervisor_for_body = Arc::clone(&supervisor);
    let vdisp_for_body = Arc::clone(&virtual_display);
    let audio_for_body = Arc::clone(&audio_endpoint);

    let hooks = ServiceDispatchHooks {
        on_stop: Arc::new(move || {
            stop_trigger.cancel();
        }),
        on_session_change: Arc::new(move |event_type| {
            info!(
                event_type,
                "SCM reported a console session change; waking the Session 0 supervisor immediately"
            );
            wake_handle.notify_one();
        }),
        run_body: Box::new(move || {
            let _restore_guard =
                VirtualDisplayRestoreGuard::new(vdisp_for_body).with_audio_endpoint(audio_for_body);
            let rt = build_tokio_runtime().map_err(|err| InfraError::InvalidInput {
                field: "tokio_runtime",
                reason: err.to_string(),
            })?;
            rt.block_on(async move { supervisor_for_body.run(stop_cancel).await })
                .map_err(|err| InfraError::InvalidInput {
                    field: "session0_supervisor",
                    reason: err.to_string(),
                })
        }),
    };

    run_windows_service_dispatcher(&options.service_name, hooks).map_err(|err| {
        error!("The Windows SCM service failed: {err}");
        AppError::from(err)
    })
}
