//! @author kongweiguang

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

use chrono::Utc;
use ghostdesk_application::{BulkChannelKind, ports::transport::PeerTransport};
use ghostdesk_domain::{
    DeviceId, TransferDirection, TransferId, TransferTask, TransferTaskSpec, TransportPathKind,
};
use ghostdesk_protocol::RemoteFsEntryKind;
use tracing::warn;

use super::{
    STREAMING_UPLOAD_CHUNK_BYTES, TransferFlowControl, TransferManager, TransferRuntimeMeta,
    download::download_file_streaming_controlled, upload::upload_file_streaming_controlled,
};
use crate::{
    file_browser_client::{
        join_remote_path, remote_create_dir, remote_list_dir, remote_path_basename,
    },
    host_bulk::sanitize_safe_file_name,
};

struct FailedDirectoryUpload<'a> {
    device_id: Option<DeviceId>,
    endpoint_id: String,
    local_dir: &'a Path,
    dir_name: &'a str,
    remote_parent_dir: &'a str,
    path_kind: TransportPathKind,
    reason: String,
}

impl TransferManager {
    fn record_failed_directory_upload(&self, info: FailedDirectoryUpload<'_>) {
        let target_remote = join_remote_path(info.remote_parent_dir, info.dir_name);
        if let Ok(mut task) = TransferTask::new(
            TransferTaskSpec {
                direction: TransferDirection::Upload,
                file_name: info.dir_name.to_owned(),
                local_path: info.local_dir.to_string_lossy().into_owned(),
                remote_path: target_remote,
                total_bytes: 0,
                chunk_size: STREAMING_UPLOAD_CHUNK_BYTES as u32,
                expected_blake3: None,
            },
            Utc::now(),
        ) {
            let _ = task.mark_failed(info.reason, Utc::now());
            let _ = self.register_tracked_task(
                task,
                info.device_id,
                info.endpoint_id,
                Some(info.remote_parent_dir.to_owned()),
                info.path_kind,
            );
        }
    }

    pub async fn upload_directory_recursive(
        self: &Arc<Self>,
        transport: Arc<dyn PeerTransport>,
        device_id: Option<DeviceId>,
        endpoint_id: String,
        root_local_dir: PathBuf,
        remote_parent_dir: String,
    ) -> Result<(), String> {
        let Some(root_name) = root_local_dir
            .file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
        else {
            return Err(format!(
                "Cannot resolve the name of the local directory to upload: {}",
                root_local_dir.display()
            ));
        };
        let path_kind = transport.stats().path_kind;
        let root_remote_dir = match ensure_remote_upload_dir(
            &*transport,
            &remote_parent_dir,
            &root_name,
        )
        .await
        {
            Ok(dir) => dir,
            Err(reason) => {
                warn!(
                    local_dir = %root_local_dir.display(),
                    remote_parent = %remote_parent_dir,
                    "Recursive upload failed to create the remote root directory; aborted uploading that directory: {reason}"
                );
                self.record_failed_directory_upload(FailedDirectoryUpload {
                    device_id,
                    endpoint_id,
                    local_dir: &root_local_dir,
                    dir_name: &root_name,
                    remote_parent_dir: &remote_parent_dir,
                    path_kind,
                    reason: reason.clone(),
                });
                return Err(reason);
            }
        };

        let mut first_error: Option<String> = None;
        let mut stack = vec![(root_local_dir, root_remote_dir)];
        while let Some((cur_local, cur_remote)) = stack.pop() {
            let mut entries = match tokio::fs::read_dir(&cur_local).await {
                Ok(rd) => rd,
                Err(err) => {
                    let reason = format!(
                        "Failed to read the local directory to upload “{}”: {err}",
                        cur_local.display()
                    );
                    warn!(path = %cur_local.display(), "{reason}");
                    first_error.get_or_insert(reason);
                    continue;
                }
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let entry_path = entry.path();
                let Ok(meta) = entry.metadata().await else {
                    continue;
                };
                if meta.is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        match ensure_remote_upload_dir(&*transport, &cur_remote, name).await {
                            Ok(next_remote_dir) => {
                                stack.push((entry_path, next_remote_dir));
                            }
                            Err(reason) => {
                                warn!(
                                    local_dir = %entry_path.display(),
                                    remote_parent = %cur_remote,
                                    "Recursive upload failed to create a remote subdirectory; skipped that subtree: {reason}"
                                );
                                self.record_failed_directory_upload(FailedDirectoryUpload {
                                    device_id,
                                    endpoint_id: endpoint_id.clone(),
                                    local_dir: &entry_path,
                                    dir_name: name,
                                    remote_parent_dir: &cur_remote,
                                    path_kind,
                                    reason: reason.clone(),
                                });
                                first_error.get_or_insert(reason);
                            }
                        }
                    }
                } else if meta.is_file() {
                    self.run_single_upload(
                        Arc::clone(&transport),
                        device_id,
                        endpoint_id.clone(),
                        entry_path.to_string_lossy().into_owned(),
                        Some(cur_remote.clone()),
                        None,
                    )
                    .await;
                }
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub(super) async fn download_directory_recursive(
        self: &Arc<Self>,
        transport: Arc<dyn PeerTransport>,
        device_id: Option<DeviceId>,
        endpoint_id: String,
        root_remote_dir: String,
        initial_entries: Vec<ghostdesk_protocol::RemoteFsEntry>,
        local_parent_dir: PathBuf,
    ) {
        let folder_name = match remote_path_basename(&root_remote_dir)
            .and_then(|raw| sanitize_safe_file_name(&raw).ok())
        {
            Some(name) => name,
            None => return,
        };
        let root_local = local_parent_dir.join(&folder_name);
        if let Err(err) = tokio::fs::create_dir_all(&root_local).await {
            warn!(path = %root_local.display(), "Failed to create the local download target directory: {err}");
            return;
        }

        let mut stack = vec![(initial_entries, root_local)];
        while let Some((entries, cur_local)) = stack.pop() {
            for entry in entries {
                match entry.kind {
                    RemoteFsEntryKind::Directory => {
                        let Ok(safe_dir) = sanitize_safe_file_name(&entry.name) else {
                            continue;
                        };
                        let next_local = cur_local.join(safe_dir);
                        if tokio::fs::create_dir_all(&next_local).await.is_err() {
                            continue;
                        }
                        if let Ok(sub_listing) = remote_list_dir(&*transport, &entry.path).await {
                            stack.push((sub_listing.entries, next_local));
                        }
                    }
                    RemoteFsEntryKind::File => {
                        self.run_single_download(
                            Arc::clone(&transport),
                            device_id,
                            endpoint_id.clone(),
                            entry.path,
                            cur_local.clone(),
                            None,
                        )
                        .await;
                    }
                    RemoteFsEntryKind::Drive => {}
                }
            }
        }
    }

    pub(super) async fn run_single_upload(
        self: &Arc<Self>,
        transport: Arc<dyn PeerTransport>,
        device_id: Option<DeviceId>,
        endpoint_id: String,
        local_path: String,
        target_remote_dir: Option<String>,
        pre_registered: Option<(TransferId, TransferFlowControl)>,
    ) {
        let file_name = Path::new(&local_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("upload.bin")
            .to_owned();
        let remote_path = target_remote_dir
            .clone()
            .unwrap_or_else(|| format!("/incoming/{file_name}"));

        let (preset_id, ctrl) = match pre_registered {
            Some((tid, ctrl)) => (Some(tid), ctrl),
            None => (None, TransferFlowControl::new()),
        };

        let stream = match transport
            .open_bulk_stream(BulkChannelKind::FileTransfer)
            .await
        {
            Ok(s) => s,
            Err(err) => {
                warn!(path = %local_path, "Failed to open the Plane 3 file upload stream: {err}");
                if let Some(tid) = preset_id {
                    self.mark_streaming_failed(
                        tid,
                        format!("Failed to open the file upload channel: {err}"),
                    );
                }
                return;
            }
        };

        let started_at = Instant::now();
        let path_kind = transport.stats().path_kind;
        if let Some(tid) = preset_id {
            self.update_task_runtime_routing(tid, &endpoint_id, path_kind);
        }
        let recorded_id = Arc::new(Mutex::new(preset_id));
        let recorded_id_cb = Arc::clone(&recorded_id);
        let mgr_for_cb = Arc::clone(self);
        let mgr_progress = Arc::clone(self);
        let meta_template = TransferRuntimeMeta {
            direction: TransferDirection::Upload,
            device_id,
            endpoint_id,
            local_path: local_path.clone(),
            remote_path: remote_path.clone(),
            target_dir: target_remote_dir,
            started_at,
            finished_throughput_bps: None,
            path_kind,
            cancel_flag: Arc::clone(&ctrl.cancel_flag),
            cancel_notify: Arc::clone(&ctrl.cancel_notify),
            paused: Arc::clone(&ctrl.paused),
            pause_notify: Arc::clone(&ctrl.pause_notify),
        };

        let res = upload_file_streaming_controlled(
            &*stream,
            Path::new(&local_path),
            file_name,
            remote_path,
            preset_id,
            &ctrl,
            move |task| {
                let mut rec = recorded_id_cb.lock().unwrap_or_else(|p| p.into_inner());
                if rec.is_none() {
                    *rec = Some(task.id);
                    mgr_for_cb
                        .meta
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(task.id, meta_template.clone());
                }
                mgr_progress.store_streaming_task(task);
            },
        )
        .await;

        let ok_bytes = match res {
            Ok(task) => Some(task.transferred_bytes),
            Err(err) => {
                warn!(path = %local_path, "Streaming file upload failed: {err}");
                let target_id = *recorded_id.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(tid) = target_id {
                    self.finish_streaming_with_error(tid, &err);
                }
                None
            }
        };

        let _ = stream.close().await;
        self.freeze_throughput(recorded_id, started_at, ok_bytes);
    }

    pub(super) async fn run_single_download(
        self: &Arc<Self>,
        transport: Arc<dyn PeerTransport>,
        device_id: Option<DeviceId>,
        endpoint_id: String,
        remote_path: String,
        local_dir: PathBuf,
        pre_registered: Option<(TransferId, TransferFlowControl)>,
    ) {
        let (preset_id, ctrl) = match pre_registered {
            Some((tid, ctrl)) => (Some(tid), ctrl),
            None => (None, TransferFlowControl::new()),
        };

        let stream = match transport
            .open_bulk_stream(BulkChannelKind::FileTransfer)
            .await
        {
            Ok(s) => s,
            Err(err) => {
                warn!(path = %remote_path, "Failed to open the Plane 3 file download stream: {err}");
                if let Some(tid) = preset_id {
                    self.mark_streaming_failed(
                        tid,
                        format!("Failed to open the file download channel: {err}"),
                    );
                }
                return;
            }
        };

        let started_at = Instant::now();
        let path_kind = transport.stats().path_kind;
        if let Some(tid) = preset_id {
            self.update_task_runtime_routing(tid, &endpoint_id, path_kind);
        }
        let local_dir_str = local_dir.to_string_lossy().into_owned();
        let recorded_id = Arc::new(Mutex::new(preset_id));
        let recorded_id_cb = Arc::clone(&recorded_id);
        let mgr_for_cb = Arc::clone(self);
        let mgr_progress = Arc::clone(self);
        let meta_template = TransferRuntimeMeta {
            direction: TransferDirection::Download,
            device_id,
            endpoint_id,
            local_path: local_dir_str.clone(),
            remote_path: remote_path.clone(),
            target_dir: Some(local_dir_str),
            started_at,
            finished_throughput_bps: None,
            path_kind,
            cancel_flag: Arc::clone(&ctrl.cancel_flag),
            cancel_notify: Arc::clone(&ctrl.cancel_notify),
            paused: Arc::clone(&ctrl.paused),
            pause_notify: Arc::clone(&ctrl.pause_notify),
        };

        let res = download_file_streaming_controlled(
            &*stream,
            &remote_path,
            &local_dir,
            preset_id,
            &ctrl,
            move |task| {
                let mut rec = recorded_id_cb.lock().unwrap_or_else(|p| p.into_inner());
                if rec.is_none() {
                    *rec = Some(task.id);
                    let mut m = meta_template.clone();
                    m.local_path = task.local_path.clone();
                    mgr_for_cb
                        .meta
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(task.id, m);
                }
                mgr_progress.store_streaming_task(task);
            },
        )
        .await;

        let ok_bytes = match res {
            Ok(task) => Some(task.transferred_bytes),
            Err(err) => {
                warn!(path = %remote_path, "Streaming file download failed: {err}");
                let target_id = *recorded_id.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(tid) = target_id {
                    self.finish_streaming_with_error(tid, &err);
                }
                None
            }
        };

        let _ = stream.close().await;
        self.freeze_throughput(recorded_id, started_at, ok_bytes);
    }
}

fn is_already_exists_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("already exists")
        || lower.contains("file exists")
        || lower.contains("os error 183")
        || lower.contains("os error 17")
}

async fn ensure_remote_upload_dir(
    transport: &dyn PeerTransport,
    parent_dir: &str,
    dir_name: &str,
) -> Result<String, String> {
    let expected_remote_dir = join_remote_path(parent_dir, dir_name);
    match remote_create_dir(transport, parent_dir, dir_name).await {
        Ok(created_path) => {
            let trimmed = created_path.trim();
            if trimmed.is_empty() {
                Ok(expected_remote_dir)
            } else {
                Ok(trimmed.to_owned())
            }
        }
        Err(err) if is_already_exists_error(&err) => {
            match remote_list_dir(transport, &expected_remote_dir).await {
                Ok(_) => Ok(expected_remote_dir),
                Err(list_err) => Err(format!(
                    "The remote path “{expected_remote_dir}” already exists but cannot be accessed as a directory: {list_err}"
                )),
            }
        }
        Err(err) => Err(format!(
            "Failed to create the directory “{expected_remote_dir}” on the remote: {err}"
        )),
    }
}
