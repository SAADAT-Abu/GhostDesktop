//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use crate::{
    error::InfraError,
    platform::{
        virtual_file_source::{
            VirtualFileChunkSource, VirtualFileDescriptor, validate_virtual_file_descriptors,
        },
        win_virtual_file_drop::VirtualFileDragOutcome,
    },
};

pub type DragOutCompleteCallback =
    Box<dyn FnOnce(Result<VirtualFileDragOutcome, InfraError>) + Send + 'static>;

pub struct VirtualFileDragHandle {
    cancel_flag: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    result_rx: Mutex<Option<mpsc::Receiver<Result<VirtualFileDragOutcome, InfraError>>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl VirtualFileDragHandle {
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    pub fn try_take_outcome(&self) -> Option<Result<VirtualFileDragOutcome, InfraError>> {
        let mut rx_guard = self.result_rx.lock().ok()?;
        let rx = rx_guard.as_ref()?;
        match rx.try_recv() {
            Ok(outcome) => {
                *rx_guard = None;
                drop(rx_guard);
                self.join_if_finished();
                Some(outcome)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                *rx_guard = None;
                Some(Err(InfraError::Clipboard {
                    reason: "The dedicated STA drag-out thread exited unexpectedly".to_owned(),
                }))
            }
        }
    }

    pub fn wait_outcome(self) -> Result<VirtualFileDragOutcome, InfraError> {
        let rx = self
            .result_rx
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
            .ok_or_else(|| InfraError::Clipboard {
                reason: "The drag-out result was already consumed".to_owned(),
            })?;
        let outcome = rx.recv().map_err(|_| InfraError::Clipboard {
            reason: "Failed to wait for the dedicated STA drag-out thread result".to_owned(),
        })?;
        if let Ok(mut thread_guard) = self.thread.lock()
            && let Some(handle) = thread_guard.take()
        {
            let _ = handle.join();
        }
        outcome
    }

    fn join_if_finished(&self) {
        if !self.is_finished() {
            return;
        }
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for VirtualFileDragHandle {
    fn drop(&mut self) {
        self.cancel();
        self.join_if_finished();
    }
}

pub fn current_os_thread_id() -> Option<u32> {
    #[cfg(windows)]
    {
        // SAFETY: `GetCurrentThreadId` takes no arguments and only reads the current thread ID.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        (tid != 0).then_some(tid)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn spawn_virtual_file_drag_out(
    files: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
    owner_thread_id: Option<u32>,
    on_complete: Option<DragOutCompleteCallback>,
) -> Result<VirtualFileDragHandle, InfraError> {
    validate_virtual_file_descriptors(&files)
        .map_err(|err| InfraError::invalid_input("virtual_files", err.to_string()))?;

    #[cfg(windows)]
    {
        spawn_drag_out_on_sta_thread(files, source, owner_thread_id, on_complete)
    }

    #[cfg(not(windows))]
    {
        let _ = (source, owner_thread_id, on_complete);
        Err(InfraError::Unsupported {
            feature: "win_virtual_file_drag_out",
            reason:
                "Only Windows supports DoDragDrop virtual file drag-out on a dedicated STA thread"
                    .to_owned(),
        })
    }
}

pub fn spawn_virtual_file_drag_with_runner<F>(
    files: Vec<VirtualFileDescriptor>,
    runner: F,
    on_complete: Option<DragOutCompleteCallback>,
) -> Result<VirtualFileDragHandle, InfraError>
where
    F: FnOnce(
            Vec<VirtualFileDescriptor>,
            Arc<AtomicBool>,
        ) -> Result<VirtualFileDragOutcome, InfraError>
        + Send
        + 'static,
{
    validate_virtual_file_descriptors(&files)
        .map_err(|err| InfraError::invalid_input("virtual_files", err.to_string()))?;
    spawn_drag_thread_inner(move |cancel_flag| runner(files, cancel_flag), on_complete)
}

#[cfg(windows)]
fn spawn_drag_out_on_sta_thread(
    files: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
    owner_thread_id: Option<u32>,
    on_complete: Option<DragOutCompleteCallback>,
) -> Result<VirtualFileDragHandle, InfraError> {
    spawn_drag_thread_inner(
        move |cancel_flag| {
            let _attach_guard =
                win_input_attach::ThreadInputAttachGuard::try_attach(owner_thread_id);
            super::begin_virtual_file_drag_out(files, source, Some(cancel_flag))
        },
        on_complete,
    )
}

fn spawn_drag_thread_inner<F>(
    task: F,
    on_complete: Option<DragOutCompleteCallback>,
) -> Result<VirtualFileDragHandle, InfraError>
where
    F: FnOnce(Arc<AtomicBool>) -> Result<VirtualFileDragOutcome, InfraError> + Send + 'static,
{
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();

    let thread_cancel = Arc::clone(&cancel_flag);
    let thread_finished = Arc::clone(&finished);
    let handle = thread::Builder::new()
        .name("ghostdesk-ole-drag-sta".to_owned())
        .spawn(move || {
            let outcome = task(thread_cancel);
            thread_finished.store(true, Ordering::SeqCst);
            if let Some(callback) = on_complete {
                let forwarded = match &outcome {
                    Ok(value) => Ok(*value),
                    Err(err) => Err(InfraError::Clipboard {
                        reason: err.to_string(),
                    }),
                };
                callback(forwarded);
            }
            let _ = tx.send(outcome);
        })
        .map_err(|err| InfraError::Clipboard {
            reason: format!(
                "Failed to start the dedicated STA virtual file drag-out thread: {err}"
            ),
        })?;

    Ok(VirtualFileDragHandle {
        cancel_flag,
        finished,
        result_rx: Mutex::new(Some(rx)),
        thread: Mutex::new(Some(handle)),
    })
}

#[cfg(windows)]
mod win_input_attach {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};

    pub(super) struct ThreadInputAttachGuard {
        sta_tid: u32,
        owner_tid: u32,
        attached: bool,
    }

    impl ThreadInputAttachGuard {
        pub(super) fn try_attach(owner_thread_id: Option<u32>) -> Self {
            // SAFETY: Only reads the current Win32 thread ID.
            let sta_tid = unsafe { GetCurrentThreadId() };
            let Some(owner_tid) = owner_thread_id.filter(|&tid| tid != 0 && tid != sta_tid) else {
                return Self {
                    sta_tid,
                    owner_tid: 0,
                    attached: false,
                };
            };
            // SAFETY: Both thread IDs are non-zero and different; `attached = true` is recorded
            // only on success so `Drop` can detach.
            let attached = unsafe { AttachThreadInput(sta_tid, owner_tid, true) }.as_bool();
            Self {
                sta_tid,
                owner_tid,
                attached,
            }
        }
    }

    impl Drop for ThreadInputAttachGuard {
        fn drop(&mut self) {
            if self.attached {
                // SAFETY: Strictly paired with the successful `AttachThreadInput(..., true)` in
                // `try_attach`.
                let _ = unsafe { AttachThreadInput(self.sta_tid, self.owner_tid, false) };
            }
        }
    }
}
