//! @author kongweiguang

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use ghostdesk_application::{
    CursorBitmap, CursorShapeUpdate,
    ports::media::{DecodedFrame, PixelFormat},
};
use gpui_kit::{RenderImage, Window};

#[derive(Default)]
pub struct CursorOverlayStore {
    shape_id: u64,
    binding_generation: u64,
    visible: bool,
    width: u16,
    height: u16,
    hotspot_x: u16,
    hotspot_y: u16,
    current: Option<(Arc<RenderImage>, Arc<AtomicBool>)>,
    current_bitmap: Option<Arc<CursorBitmap>>,
    rebuild_count: u64,
    retired: Vec<Arc<RenderImage>>,
}

impl CursorOverlayStore {
    pub fn apply_update(&mut self, update: &CursorShapeUpdate) -> Result<(), String> {
        update.validate().map_err(|err| err.to_string())?;
        if !update.visible || update.width == 0 || update.height == 0 {
            self.visible = false;
            self.width = 0;
            self.height = 0;
            self.hotspot_x = 0;
            self.hotspot_y = 0;
            self.shape_id = update.shape_id;
            self.current_bitmap = None;
            if let Some((previous, was_painted)) = self.current.take()
                && was_painted.load(Ordering::Acquire)
            {
                self.retired.push(previous);
            }
            return Ok(());
        }

        if self.visible
            && self.shape_id == update.shape_id
            && self.width == update.width
            && self.height == update.height
            && self.current.is_some()
        {
            self.hotspot_x = update.hotspot_x;
            self.hotspot_y = update.hotspot_y;
            return Ok(());
        }

        let mut bgra = update.rgba_pixels.clone();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let buffer =
            image::RgbaImage::from_raw(u32::from(update.width), u32::from(update.height), bgra)
                .ok_or_else(|| {
                    "Unable to build an image buffer from the cursor RGBA payload".to_owned()
                })?;
        let next = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        let painted_flag = Arc::new(AtomicBool::new(false));
        if let Some((previous, was_painted)) = self.current.replace((next, painted_flag))
            && was_painted.load(Ordering::Acquire)
        {
            self.retired.push(previous);
        }
        self.shape_id = update.shape_id;
        self.visible = true;
        self.width = update.width;
        self.height = update.height;
        self.hotspot_x = update.hotspot_x;
        self.hotspot_y = update.hotspot_y;
        self.current_bitmap = None;
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.visible && self.width > 0 && self.height > 0 && self.current.is_some()
    }

    pub const fn metrics(&self) -> (u16, u16, u16, u16) {
        (self.width, self.height, self.hotspot_x, self.hotspot_y)
    }

    pub const fn shape_id(&self) -> u64 {
        self.shape_id
    }

    pub fn current_bitmap(&self) -> Option<Arc<CursorBitmap>> {
        self.current_bitmap.clone()
    }

    pub const fn rebuild_count(&self) -> u64 {
        self.rebuild_count
    }

    pub fn apply_bitmap(
        &mut self,
        binding_generation: u64,
        shape_id: u64,
        bitmap: Arc<CursorBitmap>,
    ) -> Result<(), String> {
        bitmap.validate()?;
        if let Some(existing) = &self.current_bitmap
            && Arc::ptr_eq(existing, &bitmap)
            && self.current.is_some()
        {
            return Ok(());
        }
        if self.binding_generation == binding_generation
            && self.shape_id == shape_id
            && self.visible
            && self.width == bitmap.width
            && self.height == bitmap.height
            && self.hotspot_x == bitmap.hotspot_x
            && self.hotspot_y == bitmap.hotspot_y
            && self.current.is_some()
            && self
                .current_bitmap
                .as_ref()
                .is_some_and(|existing| existing.as_ref() == bitmap.as_ref())
        {
            self.current_bitmap = Some(bitmap);
            return Ok(());
        }

        let mut bgra = bitmap.rgba_pixels.clone();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let buffer =
            image::RgbaImage::from_raw(u32::from(bitmap.width), u32::from(bitmap.height), bgra)
                .ok_or_else(|| {
                    "Unable to build an image buffer from the cursor RGBA payload".to_owned()
                })?;
        let next = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        let painted_flag = Arc::new(AtomicBool::new(false));
        if let Some((previous, was_painted)) = self.current.replace((next, painted_flag))
            && was_painted.load(Ordering::Acquire)
        {
            self.retired.push(previous);
        }
        self.rebuild_count = self.rebuild_count.wrapping_add(1);
        self.binding_generation = binding_generation;
        self.shape_id = shape_id;
        self.visible = true;
        self.width = bitmap.width;
        self.height = bitmap.height;
        self.hotspot_x = bitmap.hotspot_x;
        self.hotspot_y = bitmap.hotspot_y;
        self.current_bitmap = Some(bitmap);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.visible = false;
        self.width = 0;
        self.height = 0;
        self.hotspot_x = 0;
        self.hotspot_y = 0;
        self.binding_generation = 0;
        self.current_bitmap = None;
        if let Some((previous, was_painted)) = self.current.take()
            && was_painted.load(Ordering::Acquire)
        {
            self.retired.push(previous);
        }
    }

    pub fn current_image_with_flag(&self) -> Option<(Arc<RenderImage>, Arc<AtomicBool>)> {
        if !self.visible {
            return None;
        }
        self.current
            .as_ref()
            .map(|(img, flag)| (Arc::clone(img), Arc::clone(flag)))
    }

    pub fn mark_current_painted(&self) {
        if let Some((_, flag)) = &self.current {
            flag.store(true, Ordering::Release);
        }
    }

    pub fn retired_count(&self) -> usize {
        self.retired.len()
    }

    pub fn flush_retired(&mut self, window: &mut Window) {
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    pub fn drain_all(&mut self) -> Vec<Arc<RenderImage>> {
        let mut all = std::mem::take(&mut self.retired);
        if let Some((active, was_painted)) = self.current.take()
            && was_painted.load(Ordering::Acquire)
        {
            all.push(active);
        }
        self.visible = false;
        self.current_bitmap = None;
        all
    }
}

#[derive(Default)]
pub struct VideoFrameStore {
    current: Option<(Arc<RenderImage>, Arc<AtomicBool>)>,
    retired: Vec<Arc<RenderImage>>,
    resolution: (u32, u32),
    last_frame_seq: u64,
}

impl VideoFrameStore {
    pub fn push_decoded_frame_owned(
        &mut self,
        mut frame: DecodedFrame,
    ) -> Result<Arc<RenderImage>, String> {
        let (row_bytes, stride, compact_len) = validate_bgra_frame_layout(&frame)?;
        let packed = if stride == row_bytes {
            frame.data.truncate(compact_len);
            frame.data
        } else {
            let mut buf = Vec::with_capacity(compact_len);
            for row in 0..frame.height as usize {
                let start = row * stride;
                buf.extend_from_slice(&frame.data[start..start + row_bytes]);
            }
            buf
        };
        self.install_packed_bgra(frame.width, frame.height, frame.frame_seq, packed)
    }

    pub fn push_decoded_frame(&mut self, frame: &DecodedFrame) -> Result<(), String> {
        let (row_bytes, stride, compact_len) = validate_bgra_frame_layout(frame)?;
        let packed = if stride == row_bytes {
            frame.data[..compact_len].to_vec()
        } else {
            let mut buf = Vec::with_capacity(compact_len);
            for row in 0..frame.height as usize {
                let start = row * stride;
                buf.extend_from_slice(&frame.data[start..start + row_bytes]);
            }
            buf
        };
        let _ = self.install_packed_bgra(frame.width, frame.height, frame.frame_seq, packed)?;
        Ok(())
    }

    fn install_packed_bgra(
        &mut self,
        width: u32,
        height: u32,
        frame_seq: u64,
        packed: Vec<u8>,
    ) -> Result<Arc<RenderImage>, String> {
        let buffer = image::RgbaImage::from_raw(width, height, packed)
            .ok_or_else(|| "Unable to build an image frame from the BGRA buffer".to_owned())?;
        let next = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        let painted_flag = Arc::new(AtomicBool::new(false));
        if let Some((previous, was_painted)) =
            self.current.replace((Arc::clone(&next), painted_flag))
            && was_painted.load(Ordering::Acquire)
        {
            self.retired.push(previous);
        }
        self.resolution = (width, height);
        self.last_frame_seq = frame_seq;
        Ok(next)
    }

    pub fn clear(&mut self) {
        if let Some((previous, was_painted)) = self.current.take()
            && was_painted.load(Ordering::Acquire)
        {
            self.retired.push(previous);
        }
        self.resolution = (0, 0);
        self.last_frame_seq = 0;
    }

    pub fn mark_current_painted(&self) {
        if let Some((_, flag)) = &self.current {
            flag.store(true, Ordering::Release);
        }
    }

    pub fn flush_retired(&mut self, window: &mut Window) {
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    pub fn drain_all(&mut self) -> Vec<Arc<RenderImage>> {
        let mut all = std::mem::take(&mut self.retired);
        if let Some((active, was_painted)) = self.current.take()
            && was_painted.load(Ordering::Acquire)
        {
            all.push(active);
        }
        all
    }

    pub fn current_image_with_flag(&self) -> Option<(Arc<RenderImage>, Arc<AtomicBool>)> {
        self.current
            .as_ref()
            .map(|(img, flag)| (Arc::clone(img), Arc::clone(flag)))
    }

    pub fn current_image(&self) -> Option<Arc<RenderImage>> {
        self.current.as_ref().map(|(img, _)| Arc::clone(img))
    }

    pub fn retired_count(&self) -> usize {
        self.retired.len()
    }

    pub const fn resolution(&self) -> (u32, u32) {
        self.resolution
    }

    pub const fn last_frame_seq(&self) -> u64 {
        self.last_frame_seq
    }
}

fn validate_bgra_frame_layout(frame: &DecodedFrame) -> Result<(usize, usize, usize), String> {
    if frame.pixel_format != PixelFormat::Bgra8 {
        return Err(format!(
            "The Phase 1 canvas only accepts BGRA8 pixel frames, got {:?}",
            frame.pixel_format
        ));
    }
    if frame.width == 0 || frame.height == 0 {
        return Err("The decoded frame resolution cannot be 0".to_owned());
    }
    let row_bytes = (frame.width as usize)
        .checked_mul(4)
        .ok_or_else(|| "Video frame row byte count overflowed".to_owned())?;
    let stride = (frame.stride as usize).max(row_bytes);
    let required_src = stride
        .checked_mul(frame.height as usize)
        .ok_or_else(|| "Video frame total byte count overflowed".to_owned())?;
    if frame.data.len() < required_src {
        return Err(format!(
            "Not enough BGRA frame data: expected at least {required_src} bytes, got {} bytes",
            frame.data.len()
        ));
    }
    let compact_len = row_bytes
        .checked_mul(frame.height as usize)
        .ok_or_else(|| "Compact frame byte count overflowed".to_owned())?;
    Ok((row_bytes, stride, compact_len))
}
