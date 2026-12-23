//! @author kongweiguang

use std::{collections::VecDeque, sync::Mutex};

use ghostdesk_application::{
    MAX_PERSISTENT_TERMINAL_SESSIONS, TerminalOutputChunk, TerminalSessionInfo,
};
use ghostdesk_domain::{
    MAX_TERMINAL_COLS, MAX_TERMINAL_ROWS, MIN_TERMINAL_COLS, MIN_TERMINAL_ROWS,
    validate_terminal_dimensions,
};
use gpui_kit::Keystroke;

pub trait TerminalSessionBridge: Send + Sync {
    fn list_sessions(&self) -> Result<Vec<TerminalSessionInfo>, String>;

    fn open_session(
        &self,
        session_id: String,
        name: String,
        shell: Option<String>,
        rows: u16,
        cols: u16,
    ) -> Result<TerminalSessionInfo, String>;

    fn attach_session(
        &self,
        session_id: &str,
        rows: u16,
        cols: u16,
    ) -> Result<(TerminalSessionInfo, Vec<u8>), String>;

    fn rename_session(&self, session_id: &str, new_name: String) -> Result<(), String>;

    fn send_stdin(&self, session_id: &str, data: Vec<u8>) -> Result<(), String>;

    fn resize_session(&self, session_id: &str, rows: u16, cols: u16) -> Result<(), String>;

    fn kill_session(&self, session_id: &str) -> Result<(), String>;

    fn poll_events(&self) -> Vec<TerminalOutputChunk> {
        Vec::new()
    }

    fn copy_to_clipboard(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }

    fn read_clipboard_text(&self) -> Option<String> {
        None
    }
}

pub fn compute_terminal_grid_dimensions(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    cell_height_px: f32,
) -> (u16, u16) {
    if !width_px.is_finite()
        || !height_px.is_finite()
        || cell_width_px <= 1.0
        || cell_height_px <= 1.0
    {
        return (24, 80);
    }
    let usable_w = (width_px - 20.0).max(cell_width_px * f32::from(MIN_TERMINAL_COLS));
    let usable_h = (height_px - 16.0).max(cell_height_px * f32::from(MIN_TERMINAL_ROWS));
    let cols = (usable_w / cell_width_px)
        .floor()
        .clamp(f32::from(MIN_TERMINAL_COLS), f32::from(MAX_TERMINAL_COLS)) as u16;
    let rows = (usable_h / cell_height_px)
        .floor()
        .clamp(f32::from(MIN_TERMINAL_ROWS), f32::from(MAX_TERMINAL_ROWS)) as u16;
    (rows, cols)
}

pub fn encode_terminal_keystroke(keystroke: &Keystroke) -> Option<Vec<u8>> {
    let m = keystroke.modifiers;
    if m.platform {
        return None;
    }
    let key = keystroke.key.to_ascii_lowercase();

    if m.control && !m.alt {
        if key.len() == 1 {
            let b = key.as_bytes()[0];
            if b.is_ascii_lowercase() {
                return Some(vec![b - b'a' + 1]);
            }
        }
        return match key.as_str() {
            "space" | "@" => Some(vec![0x00]),
            "[" => Some(vec![0x1B]),
            "\\" => Some(vec![0x1C]),
            "]" => Some(vec![0x1D]),
            "^" => Some(vec![0x1E]),
            "_" => Some(vec![0x1F]),
            _ => None,
        };
    }

    match key.as_str() {
        "enter" | "return" | "numpadenter" => return Some(b"\r".to_vec()),
        "backspace" => return Some(vec![0x7F]),
        "tab" => {
            return Some(if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                b"\t".to_vec()
            });
        }
        "escape" | "esc" => return Some(vec![0x1B]),
        "up" | "arrowup" => return Some(b"\x1b[A".to_vec()),
        "down" | "arrowdown" => return Some(b"\x1b[B".to_vec()),
        "right" | "arrowright" => return Some(b"\x1b[C".to_vec()),
        "left" | "arrowleft" => return Some(b"\x1b[D".to_vec()),
        "home" => return Some(b"\x1b[H".to_vec()),
        "end" => return Some(b"\x1b[F".to_vec()),
        "delete" | "del" | "forwarddelete" => return Some(b"\x1b[3~".to_vec()),
        "insert" => return Some(b"\x1b[2~".to_vec()),
        "pageup" => return Some(b"\x1b[5~".to_vec()),
        "pagedown" => return Some(b"\x1b[6~".to_vec()),
        "f1" => return Some(b"\x1bOP".to_vec()),
        "f2" => return Some(b"\x1bOQ".to_vec()),
        "f3" => return Some(b"\x1bOR".to_vec()),
        "f4" => return Some(b"\x1bOS".to_vec()),
        "f5" => return Some(b"\x1b[15~".to_vec()),
        "f6" => return Some(b"\x1b[17~".to_vec()),
        "f7" => return Some(b"\x1b[18~".to_vec()),
        "f8" => return Some(b"\x1b[19~".to_vec()),
        "f9" => return Some(b"\x1b[20~".to_vec()),
        "f10" => return Some(b"\x1b[21~".to_vec()),
        "f11" => return Some(b"\x1b[23~".to_vec()),
        "f12" => return Some(b"\x1b[24~".to_vec()),
        "space" => return Some(b" ".to_vec()),
        _ => {}
    }

    if let Some(ch_str) = keystroke.key_char.as_deref()
        && !ch_str.is_empty()
    {
        if m.alt {
            let mut out = Vec::with_capacity(1 + ch_str.len());
            out.push(0x1B);
            out.extend_from_slice(ch_str.as_bytes());
            return Some(out);
        }
        return Some(ch_str.as_bytes().to_vec());
    }

    if key.len() == 1 {
        let mut ch = key.as_bytes()[0] as char;
        if m.shift && ch.is_ascii_lowercase() {
            ch = ch.to_ascii_uppercase();
        }
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        return Some(encoded.as_bytes().to_vec());
    }

    None
}

struct InMemoryTermEntry {
    info: TerminalSessionInfo,
    replay_buf: Vec<u8>,
}

struct InMemoryTermState {
    sessions: Vec<InMemoryTermEntry>,
    events: VecDeque<TerminalOutputChunk>,
    stdin_log: Vec<(String, Vec<u8>)>,
    clipboard: Option<String>,
}

pub struct InMemoryTerminalBridge {
    state: Mutex<InMemoryTermState>,
}

impl Default for InMemoryTerminalBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryTerminalBridge {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InMemoryTermState {
                sessions: Vec::new(),
                events: VecDeque::new(),
                stdin_log: Vec::new(),
                clipboard: None,
            }),
        }
    }

    pub fn inject_stdout(&self, session_id: &str, data: &[u8]) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(entry) = guard
                .sessions
                .iter_mut()
                .find(|s| s.info.session_id == session_id)
            {
                entry.replay_buf.extend_from_slice(data);
            }
            guard.events.push_back(TerminalOutputChunk::Stdout {
                session_id: session_id.to_owned(),
                is_replay: false,
                data: data.to_vec(),
            });
        }
    }

    pub fn stdin_history(&self) -> Vec<(String, Vec<u8>)> {
        self.state
            .lock()
            .map(|g| g.stdin_log.clone())
            .unwrap_or_default()
    }

    pub fn clipboard_text(&self) -> Option<String> {
        self.state.lock().ok().and_then(|g| g.clipboard.clone())
    }

    pub fn set_clipboard_text(&self, text: impl Into<String>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.clipboard = Some(text.into());
        }
    }
}

impl TerminalSessionBridge for InMemoryTerminalBridge {
    fn list_sessions(&self) -> Result<Vec<TerminalSessionInfo>, String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        Ok(guard.sessions.iter().map(|e| e.info.clone()).collect())
    }

    fn open_session(
        &self,
        session_id: String,
        name: String,
        shell: Option<String>,
        rows: u16,
        cols: u16,
    ) -> Result<TerminalSessionInfo, String> {
        validate_terminal_dimensions(rows, cols).map_err(|e| e.to_string())?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        let alive_count = guard.sessions.iter().filter(|s| s.info.alive).count();
        if alive_count >= MAX_PERSISTENT_TERMINAL_SESSIONS {
            return Err(format!(
                "The persistent terminal session limit was reached (at most {MAX_PERSISTENT_TERMINAL_SESSIONS}). Please close an idle session first"
            ));
        }
        let resolved_shell = shell.unwrap_or_else(|| "pwsh".to_owned());
        let info = TerminalSessionInfo {
            session_id: session_id.clone(),
            name,
            shell: resolved_shell.clone(),
            rows,
            cols,
            created_at_unix_secs: 1_735_500_000,
            alive: true,
        };
        info.validate().map_err(|e| e.to_string())?;
        let banner =
            format!("\x1b[32mGhostDesk Persistent PTY\x1b[0m ({resolved_shell}) ready.\r\n$ ");
        guard.sessions.push(InMemoryTermEntry {
            info: info.clone(),
            replay_buf: banner.as_bytes().to_vec(),
        });
        guard.events.push_back(TerminalOutputChunk::Stdout {
            session_id,
            is_replay: false,
            data: banner.into_bytes(),
        });
        Ok(info)
    }

    fn attach_session(
        &self,
        session_id: &str,
        rows: u16,
        cols: u16,
    ) -> Result<(TerminalSessionInfo, Vec<u8>), String> {
        validate_terminal_dimensions(rows, cols).map_err(|e| e.to_string())?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        let entry = guard
            .sessions
            .iter_mut()
            .find(|s| s.info.session_id == session_id)
            .ok_or_else(|| "Target persistent terminal session not found".to_owned())?;
        entry.info.rows = rows;
        entry.info.cols = cols;
        Ok((entry.info.clone(), entry.replay_buf.clone()))
    }

    fn rename_session(&self, session_id: &str, new_name: String) -> Result<(), String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("The terminal session name cannot be empty".to_owned());
        }
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        let entry = guard
            .sessions
            .iter_mut()
            .find(|s| s.info.session_id == session_id)
            .ok_or_else(|| "Target persistent terminal session not found".to_owned())?;
        entry.info.name = trimmed.to_owned();
        Ok(())
    }

    fn send_stdin(&self, session_id: &str, data: Vec<u8>) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        if !guard
            .sessions
            .iter()
            .any(|s| s.info.session_id == session_id && s.info.alive)
        {
            return Err("The terminal session is not ready or has exited".to_owned());
        }
        guard.stdin_log.push((session_id.to_owned(), data));
        Ok(())
    }

    fn resize_session(&self, session_id: &str, rows: u16, cols: u16) -> Result<(), String> {
        validate_terminal_dimensions(rows, cols).map_err(|e| e.to_string())?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        let entry = guard
            .sessions
            .iter_mut()
            .find(|s| s.info.session_id == session_id)
            .ok_or_else(|| "Target persistent terminal session not found".to_owned())?;
        entry.info.rows = rows;
        entry.info.cols = cols;
        Ok(())
    }

    fn kill_session(&self, session_id: &str) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        let before = guard.sessions.len();
        guard.sessions.retain(|s| s.info.session_id != session_id);
        if guard.sessions.len() == before {
            return Err("Target persistent terminal session not found".to_owned());
        }
        Ok(())
    }

    fn poll_events(&self) -> Vec<TerminalOutputChunk> {
        self.state
            .lock()
            .map(|mut g| g.events.drain(..).collect())
            .unwrap_or_default()
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Terminal state lock unavailable".to_owned())?;
        guard.clipboard = Some(text.to_owned());
        Ok(())
    }

    fn read_clipboard_text(&self) -> Option<String> {
        self.state.lock().ok().and_then(|g| g.clipboard.clone())
    }
}
