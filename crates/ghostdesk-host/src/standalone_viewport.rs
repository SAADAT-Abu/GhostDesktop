//! @author kongweiguang

use ghostdesk_application::{
    WindowDiscoveryPort, WindowInstanceToken, host::standalone_app::WindowSession,
};
use ghostdesk_infrastructure::{
    HostViewportFitController, platform::win_window_discovery::WinWindowDiscoveryAdapter,
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
#[path = "../tests/suites/standalone_viewport.rs"]
mod tests;

struct Binding {
    generation: u64,
    token: WindowInstanceToken,
}

struct Work {
    token: WindowInstanceToken,
    kind: IntentKind,
    binding: Option<Weak<Binding>>,
}

impl Work {
    fn current(&self) -> bool {
        self.binding
            .as_ref()
            .is_none_or(|binding| binding.strong_count() != 0)
    }
}

pub(super) enum IntentKind {
    Resize(u32, u32),
    Restore,
}

pub(super) struct Intent {
    pub id: u64,
    pub generation: u64,
    pub token: WindowInstanceToken,
    pub kind: IntentKind,
}

#[derive(Default)]
pub(super) struct PendingIntents(VecDeque<Intent>);

impl PendingIntents {
    pub fn push(&mut self, intent: Intent) -> bool {
        if self.0.len() >= 64 {
            return false;
        }
        self.0.push_back(intent);
        true
    }

    pub(super) fn reconcile(&mut self, session: &WindowSession) {
        self.0.retain(|intent| {
            session
                .target(intent.id, intent.generation)
                .is_some_and(|window| window.token == intent.token)
        });
    }

    pub fn pop(&mut self) -> Option<Intent> {
        self.0.pop_front()
    }
}

#[derive(Default)]
pub(super) struct DetachedRestores {
    pending: Vec<WindowInstanceToken>,
    retry_on_failure: HashMap<WindowInstanceToken, bool>,
}

impl DetachedRestores {
    pub(super) fn defer(&mut self, token: WindowInstanceToken) {
        if !self.pending.contains(&token) {
            self.pending.push(token);
        }
    }

    pub(super) fn dispatch(&mut self, mut submit: impl FnMut(WindowInstanceToken) -> bool) {
        self.pending.retain(|token| {
            if self.retry_on_failure.contains_key(token) || !submit(token.clone()) {
                return true;
            }
            self.retry_on_failure.insert(token.clone(), true);
            false
        });
    }

    pub(super) fn supersede(&mut self, token: &WindowInstanceToken) {
        if let Some(retry) = self.retry_on_failure.get_mut(token) {
            *retry = false;
            self.pending.retain(|pending| pending != token);
        }
    }

    pub(super) fn complete(&mut self, token: WindowInstanceToken, settled: bool) {
        if self.retry_on_failure.remove(&token) == Some(true) && !settled {
            self.defer(token);
        }
    }
}

trait Backend: Send + 'static {
    fn open(&mut self) -> bool;
    fn allowed(&self, token: &WindowInstanceToken) -> bool;
    fn resize(&mut self, work: &Work, width: u32, height: u32);
    fn restore(&mut self, work: &Work) -> bool;
    fn close(&mut self, clean: bool);
}

struct SystemBackend {
    viewport: Arc<HostViewportFitController>,
    owner: (String, u64),
    cancel: CancellationToken,
}

impl Backend for SystemBackend {
    fn open(&mut self) -> bool {
        match self
            .viewport
            .open_app_windows_if(self.owner.clone(), || !self.cancel.is_cancelled())
        {
            Ok(opened) => opened,
            Err(error) => {
                tracing::error!(%error, "The window ledger is unavailable");
                false
            }
        }
    }
    fn allowed(&self, token: &WindowInstanceToken) -> bool {
        super::desktop().is_ok() && WinWindowDiscoveryAdapter::default().validate(token)
    }

    fn resize(&mut self, work: &Work, width: u32, height: u32) {
        let token = &work.token;
        if let Err(error) =
            self.viewport
                .resize_app_window_if(&self.owner, token, width, height, || {
                    self.allowed(token) && !self.cancel.is_cancelled() && work.current()
                })
        {
            tracing::warn!(%error, "Window size commit failed");
        }
    }

    fn restore(&mut self, work: &Work) -> bool {
        let token = &work.token;
        match self.viewport.restore_app_window_if(&self.owner, token, || {
            self.allowed(token) && !self.cancel.is_cancelled() && work.current()
        }) {
            Ok(Some(Some(outcome))) => outcome.is_settled(),
            Ok(Some(None)) => true,
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(%error, "Single window restore failed");
                false
            }
        }
    }

    fn close(&mut self, clean: bool) {
        if let Err(error) = self.viewport.close_app_windows(&self.owner, clean) {
            tracing::error!(%error, "Restore on disconnect failed");
        }
    }
}

static WORKER_BUSY: AtomicBool = AtomicBool::new(false);

struct WorkerLease;

impl WorkerLease {
    fn acquire() -> Option<Self> {
        WORKER_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        WORKER_BUSY.store(false, Ordering::Release);
    }
}

pub(super) struct ViewportQueue {
    bindings: BTreeMap<u64, Arc<Binding>>,
    sender: Option<mpsc::SyncSender<Work>>,
    cancel: CancellationToken,
    clean: Arc<std::sync::atomic::AtomicBool>,
    results: mpsc::Receiver<(WindowInstanceToken, bool)>,
}

impl ViewportQueue {
    pub(super) fn start(
        viewport: Arc<HostViewportFitController>,
        owner: (String, u64),
        cancel: CancellationToken,
    ) -> std::io::Result<Option<Self>> {
        let Some(lease) = WorkerLease::acquire() else {
            return Ok(None);
        };
        Self::with_backend(
            SystemBackend {
                viewport,
                owner,
                cancel: cancel.clone(),
            },
            cancel,
            64,
            Some(lease),
        )
        .map(Some)
    }

    fn with_backend(
        mut backend: impl Backend,
        cancel: CancellationToken,
        capacity: usize,
        lease: Option<WorkerLease>,
    ) -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (sender, incoming) = mpsc::sync_channel::<Work>(capacity);
        let (result_tx, results) = mpsc::sync_channel(capacity);
        let clean = Arc::new(AtomicBool::new(false));
        let worker_clean = Arc::clone(&clean);
        let worker_cancel = cancel.clone();
        thread::Builder::new()
            .name("app-viewport".into())
            .spawn(move || {
                let _lease = lease;
                if worker_cancel.is_cancelled() {
                    return;
                }
                if !backend.open() {
                    worker_cancel.cancel();
                    return;
                }
                while let Ok(work) = incoming.recv() {
                    if worker_cancel.is_cancelled() || !work.current() {
                        continue;
                    }
                    let allowed = backend.allowed(&work.token)
                        && !worker_cancel.is_cancelled()
                        && work.current();
                    match work.kind {
                        IntentKind::Resize(width, height) => {
                            if allowed {
                                backend.resize(&work, width, height);
                            }
                        }
                        IntentKind::Restore => {
                            let settled = allowed && backend.restore(&work);
                            if work.binding.is_none()
                                && result_tx.try_send((work.token, settled)).is_err()
                            {
                                worker_cancel.cancel();
                            }
                        }
                    }
                }
                backend.close(worker_clean.load(Ordering::Acquire));
            })?;
        Ok(Self {
            bindings: BTreeMap::new(),
            sender: Some(sender),
            cancel,
            clean,
            results,
        })
    }

    fn submit(&self, work: Work) -> bool {
        if self.cancel.is_cancelled() {
            return false;
        }
        if self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(work).is_ok())
        {
            true
        } else {
            self.cancel.cancel();
            false
        }
    }

    pub(super) fn revoke(&mut self, id: u64) {
        self.bindings.remove(&id);
    }

    pub(super) fn reconcile(&mut self, session: &WindowSession) {
        self.bindings.retain(|id, binding| {
            session
                .target(*id, binding.generation)
                .is_some_and(|window| window.token == binding.token)
        });
    }

    pub(super) fn command(&mut self, intent: Intent) -> bool {
        let binding = self.bindings.entry(intent.id).or_insert_with(|| {
            Arc::new(Binding {
                generation: intent.generation,
                token: intent.token.clone(),
            })
        });
        let binding = Arc::downgrade(binding);
        self.submit(Work {
            token: intent.token,
            kind: intent.kind,
            binding: Some(binding),
        })
    }

    pub(super) fn restore_detached(&self, token: WindowInstanceToken) -> bool {
        self.submit(Work {
            token,
            kind: IntentKind::Restore,
            binding: None,
        })
    }

    pub(super) fn take_results(&self) -> Vec<(WindowInstanceToken, bool)> {
        self.results.try_iter().collect()
    }

    pub(super) fn finish(&mut self, clean: bool) {
        use std::sync::atomic::Ordering;
        if self.sender.is_some() {
            self.clean.store(clean, Ordering::Release);
            self.cancel.cancel();
            self.sender.take();
        }
    }
}

impl Drop for ViewportQueue {
    fn drop(&mut self) {
        self.finish(false);
    }
}
