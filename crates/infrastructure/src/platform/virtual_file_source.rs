//! @author kongweiguang

#[path = "virtual_file_promise_cache.rs"]
pub mod promise_cache;
#[path = "virtual_file_sanitize.rs"]
mod virtual_file_sanitize;
#[path = "virtual_file_seq_stream.rs"]
mod virtual_file_seq_stream;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use thiserror::Error;
pub use virtual_file_sanitize::{
    DIRECTORY_MIME_MARKER, MAX_VIRTUAL_FILE_NAME_UTF16_UNITS, VirtualClipboardWriteGuard,
    WIN_VIRTUAL_CLIPBOARD_ORIGIN_FORMAT, is_own_virtual_clipboard_sequence,
    is_placing_virtual_clipboard, is_virtual_clipboard_origin_format,
    record_virtual_clipboard_sequence, sanitize_virtual_file_name,
    sanitize_virtual_relative_descriptor_path, validate_virtual_file_descriptors,
};
pub use virtual_file_seq_stream::{
    SequentialVirtualFileStream, VirtualSeekOrigin, VirtualStreamState,
};

use crate::error::InfraError;

pub const DEFAULT_VIRTUAL_FILE_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VirtualFileError {
    #[error("Invalid virtual file name ({raw}): {reason}")]
    InvalidFileName { raw: String, reason: String },
    #[error("Virtual file index out of range: {file_index} (total {total_files})")]
    InvalidFileIndex {
        file_index: usize,
        total_files: usize,
    },
    #[error(
        "The virtual file does not support this seek request (file #{file_index}, current position {current_offset}, requested position {requested_offset})"
    )]
    UnsupportedSeek {
        file_index: usize,
        current_offset: u64,
        requested_offset: i64,
    },
    #[error("The virtual file transfer was cancelled (file #{file_index})")]
    Cancelled { file_index: usize },
    #[error("Virtual file stream pull timed out (file #{file_index}): {reason}")]
    TimedOut { file_index: usize, reason: String },
    #[error("Virtual file stream pull channel disconnected (file #{file_index}): {reason}")]
    Disconnected { file_index: usize, reason: String },
    #[error("Virtual file remote read failed (file #{file_index}): {reason}")]
    RemoteIo { file_index: usize, reason: String },
    #[error(
        "Virtual file data exceeds the declared size (file #{file_index}, declared {declared} bytes, reached {actual} bytes)"
    )]
    SizeOverflow {
        file_index: usize,
        declared: u64,
        actual: u64,
    },
    #[error(
        "Virtual file ended early (file #{file_index}, declared {declared} bytes, only received {actual} bytes)"
    )]
    UnexpectedEof {
        file_index: usize,
        declared: u64,
        actual: u64,
    },
    #[error("Virtual file local I/O failed ({context}): {reason}")]
    LocalIo {
        context: &'static str,
        reason: String,
    },
}

impl From<VirtualFileError> for InfraError {
    fn from(error: VirtualFileError) -> Self {
        match error {
            VirtualFileError::InvalidFileName { .. }
            | VirtualFileError::InvalidFileIndex { .. } => {
                InfraError::invalid_input("virtual_file", error.to_string())
            }
            VirtualFileError::LocalIo { context, reason } => {
                InfraError::storage_io(context, std::io::Error::other(reason))
            }
            other => InfraError::Clipboard {
                reason: other.to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualFileDescriptor {
    pub name: String,
    pub size: u64,
    pub modified_unix_secs: Option<u64>,
    pub mime_type: Option<String>,
}

impl VirtualFileDescriptor {
    pub fn new(raw_name: impl AsRef<str>, size: u64) -> Result<Self, VirtualFileError> {
        Ok(Self {
            name: sanitize_virtual_file_name(raw_name.as_ref())?,
            size,
            modified_unix_secs: None,
            mime_type: None,
        })
    }

    pub fn new_relative_file(
        raw_relative_path: impl AsRef<str>,
        size: u64,
    ) -> Result<Self, VirtualFileError> {
        Ok(Self {
            name: sanitize_virtual_relative_descriptor_path(raw_relative_path.as_ref(), '\\')?,
            size,
            modified_unix_secs: None,
            mime_type: None,
        })
    }

    pub fn new_directory(raw_relative_path: impl AsRef<str>) -> Result<Self, VirtualFileError> {
        Ok(Self {
            name: sanitize_virtual_relative_descriptor_path(raw_relative_path.as_ref(), '\\')?,
            size: 0,
            modified_unix_secs: None,
            mime_type: Some(DIRECTORY_MIME_MARKER.to_owned()),
        })
    }

    pub fn is_directory(&self) -> bool {
        self.mime_type
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case(DIRECTORY_MIME_MARKER))
    }

    pub fn with_modified_unix_secs(mut self, unix_secs: u64) -> Self {
        self.modified_unix_secs = Some(unix_secs);
        self
    }

    pub fn with_mime_type(mut self, mime_type: impl Into<String>) -> Self {
        let trimmed = mime_type.into().trim().to_string();
        if !trimmed.is_empty() {
            self.mime_type = Some(trimmed);
        }
        self
    }
}

pub trait VirtualFileChunkSource: Send + Sync {
    fn read_chunk(
        &self,
        file_index: usize,
        offset: u64,
        max_len: usize,
    ) -> Result<Vec<u8>, VirtualFileError>;

    fn cancel(&self, file_index: usize);
}

pub struct VirtualFileCancelSignal {
    file_index: usize,
    source: Arc<dyn VirtualFileChunkSource>,
    cancelled: AtomicBool,
    notified: AtomicBool,
    reached_eof: AtomicBool,
}

impl VirtualFileCancelSignal {
    pub fn new(
        file_index: usize,
        initially_eof: bool,
        source: Arc<dyn VirtualFileChunkSource>,
    ) -> Arc<Self> {
        Arc::new(Self {
            file_index,
            source,
            cancelled: AtomicBool::new(false),
            notified: AtomicBool::new(false),
            reached_eof: AtomicBool::new(initially_eof),
        })
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn mark_eof(&self) {
        self.reached_eof.store(true, Ordering::Release);
    }

    pub fn trigger(&self) {
        if self.reached_eof.load(Ordering::Acquire) {
            return;
        }
        self.cancelled.store(true, Ordering::Release);
        if !self.notified.swap(true, Ordering::AcqRel) {
            self.source.cancel(self.file_index);
        }
    }
}
