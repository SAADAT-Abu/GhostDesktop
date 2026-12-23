//! @author kongweiguang

#[cfg(windows)]
use std::path::PathBuf;
use std::{collections::VecDeque, env, path::Path, time::Duration};

pub const PTY_REPLAY_RING_CAPACITY_BYTES: usize = 1024 * 1024;

pub const PTY_REATTACH_REDRAW_DELAY: Duration = Duration::from_millis(30);

const CONHOST_DSR_QUERY: &[u8] = b"\x1b[6n";
const CONHOST_WIN32_INPUT_ENABLE: &[u8] = b"\x1b[?9001h";

#[derive(Clone, Debug, Default)]
pub struct Utf8ChunkAccumulator {
    tail: [u8; 4],
    tail_len: usize,
}

impl Utf8ChunkAccumulator {
    pub const fn new() -> Self {
        Self {
            tail: [0u8; 4],
            tail_len: 0,
        }
    }

    pub const fn pending_len(&self) -> usize {
        self.tail_len
    }

    pub fn push_chunk(&mut self, incoming: &[u8]) -> Vec<u8> {
        if incoming.is_empty() {
            return Vec::new();
        }
        let mut combined = Vec::with_capacity(self.tail_len + incoming.len());
        if self.tail_len > 0 {
            combined.extend_from_slice(&self.tail[..self.tail_len]);
            self.tail_len = 0;
        }
        combined.extend_from_slice(incoming);

        let mut out = Vec::with_capacity(combined.len());
        let mut rest: &[u8] = &combined;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    out.extend_from_slice(valid.as_bytes());
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        out.extend_from_slice(&rest[..valid_len]);
                    }
                    let after_valid = &rest[valid_len..];
                    match err.error_len() {
                        None => {
                            let n = after_valid.len().min(3);
                            self.tail[..n].copy_from_slice(&after_valid[..n]);
                            self.tail_len = n;
                            break;
                        }
                        Some(invalid_len) => {
                            out.extend_from_slice("\u{FFFD}".as_bytes());
                            rest = &after_valid[invalid_len..];
                        }
                    }
                }
            }
        }
        out
    }

    pub fn flush_eof(&mut self) -> Vec<u8> {
        if self.tail_len == 0 {
            return Vec::new();
        }
        self.tail_len = 0;
        "\u{FFFD}".as_bytes().to_vec()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConhostHandshakeFilter {
    pending: Vec<u8>,
    answered_dsr: bool,
    scanned_bytes: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConhostFilterOutcome {
    pub clean_bytes: Vec<u8>,
    pub need_dsr_reply: bool,
    pub is_conhost_ready: bool,
}

impl ConhostHandshakeFilter {
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            answered_dsr: false,
            scanned_bytes: 0,
        }
    }

    pub fn filter_chunk(&mut self, incoming: &[u8]) -> ConhostFilterOutcome {
        const MAX_HANDSHAKE_WINDOW_BYTES: usize = 8192;
        if self.answered_dsr && self.scanned_bytes >= MAX_HANDSHAKE_WINDOW_BYTES {
            return ConhostFilterOutcome {
                clean_bytes: incoming.to_vec(),
                need_dsr_reply: false,
                is_conhost_ready: true,
            };
        }

        let mut buf = Vec::with_capacity(self.pending.len() + incoming.len());
        buf.append(&mut self.pending);
        buf.extend_from_slice(incoming);
        self.scanned_bytes = self.scanned_bytes.saturating_add(incoming.len());

        let mut clean = Vec::with_capacity(buf.len());
        let mut need_dsr_reply = false;
        let mut idx = 0usize;

        while idx < buf.len() {
            let rem = &buf[idx..];
            if !self.answered_dsr && rem.starts_with(CONHOST_DSR_QUERY) {
                self.answered_dsr = true;
                need_dsr_reply = true;
                idx += CONHOST_DSR_QUERY.len();
                continue;
            }
            if rem.starts_with(CONHOST_WIN32_INPUT_ENABLE) {
                idx += CONHOST_WIN32_INPUT_ENABLE.len();
                continue;
            }
            if !self.answered_dsr
                && self.scanned_bytes < MAX_HANDSHAKE_WINDOW_BYTES
                && is_proper_prefix_of_handshake(rem)
            {
                self.pending.extend_from_slice(rem);
                break;
            }
            clean.push(buf[idx]);
            idx += 1;
        }

        let ready = self.answered_dsr || self.scanned_bytes >= MAX_HANDSHAKE_WINDOW_BYTES;
        ConhostFilterOutcome {
            clean_bytes: clean,
            need_dsr_reply,
            is_conhost_ready: ready,
        }
    }

    pub fn flush_eof(&mut self) -> Vec<u8> {
        self.answered_dsr = true;
        std::mem::take(&mut self.pending)
    }
}

fn is_proper_prefix_of_handshake(slice: &[u8]) -> bool {
    !slice.is_empty()
        && ((slice.len() < CONHOST_DSR_QUERY.len() && CONHOST_DSR_QUERY.starts_with(slice))
            || (slice.len() < CONHOST_WIN32_INPUT_ENABLE.len()
                && CONHOST_WIN32_INPUT_ENABLE.starts_with(slice)))
}

#[derive(Clone, Debug)]
pub struct PtyReplayRingBuffer {
    capacity: usize,
    buf: VecDeque<u8>,
}

impl Default for PtyReplayRingBuffer {
    fn default() -> Self {
        Self::new(PTY_REPLAY_RING_CAPACITY_BYTES)
    }
}

impl PtyReplayRingBuffer {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(64);
        Self {
            capacity: cap,
            buf: VecDeque::with_capacity(cap.min(64 * 1024)),
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() >= self.capacity {
            self.buf.clear();
            let cut_offset = data.len() - self.capacity;
            let aligned = align_clean_replay_slice(data, cut_offset);
            self.buf.extend(aligned.iter().copied());
            return;
        }

        let total = self.buf.len() + data.len();
        if total > self.capacity {
            let to_drop = total - self.capacity;
            let mut dropped_tail_in_csi = false;
            for _ in 0..to_drop {
                if let Some(b) = self.buf.pop_front() {
                    if b == 0x1b {
                        dropped_tail_in_csi = true;
                    } else if dropped_tail_in_csi && is_csi_final_byte(b) {
                        dropped_tail_in_csi = false;
                    }
                }
            }
            let mut guard_steps = 0usize;
            while guard_steps < 3
                && self
                    .buf
                    .front()
                    .is_some_and(|&b| is_utf8_continuation_byte(b))
            {
                let _ = self.buf.pop_front();
                guard_steps += 1;
            }
            if dropped_tail_in_csi {
                skip_dangling_csi_tail(&mut self.buf);
            }
        }
        self.buf.extend(data.iter().copied());
    }

    pub fn snapshot(&self) -> Vec<u8> {
        let (a, b) = self.buf.as_slices();
        let mut out = Vec::with_capacity(a.len() + b.len());
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }
}

const fn is_utf8_continuation_byte(byte: u8) -> bool {
    (byte & 0b1100_0000) == 0b1000_0000
}

const fn is_csi_final_byte(byte: u8) -> bool {
    matches!(byte, 0x40..=0x7E)
}

fn skip_dangling_csi_tail(buf: &mut VecDeque<u8>) {
    let mut steps = 0usize;
    while steps < 32 {
        let Some(&front) = buf.front() else {
            break;
        };
        if front == 0x1b {
            break;
        }
        let _ = buf.pop_front();
        steps += 1;
        if is_csi_final_byte(front) {
            break;
        }
    }
}

fn align_clean_replay_slice(full: &[u8], mut start: usize) -> &[u8] {
    let mut guard = 0usize;
    while start < full.len() && guard < 3 && is_utf8_continuation_byte(full[start]) {
        start += 1;
        guard += 1;
    }
    let lookback_start = start.saturating_sub(32);
    if let Some(rel_esc) = full[lookback_start..start].iter().rposition(|&b| b == 0x1b) {
        let esc_idx = lookback_start + rel_esc;
        let already_closed = full[esc_idx + 1..start]
            .iter()
            .any(|&b| is_csi_final_byte(b));
        if !already_closed {
            let mut steps = 0usize;
            while start < full.len() && steps < 32 {
                let b = full[start];
                if b == 0x1b {
                    break;
                }
                start += 1;
                steps += 1;
                if is_csi_final_byte(b) {
                    break;
                }
            }
        }
    }
    &full[start..]
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedShellSpec {
    pub program: String,
    pub args: Vec<String>,
    pub display_name: String,
}

pub fn resolve_shell_spec(preferred: Option<&str>) -> ResolvedShellSpec {
    if let Some(explicit) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        return decorate_shell_program(explicit);
    }
    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            if let Some(found) = find_executable_in_path_or_standard(candidate) {
                return decorate_shell_program(&found.to_string_lossy());
            }
        }
        decorate_shell_program("cmd.exe")
    }
    #[cfg(not(windows))]
    {
        if let Ok(env_shell) = env::var("SHELL")
            && !env_shell.trim().is_empty()
            && Path::new(env_shell.trim()).exists()
        {
            return decorate_shell_program(env_shell.trim());
        }
        for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
            if Path::new(candidate).exists() {
                return decorate_shell_program(candidate);
            }
        }
        decorate_shell_program("/bin/sh")
    }
}

pub fn decorate_shell_program(program: &str) -> ResolvedShellSpec {
    let stem = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();

    if stem == "pwsh" || stem == "pwsh.exe" || stem == "powershell" || stem == "powershell.exe" {
        let utf8_init = "chcp 65001 >$null; [Console]::InputEncoding=[Console]::OutputEncoding=$OutputEncoding=[System.Text.UTF8Encoding]::new($false)";
        return ResolvedShellSpec {
            program: program.to_owned(),
            args: vec![
                "-NoLogo".to_owned(),
                "-NoExit".to_owned(),
                "-Command".to_owned(),
                utf8_init.to_owned(),
            ],
            display_name: if stem.starts_with("pwsh") {
                "PowerShell 7".to_owned()
            } else {
                "Windows PowerShell".to_owned()
            },
        };
    }
    if stem == "cmd" || stem == "cmd.exe" {
        return ResolvedShellSpec {
            program: program.to_owned(),
            args: vec!["/K".to_owned(), "chcp 65001 >nul".to_owned()],
            display_name: "Command Prompt".to_owned(),
        };
    }
    ResolvedShellSpec {
        program: program.to_owned(),
        args: vec!["-l".to_owned()],
        display_name: stem,
    }
}

pub(crate) fn build_pty_command(spec: &ResolvedShellSpec) -> portable_pty::CommandBuilder {
    let mut cmd = portable_pty::CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    for (k, v) in [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("PYTHONIOENCODING", "utf-8"),
        ("PYTHONUTF8", "1"),
    ] {
        cmd.env(k, v);
    }
    if let Some(home) = dirs::home_dir().filter(|p| p.is_dir()) {
        cmd.cwd(home);
    }
    cmd
}

#[cfg(windows)]
fn find_executable_in_path_or_standard(exe_name: &str) -> Option<PathBuf> {
    if exe_name.eq_ignore_ascii_case("pwsh.exe") {
        for standard in [
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
        ] {
            let p = PathBuf::from(standard);
            if is_real_unpackaged_binary(&p) {
                return Some(p);
            }
        }
    }
    if let Some(path_os) = env::var_os("PATH") {
        for dir in env::split_paths(&path_os) {
            if dir
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains(r"\microsoft\windowsapps")
            {
                continue;
            }
            let full = dir.join(exe_name);
            if is_real_unpackaged_binary(&full) {
                return Some(full);
            }
        }
    }
    for (name, fallback) in [
        (
            "powershell.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ),
        ("cmd.exe", r"C:\Windows\System32\cmd.exe"),
    ] {
        if exe_name.eq_ignore_ascii_case(name) {
            let sys_bin = PathBuf::from(fallback);
            if is_real_unpackaged_binary(&sys_bin) {
                return Some(sys_bin);
            }
        }
    }
    None
}

#[cfg(windows)]
fn is_real_unpackaged_binary(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}
