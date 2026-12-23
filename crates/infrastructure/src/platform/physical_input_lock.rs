//! @author kongweiguang

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use ghostdesk_application::{AppError, ports::system::PlatformInputLockExecutor};

use crate::error::InfraError;

const RECOVERY_RETRY_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhysicalInputLockLedger {
    pub held: bool,
    pub owners: BTreeSet<String>,
    pub recovery_owners: BTreeSet<String>,
    pub last_release_error: Option<String>,
    pub owning_thread: Option<String>,
}

impl PhysicalInputLockLedger {
    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn recovery_pending(&self) -> bool {
        !self.recovery_owners.is_empty()
    }

    pub fn recovery_pending_for_owner(&self, owner: &str) -> bool {
        self.recovery_owners.contains(owner)
    }

    pub fn has_active_lock(&self) -> bool {
        self.held && !self.owners.is_empty()
    }

    pub fn has_active_lock_for_owner(&self, owner: &str) -> bool {
        self.held && self.owners.contains(owner)
    }

    pub fn needs_cleanup_on_exit(&self) -> bool {
        self.held || !self.owners.is_empty() || !self.recovery_owners.is_empty()
    }
}

pub trait PhysicalInputOs: Send + Sync + 'static {
    fn set_blocked(&self, locked: bool) -> Result<(), InfraError>;
}

#[derive(Default)]
pub struct SystemBlockInputOs;

impl PhysicalInputOs for SystemBlockInputOs {
    fn set_blocked(&self, locked: bool) -> Result<(), InfraError> {
        #[cfg(windows)]
        {
            crate::platform::win_power_win32::call_block_input_on_current_thread(locked)
        }
        #[cfg(not(windows))]
        {
            let _ = locked;
            Err(InfraError::Unsupported {
                feature: "lock_remote_input",
                reason: "Win32 BlockInput physical keyboard and mouse locking is not supported on non-Windows platforms".to_owned(),
            })
        }
    }
}

enum InputLockCommand {
    Lock {
        owner: String,
        ticket: Option<ghostdesk_application::SecurityCommandTicket>,
        reply: mpsc::Sender<Result<(), InfraError>>,
    },
    UnlockOwner {
        owner: String,
        ticket: Option<ghostdesk_application::SecurityCommandTicket>,
        reply: mpsc::Sender<Result<(), InfraError>>,
    },
    UnlockAll {
        reply: mpsc::Sender<Result<(), InfraError>>,
    },
    RetryRelease {
        reply: mpsc::Sender<Result<(), InfraError>>,
    },
    Shutdown,
}

pub struct PhysicalInputLockService {
    tx: mpsc::Sender<InputLockCommand>,
    published: Arc<Mutex<PhysicalInputLockLedger>>,
    join: Mutex<Option<JoinHandle<()>>>,
    thread_id: thread::ThreadId,
}

struct WorkerContext {
    os: Arc<dyn PhysicalInputOs>,
    executor: Option<Arc<dyn PlatformInputLockExecutor>>,
    ledger: Arc<Mutex<PhysicalInputLockLedger>>,
    published: Arc<Mutex<PhysicalInputLockLedger>>,
}

impl PhysicalInputLockService {
    pub fn with_os<O: PhysicalInputOs>(os: O) -> Arc<Self> {
        Self::with_os_and_executor(os, None)
    }

    pub fn with_os_and_executor<O: PhysicalInputOs>(
        os: O,
        executor: Option<Arc<dyn PlatformInputLockExecutor>>,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<InputLockCommand>();
        let ledger = Arc::new(Mutex::new(PhysicalInputLockLedger::default()));
        let published = Arc::new(Mutex::new(PhysicalInputLockLedger::default()));
        let (ready_tx, ready_rx) = mpsc::channel::<thread::ThreadId>();
        let context = WorkerContext {
            os: Arc::new(os),
            executor,
            ledger,
            published: Arc::clone(&published),
        };
        let join = thread::Builder::new()
            .name("ghostdesk-physical-input-lock".to_owned())
            .spawn(move || {
                let tid = thread::current().id();
                let _ = ready_tx.send(tid);
                run_lock_worker(rx, context);
            })
            .expect("Failed to start the physical input lock thread");
        let thread_id = ready_rx
            .recv()
            .expect("Failed to initialize the physical input lock thread");
        Arc::new(Self {
            tx,
            published,
            join: Mutex::new(Some(join)),
            thread_id,
        })
    }

    pub fn worker_thread_id(&self) -> thread::ThreadId {
        self.thread_id
    }

    pub fn ledger(&self) -> PhysicalInputLockLedger {
        self.published
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn snapshot_synchronized(&self) -> PhysicalInputLockLedger {
        self.ledger()
    }

    pub fn lock(&self, owner: &str) -> Result<(), InfraError> {
        self.send_checked(|reply| InputLockCommand::Lock {
            owner: owner.to_owned(),
            ticket: None,
            reply,
        })
    }

    pub fn lock_with_ticket(
        &self,
        owner: &str,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        self.send_checked(|reply| InputLockCommand::Lock {
            owner: owner.to_owned(),
            ticket: Some(ticket.clone()),
            reply,
        })
    }

    pub fn unlock_owner(&self, owner: &str) -> Result<(), InfraError> {
        self.send_checked(|reply| InputLockCommand::UnlockOwner {
            owner: owner.to_owned(),
            ticket: None,
            reply,
        })
    }

    pub fn unlock_owner_with_ticket(
        &self,
        owner: &str,
        ticket: &ghostdesk_application::SecurityCommandTicket,
    ) -> Result<(), InfraError> {
        self.send_checked(|reply| InputLockCommand::UnlockOwner {
            owner: owner.to_owned(),
            ticket: Some(ticket.clone()),
            reply,
        })
    }

    pub fn unlock_all(&self) -> Result<(), InfraError> {
        self.send_checked(|reply| InputLockCommand::UnlockAll { reply })
    }

    pub fn retry_release(&self) -> Result<(), InfraError> {
        self.send_checked(|reply| InputLockCommand::RetryRelease { reply })
    }

    fn send_checked(
        &self,
        build: impl FnOnce(mpsc::Sender<Result<(), InfraError>>) -> InputLockCommand,
    ) -> Result<(), InfraError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(build(reply))
            .map_err(|_| InfraError::SystemControl {
                action: "lock_remote_input",
                reason: "The physical input lock dedicated thread has exited".to_owned(),
            })?;
        rx.recv().map_err(|_| InfraError::SystemControl {
            action: "lock_remote_input",
            reason: "The physical input lock dedicated thread returned no result".to_owned(),
        })?
    }
}

impl Drop for PhysicalInputLockService {
    fn drop(&mut self) {
        let _ = self.tx.send(InputLockCommand::Shutdown);
        if let Ok(mut guard) = self.join.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

fn ensure_input_lock_allowed(
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Result<(), InfraError> {
    let res = match ticket {
        Some(ticket) => ticket.check(),
        None => ghostdesk_application::ensure_platform_security_effect_allowed(),
    };
    res.map_err(|err| InfraError::SystemControl {
        action: "lock_remote_input",
        reason: err.to_string(),
    })
}

fn perform_block(
    context: &WorkerContext,
    locked: bool,
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Result<(), InfraError> {
    ensure_input_lock_allowed(ticket)?;
    if let Some(executor) = &context.executor {
        let os = Arc::clone(&context.os);
        let ticket = ticket.cloned();
        return executor
            .execute_on_input_thread(Box::new(move || {
                ensure_input_lock_allowed(ticket.as_ref()).map_err(AppError::from)?;
                os.set_blocked(locked).map_err(AppError::from)?;
                if let Some(ticket) = &ticket {
                    ticket.note_effect_committed();
                }
                Ok(())
            }))
            .map_err(|err| InfraError::SystemControl {
                action: "lock_remote_input",
                reason: err.to_string(),
            });
    }
    context.os.set_blocked(locked)?;
    if let Some(ticket) = ticket {
        ticket.note_effect_committed();
    }
    Ok(())
}

fn publish_ledger(context: &WorkerContext) {
    let snapshot = context
        .ledger
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    *context.published.lock().unwrap_or_else(|p| p.into_inner()) = snapshot;
}

fn notify_if_recovered(before_pending: bool, context: &WorkerContext) {
    if !before_pending {
        return;
    }
    let recovered = !context
        .ledger
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .recovery_pending();
    if recovered {
        #[cfg(windows)]
        crate::platform::win_privacy_curtain_gui::confirm_input_lock_resource_recovered();
    }
}

fn run_lock_worker(rx: mpsc::Receiver<InputLockCommand>, context: WorkerContext) {
    loop {
        let command = match rx.recv_timeout(RECOVERY_RETRY_INTERVAL) {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let pending = context
                    .ledger
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .recovery_pending();
                let has_active = context
                    .ledger
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .has_active_lock();
                if pending && !has_active {
                    let result = handle_retry_release(&context, None);
                    publish_ledger(&context);
                    notify_if_recovered(true, &context);
                    if let Err(err) = result {
                        let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
                        state.last_release_error = Some(err.to_string());
                    }
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match command {
            InputLockCommand::Lock {
                owner,
                ticket,
                reply,
            } => {
                let before = context
                    .ledger
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .recovery_pending();
                let result = handle_lock(&context, &owner, ticket.as_ref());
                publish_ledger(&context);
                notify_if_recovered(before, &context);
                let _ = reply.send(result);
            }
            InputLockCommand::UnlockOwner {
                owner,
                ticket,
                reply,
            } => {
                let before = context
                    .ledger
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .recovery_pending();
                let result = handle_unlock_owner(&context, &owner, ticket.as_ref());
                publish_ledger(&context);
                notify_if_recovered(before, &context);
                let _ = reply.send(result);
            }
            InputLockCommand::UnlockAll { reply } => {
                let before = context
                    .ledger
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .recovery_pending();
                let result = handle_unlock_all(&context);
                publish_ledger(&context);
                notify_if_recovered(before, &context);
                let _ = reply.send(result);
            }
            InputLockCommand::RetryRelease { reply } => {
                let before = context
                    .ledger
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .recovery_pending();
                let result = handle_retry_release(&context, None);
                publish_ledger(&context);
                notify_if_recovered(before, &context);
                let _ = reply.send(result);
            }
            InputLockCommand::Shutdown => {
                let _ = handle_unlock_all(&context);
                publish_ledger(&context);
                break;
            }
        }
    }
}

fn handle_lock(
    context: &WorkerContext,
    owner: &str,
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Result<(), InfraError> {
    ensure_input_lock_allowed(ticket)?;
    let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
    if state.held {
        state.recovery_owners.remove(owner);
        state.owners.insert(owner.to_owned());
        return Ok(());
    }
    drop(state);
    perform_block(context, true, ticket)?;
    if let Some(ticket) = ticket {
        ticket.record_outcome(true);
    }
    let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
    state.held = true;
    state.owners.clear();
    state.recovery_owners.clear();
    state.owners.insert(owner.to_owned());
    state.last_release_error = None;
    state.owning_thread = Some(format!("{:?}", thread::current().id()));
    Ok(())
}

fn handle_unlock_owner(
    context: &WorkerContext,
    owner: &str,
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Result<(), InfraError> {
    ensure_input_lock_allowed(ticket)?;
    enum UnlockDecision {
        Noop,
        RetryReleased,
        ReleaseNow,
    }
    let decision = {
        let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
        let was_active = state.owners.remove(owner);
        if !was_active && state.recovery_owners.contains(owner) {
            UnlockDecision::RetryReleased
        } else if was_active && state.owners.is_empty() && (state.held || state.recovery_pending())
        {
            UnlockDecision::ReleaseNow
        } else {
            UnlockDecision::Noop
        }
    };
    match decision {
        UnlockDecision::Noop => return Ok(()),
        UnlockDecision::RetryReleased => return handle_retry_release(context, ticket),
        UnlockDecision::ReleaseNow => {}
    }
    match perform_block(context, false, ticket) {
        Ok(()) => {
            if let Some(ticket) = ticket {
                ticket.record_outcome(false);
            }
            let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
            state.held = false;
            state.owners.clear();
            state.recovery_owners.clear();
            state.last_release_error = None;
            Ok(())
        }
        Err(err) => {
            let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
            state.recovery_owners.insert(owner.to_owned());
            let drained = std::mem::take(&mut state.owners);
            state.recovery_owners.extend(drained);
            state.last_release_error = Some(err.to_string());
            Err(err)
        }
    }
}

fn handle_unlock_all(context: &WorkerContext) -> Result<(), InfraError> {
    let needs_unlock = {
        let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
        if !state.held && !state.recovery_pending() {
            state.owners.clear();
            return Ok(());
        }
        true
    };
    if !needs_unlock {
        return Ok(());
    }
    match perform_block(context, false, None) {
        Ok(()) => {
            let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
            state.held = false;
            state.owners.clear();
            state.recovery_owners.clear();
            state.last_release_error = None;
            Ok(())
        }
        Err(err) => {
            let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
            let drained = std::mem::take(&mut state.owners);
            state.recovery_owners.extend(drained);
            state.last_release_error = Some(err.to_string());
            Err(err)
        }
    }
}

fn handle_retry_release(
    context: &WorkerContext,
    ticket: Option<&ghostdesk_application::SecurityCommandTicket>,
) -> Result<(), InfraError> {
    ensure_input_lock_allowed(ticket)?;
    let (pending, has_active) = {
        let state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
        (state.recovery_pending(), state.has_active_lock())
    };
    if !pending {
        return Ok(());
    }
    if has_active {
        return Err(InfraError::Conflict {
            reason: "A valid physical input lock holder still exists; restore retries for the revoked owner were deferred".to_owned(),
        });
    }
    match perform_block(context, false, ticket) {
        Ok(()) => {
            if let Some(ticket) = ticket {
                ticket.record_outcome(false);
            }
            let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
            state.held = false;
            state.owners.clear();
            state.recovery_owners.clear();
            state.last_release_error = None;
            Ok(())
        }
        Err(err) => {
            let mut state = context.ledger.lock().unwrap_or_else(|p| p.into_inner());
            state.last_release_error = Some(err.to_string());
            Err(err)
        }
    }
}

static GLOBAL_INPUT_LOCK: OnceLock<Arc<PhysicalInputLockService>> = OnceLock::new();
static GLOBAL_INPUT_EXECUTOR: OnceLock<Mutex<Option<Arc<dyn PlatformInputLockExecutor>>>> =
    OnceLock::new();

pub fn install_global_physical_input_executor(
    executor: Arc<dyn PlatformInputLockExecutor>,
) -> Result<(), InfraError> {
    let slot = GLOBAL_INPUT_EXECUTOR.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = guard.as_ref() {
        if Arc::ptr_eq(existing, &executor) {
            return Ok(());
        }
        return Err(InfraError::Conflict {
            reason: "A different physical input lock executor is already installed; refusing to overwrite the existing thread contract".to_owned(),
        });
    }
    if GLOBAL_INPUT_LOCK.get().is_some() {
        return Err(InfraError::Conflict {
            reason: "The physical input lock global service is already initialized; the thread executor cannot be replaced".to_owned(),
        });
    }
    *guard = Some(executor);
    Ok(())
}

pub fn global_physical_input_lock() -> &'static Arc<PhysicalInputLockService> {
    GLOBAL_INPUT_LOCK.get_or_init(|| {
        let executor = GLOBAL_INPUT_EXECUTOR
            .get()
            .and_then(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).clone());
        PhysicalInputLockService::with_os_and_executor(SystemBlockInputOs, executor)
    })
}

#[cfg(windows)]
pub(crate) fn set_locked(locked: bool) -> Result<(), InfraError> {
    if locked {
        global_physical_input_lock().lock("host")
    } else {
        global_physical_input_lock().unlock_owner("host")
    }
}

#[cfg(windows)]
pub(crate) fn set_locked_for_owner(locked: bool, owner: &str) -> Result<(), InfraError> {
    if locked {
        global_physical_input_lock().lock(owner)
    } else {
        global_physical_input_lock().unlock_owner(owner)
    }
}

#[cfg(windows)]
pub(crate) fn set_locked_for_owner_with_ticket(
    locked: bool,
    owner: &str,
    ticket: &ghostdesk_application::SecurityCommandTicket,
) -> Result<(), InfraError> {
    if locked {
        global_physical_input_lock().lock_with_ticket(owner, ticket)
    } else {
        global_physical_input_lock().unlock_owner_with_ticket(owner, ticket)
    }
}

#[cfg(windows)]
pub(crate) fn force_unlock_all() -> Result<(), InfraError> {
    global_physical_input_lock().unlock_all()
}

pub fn global_physical_input_lock_ledger() -> PhysicalInputLockLedger {
    global_physical_input_lock().ledger()
}

pub fn retry_global_physical_input_unlock() -> Result<(), InfraError> {
    global_physical_input_lock().retry_release()
}
