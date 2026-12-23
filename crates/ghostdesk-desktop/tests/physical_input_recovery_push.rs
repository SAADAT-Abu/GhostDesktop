#![cfg(windows)]
//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::ThreadId,
    time::Duration,
};

use ghostdesk_application::{AppError, ports::system::PlatformInputLockExecutor};
use ghostdesk_infrastructure::{
    InfraError, PhysicalInputLockService, PhysicalInputOs, PrivacyStatePushRegistration,
    install_global_physical_input_executor,
};
use ghostdesk_media::{InputInjectorFactory, WinSendInputWorker, shared_win_sendinput_worker};

type TestResult = Result<(), Box<dyn Error>>;

struct RecordingOs {
    calls: Arc<Mutex<Vec<(bool, ThreadId)>>>,
    fail_unlock: Arc<AtomicBool>,
}

impl PhysicalInputOs for RecordingOs {
    fn set_blocked(&self, locked: bool) -> Result<(), InfraError> {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((locked, std::thread::current().id()));
        if !locked && self.fail_unlock.load(Ordering::Acquire) {
            return Err(InfraError::SystemControl {
                action: "lock_remote_input",
                reason: "simulated BlockInput release failure".to_owned(),
            });
        }
        Ok(())
    }
}

#[test]
fn global_executor_install_is_idempotent_and_worker_thread_matches_block_input() -> TestResult {
    let shared = shared_win_sendinput_worker();
    let injector = InputInjectorFactory::create_windows_sendinput_injector(Vec::new())?;
    assert!(
        std::ptr::eq(shared.as_ref(), injector.worker()),
        "desktop SendInput injector must use the process-wide shared input thread"
    );
    let window_engine = ghostdesk_media::input::win_window_input::WindowInputEngine::default();
    assert!(
        std::ptr::eq(shared.as_ref(), window_engine.worker()),
        "standalone app window input engine must use the same process-wide shared input thread"
    );

    install_global_physical_input_executor(shared.clone())?;
    install_global_physical_input_executor(shared.clone())?;
    let other = Arc::new(WinSendInputWorker::new());
    assert!(
        install_global_physical_input_executor(other).is_err(),
        "installing a different executor twice must reject overwrite with a clear conflict error"
    );

    let probe = shared.probe_worker_thread()?;
    assert_eq!(probe.thread_name.as_deref(), Some("ghostdesk-win-input"));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let os = RecordingOs {
        calls: Arc::clone(&calls),
        fail_unlock: Arc::new(AtomicBool::new(false)),
    };
    let service = PhysicalInputLockService::with_os_and_executor(os, Some(shared));
    service.lock("desktop-session")?;
    service.unlock_owner("desktop-session")?;
    let recorded = calls.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[0].0 && !recorded[1].0);
    assert!(
        recorded.iter().all(|(_, tid)| *tid == probe.thread_id),
        "BlockInput caller thread must match WinSendInputWorker thread ID: {recorded:?}, probe={:?}",
        probe.thread_id
    );
    Ok(())
}

#[test]
fn automatic_input_lock_recovery_notifies_security_push_callbacks() -> TestResult {
    let (tx, rx) = mpsc::channel();
    let _registration = PrivacyStatePushRegistration::new(Arc::new(move || {
        let _ = tx.send(());
    }));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let fail_unlock = Arc::new(AtomicBool::new(true));
    let service = PhysicalInputLockService::with_os(RecordingOs {
        calls,
        fail_unlock: Arc::clone(&fail_unlock),
    });
    service.lock("recovery-session")?;
    service.unlock_owner("recovery-session").expect_err(
        "initial release failure must return an error and retain recovery responsibility",
    );
    assert!(service.ledger().recovery_pending());
    fail_unlock.store(false, Ordering::Release);

    rx.recv_timeout(Duration::from_secs(2)).map_err(|err| {
        AppError::Timeout(format!("timed out waiting for auto-recovery push: {err}"))
    })?;
    let ledger = service.ledger();
    assert!(!ledger.held && !ledger.recovery_pending());
    Ok(())
}

#[test]
fn duplicate_installed_worker_type_remains_platform_executor() {
    fn assert_executor<T: PlatformInputLockExecutor>() {}
    assert_executor::<WinSendInputWorker>();
}
