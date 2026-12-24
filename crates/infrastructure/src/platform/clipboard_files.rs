//! Clipboard backend contract, an in-process deterministic memory clipboard simulation and the
//! system file list (Windows `CF_HDROP` / RFC 8089 `text/uri-list`) implementation.
//!
//! Design notes:
//! - when Windows Explorer copies files (`Ctrl+C`) it writes the `CF_HDROP (15)` format (a 20-byte
//!   `DROPFILES` header + a UTF-16 double-NUL-terminated path list),
//!   which the plain text/image interfaces of `arboard` do not read; this module adds native
//!   bidirectional `CF_HDROP` read/write;
//! - it also provides the unified `ClipboardBackend` abstraction, the side-effect-free
//!   `MemoryClipboardBackend` memory simulation and `file://` URI coding.
//!
//! @author kongweiguang

use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use ghostdesk_application::ports::system::ClipboardPayload;

use crate::{
    error::InfraError,
    platform::{
        clipboard_codec::{decode_png_to_rgba, encode_rgba_to_png},
        win_virtual_file_drop::system_clipboard_has_virtual_origin_marker,
    },
};

const FILES_DIGEST_DOMAIN: &[u8] = b"ghostdesk:clipboard:files:v1:";
const MAX_CLIPBOARD_FILES_COUNT: usize = 4096;

#[doc(hidden)]
pub const PROBE_PIPE_PREFIX: &str = r"\\.\pipe\ghostdesk-vclip-probe-";
#[doc(hidden)]
pub const MAX_PROBE_RESPONSE_BYTES: usize = 256 * 1024;

#[doc(hidden)]
pub const HRESULT_DV_E_FORMATETC: i32 = 0x8004_0064_u32 as i32;
#[doc(hidden)]
pub const HRESULT_DV_E_LINDEX: i32 = 0x8004_0068_u32 as i32;
#[doc(hidden)]
pub const HRESULT_DV_E_TYMED: i32 = 0x8004_0069_u32 as i32;
#[doc(hidden)]
pub const HRESULT_DV_E_DVASPECT: i32 = 0x8004_006B_u32 as i32;
#[doc(hidden)]
pub const HRESULT_CLIPBRD_E_CANT_OPEN: i32 = 0x8004_01D0_u32 as i32;
#[doc(hidden)]
pub const HRESULT_CLIPBRD_E_BAD_DATA: i32 = 0x8004_01D3_u32 as i32;
#[doc(hidden)]
pub const HRESULT_RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OleGetDataDisposition {
    EmptyConfirmed,
    RetryableError { hr_code: i32 },
}

#[doc(hidden)]
pub fn classify_ole_getdata_hresult(hr_code: i32, hdrop_available: bool) -> OleGetDataDisposition {
    let format_unsupported = matches!(
        hr_code,
        HRESULT_DV_E_FORMATETC | HRESULT_DV_E_TYMED | HRESULT_DV_E_DVASPECT | HRESULT_DV_E_LINDEX
    );
    if format_unsupported && !hdrop_available {
        OleGetDataDisposition::EmptyConfirmed
    } else {
        OleGetDataDisposition::RetryableError { hr_code }
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardFileFallback {
    Skip,
    ProbeOrOle { hdrop_available: bool },
}

#[doc(hidden)]
pub fn decide_clipboard_file_fallback(
    hdrop_available: bool,
    has_data_object: bool,
    has_unicode_text: bool,
) -> ClipboardFileFallback {
    if hdrop_available {
        ClipboardFileFallback::ProbeOrOle {
            hdrop_available: true,
        }
    } else if has_data_object && !has_unicode_text {
        ClipboardFileFallback::ProbeOrOle {
            hdrop_available: false,
        }
    } else {
        ClipboardFileFallback::Skip
    }
}

#[doc(hidden)]
pub fn validate_probe_pipe_name(pipe_name: &str) -> bool {
    let Some(suffix) = pipe_name.strip_prefix(PROBE_PIPE_PREFIX) else {
        return false;
    };
    suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

#[doc(hidden)]
pub fn encode_probe_paths_bounded(paths: &[PathBuf], max_bytes: usize) -> Vec<u8> {
    if max_bytes < 2 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_bytes.min(4096));
    out.push(b'[');
    let mut included = 0usize;
    for path in paths {
        let encoded = match serde_json::to_vec(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!(error = %err, "Skipping a clipboard file path that cannot be written as UTF-8 JSON");
                continue;
            }
        };
        let comma = usize::from(included > 0);
        let needed = comma.saturating_add(encoded.len()).saturating_add(1);
        if out.len().saturating_add(needed) > max_bytes {
            tracing::warn!(
                included,
                total = paths.len(),
                max_bytes,
                "The clipboard probe's file paths exceed the JSON size limit; cut them at a valid array boundary to avoid endless retries"
            );
            break;
        }
        if comma == 1 {
            out.push(b',');
        }
        out.extend_from_slice(&encoded);
        included += 1;
    }
    out.push(b']');
    out
}

/// Low-level platform clipboard read/write abstraction (supporting text, PNG images and optional
/// file path lists).
pub trait ClipboardBackend: Send + Sync {
    /// Reads the raw low-level clipboard content (text or a PNG image); returns `Ok(None)` when
    /// empty.
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError>;

    /// Writes text or a PNG image to the low-level clipboard.
    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError>;

    /// Queries the underlying OS clipboard monotonic change sequence number (Windows
    /// `GetClipboardSequenceNumber` /
    /// macOS `NSPasteboard.generalPasteboard.changeCount`);
    /// `None` means the current platform or test backend provides no sequence number, and polling
    /// falls back to regular reads.
    fn change_sequence(&self) -> Option<u64> {
        None
    }

    /// Reads the file path list in the low-level clipboard (returns an empty list by default).
    fn read_files_raw(&self) -> Result<Vec<PathBuf>, InfraError> {
        Ok(Vec::new())
    }

    /// Writes a file path list to the low-level clipboard.
    fn write_files_raw(&self, _paths: &[PathBuf]) -> Result<(), InfraError> {
        Err(InfraError::Unsupported {
            feature: "clipboard_file_list",
            reason: "The current clipboard backend does not support writing file lists".to_owned(),
        })
    }

    /// Probes whether the current clipboard content carries a password manager/privacy exemption
    /// marker (Windows
    /// `ExcludeClipboardContentFromMonitorProcessing` / `Clipboard Viewer Ignore`, macOS
    /// `org.nspasteboard.{Concealed,Transient,AutoGenerated}Type`); on a hit the sync layer must
    /// skip it, never leaking it.
    /// Defaults to `false`: backends that do not support probing keep the original behavior.
    fn is_privacy_marked(&self) -> bool {
        false
    }

    /// Probes whether the system clipboard contains custom non-text/non-image formats (such as OLE
    /// virtual file `IDataObject`s, `CF_HDROP` and so on),
    /// used to keep the 32-entry anti-loopback history fingerprint pool when `read_raw()` returns
    /// `None`.
    fn has_non_empty_non_payload_format(&self) -> bool {
        false
    }

    /// Probes whether the current clipboard is occupied by a locally mounted remote virtual file
    /// (Windows `GhostDeskVirtualClipboardOrigin` / its own sequence number);
    /// on a hit local polling must skip it directly, never sending the remotely mounted virtual
    /// files back to the peer as newly copied local files.
    fn is_virtual_clipboard_origin(&self) -> bool {
        false
    }
}

/// Abstraction of the single instance driver held on the dedicated clipboard background thread.
pub trait SingleThreadClipboardDriver {
    /// Reads the current low-level clipboard content.
    fn read(&mut self) -> Result<Option<ClipboardPayload>, InfraError>;

    /// Writes the payload to the current low-level clipboard.
    fn write(&mut self, payload: &ClipboardPayload) -> Result<(), InfraError>;

    /// Probes the privacy exemption marker on the same thread/desktop that holds the clipboard;
    /// defaults to `false`.
    fn is_privacy_marked(&mut self) -> bool {
        false
    }

    fn read_files(&mut self) -> Result<Vec<PathBuf>, InfraError> {
        Ok(Vec::new())
    }

    fn write_files(&mut self, _paths: &[PathBuf]) -> Result<(), InfraError> {
        Err(InfraError::Unsupported {
            feature: "clipboard_file_list",
            reason: "This clipboard driver cannot write file lists".to_owned(),
        })
    }
}

/// In-process deterministic memory clipboard backend (simulating text, images, file lists, sequence
/// numbers and the virtual file self-loopback marker).
#[derive(Default)]
pub struct MemoryClipboardBackend {
    slot: Mutex<Option<ClipboardPayload>>,
    files_slot: Mutex<Vec<PathBuf>>,
    reencode_png_on_write: bool,
    privacy_marked: AtomicBool,
    non_payload_format: AtomicBool,
    virtual_origin_marked: AtomicBool,
    simulated_sequence: AtomicU64,
}

impl MemoryClipboardBackend {
    /// Builds a blank memory clipboard backend.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a memory backend with PNG decode then re-encode simulation enabled.
    pub fn with_png_reencode_simulation() -> Self {
        Self {
            reencode_png_on_write: true,
            ..Self::default()
        }
    }

    /// Simulates a password manager writing clipboard content with the privacy exemption marker
    /// (`true`) or ordinary content (`false`).
    pub fn simulate_privacy_marker(&self, marked: bool) {
        self.privacy_marked.store(marked, Ordering::SeqCst);
    }

    /// Simulates the system clipboard being occupied by a non-text/non-image format (such as an
    /// `OleSetClipboard` virtual file object), for testing that the anti-loopback pool is not
    /// cleared by mistake.
    pub fn simulate_non_payload_format(&self, active: bool) {
        self.non_payload_format.store(active, Ordering::SeqCst);
    }

    /// Simulates the system clipboard carrying the private `GhostDeskVirtualClipboardOrigin` virtual
    /// file self-loopback marker.
    pub fn simulate_virtual_origin_marker(&self, active: bool) {
        self.virtual_origin_marked.store(active, Ordering::SeqCst);
    }

    /// Simulates the system clipboard monotonic change sequence number (`0` means no sequence
    /// number provided).
    pub fn simulate_change_sequence(&self, seq: u64) {
        self.simulated_sequence.store(seq, Ordering::SeqCst);
    }

    /// Simulates the local user copying text or an image on the host.
    pub fn simulate_local_copy(&self, payload: Option<ClipboardPayload>) -> Result<(), InfraError> {
        let mut guard = self.slot.lock().map_err(|_| InfraError::Clipboard {
            reason: "The in-memory clipboard lock is poisoned".to_owned(),
        })?;
        *guard = payload;
        Ok(())
    }

    /// Simulates the local user copying a file list in Explorer.
    pub fn simulate_local_file_copy(&self, files: Vec<PathBuf>) -> Result<(), InfraError> {
        let mut guard = self.files_slot.lock().map_err(|_| InfraError::Clipboard {
            reason: "The in-memory clipboard file lock is poisoned".to_owned(),
        })?;
        *guard = files;
        Ok(())
    }
}

impl ClipboardBackend for MemoryClipboardBackend {
    /// Reads the current text or image payload from the memory test backend.
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        Ok(self
            .slot
            .lock()
            .map_err(|_| InfraError::Clipboard {
                reason: "The in-memory clipboard lock is poisoned".to_owned(),
            })?
            .clone())
    }

    /// Writes a text or image payload into the memory test backend (simulating OS PNG re-encoding
    /// as configured).
    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        let stored = match payload {
            ClipboardPayload::Text(text) => ClipboardPayload::Text(text.clone()),
            ClipboardPayload::ImagePng(png) => {
                let (w, h, rgba) = decode_png_to_rgba(png)?;
                if self.reencode_png_on_write {
                    ClipboardPayload::ImagePng(encode_rgba_to_png(w, h, &rgba)?)
                } else {
                    ClipboardPayload::ImagePng(png.clone())
                }
            }
        };
        *self.slot.lock().map_err(|_| InfraError::Clipboard {
            reason: "The in-memory clipboard lock is poisoned".to_owned(),
        })? = Some(stored);
        Ok(())
    }

    /// Reads the simulated local file list from the memory test backend.
    fn read_files_raw(&self) -> Result<Vec<PathBuf>, InfraError> {
        Ok(self
            .files_slot
            .lock()
            .map_err(|_| InfraError::Clipboard {
                reason: "The in-memory clipboard file lock is poisoned".to_owned(),
            })?
            .clone())
    }

    /// Writes a simulated local file list into the memory test backend.
    fn write_files_raw(&self, paths: &[PathBuf]) -> Result<(), InfraError> {
        *self.files_slot.lock().map_err(|_| InfraError::Clipboard {
            reason: "The in-memory clipboard file lock is poisoned".to_owned(),
        })? = paths.to_vec();
        Ok(())
    }

    /// Returns whether it is in the simulated password manager privacy marker state.
    fn is_privacy_marked(&self) -> bool {
        self.privacy_marked.load(Ordering::SeqCst)
    }

    /// Returns the currently simulated system clipboard change sequence number (`0` means
    /// disabled).
    fn change_sequence(&self) -> Option<u64> {
        let seq = self.simulated_sequence.load(Ordering::SeqCst);
        (seq != 0).then_some(seq)
    }

    /// Returns whether it is in the state of being occupied by a non-empty non-text/image format.
    fn has_non_empty_non_payload_format(&self) -> bool {
        self.non_payload_format.load(Ordering::SeqCst)
            || self.virtual_origin_marked.load(Ordering::SeqCst)
    }

    /// Returns whether the currently simulated clipboard was produced by a local remote virtual
    /// file mount.
    fn is_virtual_clipboard_origin(&self) -> bool {
        self.virtual_origin_marked.load(Ordering::SeqCst)
    }
}

/// Computes the canonical `blake3` digest of a file list (hashing after unifying path separators to
/// forward slashes, so cross-platform slash differences do not break anti-loopback).
pub fn canonical_file_list_digest(paths: &[PathBuf]) -> Result<blake3::Hash, InfraError> {
    if paths.is_empty() || paths.len() > MAX_CLIPBOARD_FILES_COUNT {
        return Err(InfraError::Clipboard {
            reason: format!(
                "Invalid clipboard file list count ({} items, allowed 1..={MAX_CLIPBOARD_FILES_COUNT})",
                paths.len()
            ),
        });
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(FILES_DIGEST_DOMAIN);
    hasher.update(&(paths.len() as u32).to_le_bytes());
    for p in paths {
        let normalized = p.to_string_lossy().replace('\\', "/");
        hasher.update(&(normalized.len() as u32).to_le_bytes());
        hasher.update(normalized.as_bytes());
    }
    Ok(hasher.finalize())
}

/// Encodes a local file path list into `file://` line list text conforming to RFC 8089 /
/// `text/uri-list`.
pub fn encode_file_uri_list(paths: &[PathBuf]) -> Result<String, InfraError> {
    if paths.is_empty() || paths.len() > MAX_CLIPBOARD_FILES_COUNT {
        return Err(InfraError::Clipboard {
            reason: "The clipboard file list to encode is empty or exceeds the count limit"
                .to_owned(),
        });
    }
    let mut out = String::new();
    for path in paths {
        let raw = path.to_string_lossy().replace('\\', "/");
        if raw.trim().is_empty() {
            continue;
        }
        out.push_str("file://");
        if !raw.starts_with('/') {
            out.push('/');
        }
        for byte in raw.as_bytes() {
            match *byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'~'
                | b'/'
                | b':' => out.push(*byte as char),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out.push('\n');
    }
    Ok(out)
}

/// Parses `text/uri-list` text back into a list of local `PathBuf`s (ignoring `#` comment lines and
/// empty lines).
pub fn decode_file_uri_list(uri_list: &str) -> Result<Vec<PathBuf>, InfraError> {
    let mut result = Vec::new();
    for line in uri_list.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("file://") else {
            continue;
        };
        let decoded = percent_decode_utf8(rest)?;
        // Windows drive letter URIs look like `/C:/Users/...`, so the leading `/` is stripped to
        // restore `C:/Users/...`.
        let normalized = if decoded.len() >= 3
            && decoded.as_bytes()[0] == b'/'
            && decoded.as_bytes()[1].is_ascii_alphabetic()
            && decoded.as_bytes()[2] == b':'
        {
            &decoded[1..]
        } else {
            decoded.as_str()
        };
        result.push(PathBuf::from(normalized));
        if result.len() > MAX_CLIPBOARD_FILES_COUNT {
            return Err(InfraError::Clipboard {
                reason: "The clipboard file list exceeds the maximum entry limit".to_owned(),
            });
        }
    }
    Ok(result)
}

/// Decodes the percent-encoded bytes in a `file://` URI and validates them as a legal UTF-8 string.
fn percent_decode_utf8(input: &str) -> Result<String, InfraError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|err| InfraError::Clipboard {
        reason: format!("A clipboard file URI contains an invalid UTF-8 sequence: {err}"),
    })
}

pub fn enable_windows_service_clipboard_probe() {
    #[cfg(windows)]
    {
        win_hdrop::enable_windows_service_clipboard_probe();
    }
}

pub fn maybe_run_clipboard_files_probe_from_args() -> Option<std::process::ExitCode> {
    #[cfg(windows)]
    {
        if std::env::args_os().nth(1).as_deref()
            == Some(std::ffi::OsStr::new(win_hdrop::CLIPBOARD_FILES_PROBE_ARG))
        {
            return Some(win_hdrop::run_clipboard_files_probe_child());
        }
    }
    None
}

#[cfg(windows)]
#[doc(hidden)]
pub fn is_clipboard_probe_eligible_for_test() -> bool {
    win_hdrop::is_eligible_for_user_token_probe()
}

#[cfg(windows)]
#[doc(hidden)]
pub fn run_probe_pipe_exchange_for_test<F>(
    sddl: &str,
    timeout: std::time::Duration,
    launcher: F,
) -> Result<Vec<PathBuf>, InfraError>
where
    F: FnOnce(&str) -> Result<std::process::Child, InfraError>,
{
    win_hdrop::run_probe_pipe_exchange_for_test(sddl, timeout, launcher)
}

/// Reads the local file list in the current host system clipboard; if
/// `GhostDeskVirtualClipboardOrigin` or its own sequence number is detected it is skipped directly to
/// prevent loopback.
pub fn read_system_clipboard_files() -> Result<Vec<PathBuf>, InfraError> {
    if system_clipboard_has_virtual_origin_marker() {
        return Ok(Vec::new());
    }
    #[cfg(windows)]
    {
        win_hdrop::read_cf_hdrop()
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

/// Writes a local file path list into the host system clipboard (on Windows writing native
/// `CF_HDROP` so Explorer can paste it directly with `Ctrl+V`).
pub fn write_system_clipboard_files(paths: &[PathBuf]) -> Result<(), InfraError> {
    if paths.is_empty() {
        return Err(InfraError::Clipboard {
            reason: "The file list written to the system clipboard cannot be empty".to_owned(),
        });
    }
    #[cfg(windows)]
    {
        win_hdrop::write_cf_hdrop(paths)
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        Err(InfraError::Unsupported {
            feature: "clipboard_file_list",
            reason: "This platform has no native desktop file clipboard format bound yet"
                .to_owned(),
        })
    }
}

#[cfg(windows)]
#[path = "clipboard_files_win.rs"]
mod win_hdrop;
