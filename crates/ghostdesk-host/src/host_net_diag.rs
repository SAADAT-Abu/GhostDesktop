//! @author kongweiguang

use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::ports::transport::PeerTransport;
use ghostdesk_domain::{NatTopologyKind, PeerNetEnvSnapshot};
use ghostdesk_infrastructure::HostFileAccessGuard;
use ghostdesk_protocol::ControlMessage;
use ghostdesk_transport::{
    IrohPeerTransport, build_diag_probe_response, detect_local_interface_env,
    detect_local_network_env, probe_stun_topology,
};

use crate::host_ext_handlers::WebRtcSessionSlot;

pub const HOST_EXT_FEATURE_BITS: u64 = ghostdesk_protocol::KNOWN_FEATURE_BITS
    | ghostdesk_protocol::FEAT_CURSOR_PRESENTATION
    | ghostdesk_protocol::FEAT_TRANSFER_RESOLVED_PATH;

pub fn interactive_app_desktop() -> bool {
    cfg!(windows) && crate::session_vclip_bridge::is_windows_interactive_desktop_session()
}

pub fn standalone_app_authorized() -> bool {
    standalone_app_authorized_with(
        interactive_app_desktop(),
        crate::session_pumps::app::interactive,
    )
}

pub fn standalone_app_authorized_with(
    supported: bool,
    desktop_ready: impl FnOnce() -> bool,
) -> bool {
    supported && desktop_ready()
}

const STATIC_NIC_REFRESH_TTL: Duration = Duration::from_secs(15);
const STUN_ENV_CACHE_TTL: Duration = Duration::from_secs(30);

struct CachedEnvSlot {
    snapshot: PeerNetEnvSnapshot,
    nic_checked_at: Instant,
    stun_updated_at: Option<Instant>,
}

static LOCAL_NET_ENV_CACHE: OnceLock<RwLock<CachedEnvSlot>> = OnceLock::new();
static LOCAL_NET_ENV_REFRESHING: AtomicBool = AtomicBool::new(false);

fn env_cache() -> &'static RwLock<CachedEnvSlot> {
    LOCAL_NET_ENV_CACHE.get_or_init(|| {
        let fast = detect_local_interface_env();
        RwLock::new(CachedEnvSlot {
            snapshot: PeerNetEnvSnapshot {
                nat_kind: NatTopologyKind::Unknown,
                has_global_ipv6: fast.has_global_ipv6,
                tun_interface: fast.tun_interface,
                proxy_detected: false,
                hw_encode: false,
                capture_backend: String::new(),
                missing_permissions: Vec::new(),
            },
            nic_checked_at: Instant::now(),
            stun_updated_at: None,
        })
    })
}

pub fn default_platform_capture_backend_label() -> &'static str {
    #[cfg(windows)]
    {
        "DXGI"
    }
    #[cfg(target_os = "macos")]
    {
        "SCK"
    }
    #[cfg(target_os = "linux")]
    {
        match ghostdesk_media::capture::linux_session::detect_current_linux_display_backend() {
            Ok(ghostdesk_media::capture::linux_session::LinuxDisplayBackend::Wayland) => "PipeWire",
            Ok(ghostdesk_media::capture::linux_session::LinuxDisplayBackend::Kms) => "KMS",
            _ => "X11",
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        "Stub"
    }
}

pub fn peer_supports_live_preview(
    caps: Option<&ghostdesk_protocol::PeerCapabilitiesExtInfo>,
) -> bool {
    caps.is_some_and(|info| info.supports(ghostdesk_protocol::FEAT_STANDALONE_LIVE_PREVIEW))
}

pub fn build_host_peer_capabilities_ext(hw_encode: bool, capture_backend: &str) -> ControlMessage {
    ControlMessage::PeerCapabilitiesExt {
        feature_bits: if interactive_app_desktop() {
            HOST_EXT_FEATURE_BITS
        } else {
            HOST_EXT_FEATURE_BITS
                & !(ghostdesk_protocol::FEAT_STANDALONE_APP
                    | ghostdesk_protocol::FEAT_STANDALONE_APP_CATALOG
                    | ghostdesk_protocol::FEAT_STANDALONE_LIVE_PREVIEW
                    | ghostdesk_protocol::FEAT_STANDALONE_INPUT_EPOCH)
        },
        hw_encode,
        capture_backend: capture_backend.to_owned(),
    }
}

pub fn read_local_net_env_fast() -> PeerNetEnvSnapshot {
    let nic_stale = {
        let guard = env_cache().read().unwrap_or_else(|p| p.into_inner());
        guard.nic_checked_at.elapsed() >= STATIC_NIC_REFRESH_TTL
    };
    if nic_stale {
        let fast = detect_local_interface_env();
        let mut guard = env_cache().write().unwrap_or_else(|p| p.into_inner());
        guard.snapshot.has_global_ipv6 = fast.has_global_ipv6;
        guard.snapshot.tun_interface = fast.tun_interface;
        guard.nic_checked_at = Instant::now();
    }
    env_cache()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .snapshot
        .clone()
}

pub fn warm_local_net_env_async(runtime: &tokio::runtime::Handle) {
    let stale = {
        let guard = env_cache().read().unwrap_or_else(|p| p.into_inner());
        guard
            .stun_updated_at
            .is_none_or(|ts| ts.elapsed() >= STUN_ENV_CACHE_TTL)
    };
    if !stale || LOCAL_NET_ENV_REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }
    runtime.spawn(async move {
        let local_fut = tokio::task::spawn_blocking(detect_local_network_env);
        let stun_fut = probe_stun_topology();
        let (local_res, stun) = tokio::join!(local_fut, stun_fut);
        let local = local_res.unwrap_or_else(|_| detect_local_interface_env());
        let fresh = PeerNetEnvSnapshot {
            nat_kind: stun.topology.into_domain(),
            has_global_ipv6: local.has_global_ipv6,
            tun_interface: local.tun_interface,
            proxy_detected: local.proxy_detected,
            hw_encode: false,
            capture_backend: String::new(),
            missing_permissions: Vec::new(),
        };
        let mut guard = env_cache().write().unwrap_or_else(|p| p.into_inner());
        guard.snapshot = fresh;
        guard.nic_checked_at = Instant::now();
        guard.stun_updated_at = Some(Instant::now());
        drop(guard);
        LOCAL_NET_ENV_REFRESHING.store(false, Ordering::Release);
    });
}

pub(crate) struct DiagProbeReplyArgs<'a> {
    pub probe_id: u64,
    pub client_send_us: u64,
    pub echo_bytes: u32,
    pub hw_encode: bool,
    pub capture_backend: &'a str,
    pub missing_permissions: Vec<String>,
}

pub(crate) fn reply_diag_probe_request(
    peer: &Arc<IrohPeerTransport>,
    webrtc_slot: Option<&WebRtcSessionSlot>,
    args: DiagProbeReplyArgs<'_>,
) {
    if let Ok(current) = tokio::runtime::Handle::try_current() {
        warm_local_net_env_async(&current);
    }
    let mut host_env = read_local_net_env_fast();
    host_env.hw_encode = args.hw_encode;
    host_env.capture_backend = args.capture_backend.to_owned();
    host_env.missing_permissions = args.missing_permissions;
    let resp = build_diag_probe_response(
        args.probe_id,
        args.client_send_us,
        args.echo_bytes,
        host_env,
    );
    if let Some(slot) = webrtc_slot
        && slot.try_send_control_p2p(&resp)
    {
        return;
    }
    if !peer.try_enqueue_control(resp.clone()) {
        let peer_async = Arc::clone(peer);
        let slot_async = webrtc_slot.cloned();
        tokio::spawn(async move {
            if let Some(slot) = slot_async {
                let _ = slot.send_control_prefer_p2p(&peer_async, &resp).await;
            } else {
                let _ = peer_async.send_control(&resp).await;
            }
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LegacyClipboardFilesOutcome {
    Offered(Vec<ghostdesk_protocol::OfferedRemoteFile>),
    Empty,
    RetryLater,
}

#[derive(Debug)]
pub struct PreparedLegacyClipboardFiles {
    prepared_paths: Vec<PathBuf>,
    files: Vec<ghostdesk_protocol::OfferedRemoteFile>,
}

impl PreparedLegacyClipboardFiles {
    pub fn files(&self) -> &[ghostdesk_protocol::OfferedRemoteFile] {
        &self.files
    }

    pub fn prepared_paths(&self) -> &[PathBuf] {
        &self.prepared_paths
    }

    pub fn into_files(self) -> Vec<ghostdesk_protocol::OfferedRemoteFile> {
        self.files
    }

    pub fn commit_whitelist(&self, file_guard: Option<&HostFileAccessGuard>) {
        let _ = self.commit_whitelist_with_rollback(file_guard);
    }

    pub fn commit_whitelist_with_rollback(
        &self,
        file_guard: Option<&HostFileAccessGuard>,
    ) -> Option<ghostdesk_infrastructure::ClipboardOfferRollback> {
        file_guard.and_then(|guard| {
            guard.commit_clipboard_offered_files_with_rollback(&self.prepared_paths)
        })
    }
}

#[derive(Debug)]
pub enum PreparedLegacyClipboardFilesOutcome {
    Prepared(PreparedLegacyClipboardFiles),
    AllFiltered,
    Empty,
    RetryLater,
}

pub fn prepare_offered_clipboard_files_since(
    clipboard: &ghostdesk_infrastructure::SystemClipboardPort,
    cursor: &mut Option<u64>,
    file_guard: Option<&HostFileAccessGuard>,
) -> PreparedLegacyClipboardFilesOutcome {
    let prev_cursor = *cursor;
    let raw_paths: Vec<PathBuf> = match clipboard.poll_changed_files_since(cursor) {
        Ok(Some(paths)) if !paths.is_empty() => paths.into_iter().take(64).collect(),
        Ok(_) => return PreparedLegacyClipboardFilesOutcome::Empty,
        Err(err) => {
            *cursor = prev_cursor;
            tracing::warn!(%err, "The headless host could not read the legacy clipboard file list; trying again on the next tick");
            return PreparedLegacyClipboardFilesOutcome::RetryLater;
        }
    };
    let candidate_paths = match file_guard {
        Some(guard) => guard.prepare_clipboard_offered_files(&raw_paths),
        None => raw_paths,
    };
    let mut accepted_paths = Vec::new();
    let mut offered = Vec::new();
    for path in candidate_paths {
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        offered.push(ghostdesk_protocol::OfferedRemoteFile {
            file_name: name.to_owned(),
            remote_path: path.to_string_lossy().into_owned(),
            size_bytes: meta.len(),
        });
        accepted_paths.push(path);
    }
    if offered.is_empty() {
        PreparedLegacyClipboardFilesOutcome::AllFiltered
    } else {
        PreparedLegacyClipboardFilesOutcome::Prepared(PreparedLegacyClipboardFiles {
            prepared_paths: accepted_paths,
            files: offered,
        })
    }
}

pub fn collect_offered_clipboard_files_since(
    clipboard: &ghostdesk_infrastructure::SystemClipboardPort,
    cursor: &mut Option<u64>,
    file_guard: Option<&HostFileAccessGuard>,
) -> LegacyClipboardFilesOutcome {
    match prepare_offered_clipboard_files_since(clipboard, cursor, file_guard) {
        PreparedLegacyClipboardFilesOutcome::Prepared(prepared) => {
            prepared.commit_whitelist(file_guard);
            LegacyClipboardFilesOutcome::Offered(prepared.into_files())
        }
        PreparedLegacyClipboardFilesOutcome::AllFiltered => {
            if let Some(guard) = file_guard {
                guard.commit_clipboard_offered_files(&[]);
            }
            LegacyClipboardFilesOutcome::Empty
        }
        PreparedLegacyClipboardFilesOutcome::Empty => LegacyClipboardFilesOutcome::Empty,
        PreparedLegacyClipboardFilesOutcome::RetryLater => LegacyClipboardFilesOutcome::RetryLater,
    }
}

pub fn collect_offered_clipboard_files(
    clipboard: &ghostdesk_infrastructure::SystemClipboardPort,
    file_guard: Option<&HostFileAccessGuard>,
) -> Option<Vec<ghostdesk_protocol::OfferedRemoteFile>> {
    let mut cursor = None;
    match collect_offered_clipboard_files_since(clipboard, &mut cursor, file_guard) {
        LegacyClipboardFilesOutcome::Offered(files) => Some(files),
        LegacyClipboardFilesOutcome::Empty | LegacyClipboardFilesOutcome::RetryLater => None,
    }
}
