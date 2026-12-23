//! @author kongweiguang

use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Local;
use ghostdesk_application::ports::transport::PeerTransport;
use ghostdesk_domain::{NatTopologyKind, PeerNetEnvSnapshot};
use ghostdesk_infrastructure::HostFileAccessGuard;
use ghostdesk_media::CaptureBackendKind;
use ghostdesk_protocol::ControlMessage;
use ghostdesk_transport::{
    IrohPeerTransport, build_diag_probe_response, detect_local_interface_env,
    detect_local_network_env, probe_stun_topology,
};
use ghostdesk_ui::LocalNetProbeSnapshot;

use crate::host_ext_handlers::WebRtcSessionSlot;

pub const HOST_EXT_FEATURE_BITS: u64 =
    ghostdesk_protocol::KNOWN_FEATURE_BITS | ghostdesk_protocol::FEAT_CURSOR_PRESENTATION;

pub fn interactive_app_desktop() -> bool {
    cfg!(windows) && crate::virtual_clip_bridge::is_interactive_desktop_session()
}

pub fn standalone_app_authorized() -> bool {
    standalone_app_authorized_with(
        interactive_app_desktop(),
        crate::host_pumps::app::interactive,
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
    last_probe_ms: Option<u32>,
    reflexive_addr: Option<String>,
    checked_at_label: Option<String>,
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
            last_probe_ms: None,
            reflexive_addr: None,
            checked_at_label: None,
        })
    })
}

pub const fn capture_backend_short_label(kind: CaptureBackendKind) -> &'static str {
    kind.short_label()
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

#[cfg(windows)]
pub(crate) fn peer_supports_live_preview(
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

pub fn read_local_net_probe_fast() -> LocalNetProbeSnapshot {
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
    let guard = env_cache().read().unwrap_or_else(|p| p.into_inner());
    LocalNetProbeSnapshot {
        env: guard.snapshot.clone(),
        probed: guard.stun_updated_at.is_some(),
        probe_elapsed_ms: guard.last_probe_ms,
        reflexive_addr: guard.reflexive_addr.clone(),
        checked_at_label: guard.checked_at_label.clone(),
    }
}

pub fn read_local_net_env_fast(_runtime: Option<&tokio::runtime::Handle>) -> PeerNetEnvSnapshot {
    read_local_net_probe_fast().env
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
        let _ = refresh_local_net_probe_full().await;
        LOCAL_NET_ENV_REFRESHING.store(false, Ordering::Release);
    });
}

pub async fn refresh_local_net_probe_full() -> LocalNetProbeSnapshot {
    let started = Instant::now();
    let local_fut = tokio::task::spawn_blocking(detect_local_network_env);
    let stun_fut = probe_stun_topology();
    let (local_res, stun) = tokio::join!(local_fut, stun_fut);
    let elapsed_ms = started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
    let local = local_res.unwrap_or_else(|_| detect_local_interface_env());
    let reflexive_addr = stun
        .external_addr
        .or_else(|| stun.observations.first().map(|obs| obs.mapped_addr))
        .map(|addr| addr.to_string());
    let checked_at_label = Some(Local::now().format("%H:%M:%S").to_string());
    let fresh = PeerNetEnvSnapshot {
        nat_kind: stun.topology.into_domain(),
        has_global_ipv6: local.has_global_ipv6,
        tun_interface: local.tun_interface,
        proxy_detected: local.proxy_detected,
        hw_encode: false,
        capture_backend: String::new(),
        missing_permissions: Vec::new(),
    };
    {
        let mut guard = env_cache().write().unwrap_or_else(|p| p.into_inner());
        guard.snapshot = fresh.clone();
        guard.nic_checked_at = Instant::now();
        guard.stun_updated_at = Some(Instant::now());
        guard.last_probe_ms = Some(elapsed_ms);
        guard.reflexive_addr = reflexive_addr.clone();
        guard.checked_at_label = checked_at_label.clone();
    }
    LocalNetProbeSnapshot {
        env: fresh,
        probed: true,
        probe_elapsed_ms: Some(elapsed_ms),
        reflexive_addr,
        checked_at_label,
    }
}

pub async fn refresh_local_net_env_full() -> PeerNetEnvSnapshot {
    refresh_local_net_probe_full().await.env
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
    let mut host_env = read_local_net_env_fast(None);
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

pub fn collect_offered_clipboard_files(
    clipboard: &ghostdesk_infrastructure::SystemClipboardPort,
    file_guard: Option<&HostFileAccessGuard>,
) -> Option<Vec<ghostdesk_protocol::OfferedRemoteFile>> {
    let raw_paths: Vec<PathBuf> = clipboard
        .poll_changed_files()
        .ok()
        .flatten()?
        .into_iter()
        .take(64)
        .collect();
    let allowed_paths = match file_guard {
        Some(guard) => guard.replace_clipboard_offered_files(&raw_paths),
        None => raw_paths,
    };
    let mut offered = Vec::new();
    for path in allowed_paths {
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
    }
    (!offered.is_empty()).then_some(offered)
}
