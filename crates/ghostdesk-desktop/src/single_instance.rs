//! @author kongweiguang

#[path = "single_instance_lock.rs"]
mod lock;

use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;
use tracing::{info, warn};

use crate::runtime::WindowCommand;
use lock::{
    OsInstanceLock, grant_foreground_activation_permission, open_private_write_file,
    try_acquire_os_lock,
};

const IPC_FILE_NAME: &str = "ghostdesk-desktop.instance.ipc";
const CMD_FOCUS_PREFIX: &str = "FOCUS ";
const REPLY_OK: &str = "OK";
const REPLY_SHUTTING_DOWN: &str = "SHUTTING_DOWN";
const MAX_IPC_LINE_BYTES: usize = 256;

pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(7);
const RETRY_INTERVAL: Duration = Duration::from_millis(50);
const SHUTDOWN_RETRY_INTERVAL: Duration = Duration::from_millis(80);
const IPC_IO_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Debug)]
pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    ActivatedExisting { primary_pid: u32 },
    AlreadyRunningUnreachable,
}

#[derive(Clone, Debug)]
pub struct SingleInstanceShutdownHandle(Arc<ListenerSharedState>);

impl SingleInstanceShutdownHandle {
    pub fn begin_shutdown(&self) {
        let mut guard = self
            .0
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = WakeupLifecycle::ShuttingDown;
    }
}

#[derive(Debug)]
pub struct SingleInstanceGuard {
    ipc_path: PathBuf,
    listen_addr: SocketAddr,
    token: String,
    state: Arc<ListenerSharedState>,
    listener_thread: Option<JoinHandle<()>>,
    _os_lock: OsInstanceLock,
}

#[derive(Debug)]
struct ListenerSharedState {
    stop: AtomicBool,
    lifecycle: Mutex<WakeupLifecycle>,
}

#[derive(Debug)]
enum WakeupLifecycle {
    Starting { pending_focus: bool },
    Ready(Sender<WindowCommand>),
    ShuttingDown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct IpcEndpointRecord {
    pid: u32,
    port: u16,
    token: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WakeupAttempt {
    Activated { primary_pid: u32 },
    PrimaryShuttingDown,
    Unavailable,
}

impl SingleInstanceGuard {
    pub fn acquire_or_activate(data_root: &Path) -> io::Result<SingleInstanceOutcome> {
        Self::acquire_or_activate_with_timeout(data_root, DEFAULT_ACQUIRE_TIMEOUT)
    }

    pub fn acquire_or_activate_with_timeout(
        data_root: &Path,
        timeout: Duration,
    ) -> io::Result<SingleInstanceOutcome> {
        fs::create_dir_all(data_root)?;
        let scope_key = instance_scope_key(data_root);
        let ipc_path = data_root.join(IPC_FILE_NAME);
        let deadline = Instant::now() + timeout;

        loop {
            if let Some(os_lock) = try_acquire_os_lock(data_root, &scope_key)? {
                return Self::start_as_primary(os_lock, ipc_path)
                    .map(SingleInstanceOutcome::Primary);
            }

            match try_wake_existing_instance(&ipc_path) {
                WakeupAttempt::Activated { primary_pid } => {
                    return Ok(SingleInstanceOutcome::ActivatedExisting { primary_pid });
                }
                WakeupAttempt::PrimaryShuttingDown => {
                    if Instant::now() >= deadline {
                        return Ok(SingleInstanceOutcome::AlreadyRunningUnreachable);
                    }
                    thread::sleep(SHUTDOWN_RETRY_INTERVAL);
                }
                WakeupAttempt::Unavailable => {
                    if Instant::now() >= deadline {
                        return Ok(SingleInstanceOutcome::AlreadyRunningUnreachable);
                    }
                    thread::sleep(RETRY_INTERVAL);
                }
            }
        }
    }

    pub fn attach_window_command_sender(&self, sender: Sender<WindowCommand>) {
        let should_focus = {
            let mut guard = self
                .state
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*guard {
                WakeupLifecycle::Starting { pending_focus } => {
                    let pending = *pending_focus;
                    *guard = WakeupLifecycle::Ready(sender.clone());
                    pending
                }
                WakeupLifecycle::Ready(_) => {
                    *guard = WakeupLifecycle::Ready(sender.clone());
                    false
                }
                WakeupLifecycle::ShuttingDown => false,
            }
        };
        if should_focus {
            let _ = sender.send(WindowCommand::FocusConsoleWindow);
        }
    }

    pub fn begin_shutdown(&self) {
        self.shutdown_handle().begin_shutdown();
    }

    pub fn shutdown_handle(&self) -> SingleInstanceShutdownHandle {
        SingleInstanceShutdownHandle(Arc::clone(&self.state))
    }

    pub fn listen_port(&self) -> u16 {
        self.listen_addr.port()
    }

    fn start_as_primary(os_lock: OsInstanceLock, ipc_path: PathBuf) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))?;
        let listen_addr = listener.local_addr()?;
        let token = generate_ipc_token()?;
        let record = IpcEndpointRecord {
            pid: std::process::id(),
            port: listen_addr.port(),
            token: token.clone(),
        };
        write_ipc_record_atomically(&ipc_path, &record)?;

        let state = Arc::new(ListenerSharedState {
            stop: AtomicBool::new(false),
            lifecycle: Mutex::new(WakeupLifecycle::Starting {
                pending_focus: false,
            }),
        });
        let thread_state = Arc::clone(&state);
        let expected_token = token.clone();
        let listener_thread = thread::Builder::new()
            .name("ghostdesk-single-instance".to_owned())
            .spawn(move || {
                run_wakeup_listener(listener, expected_token, thread_state);
            })?;

        Ok(Self {
            ipc_path,
            listen_addr,
            token,
            state,
            listener_thread: Some(listener_thread),
            _os_lock: os_lock,
        })
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.begin_shutdown();
        self.state.stop.store(true, Ordering::SeqCst);

        let _ = TcpStream::connect_timeout(&self.listen_addr, Duration::from_millis(120));
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }

        if let Some(current) = read_ipc_record(&self.ipc_path)
            && current.token == self.token
        {
            let _ = fs::remove_file(&self.ipc_path);
        }
    }
}

pub fn instance_scope_key(data_root: &Path) -> String {
    let canonical = fs::canonicalize(data_root).unwrap_or_else(|_| data_root.to_path_buf());
    let mut normalized = canonical.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(stripped) = normalized.strip_prefix(r"\\?\UNC\") {
            normalized = format!(r"\\{stripped}");
        } else if let Some(stripped) = normalized.strip_prefix(r"\\?\") {
            normalized = stripped.to_owned();
        }
        normalized = normalized.replace('/', "\\").to_ascii_lowercase();
        while normalized.len() > 3 && normalized.ends_with('\\') {
            normalized.pop();
        }
    }
    #[cfg(not(windows))]
    {
        while normalized.len() > 1 && normalized.ends_with('/') {
            normalized.pop();
        }
    }

    let hash = blake3::hash(normalized.as_bytes()).to_hex();
    hash[..16].to_owned()
}

fn generate_ipc_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| io::Error::other(format!("Failed to generate the wake-up token: {err}")))?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn write_ipc_record_atomically(ipc_path: &Path, record: &IpcEndpointRecord) -> io::Result<()> {
    let file_name = ipc_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(IPC_FILE_NAME);
    let tmp_path =
        ipc_path.with_file_name(format!("{file_name}.tmp.{}.{}", record.pid, record.port));
    let payload = format!("{} {} {}\n", record.pid, record.port, record.token);

    let mut file = open_private_write_file(&tmp_path)?;
    file.write_all(payload.as_bytes())?;
    file.flush()?;
    drop(file);

    if fs::rename(&tmp_path, ipc_path).is_err() {
        let _ = fs::remove_file(ipc_path);
        if let Err(retry_err) = fs::rename(&tmp_path, ipc_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(retry_err);
        }
    }
    Ok(())
}

fn read_ipc_record(ipc_path: &Path) -> Option<IpcEndpointRecord> {
    let raw = fs::read_to_string(ipc_path).ok()?;
    let mut parts = raw.split_whitespace();
    let pid = parts.next()?.parse::<u32>().ok()?;
    let port = parts.next()?.parse::<u16>().ok()?;
    let token = parts.next()?.to_owned();
    if pid == 0 || port == 0 || token.len() < 16 || parts.next().is_some() {
        return None;
    }
    Some(IpcEndpointRecord { pid, port, token })
}

fn run_wakeup_listener(
    listener: TcpListener,
    expected_token: String,
    state: Arc<ListenerSharedState>,
) {
    for incoming in listener.incoming() {
        if state.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = incoming else {
            if state.stop.load(Ordering::SeqCst) {
                break;
            }
            continue;
        };
        if state.stop.load(Ordering::SeqCst) {
            break;
        }

        let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));

        let Some(line) = read_bounded_line(&stream) else {
            continue;
        };
        let Some(provided_token) = line.trim().strip_prefix(CMD_FOCUS_PREFIX) else {
            continue;
        };
        if !constant_time_eq(provided_token.as_bytes(), expected_token.as_bytes()) {
            warn!("Ignoring a local single instance wake-up request with an invalid token");
            continue;
        }

        let reply = if dispatch_focus_request(&state) {
            REPLY_OK
        } else {
            REPLY_SHUTTING_DOWN
        };
        let _ = writeln!(stream, "{reply}");
        let _ = stream.flush();
    }
}

fn dispatch_focus_request(state: &ListenerSharedState) -> bool {
    let mut guard = state
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match &mut *guard {
        WakeupLifecycle::Starting { pending_focus } => {
            *pending_focus = true;
            true
        }
        WakeupLifecycle::Ready(tx) => {
            if tx.send(WindowCommand::FocusConsoleWindow).is_ok() {
                true
            } else {
                *guard = WakeupLifecycle::ShuttingDown;
                false
            }
        }
        WakeupLifecycle::ShuttingDown => false,
    }
}

fn try_wake_existing_instance(ipc_path: &Path) -> WakeupAttempt {
    let Some(record) = read_ipc_record(ipc_path) else {
        return WakeupAttempt::Unavailable;
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), record.port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, IPC_IO_TIMEOUT) else {
        return WakeupAttempt::Unavailable;
    };
    let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));

    grant_foreground_activation_permission(record.pid);

    if writeln!(stream, "{CMD_FOCUS_PREFIX}{}", record.token).is_err() || stream.flush().is_err() {
        return WakeupAttempt::Unavailable;
    }

    match read_bounded_line(&stream).as_deref().map(str::trim) {
        Some(REPLY_OK) => {
            info!(
                primary_pid = record.pid,
                "Woke the running GhostDesk main console window through the single instance local IPC"
            );
            WakeupAttempt::Activated {
                primary_pid: record.pid,
            }
        }
        Some(REPLY_SHUTTING_DOWN) => WakeupAttempt::PrimaryShuttingDown,
        _ => WakeupAttempt::Unavailable,
    }
}

fn read_bounded_line(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES as u64));
    let mut line = String::new();
    let bytes = reader.read_line(&mut line).ok()?;
    (bytes > 0).then_some(line)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
