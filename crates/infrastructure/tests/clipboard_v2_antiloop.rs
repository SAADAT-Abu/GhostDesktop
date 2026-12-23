//! @author kongweiguang

use std::{
    error::Error,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ghostdesk_application::ports::system::{ClipboardPayload, ClipboardPort};
use ghostdesk_infrastructure::{
    CLIPBOARD_FINGERPRINT_HISTORY_TTL, CLIPBOARD_FINGERPRINT_POOL_CAPACITY,
    CLIPBOARD_LOOP_SUPPRESSION_WINDOW, CLIPBOARD_PERCEPTUAL_MATCH_WINDOW,
    CLIPBOARD_PRIVACY_MARKER_FORMATS, ClipboardBackend, ClipboardLoopSuppressor,
    ClipboardReadDecision, InfraError, MemoryClipboardBackend, PRE_PASTE_SYNC_BUDGET,
    SystemClipboardPort, canonical_clipboard_digest, clipboard_changed_since,
    clipboard_fingerprints, contains_privacy_marker, encode_rgba_to_png, is_privacy_marker_format,
    perceptual_image_hash,
};

type TestResult = Result<(), Box<dyn Error>>;

fn make_pattern_png(
    width: u32,
    height: u32,
    mut pixel_fn: impl FnMut(u32, u32) -> [u8; 4],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&pixel_fn(x, y));
        }
    }
    Ok(encode_rgba_to_png(width, height, &rgba)?)
}

#[test]
fn clipboard_ring_pool_retains_32_fingerprints_and_evicts_oldest() -> TestResult {
    assert_eq!(CLIPBOARD_FINGERPRINT_POOL_CAPACITY, 32);
    let mut suppressor = ClipboardLoopSuppressor::new(CLIPBOARD_LOOP_SUPPRESSION_WINDOW);
    let t0 = Instant::now();

    let mut digests = Vec::with_capacity(33);
    for idx in 0..33u32 {
        let payload = ClipboardPayload::Text(format!("ring-item-{idx}"));
        digests.push(canonical_clipboard_digest(&payload)?);
    }

    for (idx, digest) in digests.iter().take(32).enumerate() {
        suppressor.record_remote_write(*digest, t0 + Duration::from_millis(idx as u64 * 10));
    }
    assert_eq!(suppressor.fingerprint_pool_len(), 32);

    let check_time = t0 + Duration::from_secs(5);
    for idx in [0usize, 7, 15, 31] {
        assert_eq!(
            suppressor.evaluate_read(digests[idx], true, check_time),
            ClipboardReadDecision::SuppressRemoteEcho,
            "ring pool item {idx} must be suppressed"
        );
    }

    suppressor.record_remote_write(digests[32], t0 + Duration::from_secs(6));
    assert_eq!(suppressor.fingerprint_pool_len(), 32);
    assert_eq!(
        suppressor.evaluate_read(digests[1], true, t0 + Duration::from_secs(7)),
        ClipboardReadDecision::SuppressRemoteEcho
    );
    assert_eq!(
        suppressor.evaluate_read(digests[0], true, t0 + Duration::from_secs(7)),
        ClipboardReadDecision::Emit
    );

    assert_eq!(
        suppressor.evaluate_read(
            digests[10],
            true,
            t0 + CLIPBOARD_FINGERPRINT_HISTORY_TTL + Duration::from_secs(20)
        ),
        ClipboardReadDecision::Emit
    );
    Ok(())
}

#[tokio::test]
async fn clipboard_perceptual_hash_absorbs_colorsync_rounding_and_emits_distinct_image()
-> TestResult {
    let orig_png = make_pattern_png(128, 128, |x, y| {
        let r = if x < 64 { 160 } else { 32 };
        let g = if y < 64 { 64 } else { 192 };
        [r, g, 128, 255]
    })?;
    let colorsync_reencoded_png = make_pattern_png(128, 128, |x, y| {
        let r = if x < 64 { 163 } else { 35 };
        let g = if y < 64 { 67 } else { 195 };
        [r, g, 131, 255]
    })?;
    let distinct_png = make_pattern_png(128, 128, |_, _| [16, 232, 32, 255])?;
    let resized_same_color_png = make_pattern_png(160, 128, |x, y| {
        let r = if x < 80 { 160 } else { 32 };
        let g = if y < 64 { 64 } else { 192 };
        [r, g, 128, 255]
    })?;

    let fp_orig = clipboard_fingerprints(&ClipboardPayload::ImagePng(orig_png.clone()))?;
    let fp_drift =
        clipboard_fingerprints(&ClipboardPayload::ImagePng(colorsync_reencoded_png.clone()))?;
    let fp_distinct = clipboard_fingerprints(&ClipboardPayload::ImagePng(distinct_png.clone()))?;
    let fp_resized = clipboard_fingerprints(&ClipboardPayload::ImagePng(resized_same_color_png))?;

    assert_ne!(fp_orig.exact, fp_drift.exact);
    assert_eq!(fp_orig.perceptual, fp_drift.perceptual);
    assert_ne!(fp_orig.perceptual, fp_distinct.perceptual);
    assert_ne!(fp_orig.perceptual, fp_resized.perceptual);

    let transparent_red = [255, 0, 0, 0].repeat(4);
    let transparent_zero = [0, 0, 0, 0].repeat(4);
    assert_eq!(
        perceptual_image_hash(2, 2, &transparent_red)?,
        perceptual_image_hash(2, 2, &transparent_zero)?
    );

    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());
    port.write(&ClipboardPayload::ImagePng(orig_png)).await?;
    backend.simulate_local_copy(Some(ClipboardPayload::ImagePng(colorsync_reencoded_png)))?;
    assert_eq!(port.read().await?, None);
    assert_eq!(port.poll_changed().await?, None);

    backend.simulate_local_copy(Some(ClipboardPayload::ImagePng(distinct_png.clone())))?;
    assert_eq!(
        port.poll_changed().await?,
        Some(ClipboardPayload::ImagePng(distinct_png))
    );

    let mut suppressor = ClipboardLoopSuppressor::default();
    let t0 = Instant::now();
    suppressor.record_remote_write_set(fp_orig, t0);
    assert_eq!(
        suppressor.evaluate_read_set(
            &fp_drift,
            true,
            t0 + CLIPBOARD_PERCEPTUAL_MATCH_WINDOW + Duration::from_secs(1)
        ),
        ClipboardReadDecision::Emit
    );
    Ok(())
}

#[tokio::test]
async fn clipboard_privacy_markers_block_password_manager_leak() -> TestResult {
    for marker in CLIPBOARD_PRIVACY_MARKER_FORMATS {
        assert!(is_privacy_marker_format(marker));
        assert!(is_privacy_marker_format(&marker.to_ascii_lowercase()));
    }
    assert!(contains_privacy_marker([
        "public.utf8-plain-text",
        "org.nspasteboard.ConcealedType"
    ]));
    assert!(contains_privacy_marker([
        "CF_UNICODETEXT",
        "ExcludeClipboardContentFromMonitorProcessing"
    ]));
    assert!(contains_privacy_marker(["Clipboard Viewer Ignore"]));
    assert!(!contains_privacy_marker([
        "public.utf8-plain-text",
        "public.png"
    ]));

    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());

    backend.simulate_privacy_marker(true);
    backend.simulate_local_copy(Some(ClipboardPayload::Text(
        "SuperSecret!1Password".to_owned(),
    )))?;
    backend.simulate_local_file_copy(vec![PathBuf::from(r"C:\vault\secret.kdbx")])?;

    assert_eq!(port.read().await?, None);
    assert_eq!(port.poll_changed().await?, None);
    assert_eq!(port.poll_changed_files()?, None);

    backend.simulate_privacy_marker(false);
    let safe = ClipboardPayload::Text("ordinary-note".to_owned());
    backend.simulate_local_copy(Some(safe.clone()))?;
    assert_eq!(port.poll_changed().await?, Some(safe));
    Ok(())
}

struct DelayedSequenceBackend {
    seq: AtomicU64,
    read_calls: AtomicUsize,
    delay: Mutex<Duration>,
    slot: Mutex<Option<ClipboardPayload>>,
    privacy: AtomicBool,
}

impl DelayedSequenceBackend {
    fn new(delay: Duration) -> Self {
        Self {
            seq: AtomicU64::new(10),
            read_calls: AtomicUsize::new(0),
            delay: Mutex::new(delay),
            slot: Mutex::new(None),
            privacy: AtomicBool::new(false),
        }
    }

    fn set_local(&self, payload: ClipboardPayload, delay: Duration) {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(payload);
        *self.delay.lock().unwrap_or_else(|p| p.into_inner()) = delay;
        self.seq.fetch_add(1, Ordering::SeqCst);
    }
}

impl ClipboardBackend for DelayedSequenceBackend {
    fn read_raw(&self) -> Result<Option<ClipboardPayload>, InfraError> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        let sleep_for = *self.delay.lock().unwrap_or_else(|p| p.into_inner());
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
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

    fn is_privacy_marked(&self) -> bool {
        self.privacy.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn clipboard_sync_before_paste_survives_concurrent_poll_and_timeout() -> TestResult {
    let backend = Arc::new(DelayedSequenceBackend::new(Duration::ZERO));
    let port = SystemClipboardPort::with_backend(backend.clone());
    let before = port.change_sequence();
    let local = ClipboardPayload::Text("fresh-shared-with-background-poll".to_owned());
    backend.set_local(local.clone(), Duration::ZERO);
    assert_eq!(port.read().await?, Some(local.clone()));
    assert_eq!(
        port.sync_before_paste(before, PRE_PASTE_SYNC_BUDGET)
            .await?,
        Some(local)
    );

    let before_slow = port.change_sequence();
    let slow = ClipboardPayload::Text("slow-but-must-still-sync".to_owned());
    backend.set_local(slow.clone(), Duration::from_millis(80));
    assert_eq!(
        port.sync_before_paste(before_slow, Duration::from_millis(15))
            .await?,
        None
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(port.read().await?, Some(slow));
    Ok(())
}

#[tokio::test]
async fn clipboard_sync_before_paste_fast_path_and_micro_timeout() -> TestResult {
    assert_eq!(PRE_PASTE_SYNC_BUDGET, Duration::from_millis(80));
    assert_eq!(clipboard_changed_since(Some(5), Some(5)), Some(false));
    assert_eq!(clipboard_changed_since(Some(6), Some(5)), Some(true));
    assert_eq!(clipboard_changed_since(None, Some(5)), None);

    let backend = Arc::new(DelayedSequenceBackend::new(Duration::ZERO));
    let port = SystemClipboardPort::with_backend(backend.clone());

    let seq0 = port.change_sequence();
    assert_eq!(port.changed_since(seq0), Some(false));
    assert_eq!(
        port.sync_before_paste(seq0, PRE_PASTE_SYNC_BUDGET).await?,
        None
    );
    assert_eq!(backend.read_calls.load(Ordering::SeqCst), 0);

    let fresh = ClipboardPayload::Text("fresh-before-ctrl-v".to_owned());
    backend.set_local(fresh.clone(), Duration::from_millis(5));
    assert_eq!(port.changed_since(seq0), Some(true));
    assert_eq!(
        port.sync_before_paste(seq0, PRE_PASTE_SYNC_BUDGET).await?,
        Some(fresh)
    );

    let seq1 = port.change_sequence();
    backend.set_local(
        ClipboardPayload::Text("slow-payload".to_owned()),
        Duration::from_millis(220),
    );
    let started = Instant::now();
    let res = port
        .sync_before_paste(seq1, Duration::from_millis(30))
        .await?;
    assert_eq!(res, None);
    assert!(
        started.elapsed() < Duration::from_millis(160),
        "micro-timeout pre-paste sync should not block waiting for slow underlying read: {:?}",
        started.elapsed()
    );
    Ok(())
}

#[test]
fn clipboard_payload_budget_leaves_control_frame_margin() {
    let limit = ghostdesk_infrastructure::MAX_CLIPBOARD_PAYLOAD_BYTES;
    assert_eq!(
        limit + ghostdesk_infrastructure::CLIPBOARD_CONTROL_FRAME_OVERHEAD_BYTES,
        4 * 1024 * 1024,
        "net budget + framing margin must exactly equal 4 MiB control frame limit"
    );
    let fits = ClipboardPayload::Text("a".repeat(limit));
    let exact_frame = ClipboardPayload::Text("a".repeat(4 * 1024 * 1024));
    assert!(ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&fits));
    assert!(
        !ghostdesk_infrastructure::clipboard_payload_fits_control_frame(&exact_frame),
        "exact 4 MiB text must be rejected by pre-enqueue budget rather than breaking polling on framing"
    );
}

#[test]
fn per_consumer_file_cursor_does_not_steal_offers() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());
    let paths = vec![PathBuf::from(r"C:\Copied\report.txt")];
    backend.simulate_local_file_copy(paths.clone())?;
    backend.simulate_change_sequence(10);

    let mut desktop: Option<u64> = None;
    let mut remote_app: Option<u64> = None;
    let first = port.poll_changed_files_since(&mut desktop)?;
    let second = port.poll_changed_files_since(&mut remote_app)?;
    assert_eq!(
        first,
        Some(paths.clone()),
        "first consumer must see file offer"
    );
    assert_eq!(
        second,
        Some(paths.clone()),
        "second consumer must not miss the same copy due to a shared cursor"
    );
    assert_eq!(desktop, remote_app);
    Ok(())
}

#[test]
fn outbound_guard_invalidates_on_remote_write() {
    let guard = ghostdesk_infrastructure::ClipboardOutboundGuard::new();
    let alpha = blake3::hash(b"A");
    let initial_generation = guard.generation();
    assert!(!guard.is_duplicate(None, alpha));
    let sent = Some((initial_generation, alpha));
    assert!(
        guard.is_duplicate(sent, alpha),
        "same generation and digest may be suppressed"
    );
    guard.invalidate();
    assert!(
        !guard.is_duplicate(sent, alpha),
        "same digest must be resent after a remote overwrite"
    );
}

#[tokio::test]
async fn retired_write_token_never_overwrites_clipboard() -> TestResult {
    let backend = Arc::new(MemoryClipboardBackend::new());
    let port = SystemClipboardPort::with_backend(backend.clone());
    let token = ghostdesk_infrastructure::acquire_clipboard_write_token();
    assert!(
        port.write_fenced(&ClipboardPayload::Text("live".to_owned()), token)
            .await?
    );
    ghostdesk_infrastructure::retire_clipboard_write_token(token);
    assert!(
        !port
            .write_fenced(&ClipboardPayload::Text("late".to_owned()), token)
            .await?
    );
    assert_eq!(
        backend.read_raw()?,
        Some(ClipboardPayload::Text("live".to_owned()))
    );
    Ok(())
}
