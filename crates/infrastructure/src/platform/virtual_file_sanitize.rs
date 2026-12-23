//! @author kongweiguang

use std::sync::{
    Mutex,
    atomic::{AtomicU32, AtomicUsize, Ordering},
};

use crate::platform::virtual_file_source::{VirtualFileDescriptor, VirtualFileError};

pub const MAX_VIRTUAL_FILE_NAME_UTF16_UNITS: usize = 259;

pub const DIRECTORY_MIME_MARKER: &str = "inode/directory";

pub const WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT: &str = "GhostDeskVirtualClipboardOrigin";

const WINDOWS_RESERVED_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7",
    "LPT8", "LPT9",
];

const OWN_SEQ_RING_LEN: usize = 16;
static VIRTUAL_CLIP_WRITING_DEPTH: AtomicU32 = AtomicU32::new(0);
static OWN_VIRTUAL_CLIP_SEQS: Mutex<[u64; OWN_SEQ_RING_LEN]> = Mutex::new([0; OWN_SEQ_RING_LEN]);
static OWN_VIRTUAL_CLIP_SEQ_CURSOR: AtomicUsize = AtomicUsize::new(0);

pub struct VirtualClipboardWriteGuard {
    _priv: (),
}

impl VirtualClipboardWriteGuard {
    pub fn enter() -> Self {
        VIRTUAL_CLIP_WRITING_DEPTH.fetch_add(1, Ordering::SeqCst);
        Self { _priv: () }
    }
}

impl Drop for VirtualClipboardWriteGuard {
    fn drop(&mut self) {
        VIRTUAL_CLIP_WRITING_DEPTH.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn is_placing_virtual_clipboard() -> bool {
    VIRTUAL_CLIP_WRITING_DEPTH.load(Ordering::SeqCst) > 0
}

pub fn record_virtual_clipboard_sequence(seq: u64) {
    if seq == 0 {
        return;
    }
    let idx = OWN_VIRTUAL_CLIP_SEQ_CURSOR.fetch_add(1, Ordering::Relaxed) % OWN_SEQ_RING_LEN;
    if let Ok(mut ring) = OWN_VIRTUAL_CLIP_SEQS.lock() {
        ring[idx] = seq;
    }
}

pub fn is_own_virtual_clipboard_sequence(seq: u64) -> bool {
    if seq == 0 {
        return false;
    }
    OWN_VIRTUAL_CLIP_SEQS
        .lock()
        .map(|ring| ring.contains(&seq))
        .unwrap_or(false)
}

pub fn is_virtual_clipboard_origin_format(name: &str) -> bool {
    name.trim()
        .eq_ignore_ascii_case(WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT)
}

pub fn sanitize_virtual_file_name(raw: &str) -> Result<String, VirtualFileError> {
    if raw.contains('\0') || raw.contains('/') || raw.contains('\\') {
        return Err(VirtualFileError::InvalidFileName {
            raw: raw.to_string(),
            reason: "File names cannot contain NUL or path separators (path traversal protection)"
                .to_string(),
        });
    }
    sanitize_single_segment(raw, raw, MAX_VIRTUAL_FILE_NAME_UTF16_UNITS)
}

pub fn sanitize_virtual_relative_descriptor_path(
    raw: &str,
    sep: char,
) -> Result<String, VirtualFileError> {
    if raw.is_empty()
        || raw.contains('\0')
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.ends_with('/')
        || raw.ends_with('\\')
    {
        return Err(VirtualFileError::InvalidFileName {
            raw: raw.to_string(),
            reason: "Directory tree relative paths cannot be empty, contain NUL, or start/end with a separator".to_string(),
        });
    }

    let raw_segments: Vec<&str> = raw.split(['/', '\\']).collect();
    if let Some(first) = raw_segments.first()
        && first.contains(':')
        && raw_segments.len() > 1
    {
        return Err(VirtualFileError::InvalidFileName {
            raw: raw.to_string(),
            reason: "Directory tree relative paths must not carry a drive letter prefix"
                .to_string(),
        });
    }

    let mut clean_segments = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        if seg.is_empty() || seg.trim() == "." || seg.trim() == ".." {
            return Err(VirtualFileError::InvalidFileName {
                raw: raw.to_string(),
                reason: "Directory tree relative paths cannot contain empty segments or relative traversal segments (. / ..)".to_string(),
            });
        }
        clean_segments.push(sanitize_single_segment(
            seg,
            raw,
            MAX_VIRTUAL_FILE_NAME_UTF16_UNITS,
        )?);
    }

    let mut sep_buf = [0u8; 4];
    let joined = clean_segments.join(sep.encode_utf8(&mut sep_buf));
    if joined.encode_utf16().count() > MAX_VIRTUAL_FILE_NAME_UTF16_UNITS {
        return Err(VirtualFileError::InvalidFileName {
            raw: raw.to_string(),
            reason: "The total directory tree relative path length exceeds the Win32 FILEDESCRIPTORW limit of 259 UTF-16 code units"
                .to_string(),
        });
    }
    Ok(joined)
}

pub fn validate_virtual_file_descriptors(
    descriptors: &[VirtualFileDescriptor],
) -> Result<Vec<VirtualFileDescriptor>, VirtualFileError> {
    if descriptors.is_empty() {
        return Err(VirtualFileError::InvalidFileName {
            raw: String::new(),
            reason: "The virtual file list cannot be empty".to_string(),
        });
    }

    descriptors
        .iter()
        .map(|desc| {
            let clean_name = if desc.name.contains('/') || desc.name.contains('\\') {
                sanitize_virtual_relative_descriptor_path(&desc.name, '\\')?
            } else {
                sanitize_virtual_file_name(&desc.name)?
            };
            Ok(VirtualFileDescriptor {
                name: clean_name,
                size: if desc.is_directory() { 0 } else { desc.size },
                modified_unix_secs: desc.modified_unix_secs,
                mime_type: desc.mime_type.clone(),
            })
        })
        .collect()
}

fn sanitize_single_segment(
    segment: &str,
    full_raw: &str,
    max_units: usize,
) -> Result<String, VirtualFileError> {
    let trimmed = segment.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(VirtualFileError::InvalidFileName {
            raw: full_raw.to_string(),
            reason: "File names cannot be empty or relative directory references (. / ..)"
                .to_string(),
        });
    }

    let replaced: String = trimmed
        .chars()
        .map(|ch| {
            let illegal = (ch as u32) < 0x20
                || ch == '\x7f'
                || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*');
            if illegal { '_' } else { ch }
        })
        .collect();

    let stripped = replaced.trim_end_matches([' ', '.']).trim_start();
    if stripped.is_empty() || stripped == "." || stripped == ".." {
        return Err(VirtualFileError::InvalidFileName {
            raw: full_raw.to_string(),
            reason: "The sanitized file name is empty or only dots".to_string(),
        });
    }

    let neutralized = if is_windows_reserved_device_name(stripped) {
        format!("_{stripped}")
    } else {
        stripped.to_string()
    };

    let truncated = truncate_utf16_preserving_extension(&neutralized, max_units);
    let candidate = truncated.trim_end_matches([' ', '.']).to_string();
    if candidate.is_empty() || candidate == "." || candidate == ".." {
        return Err(VirtualFileError::InvalidFileName {
            raw: full_raw.to_string(),
            reason: "The truncated file name is empty or invalid".to_string(),
        });
    }
    Ok(candidate)
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    WINDOWS_RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

fn truncate_utf16_preserving_extension(name: &str, max_units: usize) -> String {
    if name.encode_utf16().count() <= max_units {
        return name.to_string();
    }
    if let Some(dot_idx) = name.rfind('.')
        && dot_idx > 0
        && dot_idx < name.len() - 1
    {
        let ext = &name[dot_idx..];
        let ext_units = ext.encode_utf16().count();
        if ext_units < max_units {
            let stem = truncate_utf16_prefix(&name[..dot_idx], max_units - ext_units);
            if !stem.is_empty() {
                return format!("{stem}{ext}");
            }
        }
    }
    truncate_utf16_prefix(name, max_units)
}

fn truncate_utf16_prefix(input: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in input.chars() {
        let len = ch.len_utf16();
        if used + len > max_units {
            break;
        }
        out.push(ch);
        used += len;
    }
    out
}
