//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle, ThreadId},
};

use ghostdesk_application::AppError;
use ghostdesk_application::ports::system::PlatformInputLockExecutor;
use ghostdesk_infrastructure::{InfraError, PhysicalInputLockService, PhysicalInputOs};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Clone)]
struct RecordingBlockInputOs {
    calls: Arc<Mutex<Vec<(bool, ThreadId)>>>,
    fail_unlock: Arc<AtomicBool>,
}

impl RecordingBlockInputOs {
    fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_unlock: Arc::new(AtomicBool::new(false)),
        }
    }

    fn calls(&self) -> Vec<(bool, ThreadId)> {
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl PhysicalInputOs for RecordingBlockInputOs {
    fn set_blocked(&self, locked: bool) -> Result<(), InfraError> {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((locked, std::thread::current().id()));
        if !locked && self.fail_unlock.load(Ordering::Acquire) {
            return Err(InfraError::SystemControl {
                action: "lock_remote_input",
                reason: "simulated BlockInput unlock failure".to_owned(),
            });
        }
        Ok(())
    }
}

type InputExecutorTask = Box<dyn FnOnce() -> Result<(), AppError> + Send>;
type InputExecutorMessage = (InputExecutorTask, mpsc::SyncSender<Result<(), AppError>>);

struct RecordingInputExecutor {
    tx: Option<mpsc::SyncSender<InputExecutorMessage>>,
    thread_id: ThreadId,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl RecordingInputExecutor {
    fn start() -> Arc<Self> {
        let (tx, rx) = mpsc::sync_channel::<InputExecutorMessage>(8);
        let (tid_tx, tid_rx) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("test-input-executor".to_owned())
            .spawn(move || {
                let _ = tid_tx.send(thread::current().id());
                while let Ok((task, reply)) = rx.recv() {
                    let _ = reply.send(task());
                }
            })
            .expect("spawn injected input thread");
        let thread_id = tid_rx.recv().expect("injected input thread ID");
        Arc::new(Self {
            tx: Some(tx),
            thread_id,
            join: Mutex::new(Some(join)),
        })
    }
}

impl PlatformInputLockExecutor for RecordingInputExecutor {
    fn execute_on_input_thread(
        &self,
        task: Box<dyn FnOnce() -> Result<(), AppError> + Send>,
    ) -> Result<(), AppError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .as_ref()
            .ok_or_else(|| AppError::Internal("injected input thread closed".to_owned()))?
            .send((task, reply_tx))
            .map_err(|_| AppError::Internal("injected input thread channel closed".to_owned()))?;
        reply_rx.recv().map_err(|_| {
            AppError::Internal("injected input thread returned no result".to_owned())
        })?
    }
}

impl Drop for RecordingInputExecutor {
    fn drop(&mut self) {
        let _ = self.tx.take();
        let join = self.join.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(join) = join {
            let _ = join.join();
        }
    }
}

#[test]
fn dedicated_thread_owns_block_input_and_merges_owner_references() -> TestResult {
    let os = RecordingBlockInputOs::new();
    let service = PhysicalInputLockService::with_os(os.clone());
    let worker = service.worker_thread_id();

    service.lock("session-a")?;
    service.lock("session-b")?;
    service.lock("session-a")?;
    let first = os.calls();
    assert_eq!(
        first.len(),
        1,
        "repeated locking must not call BlockInput(TRUE) again"
    );
    assert!(first[0].0);
    assert_eq!(first[0].1, worker, "locking must occur on dedicated thread");
    let ledger = service.snapshot_synchronized();
    assert!(ledger.held && !ledger.recovery_pending());
    assert_eq!(
        ledger.owners,
        ["session-a".to_owned(), "session-b".to_owned()]
            .into_iter()
            .collect()
    );

    service.unlock_owner("session-a")?;
    assert_eq!(
        os.calls().len(),
        1,
        "must not release OS lock early while another session holds it"
    );
    let ledger = service.snapshot_synchronized();
    assert!(ledger.held);
    assert_eq!(
        ledger.owners,
        ["session-b".to_owned()].into_iter().collect()
    );

    service.unlock_owner("session-b")?;
    let calls = os.calls();
    assert_eq!(calls.len(), 2);
    assert!(!calls[1].0);
    assert_eq!(
        calls[1].1, worker,
        "unlocking must occur on the same dedicated thread as locking"
    );
    let ledger = service.snapshot_synchronized();
    assert!(!ledger.held && !ledger.recovery_pending() && ledger.owners.is_empty());
    Ok(())
}

#[test]
fn wrong_owner_unlock_is_isolated_and_keeps_active_holder() -> TestResult {
    let os = RecordingBlockInputOs::new();
    let service = PhysicalInputLockService::with_os(os.clone());
    service.lock("session-a")?;
    let calls_before = os.calls().len();

    service.unlock_owner("session-wrong")?;
    let ledger = service.snapshot_synchronized();
    assert!(
        ledger.held,
        "mismatched owner must not release physical input lock"
    );
    assert!(ledger.owners.contains("session-a"));
    assert!(!ledger.owners.contains("session-wrong"));
    assert_eq!(
        os.calls().len(),
        calls_before,
        "mismatched owner must not trigger any OS BlockInput calls"
    );

    service.unlock_owner("session-a")?;
    let ledger = service.snapshot_synchronized();
    assert!(!ledger.held);
    assert!(!ledger.recovery_pending());
    Ok(())
}

#[test]
fn injected_input_thread_executor_routes_block_input_calls_on_worker_thread() -> TestResult {
    let os = RecordingBlockInputOs::new();
    let executor = RecordingInputExecutor::start();
    let executor_tid = executor.thread_id;
    let service =
        PhysicalInputLockService::with_os_and_executor(os.clone(), Some(executor.clone()));
    let _ = service.worker_thread_id();

    service.lock("session-a")?;
    service.unlock_owner("session-a")?;
    let calls = os.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].0 && !calls[1].0);
    assert!(
        calls.iter().all(|(_, tid)| *tid == executor_tid),
        "with injected executor, BlockInput must run on the same input thread as SendInput: {calls:?}"
    );
    Ok(())
}

#[test]
fn failed_unlock_then_new_owner_lock_then_old_owner_retry_preserves_new_holder() -> TestResult {
    let os = RecordingBlockInputOs::new();
    let service = PhysicalInputLockService::with_os(os.clone());
    service.lock("session-a")?;
    os.fail_unlock.store(true, Ordering::Release);
    service
        .unlock_owner("session-a")
        .expect_err("initial unlock failure for A must return an error");
    let ledger = service.snapshot_synchronized();
    assert!(ledger.held);
    assert!(ledger.owners.is_empty());
    assert!(ledger.recovery_owners.contains("session-a"));

    service.lock("session-b")?;
    let calls_before = os.calls().len();
    let ledger = service.snapshot_synchronized();
    assert!(ledger.held);
    assert!(ledger.owners.contains("session-b"));
    assert!(ledger.recovery_owners.contains("session-a"));

    os.fail_unlock.store(false, Ordering::Release);
    let retry_err = service
        .unlock_owner("session-a")
        .expect_err("recovery retry for A must be deferred and not unlock current holder while B still holds lock");
    assert!(
        retry_err
            .to_string()
            .contains("A valid physical input lock holder still exists")
    );
    assert_eq!(os.calls().len(), calls_before);
    let ledger = service.snapshot_synchronized();
    assert!(ledger.held && ledger.owners.contains("session-b"));

    service.unlock_owner("session-b")?;
    let ledger = service.snapshot_synchronized();
    assert!(!ledger.held);
    assert!(ledger.owners.is_empty());
    assert!(!ledger.recovery_pending());
    Ok(())
}

#[test]
fn failed_unlock_retains_ledger_obligation_until_retry_confirmed() -> TestResult {
    let os = RecordingBlockInputOs::new();
    let service = PhysicalInputLockService::with_os(os.clone());
    service.lock("session-a")?;
    os.fail_unlock.store(true, Ordering::Release);

    let err = service
        .unlock_owner("session-a")
        .expect_err("OS unlock failure must propagate error to caller");
    assert!(
        err.to_string()
            .contains("simulated BlockInput unlock failure")
    );
    let ledger = service.snapshot_synchronized();
    assert!(
        ledger.held,
        "held must not be cleared until unlock is confirmed"
    );
    assert!(ledger.recovery_pending());
    assert!(
        ledger.recovery_owners.contains("session-a"),
        "failed unlock must move owner to recovery_owners to retain recovery responsibility"
    );
    assert!(ledger.owners.is_empty());
    assert!(
        ledger
            .last_release_error
            .as_deref()
            .is_some_and(|msg| msg.contains("simulated BlockInput unlock failure"))
    );

    os.fail_unlock.store(false, Ordering::Release);
    service.retry_release()?;
    let ledger = service.snapshot_synchronized();
    assert!(!ledger.held && !ledger.recovery_pending() && ledger.owners.is_empty());
    assert!(ledger.last_release_error.is_none());
    Ok(())
}
