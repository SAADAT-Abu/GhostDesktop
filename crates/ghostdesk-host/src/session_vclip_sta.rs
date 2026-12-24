//! @author kongweiguang

#[cfg(any(windows, target_os = "macos"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ghostdesk_application::ports::transport::PeerTransport;
use ghostdesk_infrastructure::SystemClipboardPort;
#[cfg(any(windows, target_os = "macos"))]
use ghostdesk_infrastructure::platform::virtual_file_source::VirtualFileChunkSource;
use ghostdesk_protocol::VirtualClipboardTreeEntry;
#[cfg(windows)]
use tracing::debug;

use super::{WindowedBulkVirtualFileSource, build_tree_virtual_descriptors};

#[cfg(any(windows, target_os = "macos"))]
static NEXT_MOUNT_SESSION_TOKEN: AtomicU64 = AtomicU64::new(1);

#[cfg(windows)]
type ClipboardPlacedSeqHook = Box<dyn FnOnce(Option<u64>) + Send + 'static>;

#[cfg(windows)]
pub fn is_windows_interactive_desktop_session() -> bool {
    use windows_sys::Win32::System::{
        RemoteDesktop::ProcessIdToSessionId, Threading::GetCurrentProcessId,
    };
    let mut session_id: u32 = 0;
    // SAFETY: `GetCurrentProcessId` and `ProcessIdToSessionId` are read-only queries given a valid
    // stack `u32` pointer.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) };
    ok != 0 && session_id != 0
}

#[cfg(not(windows))]
pub fn is_windows_interactive_desktop_session() -> bool {
    false
}

#[cfg(windows)]
mod win_sta {
    use std::{
        ptr::null_mut,
        sync::{Arc, Mutex, OnceLock, mpsc},
    };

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

    const WM_HOST_VCLIP_CMD: u32 = WM_USER + 0x52;

    enum StaClipboardCmd {
        Place {
            session_token: u64,
            descriptors: Vec<VirtualFileDescriptor>,
            source: Arc<dyn VirtualFileChunkSource>,
            on_placed: ClipboardPlacedSeqHook,
        },
        Clear {
            session_token: u64,
        },
    }

    struct StaWorkerHandle {
        tx: Mutex<mpsc::Sender<StaClipboardCmd>>,
        thread_id: u32,
    }

    static HOST_STA_WORKER: OnceLock<Option<StaWorkerHandle>> = OnceLock::new();

    fn ensure_sta_worker() -> Option<&'static StaWorkerHandle> {
        HOST_STA_WORKER
            .get_or_init(|| {
                let (cmd_tx, cmd_rx) = mpsc::channel::<StaClipboardCmd>();
                let (tid_tx, tid_rx) = mpsc::sync_channel::<u32>(1);
                let spawned = std::thread::Builder::new()
                    .name("ghostdesk-host-vfile-ole-sta".to_owned())
                    .spawn(move || {
                        let _ = ghostdesk_infrastructure::platform::win_session::sync_current_thread_to_active_input_desktop();
                        // SAFETY: The first `PeekMessageW` creates this thread's message queue so
                        // `PostThreadMessageW` can wake it.
                        unsafe {
                            let mut init_msg: MSG = std::mem::zeroed();
                            PeekMessageW(&mut init_msg, null_mut(), 0, 0, PM_NOREMOVE);
                            let _ = tid_tx.send(GetCurrentThreadId());
                        }
                        run_sta_message_loop(cmd_rx);
                    });
                match spawned {
                    Ok(_) => tid_rx.recv().ok().map(|thread_id| StaWorkerHandle {
                        tx: Mutex::new(cmd_tx),
                        thread_id,
                    }),
                    Err(err) => {
                        warn!("Failed to start the headless host virtual file OLE STA clipboard thread: {err}");
                        None
                    }
                }
            })
            .as_ref()
    }

    fn run_sta_message_loop(cmd_rx: mpsc::Receiver<StaClipboardCmd>) {
        let mut active: Option<(u64, VirtualFileClipboardSession)> = None;
        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    StaClipboardCmd::Place {
                        session_token,
                        descriptors,
                        source,
                        on_placed,
                    } => {
                        if let Some((_, mut prev)) = active.take() {
                            let _ = prev.clear();
                        }
                        let _ = ghostdesk_infrastructure::platform::win_session::sync_current_thread_to_active_input_desktop();
                        match place_virtual_files_on_clipboard(descriptors, source) {
                            Ok(session) => {
                                let seq = session.clipboard_sequence_after_place();
                                on_placed(seq);
                                active = Some((session_token, session));
                            }
                            Err(err) => {
                                warn!(
                                    "The headless host failed to mount the controller's virtual files to the OLE clipboard: {err}"
                                )
                            }
                        }
                    }
                    StaClipboardCmd::Clear { session_token } => {
                        if active
                            .as_ref()
                            .is_some_and(|(tok, _)| *tok == session_token)
                            && let Some((_, mut prev)) = active.take()
                        {
                            let _ = prev.clear();
                        }
                    }
                }
            }

            // SAFETY: This thread has its own STA message queue; `msg` is zeroed and filled by
            // `GetMessageW`.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                let ret = GetMessageW(&mut msg, null_mut(), 0, 0);
                if ret <= 0 {
                    break;
                }
                if msg.message == WM_HOST_VCLIP_CMD {
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        drop(active);
    }

    fn dispatch_cmd(cmd: StaClipboardCmd) {
        let Some(worker) = ensure_sta_worker() else {
            return;
        };
        let sent = worker
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(cmd)
            .is_ok();
        if sent {
            // SAFETY: `worker.thread_id` created its queue in the startup handshake, so a user
            // message can wake `GetMessageW`.
            unsafe {
                PostThreadMessageW(worker.thread_id, WM_HOST_VCLIP_CMD, 0, 0);
            }
        }
    }

    pub(super) fn submit_place(
        session_token: u64,
        descriptors: Vec<VirtualFileDescriptor>,
        source: Arc<dyn VirtualFileChunkSource>,
        on_placed: ClipboardPlacedSeqHook,
    ) {
        dispatch_cmd(StaClipboardCmd::Place {
            session_token,
            descriptors,
            source,
            on_placed,
        });
    }

    pub(super) fn submit_clear_if_started(session_token: u64) {
        if HOST_STA_WORKER.get().is_none() {
            return;
        }
        dispatch_cmd(StaClipboardCmd::Clear { session_token });
    }
}

pub struct HostVirtualClipboardMount {
    #[cfg(windows)]
    session_token: u64,
    clipboard: Option<Arc<SystemClipboardPort>>,
    active_source: Mutex<Option<Arc<WindowedBulkVirtualFileSource>>>,
    #[cfg(target_os = "macos")]
    mac_promise: ghostdesk_infrastructure::MacPasteboardPromiseManager,
}

impl HostVirtualClipboardMount {
    pub fn new(clipboard: Option<Arc<SystemClipboardPort>>) -> Self {
        #[cfg(any(windows, target_os = "macos"))]
        let session_token = NEXT_MOUNT_SESSION_TOKEN.fetch_add(1, Ordering::Relaxed);
        Self {
            #[cfg(windows)]
            session_token,
            clipboard,
            active_source: Mutex::new(None),
            #[cfg(target_os = "macos")]
            mac_promise: ghostdesk_infrastructure::MacPasteboardPromiseManager::new(
                std::env::temp_dir()
                    .join("ghostdesk-vclip-stage")
                    .join(format!("host-{}-{}", std::process::id(), session_token)),
            ),
        }
    }

    pub fn mount_tree_offer(
        &self,
        runtime: &tokio::runtime::Handle,
        transport: Arc<dyn PeerTransport>,
        offer_id: u64,
        entries: Vec<VirtualClipboardTreeEntry>,
    ) {
        let (descriptors, valid_entries) = build_tree_virtual_descriptors(entries);
        if descriptors.is_empty() {
            self.withdraw();
            return;
        }

        let source = Arc::new(WindowedBulkVirtualFileSource::for_transport(
            runtime.clone(),
            transport,
            valid_entries,
        ));
        if let Some(prev) = self
            .active_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(Arc::clone(&source))
        {
            prev.cancel_all();
        }

        #[cfg(windows)]
        {
            if !is_windows_interactive_desktop_session() {
                debug!(
                    offer_id,
                    "This process runs in the Windows Session 0 service session where the OLE clipboard is forbidden; skipped mounting the controller's virtual files"
                );
                return;
            }
            let clip_for_cb = self.clipboard.clone();
            let chunk_source: Arc<dyn VirtualFileChunkSource> = source;
            let on_placed: ClipboardPlacedSeqHook = Box::new(move |seq| {
                if let Some(ref clip) = clip_for_cb {
                    clip.note_external_clipboard_write(seq);
                }
            });
            win_sta::submit_place(self.session_token, descriptors, chunk_source, on_placed);
        }

        #[cfg(target_os = "macos")]
        {
            let mut top_names = Vec::new();
            let mut mac_entries = Vec::with_capacity(descriptors.len());
            for (idx, desc) in descriptors.iter().enumerate() {
                let rel = desc.name.replace('\\', "/");
                if let Some(top) = rel.split('/').next().filter(|s| !s.is_empty())
                    && !top_names.iter().any(|existing: &String| existing == top)
                {
                    top_names.push(top.to_owned());
                }
                mac_entries.push(ghostdesk_infrastructure::MacPasteboardTreeEntry {
                    relative_path: rel,
                    is_dir: desc.is_directory(),
                    size_bytes: desc.size,
                    modified_unix_secs: desc.modified_unix_secs,
                    source_file_index: (!desc.is_directory()).then_some(idx),
                });
            }
            let chunk_source: Arc<dyn VirtualFileChunkSource> = source;
            match self.mac_promise.offer_virtual_tree(
                offer_id,
                top_names,
                mac_entries,
                chunk_source,
            ) {
                Ok(seq) => {
                    if let Some(ref clip) = self.clipboard {
                        clip.note_external_clipboard_write(seq);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "The headless host failed to mount the macOS deferred virtual file promise: {err}"
                    );
                }
            }
        }

        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (offer_id, descriptors, &self.clipboard);
        }
    }

    pub fn withdraw(&self) {
        if let Some(prev) = self
            .active_source
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            prev.cancel_all();
        }

        #[cfg(windows)]
        {
            if !is_windows_interactive_desktop_session() {
                return;
            }
            win_sta::submit_clear_if_started(self.session_token);
        }

        #[cfg(target_os = "macos")]
        {
            self.mac_promise.shutdown_and_cleanup();
        }
    }
}

impl Drop for HostVirtualClipboardMount {
    fn drop(&mut self) {
        self.withdraw();
    }
}
