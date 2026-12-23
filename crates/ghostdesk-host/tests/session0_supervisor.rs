//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec},
};
use ghostdesk_host::{Session0Supervisor, SupervisorConfig};
use ghostdesk_infrastructure::{
    DesktopKind, InfraError, ManagedWorkerProcess, SessionSnapshot, SessionSupervisorBackend,
    WINDOWS_DEFAULT_DESKTOP,
};
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct CountingVirtualDisplay {
    restore_all_calls: AtomicUsize,
}

impl VirtualDisplayPort for CountingVirtualDisplay {
    fn create_or_activate(
        &self,
        _spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, AppError> {
        Ok(VirtualDisplayHandle {
            display_id: 1,
            slot: 0,
            mode: ghostdesk_domain::VirtualDisplayMode::Extend,
            token: "mock".to_owned(),
        })
    }

    fn restore_physical_topology(&self, _handle: &VirtualDisplayHandle) -> Result<(), AppError> {
        Ok(())
    }

    fn restore_all(&self) -> Result<(), AppError> {
        self.restore_all_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct MockWorkerHandle {
    pid: u32,
    session_id: u32,
    desktop: String,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

impl ManagedWorkerProcess for MockWorkerHandle {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn session_id(&self) -> u32 {
        self.session_id
    }

    fn desktop(&self) -> &str {
        &self.desktop
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn terminate(&mut self, _deadline: Duration) -> Result<(), InfraError> {
        self.alive.store(false, Ordering::SeqCst);
        self.terminated.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Clone)]
struct SpawnRecord {
    session_id: u32,
    desktop: String,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

struct MockSessionBackend {
    snapshot: Mutex<SessionSnapshot>,
    fail_next_spawns: AtomicUsize,
    next_pid: AtomicU32,
    spawns: Mutex<Vec<SpawnRecord>>,
}

impl MockSessionBackend {
    fn new(initial: SessionSnapshot) -> Self {
        Self {
            snapshot: Mutex::new(initial),
            fail_next_spawns: AtomicUsize::new(0),
            next_pid: AtomicU32::new(1000),
            spawns: Mutex::new(Vec::new()),
        }
    }

    fn set_snapshot(&self, next: SessionSnapshot) {
        if let Ok(mut guard) = self.snapshot.lock() {
            *guard = next;
        }
    }

    fn spawns(&self) -> Vec<SpawnRecord> {
        self.spawns
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl SessionSupervisorBackend for MockSessionBackend {
    fn query_session(&self) -> SessionSnapshot {
        self.snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(SessionSnapshot {
                active_console_session_id: None,
                desktop: DesktopKind::Disconnected,
                session_locked: false,
            })
    }

    fn spawn_worker(
        &self,
        session_id: u32,
        desktop: &str,
    ) -> Result<Box<dyn ManagedWorkerProcess>, InfraError> {
        let remaining_failures = self.fail_next_spawns.load(Ordering::SeqCst);
        if remaining_failures > 0 {
            self.fail_next_spawns.fetch_sub(1, Ordering::SeqCst);
            return Err(InfraError::invalid_input(
                "mock_spawn",
                "simulated transient spawn failure",
            ));
        }
        let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
        let alive = Arc::new(AtomicBool::new(true));
        let terminated = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.spawns.lock() {
            guard.push(SpawnRecord {
                session_id,
                desktop: desktop.to_owned(),
                alive: Arc::clone(&alive),
                terminated: Arc::clone(&terminated),
            });
        }
        Ok(Box::new(MockWorkerHandle {
            pid,
            session_id,
            desktop: desktop.to_owned(),
            alive,
            terminated,
        }))
    }
}

fn fast_supervisor_config() -> SupervisorConfig {
    SupervisorConfig {
        poll_interval: Duration::from_millis(15),
        worker_stop_timeout: Duration::from_millis(200),
        initial_restart_backoff: Duration::from_millis(15),
        max_restart_backoff: Duration::from_millis(60),
        shutdown_budget: Duration::from_secs(2),
    }
}

async fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if predicate() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    predicate()
}

#[tokio::test]
async fn supervisor_handles_session_switch_uac_crash_and_shutdown_restore() -> TestResult {
    let backend = Arc::new(MockSessionBackend::new(SessionSnapshot {
        active_console_session_id: Some(1),
        desktop: DesktopKind::InteractiveDefault,
        session_locked: false,
    }));
    let vdisp = Arc::new(CountingVirtualDisplay::default());
    let supervisor = Arc::new(Session0Supervisor::new(
        Arc::clone(&backend) as Arc<dyn SessionSupervisorBackend>,
        Arc::clone(&vdisp) as Arc<dyn VirtualDisplayPort>,
        fast_supervisor_config(),
    ));
    let wake = supervisor.wake_handle();
    let cancel = CancellationToken::new();

    let sup_task = {
        let sup = Arc::clone(&supervisor);
        let tok = cancel.clone();
        tokio::spawn(async move { sup.run(tok).await })
    };

    assert!(wait_until(Duration::from_secs(1), || backend.spawns().len() == 1).await);
    let first = &backend.spawns()[0];
    assert_eq!(first.session_id, 1);
    assert_eq!(first.desktop, WINDOWS_DEFAULT_DESKTOP);

    let first_terminated = Arc::clone(&backend.spawns()[0].terminated);
    backend.set_snapshot(SessionSnapshot {
        active_console_session_id: Some(1),
        desktop: DesktopKind::SecureWinlogon,
        session_locked: true,
    });
    wake.notify_one();
    assert!(
        wait_until(Duration::from_secs(1), || {
            supervisor.metrics().secure_desktop_transitions >= 1
        })
        .await
    );
    assert!(!first_terminated.load(Ordering::SeqCst));
    assert_eq!(backend.spawns().len(), 1);

    let restores_before_crash = vdisp.restore_all_calls.load(Ordering::SeqCst);
    backend.spawns()[0].alive.store(false, Ordering::SeqCst);
    wake.notify_one();
    assert!(wait_until(Duration::from_secs(1), || backend.spawns().len() == 2).await);
    assert!(vdisp.restore_all_calls.load(Ordering::SeqCst) > restores_before_crash);
    assert_eq!(supervisor.metrics().crash_restarts, 1);
    assert_eq!(backend.spawns()[1].session_id, 1);
    assert_eq!(backend.spawns()[1].desktop, WINDOWS_DEFAULT_DESKTOP);

    let recovered_terminated = Arc::clone(&backend.spawns()[1].terminated);
    backend.set_snapshot(SessionSnapshot {
        active_console_session_id: Some(1),
        desktop: DesktopKind::InteractiveDefault,
        session_locked: false,
    });
    wake.notify_one();
    assert!(
        wait_until(Duration::from_secs(1), || {
            supervisor.metrics().secure_desktop_transitions >= 2
        })
        .await
    );
    assert!(!recovered_terminated.load(Ordering::SeqCst));
    assert_eq!(backend.spawns().len(), 2);

    let old_terminated = Arc::clone(&backend.spawns()[1].terminated);
    backend.set_snapshot(SessionSnapshot {
        active_console_session_id: Some(2),
        desktop: DesktopKind::InteractiveDefault,
        session_locked: false,
    });
    wake.notify_one();
    assert!(wait_until(Duration::from_secs(1), || backend.spawns().len() == 3).await);
    assert!(old_terminated.load(Ordering::SeqCst));
    assert_eq!(backend.spawns()[2].session_id, 2);
    assert_eq!(backend.spawns()[2].desktop, WINDOWS_DEFAULT_DESKTOP);
    assert_eq!(supervisor.metrics().session_switches, 1);

    let last_terminated = Arc::clone(&backend.spawns()[2].terminated);
    let restores_before_stop = vdisp.restore_all_calls.load(Ordering::SeqCst);
    cancel.cancel();
    sup_task.await??;
    assert!(last_terminated.load(Ordering::SeqCst));
    assert!(vdisp.restore_all_calls.load(Ordering::SeqCst) > restores_before_stop);
    Ok(())
}

#[tokio::test]
async fn supervisor_recovers_from_spawn_failure_and_console_disconnect() -> TestResult {
    let backend = Arc::new(MockSessionBackend::new(SessionSnapshot {
        active_console_session_id: Some(3),
        desktop: DesktopKind::InteractiveDefault,
        session_locked: false,
    }));
    backend.fail_next_spawns.store(2, Ordering::SeqCst);

    let vdisp = Arc::new(CountingVirtualDisplay::default());
    let supervisor = Arc::new(Session0Supervisor::new(
        Arc::clone(&backend) as Arc<dyn SessionSupervisorBackend>,
        Arc::clone(&vdisp) as Arc<dyn VirtualDisplayPort>,
        fast_supervisor_config(),
    ));
    let wake = supervisor.wake_handle();
    let cancel = CancellationToken::new();

    let sup_task = {
        let sup = Arc::clone(&supervisor);
        let tok = cancel.clone();
        tokio::spawn(async move { sup.run(tok).await })
    };

    assert!(wait_until(Duration::from_secs(1), || backend.spawns().len() == 1).await);
    let worker_terminated = Arc::clone(&backend.spawns()[0].terminated);

    backend.set_snapshot(SessionSnapshot {
        active_console_session_id: None,
        desktop: DesktopKind::Disconnected,
        session_locked: false,
    });
    wake.notify_one();
    assert!(
        wait_until(Duration::from_secs(1), || worker_terminated
            .load(Ordering::SeqCst))
        .await
    );
    assert!(vdisp.restore_all_calls.load(Ordering::SeqCst) >= 1);

    cancel.cancel();
    sup_task.await??;
    Ok(())
}
