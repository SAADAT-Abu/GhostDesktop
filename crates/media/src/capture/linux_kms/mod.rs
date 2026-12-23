//! Kernel-level (KMS) screen capture for Linux.
//!
//! It reads what the graphics card sends to the monitor, so it needs no desktop session and works
//! at the login screen, on the lock screen and with every desktop. The price is administrator
//! rights, so only the system service uses it.
//!
//! Limits: the cursor is part of the picture because the kernel does not know its hot spot, and
//! rotated displays are shown unrotated.
//!
//! @author kongweiguang

mod device;
mod gl;
pub mod plan;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ghostdesk_application::{
    AppError,
    ports::media::{CaptureOutcome, CapturedFrame, DisplayInfo, PixelFormat, ScreenCapturer},
};
use ghostdesk_domain::CursorCaptureMode;
use tracing::{info, warn};

use self::{
    device::{KmsCard, KmsOutput, enumerate_outputs},
    gl::{DrawLayer, GlReader},
    plan::{PlaneKind, PlaneState, normalized_dst, normalized_src},
};
use crate::{frame_pool::FrameBufferPool, input::linux_uinput::wake_screen};

/// How often the display state is checked while waiting for a new picture.
const POLL_INTERVAL: Duration = Duration::from_millis(3);
/// Some programs draw into the visible framebuffer without a flip (the text console does), so the
/// pixels are compared at this interval even when the display state did not change.
const FORCED_READ_INTERVAL: Duration = Duration::from_millis(250);

/// How long a sleeping screen may take to switch on.
const WAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Lists the displays that currently show a picture.
pub fn enumerate_kms_displays() -> Result<Vec<DisplayInfo>, AppError> {
    Ok(enumerate_outputs()?
        .into_iter()
        .map(|output| output.info)
        .collect())
}

pub struct KmsScreenCapturer {
    pool: FrameBufferPool,
    output: KmsOutput,
    card: KmsCard,
    reader: GlReader,
    last_planes: Vec<PlaneState>,
    last_read: Option<Instant>,
    last_frame: Vec<u8>,
}

impl KmsScreenCapturer {
    pub fn new(display_id: Option<u16>, pool: FrameBufferPool) -> Result<Self, AppError> {
        let (output, card, reader) = open_output(display_id)?;
        info!(
            display = output.info.name,
            width = output.info.width,
            height = output.info.height,
            "The Linux kernel-level (KMS) capturer is ready"
        );
        Ok(Self {
            pool,
            output,
            card,
            reader,
            last_planes: Vec::new(),
            last_read: None,
            last_frame: Vec::new(),
        })
    }

    /// Reads the picture described by `planes`, or `None` if it was replaced meanwhile.
    fn read_planes(&mut self, planes: &[PlaneState]) -> Result<Option<Vec<u8>>, AppError> {
        let size = (self.output.info.width, self.output.info.height);
        let mut layers = Vec::with_capacity(planes.len());
        for plane in planes {
            let Some(framebuffer) = self.card.export(plane.framebuffer_id)? else {
                return Ok(None);
            };
            layers.push(DrawLayer {
                dst: normalized_dst(plane.dst, size),
                src: normalized_src(plane.src, framebuffer.size),
                framebuffer,
            });
        }
        let length = size.0 as usize * size.1 as usize * 4;
        let mut data = self.pool.acquire_sized(length).into_vec();
        self.reader.read(size, &layers, &mut data)?;
        Ok(Some(data))
    }
}

fn open_output(display_id: Option<u16>) -> Result<(KmsOutput, KmsCard, GlReader), AppError> {
    let mut outputs = enumerate_outputs()?;
    if outputs.is_empty() {
        info!("Every screen is off; waking it for the remote session");
        wake_screen(
            WAKE_TIMEOUT,
            || matches!(enumerate_outputs(), Ok(found) if !found.is_empty()),
        )?;
        outputs = enumerate_outputs()?;
    }
    if outputs.is_empty() {
        return Err(AppError::Media(
            "No display is switched on. Connect a monitor or wake the screen".to_owned(),
        ));
    }
    let index = display_id
        .and_then(|id| outputs.iter().position(|output| output.info.id == id))
        .unwrap_or(0);
    let output = outputs.swap_remove(index);
    let card = KmsCard::open(&output.card_path)?;
    let reader = GlReader::new(&output.card_path)?;
    Ok((output, card, reader))
}

impl ScreenCapturer for KmsScreenCapturer {
    fn displays(&self) -> Result<Vec<DisplayInfo>, AppError> {
        enumerate_kms_displays()
    }

    fn select_display(&mut self, display_id: u16) -> Result<(), AppError> {
        let (output, card, reader) = open_output(Some(display_id))?;
        self.output = output;
        self.card = card;
        self.reader = reader;
        self.last_planes.clear();
        self.last_read = None;
        self.last_frame.clear();
        Ok(())
    }

    fn capture_next(&mut self, timeout_ms: u32) -> Result<CaptureOutcome, AppError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            let size = (self.output.info.width, self.output.info.height);
            match self.card.output_size(&self.output)? {
                Some(current) if current != size => return Ok(CaptureOutcome::AccessLost),
                _ => {}
            }
            let planes = self.card.output_planes(&self.output)?;
            // Without a primary plane the screen is off or being reconfigured; the last picture
            // stays valid until it comes back.
            let visible = planes.iter().any(|plane| plane.kind == PlaneKind::Primary);
            let due = self
                .last_read
                .is_none_or(|last| last.elapsed() >= FORCED_READ_INTERVAL);
            if visible && (due || planes != self.last_planes) {
                match self.read_planes(&planes) {
                    Ok(Some(data)) => {
                        self.last_planes = planes;
                        self.last_read = Some(Instant::now());
                        if data != self.last_frame {
                            self.last_frame.clear();
                            self.last_frame.extend_from_slice(&data);
                            return Ok(CaptureOutcome::Frame(CapturedFrame {
                                display_id: self.output.info.id,
                                width: size.0,
                                height: size.1,
                                stride: size.0 * 4,
                                pixel_format: PixelFormat::Bgra8,
                                capture_timestamp_us: now_unix_micros(),
                                dirty_rects: Vec::new(),
                                data,
                                cursor: None,
                            }));
                        }
                        self.pool.recycle(data);
                    }
                    Ok(None) => {}
                    Err(err @ AppError::PermissionDenied(_)) => return Err(err),
                    Err(err) => {
                        warn!("Kernel-level capture failed; asking the pipeline to rebuild: {err}");
                        return Ok(CaptureOutcome::AccessLost);
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(CaptureOutcome::Unchanged);
            }
            std::thread::sleep(left.min(POLL_INTERVAL));
        }
    }

    fn backend_label(&self) -> Option<&'static str> {
        Some("KMS")
    }

    fn cursor_capture_mode(&self) -> CursorCaptureMode {
        CursorCaptureMode::Embedded
    }
}

fn now_unix_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
        })
}
