//! @author kongweiguang

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    time::Duration,
};

pub(super) fn begin_edit(state: &AtomicU8) -> bool {
    state
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

pub(super) fn wait_for_edit<T, F, Fut>(
    runtime_handle: &tokio::runtime::Handle,
    timeout: Duration,
    work: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(Arc<AtomicU8>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, String>> + Send + 'static,
{
    let state = Arc::new(AtomicU8::new(0));
    let task_state = Arc::clone(&state);
    let (sender, receiver) = mpsc::sync_channel(1);
    let task = runtime_handle.spawn(async move {
        let _ = sender.send(work(task_state).await);
    });
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if state
                .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                task.abort();
                Err("Timed out waiting for the background async operation response".into())
            } else {
                receiver
                    .recv()
                    .unwrap_or_else(|_| Err("The background async runtime is closed".into()))
            }
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err("The background async runtime is closed".into())
        }
    }
}
