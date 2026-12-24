//! @author kongweiguang

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use ghostdesk_infrastructure::platform::virtual_file_source::{
    VirtualFileChunkSource, VirtualFileDescriptor,
};
use ghostdesk_protocol::OfferedRemoteFile;
use ghostdesk_ui::OfferedRemoteFilesSummary;

pub(crate) type ClipboardPlacedSeqHook = Box<dyn FnOnce(Option<u64>) + Send + 'static>;

static NEXT_CLIPBOARD_OWNER_TOKEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn alloc_virtual_clipboard_owner_token() -> u64 {
    NEXT_CLIPBOARD_OWNER_TOKEN.fetch_add(1, Ordering::Relaxed)
}

#[cfg(windows)]
mod imp {
    use std::{
        ptr::null_mut,
        sync::{Arc, OnceLock, mpsc as std_mpsc},
    };

    use crossbeam_channel::{Sender, unbounded};
    use ghostdesk_infrastructure::platform::{
        virtual_file_source::{VirtualFileChunkSource, VirtualFileDescriptor},
        win_virtual_file_drop::{VirtualFileClipboardSession, place_virtual_files_on_clipboard},
    };
    use tracing::warn;
    use windows_sys::Win32::{
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
            TranslateMessage, WM_USER,
        },
    };

    use super::ClipboardPlacedSeqHook;

    const WM_VFILE_CLIPBOARD_CMD: u32 = WM_USER + 0x4E;

    enum StaClipboardCmd {
        Place {
            owner_token: u64,
            descriptors: Vec<VirtualFileDescriptor>,
            source: Arc<dyn VirtualFileChunkSource>,
            on_placed: ClipboardPlacedSeqHook,
        },
        Clear {
            owner_token: u64,
        },
    }

    struct StaWorkerHandle {
        tx: Sender<StaClipboardCmd>,
        thread_id: u32,
    }

    static STA_WORKER: OnceLock<Option<StaWorkerHandle>> = OnceLock::new();

    fn ensure_sta_worker() -> Option<&'static StaWorkerHandle> {
        STA_WORKER
            .get_or_init(|| {
                let (cmd_tx, cmd_rx) = unbounded::<StaClipboardCmd>();
                let (tid_tx, tid_rx) = std_mpsc::sync_channel::<u32>(1);
                let spawned = std::thread::Builder::new()
                    .name("ghostdesk-vfile-ole-sta".to_owned())
                    .spawn(move || {
                        // SAFETY: The first `PeekMessageW` creates this thread's message queue so
                        // later `PostThreadMessageW` calls arrive.
                        unsafe {
                            let mut init_msg: MSG = std::mem::zeroed();
                            PeekMessageW(&mut init_msg, null_mut(), 0, 0, PM_NOREMOVE);
                            let _ = tid_tx.send(GetCurrentThreadId());
                        }
                        run_sta_message_loop(cmd_rx);
                    });
                match spawned {
                    Ok(_) => tid_rx.recv().ok().map(|thread_id| StaWorkerHandle {
                        tx: cmd_tx,
                        thread_id,
                    }),
                    Err(err) => {
                        warn!("Failed to start the virtual file OLE STA clipboard worker thread: {err}");
                        None
                    }
                }
            })
            .as_ref()
    }

    fn run_sta_message_loop(cmd_rx: crossbeam_channel::Receiver<StaClipboardCmd>) {
        let mut active_session: Option<(u64, VirtualFileClipboardSession)> = None;
        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    StaClipboardCmd::Place {
                        owner_token,
                        descriptors,
                        source,
                        on_placed,
                    } => {
                        if let Some((_, mut prev)) = active_session.take() {
                            let _ = prev.clear();
                        }
                        match place_virtual_files_on_clipboard(descriptors, source) {
                            Ok(session) => {
                                let seq = session.clipboard_sequence_after_place();
                                on_placed(seq);
                                active_session = Some((owner_token, session));
                            }
                            Err(err) => warn!(
                                "Failed to mount the remote virtual file to the Windows OLE clipboard: {err}"
                            ),
                        }
                    }
                    StaClipboardCmd::Clear { owner_token } => {
                        if active_session
                            .as_ref()
                            .is_some_and(|(tok, _)| *tok == owner_token)
                            && let Some((_, mut prev)) = active_session.take()
                        {
                            let _ = prev.clear();
                        }
                    }
                }
            }

            // SAFETY: This is a dedicated STA message thread; `msg` is zeroed on the stack and
            // filled by `GetMessageW`.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                let ret = GetMessageW(&mut msg, null_mut(), 0, 0);
                if ret <= 0 {
                    break;
                }
                if msg.message == WM_VFILE_CLIPBOARD_CMD {
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        drop(active_session);
    }

    pub(super) fn clear_sta_clipboard_for_owner(owner_token: u64) {
        let Some(worker) = STA_WORKER.get().and_then(|slot| slot.as_ref()) else {
            return;
        };
        if worker
            .tx
            .send(StaClipboardCmd::Clear { owner_token })
            .is_ok()
        {
            // SAFETY: `worker.thread_id` had its message queue created at startup.
            unsafe {
                PostThreadMessageW(worker.thread_id, WM_VFILE_CLIPBOARD_CMD, 0, 0);
            }
        }
    }

    pub(super) fn submit_to_sta_clipboard_for_owner(
        owner_token: u64,
        descriptors: Vec<VirtualFileDescriptor>,
        source: Arc<dyn VirtualFileChunkSource>,
        on_placed: ClipboardPlacedSeqHook,
    ) {
        if !crate::virtual_clip_bridge::is_interactive_desktop_session() {
            return;
        }
        let Some(worker) = ensure_sta_worker() else {
            return;
        };
        if worker
            .tx
            .send(StaClipboardCmd::Place {
                owner_token,
                descriptors,
                source,
                on_placed,
            })
            .is_ok()
        {
            // SAFETY: `worker.thread_id` had its message queue created in the startup handshake;
            // this wakes `GetMessageW`.
            unsafe {
                PostThreadMessageW(worker.thread_id, WM_VFILE_CLIPBOARD_CMD, 0, 0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[path = "viewer_virtual_files_mac.rs"]
mod mac_promise;

pub(crate) fn clear_virtual_clipboard_files_for_owner(owner_token: u64) {
    #[cfg(windows)]
    {
        imp::clear_sta_clipboard_for_owner(owner_token);
    }
    #[cfg(target_os = "macos")]
    {
        mac_promise::clear_mac_clipboard_for_owner(owner_token);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = owner_token;
    }
}

pub(crate) fn submit_virtual_clipboard_files_for_owner(
    owner_token: u64,
    descriptors: Vec<VirtualFileDescriptor>,
    source: Arc<dyn VirtualFileChunkSource>,
    on_placed: ClipboardPlacedSeqHook,
) {
    #[cfg(windows)]
    {
        imp::submit_to_sta_clipboard_for_owner(owner_token, descriptors, source, on_placed);
    }
    #[cfg(target_os = "macos")]
    {
        mac_promise::submit_to_mac_clipboard_for_owner(owner_token, descriptors, source, on_placed);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (owner_token, descriptors, source, on_placed);
    }
}

impl crate::session_bridge::DesktopSessionBridge {
    pub(crate) fn pre_paste_clipboard_sync_impl(&self) {
        self.pending_pre_paste
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) async fn paste_sync_now(&self) {
        use ghostdesk_application::ControlMessage;
        use ghostdesk_infrastructure::platform::clipboard_privacy::PRE_PASTE_SYNC_BUDGET;
        use std::sync::atomic::Ordering;

        if !self.session.clipboard_sync.load(Ordering::Relaxed) {
            return;
        }
        let Some(transport) = self.session.active_transport() else {
            return;
        };
        let sys_clip = self.session.system_clipboard();
        let Some(trait_clip) = self.session.clipboard.clone() else {
            return;
        };
        let deadline = tokio::time::Instant::now() + PRE_PASTE_SYNC_BUDGET;
        let seq_before_read = sys_clip
            .as_ref()
            .and_then(|sc| sc.peek_change_sequence())
            .or_else(|| trait_clip.change_sequence());
        let offered_file_seq = self.session.last_offered_file_seq.load(Ordering::Acquire);
        if crate::host_net_diag::should_skip_pre_paste_for_offered_files(
            seq_before_read,
            offered_file_seq,
        ) {
            return;
        }

        let maybe_payload = match sys_clip.as_ref() {
            Some(sc) => {
                let budget = deadline.saturating_duration_since(tokio::time::Instant::now());
                tokio::time::timeout(budget, sc.sync_before_paste(None, budget))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
            }
            None => {
                let clip = trait_clip.clone();
                tokio::time::timeout_at(deadline, async move { clip.read().await })
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
            }
        };
        let Some(payload) = maybe_payload else {
            return;
        };
        if !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&payload) {
            tracing::warn!(
                bytes = ghostdesk_application::clipboard_payload_len(&payload),
                "The clipboard payload before paste exceeds the single frame budget; not syncing this round"
            );
            return;
        }
        let Ok(_send_guard) =
            tokio::time::timeout_at(deadline, self.session.clipboard_send_arbiter.lock()).await
        else {
            tracing::warn!(
                "The clipboard sync before pasting timed out waiting to send; still forwarding the key press"
            );
            return;
        };
        if !self.session.clipboard_sync.load(Ordering::Acquire)
            || self.session.closed_by_user.load(Ordering::Acquire)
        {
            return;
        }
        let current_seq = sys_clip
            .as_ref()
            .and_then(|sc| sc.peek_change_sequence())
            .or_else(|| trait_clip.change_sequence());
        let current_offered_file_seq = self.session.last_offered_file_seq.load(Ordering::Acquire);
        if current_seq != seq_before_read
            || crate::host_net_diag::should_skip_pre_paste_for_offered_files(
                current_seq,
                current_offered_file_seq,
            )
        {
            return;
        }
        let msg = ControlMessage::ClipboardUpdate(payload);
        let mut sent = self
            .session
            .current_iroh_transport()
            .is_some_and(|iroh| iroh.try_enqueue_control(msg.clone()));
        if !sent {
            sent = tokio::time::timeout_at(deadline, transport.send_control(&msg))
                .await
                .is_ok_and(|result| result.is_ok());
        }
        if sent && let Some(seq) = current_seq {
            self.session
                .last_synced_clipboard_seq
                .store(seq, Ordering::Release);
            if current_offered_file_seq != 0 && current_offered_file_seq != seq {
                let _ = self.session.last_offered_file_seq.compare_exchange(
                    current_offered_file_seq,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
    }

    pub(crate) fn offered_remote_files_summary_impl(&self) -> Option<OfferedRemoteFilesSummary> {
        let guard = self
            .session
            .offered_remote_files
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (offer_id, files) = guard.as_ref()?;
        let (descriptors, _) = super::build_virtual_descriptors(files.clone());
        let first = descriptors.first()?;
        let total_bytes = descriptors
            .iter()
            .fold(0_u64, |acc, d| acc.saturating_add(d.size));
        Some(OfferedRemoteFilesSummary {
            offer_id: *offer_id,
            file_count: descriptors.len(),
            primary_file_name: first.name.clone(),
            total_bytes,
        })
    }

    pub(crate) fn has_offered_remote_files_impl(&self) -> bool {
        self.offered_remote_files_summary_impl().is_some()
    }

    pub(crate) fn begin_virtual_file_drag_out_impl(&self) -> Result<(), String> {
        {
            let mut active = self
                .session
                .active_drag_out
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(ref existing) = *active
                && !existing.is_finished()
            {
                return Ok(());
            }
            *active = None;
        }
        let offered = self
            .session
            .offered_remote_files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|(_, files)| files.clone())
            .unwrap_or_default();
        let (descriptors, valid_offers) = super::build_virtual_descriptors(offered);
        if descriptors.is_empty() {
            return Err("No remote clipboard files to drag out".to_owned());
        }
        let source: Arc<dyn VirtualFileChunkSource> = Arc::new(
            super::Plane3VirtualFileChunkSource::for_session(&self.session, valid_offers),
        );
        let owner_tid = ghostdesk_infrastructure::current_os_thread_id();
        let handle = ghostdesk_infrastructure::spawn_virtual_file_drag_out(
            descriptors,
            source,
            owner_tid,
            None,
        )
        .map_err(|err| format!("Failed to start the virtual file streaming drag out: {err}"))?;
        *self
            .session
            .active_drag_out
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(handle);
        Ok(())
    }

    pub(crate) fn save_offered_remote_files_impl(&self) -> Result<String, String> {
        let offered = self
            .session
            .offered_remote_files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|(_, files)| files.clone())
            .unwrap_or_default();
        let (descriptors, valid_offers) = super::build_virtual_descriptors(offered);
        if descriptors.is_empty() {
            return Err("The remote clipboard files have expired or were cleared".to_owned());
        }
        let dest_dir = dirs::download_dir()
            .or_else(dirs::desktop_dir)
            .ok_or_else(|| "Cannot locate the local Downloads or Desktop directory".to_owned())?;
        let source: Arc<dyn VirtualFileChunkSource> = Arc::new(
            super::Plane3VirtualFileChunkSource::for_session(&self.session, valid_offers),
        );
        let mut last_saved = None;
        for (idx, desc) in descriptors.iter().enumerate() {
            let path =
                ghostdesk_infrastructure::platform::mac_file_promise_drop::write_promised_file(
                    &dest_dir,
                    idx,
                    desc,
                    Arc::clone(&source),
                )
                .map_err(|err| format!("Failed to save “{}”: {err}", desc.name))?;
            last_saved = Some(path);
        }
        if descriptors.len() == 1
            && let Some(saved_path) = last_saved
        {
            Ok(format!(
                "Saved by streaming to {}",
                saved_path.final_path.display()
            ))
        } else {
            Ok(format!(
                "Saved {} remote files to {}",
                descriptors.len(),
                dest_dir.display()
            ))
        }
    }
}

pub fn build_virtual_descriptors(
    files: Vec<OfferedRemoteFile>,
) -> (Vec<VirtualFileDescriptor>, Vec<OfferedRemoteFile>) {
    let mut descriptors = Vec::with_capacity(files.len());
    let mut valid_offers = Vec::with_capacity(files.len());
    for item in files {
        if let Ok(desc) = VirtualFileDescriptor::new(&item.file_name, item.size_bytes) {
            descriptors.push(desc);
            valid_offers.push(item);
        }
    }
    (descriptors, valid_offers)
}
