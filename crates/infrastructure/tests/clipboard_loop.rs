//! @author kongweiguang

use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use ghostdesk_application::ports::system::{ClipboardPayload, ClipboardPort};
use ghostdesk_infrastructure::{
    CLIPBOARD_LOOP_SUPPRESSION_WINDOW, ClipboardBackend, ClipboardLoopSuppressor,
    ClipboardReadDecision, InfraError, MemoryClipboardBackend, PersistentClipboardWorkerBackend,
    SingleThreadClipboardDriver, SystemClipboardPort, canonical_clipboard_digest,
    decode_png_to_rgba, encode_rgba_to_png, normalize_clipboard_line_endings,
};

type TestResult = Result<(), Box<dyn Error>>;

fn sample_png(rgba_pixel: [u8; 4]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut pixels = Vec::with_capacity(2 * 2 * 4);
    for _ in 0..4 {
        pixels.extend_from_slice(&rgba_pixel);
    }
    Ok(encode_rgba_to_png(2, 2, &pixels)?)
}

#[tokio::test]
async fn clipboard_suppresses_remote_text_echo_until_local_change() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());

    let remote_text = ClipboardPayload::Text("clipboard text from remote".to_owned());
    port.write(&remote_text).await?;
    assert_eq!(
        port.last_suppressed_digest()?,
        Some(canonical_clipboard_digest(&remote_text)?)
    );

    assert_eq!(port.read().await?, None);
    assert_eq!(port.read().await?, None);

    let local_text = ClipboardPayload::Text("new text copied by local user".to_owned());
    backend.simulate_local_copy(Some(local_text.clone()))?;
    assert_eq!(port.read().await?, Some(local_text));
    assert_eq!(port.last_suppressed_digest()?, None);
    Ok(())
}

#[tokio::test]
async fn clipboard_suppresses_remote_image_echo_across_reencode() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::with_png_reencode_simulation());
    let port = SystemClipboardPort::with_backend(backend.clone());

    let red_png = sample_png([255, 0, 0, 255])?;
    let remote_image = ClipboardPayload::ImagePng(red_png);
    port.write(&remote_image).await?;

    assert_eq!(port.read().await?, None);

    let blue_png = sample_png([0, 64, 255, 255])?;
    backend.simulate_local_copy(Some(ClipboardPayload::ImagePng(blue_png)))?;
    let read_back = port
        .read()
        .await?
        .ok_or("new local image must be read back")?;
    match read_back {
        ClipboardPayload::ImagePng(bytes) => {
            let (w, h, rgba) = decode_png_to_rgba(&bytes)?;
            assert_eq!((w, h), (2, 2));
            assert_eq!(&rgba[..4], &[0, 64, 255, 255]);
        }
        ClipboardPayload::Text(_) => return Err("expected image payload".into()),
    }
    Ok(())
}

#[tokio::test]
async fn clipboard_poll_changed_deduplicates_unchanged_local_content() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());

    let local_first = ClipboardPayload::Text("first-copy".to_owned());
    backend.simulate_local_copy(Some(local_first.clone()))?;
    assert_eq!(port.poll_changed().await?, Some(local_first));
    assert_eq!(port.poll_changed().await?, None);

    let local_second = ClipboardPayload::Text("second-copy".to_owned());
    backend.simulate_local_copy(Some(local_second.clone()))?;
    assert_eq!(port.poll_changed().await?, Some(local_second));
    Ok(())
}

#[tokio::test]
async fn clipboard_rejects_corrupt_png_payload() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend);

    let invalid = ClipboardPayload::ImagePng(b"not-a-valid-png".to_vec());
    assert!(port.write(&invalid).await.is_err());
    assert_eq!(port.last_suppressed_digest()?, None);
    Ok(())
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn clipboard_rejects_png_decompression_bomb_before_allocating() -> TestResult {
    let mut bomb = Vec::new();
    bomb.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    bomb.extend_from_slice(&13u32.to_be_bytes());
    bomb.extend_from_slice(&ihdr);
    bomb.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());

    let err = decode_png_to_rgba(&bomb)
        .err()
        .ok_or("oversized 10000x10000 PNG must be rejected before decoding")?;
    assert!(
        err.to_string().contains("size")
            || err.to_string().contains("limits")
            || err.to_string().contains("header"),
        "error should explicitly indicate size or header limits: {err}"
    );
    Ok(())
}

#[tokio::test]
async fn clipboard_concurrent_write_and_poll_never_leaks_remote_echo() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend);

    let writer_port = port.clone();
    let writer = tokio::spawn(async move {
        for idx in 0..40u32 {
            let payload = ClipboardPayload::Text(format!("remote-sync-payload-{idx}"));
            writer_port.write(&payload).await?;
        }
        Ok::<(), ghostdesk_application::AppError>(())
    });

    let reader_port = port.clone();
    let reader = tokio::spawn(async move {
        for _ in 0..80u32 {
            if let Some(leaked) = reader_port.read().await.map_err(|err| err.to_string())? {
                return Err(format!(
                    "concurrent poll erroneously read back remote write: {leaked:?}"
                ));
            }
            if let Some(leaked) = reader_port
                .poll_changed()
                .await
                .map_err(|err| err.to_string())?
            {
                return Err(format!(
                    "concurrent incremental poll erroneously read back remote write: {leaked:?}"
                ));
            }
        }
        Ok::<(), String>(())
    });

    writer.await??;
    reader.await?.map_err(std::io::Error::other)?;
    Ok(())
}

#[tokio::test]
async fn clipboard_normalizes_crlf_and_cr_to_lf_with_identical_digest() -> TestResult {
    assert_eq!(
        normalize_clipboard_line_endings("line1\r\nline2\rline3\n"),
        "line1\nline2\nline3\n"
    );

    let lf = ClipboardPayload::Text("alpha\nbeta\ngamma".to_owned());
    let crlf = ClipboardPayload::Text("alpha\r\nbeta\r\ngamma".to_owned());
    let cr = ClipboardPayload::Text("alpha\rbeta\rgamma".to_owned());
    assert_eq!(
        canonical_clipboard_digest(&lf)?,
        canonical_clipboard_digest(&crlf)?
    );
    assert_eq!(
        canonical_clipboard_digest(&lf)?,
        canonical_clipboard_digest(&cr)?
    );

    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());
    port.write(&lf).await?;
    backend.simulate_local_copy(Some(crlf))?;
    assert_eq!(port.read().await?, None);

    backend.simulate_local_copy(Some(ClipboardPayload::Text("new\r\nlocal".to_owned())))?;
    assert_eq!(
        port.read().await?,
        Some(ClipboardPayload::Text("new\nlocal".to_owned()))
    );
    Ok(())
}

#[test]
fn clipboard_suppression_window_absorbs_transient_empty_bounce_and_expires_after_1000ms()
-> TestResult {
    let mut suppressor = ClipboardLoopSuppressor::new(CLIPBOARD_LOOP_SUPPRESSION_WINDOW);
    let digest_a = canonical_clipboard_digest(&ClipboardPayload::Text("hello".to_owned()))?;
    let digest_b = canonical_clipboard_digest(&ClipboardPayload::Text("world".to_owned()))?;

    let t0 = Instant::now();
    suppressor.record_remote_write(digest_a, t0);
    assert!(suppressor.is_within_suppression_window(t0 + Duration::from_millis(500)));
    assert!(!suppressor.is_within_suppression_window(t0 + Duration::from_millis(1_000)));

    suppressor.on_empty_read(t0 + Duration::from_millis(200));
    assert_eq!(suppressor.last_suppressed_digest(), Some(digest_a));
    assert_eq!(
        suppressor.evaluate_read(digest_a, false, t0 + Duration::from_millis(400)),
        ClipboardReadDecision::SuppressRemoteEcho
    );

    suppressor.on_empty_read(t0 + Duration::from_millis(1_200));
    assert_eq!(suppressor.last_suppressed_digest(), None);
    assert_eq!(
        suppressor.evaluate_read(digest_a, false, t0 + Duration::from_millis(1_300)),
        ClipboardReadDecision::Emit
    );

    let t1 = t0 + Duration::from_millis(2_000);
    suppressor.record_remote_write(digest_a, t1);
    assert_eq!(
        suppressor.evaluate_read(digest_b, true, t1 + Duration::from_millis(50)),
        ClipboardReadDecision::Emit
    );
    assert_eq!(suppressor.last_suppressed_digest(), None);
    assert_eq!(
        suppressor.evaluate_read(digest_b, true, t1 + Duration::from_millis(100)),
        ClipboardReadDecision::SuppressUnchangedLocal
    );
    Ok(())
}

struct MockPersistentDriver {
    slot: Option<ClipboardPayload>,
    owner_thread: ThreadId,
    observed_threads: Arc<Mutex<Vec<ThreadId>>>,
    dropped: Arc<AtomicBool>,
}

impl SingleThreadClipboardDriver for MockPersistentDriver {
    fn read(&mut self) -> Result<Option<ClipboardPayload>, InfraError> {
        let current = thread::current().id();
        assert_eq!(current, self.owner_thread);
        if let Ok(mut guard) = self.observed_threads.lock() {
            guard.push(current);
        }
        Ok(self.slot.clone())
    }

    fn write(&mut self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        let current = thread::current().id();
        assert_eq!(current, self.owner_thread);
        if let Ok(mut guard) = self.observed_threads.lock() {
            guard.push(current);
        }
        self.slot = Some(payload.clone());
        Ok(())
    }
}

impl Drop for MockPersistentDriver {
    fn drop(&mut self) {
        assert_eq!(thread::current().id(), self.owner_thread);
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[test]
fn persistent_clipboard_worker_reuses_single_instance_and_drops_gracefully() -> TestResult {
    let caller_thread = thread::current().id();
    let create_count = Arc::new(AtomicUsize::new(0));
    let observed_threads = Arc::new(Mutex::new(Vec::new()));
    let dropped = Arc::new(AtomicBool::new(false));

    let factory_count = create_count.clone();
    let factory_threads = observed_threads.clone();
    let factory_dropped = dropped.clone();

    {
        let backend = PersistentClipboardWorkerBackend::from_factory(move || {
            factory_count.fetch_add(1, Ordering::SeqCst);
            Ok(MockPersistentDriver {
                slot: None,
                owner_thread: thread::current().id(),
                observed_threads: factory_threads.clone(),
                dropped: factory_dropped.clone(),
            })
        });

        assert_eq!(create_count.load(Ordering::SeqCst), 0);

        let first = ClipboardPayload::Text("stay-alive-on-x11-wayland".to_owned());
        backend.write_raw(&first)?;
        assert_eq!(backend.read_raw()?, Some(first));

        let second = ClipboardPayload::Text("second-write-same-owner".to_owned());
        backend.write_raw(&second)?;
        assert_eq!(backend.read_raw()?, Some(second));

        assert_eq!(create_count.load(Ordering::SeqCst), 1);
        assert!(!dropped.load(Ordering::SeqCst));
    }

    assert!(dropped.load(Ordering::SeqCst));

    let threads = observed_threads
        .lock()
        .map_err(|_| "threads lock poisoned")?;
    assert_eq!(threads.len(), 4);
    assert!(threads.iter().all(|&tid| tid != caller_thread));
    assert!(threads.iter().all(|&tid| tid == threads[0]));
    Ok(())
}

struct SequencedMockClipboardBackend {
    seq: AtomicU64,
    read_calls: AtomicUsize,
    slot: Mutex<Option<ClipboardPayload>>,
}

impl SequencedMockClipboardBackend {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(1),
            read_calls: AtomicUsize::new(0),
            slot: Mutex::new(None),
        }
    }

    fn set_local(&self, payload: Option<ClipboardPayload>) {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = payload;
        self.seq.fetch_add(1, Ordering::SeqCst);
    }
}

impl ClipboardBackend for SequencedMockClipboardBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.slot.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn write_raw(&self, payload: &ClipboardPayload) -> Result<(), InfraError> {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_sequence(&self) -> Option<u64> {
        Some(self.seq.load(Ordering::SeqCst))
    }
}

#[tokio::test]
async fn clipboard_poll_changed_skips_backend_read_when_os_sequence_unchanged() -> TestResult {
    let backend = Arc::new(SequencedMockClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());

    backend.set_local(Some(ClipboardPayload::Text("hello".to_owned())));
    assert_eq!(
        port.poll_changed().await?,
        Some(ClipboardPayload::Text("hello".to_owned()))
    );
    assert_eq!(backend.read_calls.load(Ordering::SeqCst), 1);

    assert_eq!(port.poll_changed().await?, None);
    assert_eq!(port.poll_changed().await?, None);
    assert_eq!(backend.read_calls.load(Ordering::SeqCst), 1);

    port.write(&ClipboardPayload::Text("from-remote".to_owned()))
        .await?;
    assert_eq!(port.poll_changed().await?, None);
    assert_eq!(backend.read_calls.load(Ordering::SeqCst), 1);

    backend.set_local(Some(ClipboardPayload::Text("local-v2".to_owned())));
    assert_eq!(
        port.poll_changed().await?,
        Some(ClipboardPayload::Text("local-v2".to_owned()))
    );
    assert_eq!(backend.read_calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn clipboard_per_session_sequence_allows_two_consumers_without_starvation_and_skips_unchanged()
-> TestResult {
    async fn poll_session(
        port: &dyn ClipboardPort,
        last_polled_seq: &mut Option<u64>,
    ) -> Result<Option<ClipboardPayload>, ghostdesk_application::AppError> {
        let seq_before = port.change_sequence();
        if seq_before.is_some() && seq_before == *last_polled_seq {
            return Ok(None);
        }
        let result = port.read().await?;
        *last_polled_seq = seq_before;
        Ok(result)
    }

    let backend = Arc::new(SequencedMockClipboardBackend::new());
    let port: Arc<dyn ClipboardPort> = Arc::new(SystemClipboardPort::with_backend(backend.clone()));
    let mut session_a_seq = None;
    let mut session_b_seq = None;

    backend.set_local(Some(ClipboardPayload::Text("shared-local-v1".to_owned())));
    assert_eq!(
        poll_session(port.as_ref(), &mut session_a_seq).await?,
        Some(ClipboardPayload::Text("shared-local-v1".to_owned()))
    );
    assert_eq!(
        poll_session(port.as_ref(), &mut session_b_seq).await?,
        Some(ClipboardPayload::Text("shared-local-v1".to_owned()))
    );
    let reads_after_first_change = backend.read_calls.load(Ordering::SeqCst);
    assert_eq!(reads_after_first_change, 2);

    for _ in 0..5 {
        assert_eq!(poll_session(port.as_ref(), &mut session_a_seq).await?, None);
        assert_eq!(poll_session(port.as_ref(), &mut session_b_seq).await?, None);
    }
    assert_eq!(
        backend.read_calls.load(Ordering::SeqCst),
        reads_after_first_change
    );

    port.write(&ClipboardPayload::Text("remote-echo-v1".to_owned()))
        .await?;
    assert_eq!(poll_session(port.as_ref(), &mut session_a_seq).await?, None);
    assert_eq!(poll_session(port.as_ref(), &mut session_b_seq).await?, None);
    let reads_after_remote_echo = backend.read_calls.load(Ordering::SeqCst);
    assert_eq!(reads_after_remote_echo, reads_after_first_change + 2);
    assert_eq!(poll_session(port.as_ref(), &mut session_a_seq).await?, None);
    assert_eq!(poll_session(port.as_ref(), &mut session_b_seq).await?, None);
    assert_eq!(
        backend.read_calls.load(Ordering::SeqCst),
        reads_after_remote_echo
    );

    backend.set_local(Some(ClipboardPayload::Text("shared-local-v2".to_owned())));
    assert_eq!(
        poll_session(port.as_ref(), &mut session_b_seq).await?,
        Some(ClipboardPayload::Text("shared-local-v2".to_owned()))
    );
    assert_eq!(
        poll_session(port.as_ref(), &mut session_a_seq).await?,
        Some(ClipboardPayload::Text("shared-local-v2".to_owned()))
    );
    assert_eq!(
        backend.read_calls.load(Ordering::SeqCst),
        reads_after_remote_echo + 2
    );
    Ok(())
}
