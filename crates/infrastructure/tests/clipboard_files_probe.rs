//! Regression tests for the Windows file clipboard: OLE error classes, mixed formats, pipe name checks, bounded JSON and the named pipe end to end.
//!
//! @author kongweiguang

use std::path::PathBuf;

use ghostdesk_infrastructure::platform::clipboard_files::{
    ClipboardFileFallback, HRESULT_CLIPBRD_E_BAD_DATA, HRESULT_CLIPBRD_E_CANT_OPEN,
    HRESULT_DV_E_DVASPECT, HRESULT_DV_E_FORMATETC, HRESULT_DV_E_LINDEX, HRESULT_DV_E_TYMED,
    HRESULT_RPC_E_CHANGED_MODE, MAX_PROBE_RESPONSE_BYTES, OleGetDataDisposition, PROBE_PIPE_PREFIX,
    classify_ole_getdata_hresult, decide_clipboard_file_fallback, encode_probe_paths_bounded,
    validate_probe_pipe_name,
};

#[test]
fn validate_probe_pipe_name_enforces_exact_prefix_and_32_hex_chars() {
    let valid_lower = format!("{PROBE_PIPE_PREFIX}0123456789abcdef0123456789abcdef");
    let valid_upper = format!("{PROBE_PIPE_PREFIX}0123456789ABCDEF0123456789ABCDEF");
    assert!(validate_probe_pipe_name(&valid_lower));
    assert!(validate_probe_pipe_name(&valid_upper));

    let rejected = [
        "",
        r"C:\temp\a.json",
        "0123456789abcdef0123456789abcdef",
        r"\\.\pipe\other-0123456789abcdef0123456789abcdef",
        r"\\.\PIPE\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdef",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcde",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdef0",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdeg",
        r"\\.\pipe\ghostdesk-vclip-probe-01234567-89ab-cdef-0123-456789abcdef",
        r"\\.\pipe\ghostdesk-vclip-probe-../0123456789abcdef0123456789abcde",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdef\extra",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdef ",
        "\\\\.\\pipe\\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdef\n",
        "\\\\.\\pipe\\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdef\r",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcde０",
        r"\\.\pipe\ghostdesk-vclip-probe-0123456789abcdef0123456789abcdeé",
        "\\\\.\\pipe\\ghostdesk-vclip-probe-0123456789abcdef0123456789abcde\0",
    ];
    for candidate in rejected {
        assert!(
            !validate_probe_pipe_name(candidate),
            "an invalid pipe name must be refused: {candidate:?}"
        );
    }
}

#[test]
fn classify_ole_getdata_hresult_distinguishes_confirmed_empty_from_retryable_errors() {
    let unsupported_codes = [
        HRESULT_DV_E_FORMATETC,
        HRESULT_DV_E_TYMED,
        HRESULT_DV_E_DVASPECT,
        HRESULT_DV_E_LINDEX,
    ];
    for code in unsupported_codes {
        assert_eq!(
            classify_ole_getdata_hresult(code, false),
            OleGetDataDisposition::EmptyConfirmed,
            "without CF_HDROP, HRESULT=0x{:08X} must count as empty",
            code as u32
        );
        assert_eq!(
            classify_ole_getdata_hresult(code, true),
            OleGetDataDisposition::RetryableError { hr_code: code },
            "HRESULT=0x{:08X} although CF_HDROP was announced must be an error that is retried",
            code as u32
        );
    }

    let always_retryable = [
        HRESULT_CLIPBRD_E_CANT_OPEN,
        HRESULT_CLIPBRD_E_BAD_DATA,
        HRESULT_RPC_E_CHANGED_MODE,
        0x8000_4005_u32 as i32,
        0x8007_0005_u32 as i32,
    ];
    for code in always_retryable {
        for hdrop_available in [false, true] {
            assert_eq!(
                classify_ole_getdata_hresult(code, hdrop_available),
                OleGetDataDisposition::RetryableError { hr_code: code },
                "HRESULT=0x{:08X} (avail={hdrop_available}) must count as a retryable error",
                code as u32
            );
        }
    }
}

#[test]
fn encode_probe_paths_bounded_keeps_valid_json_within_limit() {
    assert_eq!(
        encode_probe_paths_bounded(&[], MAX_PROBE_RESPONSE_BYTES),
        b"[]"
    );
    assert!(encode_probe_paths_bounded(&[PathBuf::from("a")], 1).is_empty());
    assert_eq!(
        encode_probe_paths_bounded(&[PathBuf::from("long-path")], 2),
        b"[]"
    );

    let normal = vec![
        PathBuf::from(r#"C:\Users\Alice\Desktop\报告 "最终版"\a\n.pdf"#),
        PathBuf::from(r"D:\Projects\ghostdesk\README.md"),
    ];
    let encoded_normal = encode_probe_paths_bounded(&normal, MAX_PROBE_RESPONSE_BYTES);
    assert_eq!(
        serde_json::from_slice::<Vec<PathBuf>>(&encoded_normal).expect("valid normal json"),
        normal
    );

    // Exact limit: one escaped JSON entry that just fits is kept, and with 1 byte less the result is the empty array `[]`.
    let escaped = vec![PathBuf::from("a\"\\中\n")];
    let exact_bytes = serde_json::to_vec(&escaped).expect("exact json").len();
    assert_eq!(
        serde_json::from_slice::<Vec<PathBuf>>(&encode_probe_paths_bounded(&escaped, exact_bytes))
            .expect("exact fit"),
        escaped
    );
    assert_eq!(encode_probe_paths_bounded(&escaped, exact_bytes - 1), b"[]");

    let long_segment = "a".repeat(220);
    let huge: Vec<PathBuf> = (0..2000)
        .map(|i| PathBuf::from(format!(r"C:\data\{long_segment}\file_{i:04}.bin")))
        .collect();
    let encoded_huge = encode_probe_paths_bounded(&huge, MAX_PROBE_RESPONSE_BYTES);
    assert!(encoded_huge.len() <= MAX_PROBE_RESPONSE_BYTES);
    let decoded: Vec<PathBuf> = serde_json::from_slice(&encoded_huge)
        .expect("must still be a valid JSON array after cutting");
    assert!(!decoded.is_empty());
    assert!(decoded.len() < huge.len());
    assert_eq!(decoded.as_slice(), &huge[..decoded.len()]);
}

#[test]
fn decide_clipboard_file_fallback_handles_mixed_and_plain_text_cases() {
    assert_eq!(
        decide_clipboard_file_fallback(true, false, true),
        ClipboardFileFallback::ProbeOrOle {
            hdrop_available: true
        }
    );
    assert_eq!(
        decide_clipboard_file_fallback(true, true, true),
        ClipboardFileFallback::ProbeOrOle {
            hdrop_available: true
        }
    );
    assert_eq!(
        decide_clipboard_file_fallback(false, true, false),
        ClipboardFileFallback::ProbeOrOle {
            hdrop_available: false
        }
    );
    assert_eq!(
        decide_clipboard_file_fallback(false, true, true),
        ClipboardFileFallback::Skip
    );
    assert_eq!(
        decide_clipboard_file_fallback(false, false, false),
        ClipboardFileFallback::Skip
    );
    assert_eq!(
        decide_clipboard_file_fallback(false, false, true),
        ClipboardFileFallback::Skip
    );
}

#[cfg(windows)]
mod win_probe_tests {
    use std::{
        fs::OpenOptions,
        io::Write,
        path::PathBuf,
        process::{Child, Command},
        thread,
        time::{Duration, Instant},
    };

    use ghostdesk_infrastructure::platform::clipboard_files::{
        MAX_PROBE_RESPONSE_BYTES, is_clipboard_probe_eligible_for_test,
        run_probe_pipe_exchange_for_test,
    };

    const ENV_PIPE: &str = "GHOSTDESK_VCLIP_TEST_PIPE";
    const ENV_SCENARIO: &str = "GHOSTDESK_VCLIP_TEST_SCENARIO";

    /// Runs the controlled pipe client by starting this test program again, so no script interpreter is needed and it takes only milliseconds.
    fn spawn_pipe_child(pipe_name: &str, scenario: &str) -> Child {
        let exe = std::env::current_exe().expect("current test exe");
        Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "win_probe_tests::probe_pipe_child_entry",
            ])
            .env(ENV_PIPE, pipe_name)
            .env(ENV_SCENARIO, scenario)
            .spawn()
            .expect("spawn pipe child")
    }

    /// Real named pipe client that the parent test controls through environment variables.
    #[test]
    #[ignore = "only started as a child process by the named pipe tests in this file"]
    fn probe_pipe_child_entry() {
        let scenario = std::env::var(ENV_SCENARIO).expect("scenario env");
        if scenario == "early_exit" {
            std::process::exit(3);
        }
        let pipe_name = std::env::var(ENV_PIPE).expect("pipe env");
        let mut pipe = OpenOptions::new()
            .write(true)
            .open(&pipe_name)
            .expect("open probe pipe");
        match scenario.as_str() {
            "chunked_ok" => {
                let paths = expected_chunked_paths();
                let payload = serde_json::to_vec(&paths).expect("serialize paths");
                assert!(payload.len() > 10 * 1024);
                for chunk in payload.chunks(1024) {
                    pipe.write_all(chunk).expect("write chunk");
                    pipe.flush().expect("flush chunk");
                    thread::sleep(Duration::from_millis(5));
                }
            }
            "nonzero_exit" => {
                let payload = br#"["C:\\ok.txt"]"#;
                pipe.write_all(payload).expect("write payload");
                pipe.flush().expect("flush payload");
                drop(pipe);
                std::process::exit(7);
            }
            "empty" => {
                drop(pipe);
            }
            "fast_ok_exit" => {
                let payload = serde_json::to_vec(&[PathBuf::from(r"C:\fast\ok.txt")])
                    .expect("serialize fast payload");
                pipe.write_all(&payload).expect("write fast payload");
                pipe.flush().expect("flush fast payload");
                drop(pipe);
                std::process::exit(0);
            }
            "invalid_json" => {
                pipe.write_all(b"{not-json").expect("write invalid json");
                pipe.flush().expect("flush invalid json");
            }
            "oversized" => {
                let big = vec![b'a'; MAX_PROBE_RESPONSE_BYTES + 1];
                let _ = pipe.write_all(&big);
                let _ = pipe.flush();
            }
            other => panic!("unknown test scenario: {other}"),
        }
    }

    fn expected_chunked_paths() -> Vec<PathBuf> {
        (0..220)
            .map(|i| {
                PathBuf::from(format!(
                    r"C:\Users\Tester\Documents\chunk_dir\item_{i:04}.dat"
                ))
            })
            .collect()
    }

    #[test]
    fn normal_process_is_not_eligible_for_user_token_probe_without_service_flag() {
        assert!(!is_clipboard_probe_eligible_for_test());
    }

    #[test]
    fn pipe_exchange_reads_chunked_valid_json() {
        let result = run_probe_pipe_exchange_for_test("", Duration::from_secs(5), |pipe| {
            Ok(spawn_pipe_child(pipe, "chunked_ok"))
        })
        .expect("chunked json should succeed");
        assert_eq!(result, expected_chunked_paths());
    }

    #[test]
    fn pipe_exchange_returns_fast_when_child_exits_before_connecting() {
        let start = Instant::now();
        let err = run_probe_pipe_exchange_for_test("", Duration::from_millis(2500), |pipe| {
            Ok(spawn_pipe_child(pipe, "early_exit"))
        })
        .expect_err("early exit child must fail");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1200),
            "an early child exit must not wait the full 2500ms, took {elapsed:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("exited before connecting to the pipe"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn pipe_exchange_rejects_nonzero_exit_code() {
        let err = run_probe_pipe_exchange_for_test("", Duration::from_secs(5), |pipe| {
            Ok(spawn_pipe_child(pipe, "nonzero_exit"))
        })
        .expect_err("nonzero exit must fail");
        assert!(err.to_string().contains("exit code 7"), "error: {err}");
    }

    #[test]
    fn pipe_exchange_rejects_empty_response() {
        let err = run_probe_pipe_exchange_for_test("", Duration::from_secs(5), |pipe| {
            Ok(spawn_pipe_child(pipe, "empty"))
        })
        .expect_err("empty response must fail");
        assert!(err.to_string().contains("returned no data"), "error: {err}");
    }

    #[test]
    fn pipe_exchange_rejects_invalid_json() {
        let err = run_probe_pipe_exchange_for_test("", Duration::from_secs(5), |pipe| {
            Ok(spawn_pipe_child(pipe, "invalid_json"))
        })
        .expect_err("invalid json must fail");
        assert!(err.to_string().contains("JSON"), "error: {err}");
    }

    #[test]
    fn pipe_exchange_reads_fast_write_and_immediate_exit() {
        let result = run_probe_pipe_exchange_for_test("", Duration::from_secs(5), |pipe| {
            Ok(spawn_pipe_child(pipe, "fast_ok_exit"))
        })
        .expect("fast write and immediate exit should succeed");
        assert_eq!(result, vec![PathBuf::from(r"C:\fast\ok.txt")]);
    }

    #[test]
    fn pipe_exchange_rejects_oversized_response() {
        let err = run_probe_pipe_exchange_for_test("", Duration::from_secs(5), |pipe| {
            Ok(spawn_pipe_child(pipe, "oversized"))
        })
        .expect_err("oversized response must fail");
        assert!(err.to_string().contains("256 KiB"), "error: {err}");
    }
}
