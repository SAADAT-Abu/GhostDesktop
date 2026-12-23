//! @author kongweiguang

#[path = "transfer_directory_ops.rs"]
mod directory_ops;
#[path = "transfer_download.rs"]
mod download;
#[path = "transfer_enqueue.rs"]
mod enqueue;
#[path = "transfer_state_ops.rs"]
mod state_ops;
#[path = "transfer_upload.rs"]
mod upload;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use chrono::Utc;
use ghostdesk_application::FileTransferService;
use ghostdesk_domain::{
    DeviceId, TransferDirection, TransferId, TransferState, TransferTask, TransportPathKind,
};
use ghostdesk_ui::TransferProgressItem;
use tokio::sync::Notify;

pub use download::download_file_streaming_controlled;
pub use enqueue::EnqueueRoutingHint;
pub use upload::{upload_file_streaming, upload_file_streaming_controlled, wait_if_paused};

pub const STREAMING_UPLOAD_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct RetryTarget {
    pub direction: TransferDirection,
    pub device_id: Option<DeviceId>,
    pub endpoint_id: String,
    pub local_path: String,
    pub remote_path: String,
    pub target_dir: Option<String>,
}

#[derive(Clone)]
pub(crate) struct TransferRuntimeMeta {
    pub(crate) direction: TransferDirection,
    pub(crate) device_id: Option<DeviceId>,
    pub(crate) endpoint_id: String,
    pub(crate) local_path: String,
    pub(crate) remote_path: String,
    pub(crate) target_dir: Option<String>,
    pub(crate) started_at: Instant,
    pub(crate) finished_throughput_bps: Option<u64>,
    pub(crate) path_kind: TransportPathKind,
    pub(crate) cancel_flag: Arc<AtomicBool>,
    pub(crate) cancel_notify: Arc<Notify>,
    pub(crate) paused: Arc<AtomicBool>,
    pub(crate) pause_notify: Arc<Notify>,
}

pub struct TransferFlowControl {
    pub cancel_flag: Arc<AtomicBool>,
    pub cancel_notify: Arc<Notify>,
    pub paused: Arc<AtomicBool>,
    pub pause_notify: Arc<Notify>,
}

impl TransferFlowControl {
    pub fn new() -> Self {
        Self {
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            paused: Arc::new(AtomicBool::new(false)),
            pause_notify: Arc::new(Notify::new()),
        }
    }
}

impl Default for TransferFlowControl {
    fn default() -> Self {
        Self::new()
    }
}

pub struct TransferManager {
    service: Arc<FileTransferService>,
    pub(crate) streaming_tasks: Mutex<BTreeMap<TransferId, TransferTask>>,
    pub(crate) meta: Mutex<HashMap<TransferId, TransferRuntimeMeta>>,
    pub(crate) cleared_service_ids: Mutex<HashSet<TransferId>>,
    on_progress_change: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl TransferManager {
    pub fn new(service: Arc<FileTransferService>) -> Arc<Self> {
        Arc::new(Self {
            service,
            streaming_tasks: Mutex::new(BTreeMap::new()),
            meta: Mutex::new(HashMap::new()),
            cleared_service_ids: Mutex::new(HashSet::new()),
            on_progress_change: RwLock::new(None),
        })
    }

    pub fn set_on_progress_change(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self
            .on_progress_change
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(cb);
    }

    pub(crate) fn notify_progress_changed(&self) {
        let maybe_cb = self
            .on_progress_change
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(cb) = maybe_cb {
            cb();
        }
    }

    pub fn register_tracked_task(
        &self,
        task: TransferTask,
        device_id: Option<DeviceId>,
        endpoint_id: String,
        target_dir: Option<String>,
        path_kind: TransportPathKind,
    ) -> TransferFlowControl {
        let ctrl = TransferFlowControl::new();
        let meta = TransferRuntimeMeta {
            direction: task.direction,
            device_id,
            endpoint_id,
            local_path: task.local_path.clone(),
            remote_path: task.remote_path.clone(),
            target_dir,
            started_at: Instant::now(),
            finished_throughput_bps: None,
            path_kind,
            cancel_flag: Arc::clone(&ctrl.cancel_flag),
            cancel_notify: Arc::clone(&ctrl.cancel_notify),
            paused: Arc::clone(&ctrl.paused),
            pause_notify: Arc::clone(&ctrl.pause_notify),
        };
        let task_id = task.id;
        self.meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(task_id, meta);
        self.store_streaming_task(task);
        ctrl
    }

    pub fn list_progress_items(&self) -> Vec<TransferProgressItem> {
        let cleared = self
            .cleared_service_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut merged: BTreeMap<TransferId, TransferTask> = self
            .service
            .list_tasks()
            .into_iter()
            .filter(|task| !cleared.contains(&task.id))
            .map(|task| (task.id, task))
            .collect();
        for (id, task) in self
            .streaming_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
        {
            merged.insert(*id, task.clone());
        }

        let meta_guard = self.meta.lock().unwrap_or_else(|p| p.into_inner());
        merged
            .into_values()
            .map(|task| {
                let (throughput, path_kind) = match meta_guard.get(&task.id) {
                    Some(m) => {
                        let bps = m.finished_throughput_bps.unwrap_or_else(|| {
                            if task.state == TransferState::Paused {
                                0
                            } else {
                                let elapsed = m.started_at.elapsed().as_secs_f64().max(0.05);
                                (task.transferred_bytes as f64 / elapsed) as u64
                            }
                        });
                        (bps, m.path_kind)
                    }
                    None => (0, TransportPathKind::DirectLan),
                };
                TransferProgressItem {
                    task,
                    throughput_bytes_per_sec: throughput,
                    path_kind,
                }
            })
            .collect()
    }

    pub fn has_active_transfers_for_device(&self, device_id: DeviceId) -> bool {
        let active_ids: Vec<TransferId> = self
            .streaming_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|task| !is_terminal_transfer_state(task.state))
            .map(|task| task.id)
            .collect();
        if active_ids.is_empty() {
            return false;
        }
        let meta_guard = self.meta.lock().unwrap_or_else(|p| p.into_inner());
        active_ids.into_iter().any(|id| {
            meta_guard
                .get(&id)
                .is_some_and(|meta| meta.device_id == Some(device_id))
        })
    }

    pub fn pause_transfer(&self, transfer_id: TransferId) -> Result<(), String> {
        {
            let mut tasks = self
                .streaming_tasks
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let task = tasks
                .get_mut(&transfer_id)
                .ok_or_else(|| "No pausable file transfer task found".to_owned())?;
            if task.state == TransferState::Paused {
                return Ok(());
            }
            if is_terminal_transfer_state(task.state) {
                return Err(
                    "The transfer task is already in a final state and cannot be paused".to_owned(),
                );
            }
            if let Some(meta) = self
                .meta
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&transfer_id)
            {
                meta.paused.store(true, Ordering::Release);
            }
            if task.state == TransferState::InProgress {
                task.transition_to(TransferState::Paused, Utc::now())
                    .map_err(|err| err.to_string())?;
            }
        }
        self.notify_progress_changed();
        Ok(())
    }

    pub fn resume_transfer(&self, transfer_id: TransferId) -> Result<(), String> {
        {
            let mut tasks = self
                .streaming_tasks
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let task = tasks
                .get_mut(&transfer_id)
                .ok_or_else(|| "No resumable file transfer task found".to_owned())?;
            if task.state != TransferState::Paused {
                return Err("Only paused file transfer tasks can be resumed".to_owned());
            }
            if let Some(meta) = self
                .meta
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&transfer_id)
            {
                meta.paused.store(false, Ordering::Release);
                meta.pause_notify.notify_waiters();
            }
            task.transition_to(TransferState::InProgress, Utc::now())
                .map_err(|err| err.to_string())?;
        }
        self.notify_progress_changed();
        Ok(())
    }

    pub fn cancel_transfer(&self, transfer_id: TransferId) -> Result<(), String> {
        if let Some(meta) = self
            .meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&transfer_id)
        {
            meta.cancel_flag.store(true, Ordering::Release);
            meta.paused.store(false, Ordering::Release);
            meta.cancel_notify.notify_waiters();
            meta.pause_notify.notify_waiters();
        }
        let handled = {
            let mut guard = self
                .streaming_tasks
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(task) = guard.get_mut(&transfer_id) {
                if is_terminal_transfer_state(task.state) {
                    return Err(
                        "The transfer task is already in a final state and cannot be cancelled"
                            .to_owned(),
                    );
                }
                task.transition_to(TransferState::Cancelled, Utc::now())
                    .map_err(|err| err.to_string())?;
                true
            } else {
                false
            }
        };
        if handled {
            self.notify_progress_changed();
            return Ok(());
        }
        let res = self
            .service
            .mark_cancelled(transfer_id)
            .map(|_| ())
            .map_err(|err| err.to_string());
        if res.is_ok() {
            self.notify_progress_changed();
        }
        res
    }

    pub fn pause_all(&self) -> Result<(), String> {
        let ids: Vec<TransferId> = self
            .streaming_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|t| matches!(t.state, TransferState::InProgress | TransferState::Queued))
            .map(|t| t.id)
            .collect();
        for id in ids {
            let _ = self.pause_transfer(id);
        }
        Ok(())
    }

    pub fn resume_all(&self) -> Result<(), String> {
        let ids: Vec<TransferId> = self
            .streaming_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|t| t.state == TransferState::Paused)
            .map(|t| t.id)
            .collect();
        for id in ids {
            let _ = self.resume_transfer(id);
        }
        Ok(())
    }

    pub fn cancel_all(&self) -> Result<(), String> {
        let mut ids: Vec<TransferId> = self
            .streaming_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|t| !is_terminal_transfer_state(t.state))
            .map(|t| t.id)
            .collect();
        for task in self.service.list_tasks() {
            if !is_terminal_transfer_state(task.state) && !ids.contains(&task.id) {
                ids.push(task.id);
            }
        }
        for id in ids {
            let _ = self.cancel_transfer(id);
        }
        Ok(())
    }

    pub(crate) fn file_service(&self) -> &Arc<FileTransferService> {
        &self.service
    }
}

pub(crate) fn is_terminal_transfer_state(state: TransferState) -> bool {
    matches!(
        state,
        TransferState::Completed | TransferState::Cancelled | TransferState::Failed
    )
}
