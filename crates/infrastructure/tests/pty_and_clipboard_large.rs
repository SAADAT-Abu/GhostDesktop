//! @author kongweiguang

use std::{
    error::Error,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ghostdesk_application::{
    AppError, TerminalScreenGrid,
    ports::terminal::{PersistentTerminalPort, TerminalOutputChunk},
};
use ghostdesk_infrastructure::{
    ClipboardChunkAssembler, ConhostHandshakeFilter, MemoryClipboardBackend, PersistentPtyManager,
    PtyReplayRingBuffer, PtyTeardownPhase, SAFE_SINGLE_FRAME_PNG_BUDGET_BYTES, SystemClipboardPort,
    Utf8ChunkAccumulator, decode_file_uri_list, encode_file_uri_list, encode_rgba_to_png,
    encode_rgba_to_png_fitting_budget, split_clipboard_image_chunks,
};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn utf8_accumulator_and_replay_ring_preserve_multibyte_boundaries() -> TestResult {
    let sample = "\x1b[38;2;0;200;120mRemote terminal persistence café🚀Héllo Wörld—UTF8 multi-byte boundary check🔥\x1b[0mEND";
    let raw = sample.as_bytes();

    for chunk_size in [1usize, 2, 3, 5, 7] {
        let mut acc = Utf8ChunkAccumulator::new();
        let mut rebuilt = Vec::new();
        let mut grid = TerminalScreenGrid::new(24, 80, 200);
        for slice in raw.chunks(chunk_size) {
            let valid = acc.push_chunk(slice);
            assert!(
                std::str::from_utf8(&valid).is_ok(),
                "chunk_size={chunk_size} emitted an incomplete UTF-8 fragment"
            );
            grid.feed_bytes(&valid);
            rebuilt.extend_from_slice(&valid);
        }
        let eof_tail = acc.flush_eof();
        grid.feed_bytes(&eof_tail);
        rebuilt.extend_from_slice(&eof_tail);
        let text = std::str::from_utf8(&rebuilt)?;
        assert_eq!(text, sample);
        assert!(!text.contains('\u{FFFD}'));
        let row0: String = grid
            .visible_row(0)
            .unwrap_or(&[])
            .iter()
            .filter(|c| !c.flags.wide_spacer)
            .map(|c| c.ch)
            .collect();
        assert!(row0.contains("Remote terminal persistence café"));
        assert!(row0.contains("Héllo Wörld"));
    }

    let mut filter = ConhostHandshakeFilter::new();
    let r0 = filter.filter_chunk(b"\x1b[?25l");
    assert_eq!(r0.clean_bytes, b"\x1b[?25l");
    assert!(!r0.need_dsr_reply && !r0.is_conhost_ready);
    let r1 = filter.filter_chunk(b"\x1b[?90");
    assert!(r1.clean_bytes.is_empty() && !r1.need_dsr_reply && !r1.is_conhost_ready);
    let r2 = filter.filter_chunk(b"01h\x1b[");
    assert!(r2.clean_bytes.is_empty() && !r2.need_dsr_reply && !r2.is_conhost_ready);
    let r3 = filter.filter_chunk(b"6n");
    assert!(r3.clean_bytes.is_empty() && r3.need_dsr_reply && r3.is_conhost_ready);
    let r4 = filter.filter_chunk("UTF8 prompt café>".as_bytes());
    assert_eq!(std::str::from_utf8(&r4.clean_bytes)?, "UTF8 prompt café>");
    assert!(!r4.need_dsr_reply && r4.is_conhost_ready);

    let mut ring = PtyReplayRingBuffer::new(64);
    for _ in 0..10 {
        ring.push(sample.as_bytes());
    }
    assert!(ring.len() <= 64);
    let snap = ring.snapshot();
    let snap_str = std::str::from_utf8(&snap)?;
    assert!(!snap_str.contains('\u{FFFD}'));
    assert!(!snap_str.starts_with("38;2;"));
    assert!(!snap_str.starts_with("[38;2;"));
    assert!(snap_str.ends_with("END"));
    Ok(())
}

#[test]
fn persistent_pty_enforces_5_cap_replays_utf8_and_tears_down_in_exact_4_steps() -> TestResult {
    let observer = Arc::new(Mutex::new(Vec::new()));
    let mgr = PersistentPtyManager::with_config_and_observer(1024 * 1024, observer.clone());

    let light_shell = if cfg!(windows) {
        Some("cmd.exe".to_owned())
    } else {
        Some("/bin/sh".to_owned())
    };
    for idx in 1..=5 {
        let shell = if idx == 1 { None } else { light_shell.clone() };
        let info = mgr.open_session(
            format!("term-{idx}"),
            format!("Terminal {idx}"),
            shell,
            24,
            80,
        )?;
        assert_eq!(info.name, format!("Terminal {idx}"));
        assert!(info.alive);
    }
    assert_eq!(mgr.list_sessions()?.len(), 5);
    let sixth = mgr.open_session(
        "term-6".to_owned(),
        "Overflow Terminal".to_owned(),
        None,
        24,
        80,
    );
    assert!(matches!(sixth, Err(AppError::InvalidState(_))));

    mgr.rename_session("term-1", "Primary Dev Terminal".to_owned())?;
    mgr.write_stdin("term-1", "echo GHOSTDESK_UTF8_CAFÉ_TERM\r\n".as_bytes())?;

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut collected = String::new();
    while Instant::now() < deadline {
        for chunk in mgr.wait_output("term-1", Duration::from_millis(200))? {
            if let TerminalOutputChunk::Stdout {
                is_replay, data, ..
            } = chunk
            {
                assert!(!is_replay);
                collected.push_str(&String::from_utf8_lossy(&data));
            }
        }
        if collected.contains("GHOSTDESK_UTF8_CAFÉ_TERM") {
            break;
        }
    }
    assert!(
        collected.contains("GHOSTDESK_UTF8_CAFÉ_TERM"),
        "PTY should echo UTF-8 marker, received: {collected}"
    );

    let (attached_info, replay) = mgr.attach_session("term-1", 30, 100)?;
    assert_eq!(attached_info.name, "Primary Dev Terminal");
    assert_eq!(attached_info.rows, 30);
    assert_eq!(attached_info.cols, 100);
    assert!(String::from_utf8_lossy(&replay).contains("GHOSTDESK_UTF8_CAFÉ_TERM"));

    mgr.write_stdin("term-2", "exit 42\r\n".as_bytes())?;
    let exit_deadline = Instant::now() + Duration::from_secs(6);
    let mut observed_exit_code = None;
    while Instant::now() < exit_deadline && observed_exit_code.is_none() {
        for chunk in mgr.wait_output("term-2", Duration::from_millis(200))? {
            if let TerminalOutputChunk::Exited { exit_code, .. } = chunk {
                observed_exit_code = Some(exit_code);
            }
        }
    }
    assert_eq!(observed_exit_code, Some(42));

    observer.lock().unwrap().clear();
    mgr.kill_session("term-1")?;
    let phases: Vec<PtyTeardownPhase> = observer
        .lock()
        .unwrap()
        .iter()
        .filter(|(sid, _)| sid == "term-1")
        .map(|(_, p)| *p)
        .collect();
    assert_eq!(
        phases,
        vec![
            PtyTeardownPhase::SetClosingFlag,
            PtyTeardownPhase::CloseStdinStream,
            PtyTeardownPhase::KillChildAndDropPty,
            PtyTeardownPhase::JoinReaderThread,
        ]
    );

    mgr.kill_all_sessions()?;
    assert!(mgr.list_sessions()?.is_empty());
    Ok(())
}

#[test]
fn clipboard_large_image_compression_chunking_and_file_list_sync() -> TestResult {
    let width = 1400u32;
    let height = 1000u32;
    let mut noisy_rgba = vec![0u8; (width * height * 4) as usize];
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for chunk in noisy_rgba.as_chunks_mut::<4>().0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk[0] = (state & 0xFF) as u8;
        chunk[1] = ((state >> 8) & 0xFF) as u8;
        chunk[2] = ((state >> 16) & 0xFF) as u8;
        chunk[3] = 255;
    }

    let raw_large_png = encode_rgba_to_png(width, height, &noisy_rgba)?;
    assert!(
        raw_large_png.len() > 4 * 1024 * 1024,
        "high-entropy raw PNG should exceed 4 MiB, got {} bytes",
        raw_large_png.len()
    );

    let fitted = encode_rgba_to_png_fitting_budget(
        width,
        height,
        &noisy_rgba,
        SAFE_SINGLE_FRAME_PNG_BUDGET_BYTES,
    )?;
    assert!(fitted.len() <= SAFE_SINGLE_FRAME_PNG_BUDGET_BYTES);

    let mut chunks = split_clipboard_image_chunks(42, &raw_large_png, 1024 * 1024)?;
    assert!(chunks.len() >= 5);
    chunks.reverse();
    let mut assembler = ClipboardChunkAssembler::new();
    let mut reassembled = None;
    for c in chunks {
        if let Some(done) = assembler.push_chunk(c)? {
            reassembled = Some(done);
        }
    }
    assert_eq!(reassembled.as_deref(), Some(raw_large_png.as_slice()));

    let mut bad_chunks = split_clipboard_image_chunks(99, b"valid-bytes-payload", 8)?;
    bad_chunks[0].data[0] ^= 0xFF;
    let mut bad_asm = ClipboardChunkAssembler::new();
    let mut got_err = false;
    for bc in bad_chunks {
        if bad_asm.push_chunk(bc).is_err() {
            got_err = true;
            break;
        }
    }
    assert!(
        got_err,
        "tampered chunk must be rejected by BLAKE3 during reassembly"
    );

    let sample_files = vec![
        PathBuf::from("C:/Users/kong/Documents/Project Report 2026.pdf"),
        PathBuf::from("D:/Share/architecture-café.png"),
    ];
    let uri_text = encode_file_uri_list(&sample_files)?;
    let decoded_files = decode_file_uri_list(&uri_text)?;
    assert_eq!(decoded_files, sample_files);

    let mem_backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(mem_backend.clone());
    port.write_files(&sample_files)?;
    assert_eq!(port.poll_changed_files()?, None);

    let local_files = vec![PathBuf::from("C:/Temp/new_archive.zip")];
    mem_backend.simulate_local_file_copy(local_files.clone())?;
    assert_eq!(port.poll_changed_files()?, Some(local_files));
    assert_eq!(port.poll_changed_files()?, None);
    Ok(())
}
