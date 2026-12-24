//! Named pipe probe that lets a Windows `LocalSystem` service read `CF_HDROP` with the user's token (mounted by `clipboard_files_win`).
//!
//! Why:
//! - a `LocalSystem` service in session 0 often cannot read a delayed-rendering `CF_HDROP` through `OleGetClipboard()`, because sessions are isolated;
//! - after checking both service mode and the `S-1-5-18` identity, this module uses a local named pipe with a random UUID, an exclusive
//!   first instance, an exact SID and the client PID, and gets a bounded JSON file list from a short-lived child with the signed-in user's primary token.
//!
//! @author kongweiguang

use std::{
    ffi::OsString,
    io::Write,
    mem::size_of,
    os::windows::io::AsRawHandle,
    path::PathBuf,
    process::{Child, ExitCode},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    Security,
    Storage::FileSystem as Fs,
    System::{IO::*, Pipes::*, Threading::*},
};
use windows::core::PCWSTR;

use super::{
    super::{
        MAX_PROBE_RESPONSE_BYTES, PROBE_PIPE_PREFIX, encode_probe_paths_bounded,
        validate_probe_pipe_name,
    },
    OwnedHandle, current_process_user_sid,
};
use crate::{
    error::InfraError,
    platform::win_user_process::{
        InteractiveUserContext, UserLaunchErrorKind, is_interactive_user_sid,
    },
};

pub(crate) const CLIPBOARD_FILES_PROBE_ARG: &str = "--read-clipboard-files";
const PROBE_TOTAL_TIMEOUT: Duration = Duration::from_millis(2500);
const TERMINATE_REAP_TIMEOUT_MS: u32 = 500;
static SERVICE_CLIPBOARD_PROBE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Builds the common probe error. Its text must contain "clipboard probe", so `clipboard_arboard` recognizes it and does not read twice in one tick.
fn probe_err(reason: impl Into<String>) -> InfraError {
    InfraError::Clipboard {
        reason: reason.into(),
    }
}

/// Who owns the probe child's handle: production takes the raw `CreateProcessAsUserW` handle, tests hold a `Child`.
enum ProbeChild {
    Raw(u32, OwnedHandle),
    Std(Child),
}

impl ProbeChild {
    /// Returns the child's PID and a borrowed handle for waiting and reading the exit code.
    fn pid_and_handle(&self) -> (u32, HANDLE) {
        match self {
            Self::Raw(pid, process) => (*pid, process.0),
            Self::Std(child) => (child.id(), HANDLE(child.as_raw_handle())),
        }
    }
}

/// Turned on only by the Windows `GhostDeskHostService --worker`; the desktop client never calls it.
pub(crate) fn enable_windows_service_clipboard_probe() {
    SERVICE_CLIPBOARD_PROBE_ENABLED.store(true, Ordering::Release);
}

/// Checks that this process has both the service `--worker` switch and the `LocalSystem` (`S-1-5-18`) primary token.
pub(crate) fn is_eligible_for_user_token_probe() -> bool {
    SERVICE_CLIPBOARD_PROBE_ENABLED.load(Ordering::Acquire)
        && current_process_user_sid()
            .as_deref()
            .is_some_and(|sid| sid.eq_ignore_ascii_case("S-1-5-18"))
}

/// Called by the `--read-clipboard-files <pipe_name>` child that runs with the signed-in user's primary token.
///
/// Security: takes exactly 3 arguments and a pipe name with the random UUID prefix, and never writes to a file or stdout;
/// `encode_probe_paths_bounded` keeps a very long list a valid JSON array within 256 KiB, which avoids endless retries.
pub(crate) fn run_clipboard_files_probe_child() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().take(4).collect();
    if args.len() != 3 {
        return ExitCode::FAILURE;
    }
    let (Ok(flag), Ok(pipe_name)) = (args[1].clone().into_string(), args[2].clone().into_string())
    else {
        return ExitCode::FAILURE;
    };
    if flag != CLIPBOARD_FILES_PROBE_ARG || !validate_probe_pipe_name(&pipe_name) {
        return ExitCode::FAILURE;
    }
    let paths = match super::read_cf_hdrop_inner(false) {
        Ok(files) => files,
        Err(err) => {
            tracing::warn!(error = %err, "The clipboard probe child could not read CF_HDROP");
            return ExitCode::FAILURE;
        }
    };
    let json = encode_probe_paths_bounded(&paths, MAX_PROBE_RESPONSE_BYTES);
    if json.is_empty() {
        return ExitCode::FAILURE;
    }
    let Ok(mut pipe) = std::fs::OpenOptions::new().write(true).open(&pipe_name) else {
        return ExitCode::FAILURE;
    };
    if pipe.write_all(&json).is_err() || pipe.flush().is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Cancels pending overlapped I/O and waits for the kernel to drain it, so the `OVERLAPPED` and buffer on the stack are not freed too early.
unsafe fn cancel_and_drain_overlapped(pipe: HANDLE, ov: &OVERLAPPED) {
    if let Err(err) = unsafe { CancelIoEx(pipe, Some(ov)) }
        && err.code() != ERROR_NOT_FOUND.to_hresult()
    {
        tracing::warn!(hr = format_args!("0x{:08X}", err.code().0 as u32), error = %err, "CancelIoEx could not cancel the clipboard probe's pending I/O");
    }
    let mut drained = 0u32;
    if let Err(err) = unsafe { GetOverlappedResult(pipe, ov, &mut drained, true) } {
        let code = err.code();
        if code != ERROR_OPERATION_ABORTED.to_hresult() && code != ERROR_BROKEN_PIPE.to_hresult() {
            tracing::warn!(hr = format_args!("0x{:08X}", code.0 as u32), error = %err, "GetOverlappedResult failed while draining the clipboard probe's I/O");
        }
    }
}

/// Milliseconds left until the overall deadline (`0` once it has passed, otherwise at least `1ms`).
fn remaining_budget_ms(deadline: Instant) -> u32 {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        0
    } else {
        u32::try_from(rem.as_millis()).unwrap_or(u32::MAX).max(1)
    }
}

/// Terminates the probe child and waits at most 500ms for it; skips the call if it already exited, to avoid a false warning.
fn terminate_and_reap(proc_handle: HANDLE) {
    if unsafe { WaitForSingleObject(proc_handle, 0) } == WAIT_OBJECT_0 {
        return;
    }
    if let Err(err) = unsafe { TerminateProcess(proc_handle, 1) }
        && unsafe { WaitForSingleObject(proc_handle, 0) } != WAIT_OBJECT_0
    {
        tracing::warn!(hr = format_args!("0x{:08X}", err.code().0 as u32), error = %err, "TerminateProcess could not stop the clipboard probe child");
    }
    let reap = unsafe { WaitForSingleObject(proc_handle, TERMINATE_REAP_TIMEOUT_MS) };
    if reap != WAIT_OBJECT_0 {
        tracing::warn!(
            wait = format_args!("0x{:08X}", reap.0),
            "The clipboard probe child was not gone 500ms after it was terminated"
        );
    }
}

/// Starts a windowless probe child with the checked user primary token and reads `CF_HDROP` over an exclusive named pipe.
///
/// `deadline` covers everything from resolving the context to waiting for the exit. Only a certain "no interactive user" or lock screen gives an empty list;
/// other brief errors (session switch, token or environment not ready, unknown lock state) return `Err` so it is tried again.
pub(super) fn read_cf_hdrop_via_user_token_probe() -> Result<Vec<PathBuf>, InfraError> {
    let deadline = Instant::now() + PROBE_TOTAL_TIMEOUT;
    let user_ctx = match InteractiveUserContext::resolve(None, None) {
        Ok(ctx) => ctx,
        Err(e)
            if matches!(
                e.kind(),
                UserLaunchErrorKind::NoInteractiveUser | UserLaunchErrorKind::DesktopLocked
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => {
            return Err(probe_err(format!(
                "Could not resolve the interactive user's clipboard probe context (will retry): {e}"
            )));
        }
    };
    let user_sid = user_ctx.user_sid();
    if !is_interactive_user_sid(user_sid) {
        return Ok(Vec::new());
    }
    let exe_path = std::env::current_exe().map_err(|e| {
        probe_err(format!(
            "Could not get the clipboard probe program path: {e}"
        ))
    })?;
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user_sid})");
    run_probe_pipe_exchange(&sddl, deadline, |pipe_name| {
        let args = vec![CLIPBOARD_FILES_PROBE_ARG.to_owned(), pipe_name.to_owned()];
        let (pid, p, t) = user_ctx
            .launch(&exe_path, &args, None, true, false)
            .map_err(|e| {
                probe_err(format!(
                    "Could not start the signed-in user's clipboard probe: {e}"
                ))
            })?
            .into_raw_handles();
        // The main thread handle is no longer needed; `OwnedHandle` releases it at once.
        drop(OwnedHandle(HANDLE(t)));
        Ok(ProbeChild::Raw(pid, OwnedHandle(HANDLE(p))))
    })
}

/// Lets external regression tests use the production pipe, `WaitForMultipleObjects`, PID check and chunked reading.
pub(crate) fn run_probe_pipe_exchange_for_test<F>(
    sddl: &str,
    timeout: Duration,
    launcher: F,
) -> Result<Vec<PathBuf>, InfraError>
where
    F: FnOnce(&str) -> Result<Child, InfraError>,
{
    let effective = if sddl.is_empty() {
        let sid = current_process_user_sid().ok_or_else(|| {
            probe_err("Could not get this test process's SID for the clipboard probe ACL")
        })?;
        format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})")
    } else {
        sddl.to_owned()
    };
    run_probe_pipe_exchange(&effective, Instant::now() + timeout, |p| {
        launcher(p).map(ProbeChild::Std)
    })
}

/// Creates an exclusive first-instance named pipe with an explicit SDDL (refuses remote clients and handle inheritance).
fn create_exclusive_probe_pipe(sddl: &str, pipe_name: &str) -> Result<OwnedHandle, InfraError> {
    use Security::Authorization::*;
    let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd = Security::PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|e| {
        probe_err(format!(
            "Could not build the clipboard probe pipe's security descriptor: {e}"
        ))
    })?;
    let pipe_wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let sa = Security::SECURITY_ATTRIBUTES {
        nLength: size_of::<Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let pipe_handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(pipe_wide.as_ptr()),
            Fs::PIPE_ACCESS_INBOUND | Fs::FILE_FLAG_OVERLAPPED | Fs::FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            64 * 1024,
            2000,
            Some(&sa),
        )
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if pipe_handle.is_invalid() {
        return Err(probe_err(
            "Could not create the exclusive clipboard probe pipe",
        ));
    }
    Ok(OwnedHandle(pipe_handle))
}

/// Waits for both the connect event and the child's exit; if the child exits early, checks the race once without waiting and cancels.
fn wait_for_probe_connect(
    pipe: HANDLE,
    ev: HANDLE,
    proc_handle: HANDLE,
    ov: &OVERLAPPED,
    deadline: Instant,
) -> Result<(), InfraError> {
    let wait_ms = remaining_budget_ms(deadline);
    let wait = if wait_ms == 0 {
        WAIT_TIMEOUT
    } else {
        unsafe { WaitForMultipleObjects(&[ev, proc_handle], false, wait_ms) }
    };
    if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1)
        && unsafe { WaitForSingleObject(ev, 0) } != WAIT_OBJECT_0
    {
        unsafe { cancel_and_drain_overlapped(pipe, ov) };
        let mut exit_code = u32::MAX;
        let _ = unsafe { GetExitCodeProcess(proc_handle, &mut exit_code) };
        return Err(probe_err(format!(
            "The clipboard probe child exited before connecting to the pipe (exit code {exit_code})"
        )));
    }
    if wait != WAIT_OBJECT_0 && wait != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
        let msg = format!(
            "Waiting for the clipboard probe to connect timed out or failed (wait=0x{:08X})",
            wait.0
        );
        return Err(unsafe { abort_io(pipe, ov, proc_handle, msg) });
    }
    let mut ignored = 0u32;
    unsafe { GetOverlappedResult(pipe, ov, &mut ignored, false) }.map_err(|e| unsafe {
        abort_io(
            pipe,
            ov,
            proc_handle,
            format!("Could not finish the clipboard probe pipe connection: {e}"),
        )
    })
}

/// Terminates the probe child and returns the common error, so failure paths do not repeat the cleanup.
fn abort_probe(proc_handle: HANDLE, reason: impl Into<String>) -> InfraError {
    terminate_and_reap(proc_handle);
    probe_err(reason)
}

/// Terminates the child, cancels and drains pending overlapped I/O, then returns the error.
unsafe fn abort_io(pipe: HANDLE, ov: &OVERLAPPED, proc_handle: HANDLE, msg: String) -> InfraError {
    terminate_and_reap(proc_handle);
    unsafe { cancel_and_drain_overlapped(pipe, ov) };
    probe_err(msg)
}

/// Reads at most 256 KiB in chunks from the pipe with the checked PID, within the overall deadline.
fn read_probe_pipe_response(
    pipe: HANDLE,
    ev: HANDLE,
    proc_handle: HANDLE,
    deadline: Instant,
) -> Result<Vec<u8>, InfraError> {
    let (mut out, mut chunk) = (Vec::new(), [0u8; 4096]);
    loop {
        let wait_ms = remaining_budget_ms(deadline);
        if wait_ms == 0 {
            return Err(abort_probe(
                proc_handle,
                "Reading the clipboard probe response passed the overall deadline",
            ));
        }
        let _ = unsafe { ResetEvent(ev) };
        let mut ov = OVERLAPPED {
            hEvent: ev,
            ..Default::default()
        };
        let stage = match unsafe { Fs::ReadFile(pipe, Some(&mut chunk), None, Some(&mut ov)) } {
            Ok(()) => "synchronous",
            Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => break,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if unsafe { WaitForSingleObject(ev, wait_ms) } != WAIT_OBJECT_0 {
                    return Err(unsafe {
                        abort_io(
                            pipe,
                            &ov,
                            proc_handle,
                            "Reading the clipboard probe pipe timed out".into(),
                        )
                    });
                }
                "asynchronous"
            }
            Err(e) => {
                return Err(abort_probe(
                    proc_handle,
                    format!("Could not read the clipboard probe pipe: {e}"),
                ));
            }
        };
        let mut n = 0u32;
        match unsafe { GetOverlappedResult(pipe, &ov, &mut n, false) } {
            Ok(()) if n == 0 => break,
            Ok(()) => {}
            Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => break,
            Err(e) => {
                return Err(unsafe {
                    abort_io(
                        pipe,
                        &ov,
                        proc_handle,
                        format!(
                            "Could not get the {stage} result of the clipboard probe pipe: {e}"
                        ),
                    )
                });
            }
        }
        if out.len().saturating_add(n as usize) > MAX_PROBE_RESPONSE_BYTES {
            return Err(abort_probe(
                proc_handle,
                "The clipboard probe response is larger than the 256 KiB safety limit",
            ));
        }
        out.extend_from_slice(&chunk[..n as usize]);
    }
    Ok(out)
}

/// Runs the whole probe: creates the pipe, waits for the connection, checks the PID, reads in bounded chunks, checks the exit code and decodes the JSON.
fn run_probe_pipe_exchange<F: FnOnce(&str) -> Result<ProbeChild, InfraError>>(
    sddl: &str,
    deadline: Instant,
    launcher: F,
) -> Result<Vec<PathBuf>, InfraError> {
    let pipe_name = format!("{PROBE_PIPE_PREFIX}{}", uuid::Uuid::new_v4().simple());
    let pipe_guard = create_exclusive_probe_pipe(sddl, &pipe_name)?;
    let ev_guard = OwnedHandle(
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| {
            probe_err(format!(
                "Could not create the clipboard probe wait event: {e}"
            ))
        })?,
    );
    let mut ov = OVERLAPPED {
        hEvent: ev_guard.0,
        ..Default::default()
    };
    let need_wait = match unsafe { ConnectNamedPipe(pipe_guard.0, Some(&mut ov)) } {
        Ok(()) => false,
        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => false,
        Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => true,
        Err(e) => {
            return Err(probe_err(format!(
                "Could not listen on the clipboard probe pipe: {e}"
            )));
        }
    };
    let child = if remaining_budget_ms(deadline) == 0 {
        Err(probe_err(
            "The overall deadline passed before the clipboard probe child was started",
        ))
    } else {
        launcher(&pipe_name)
    }
    .inspect_err(|_| {
        if need_wait {
            unsafe { cancel_and_drain_overlapped(pipe_guard.0, &ov) };
        }
    })?;
    let (child_pid, proc_handle) = child.pid_and_handle();
    if need_wait {
        wait_for_probe_connect(pipe_guard.0, ev_guard.0, proc_handle, &ov, deadline)?;
    }
    let mut client_pid = 0u32;
    if unsafe { GetNamedPipeClientProcessId(pipe_guard.0, &mut client_pid) }.is_err()
        || client_pid != child_pid
    {
        return Err(abort_probe(
            proc_handle,
            format!(
                "The clipboard probe pipe client has the wrong PID (expected {child_pid}, got {client_pid})"
            ),
        ));
    }
    let out = read_probe_pipe_response(pipe_guard.0, ev_guard.0, proc_handle, deadline)?;
    let exit_wait_ms = remaining_budget_ms(deadline);
    if exit_wait_ms == 0
        || unsafe { WaitForSingleObject(proc_handle, exit_wait_ms) } != WAIT_OBJECT_0
    {
        return Err(abort_probe(
            proc_handle,
            "The clipboard probe child did not exit before the deadline",
        ));
    }
    let mut exit_code = u32::MAX;
    if unsafe { GetExitCodeProcess(proc_handle, &mut exit_code) }.is_err() || exit_code != 0 {
        return Err(probe_err(format!(
            "The clipboard probe child exited abnormally (exit code {exit_code})"
        )));
    }
    if out.is_empty() {
        return Err(probe_err("The clipboard probe child returned no data"));
    }
    serde_json::from_slice(&out).map_err(|e| {
        probe_err(format!(
            "Could not parse the clipboard probe's JSON response: {e}"
        ))
    })
}
