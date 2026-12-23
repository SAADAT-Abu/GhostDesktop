//! On-demand decoding for Windows Shell icons.
//! @author kongweiguang

use std::{collections::VecDeque, mem::size_of, path::Path, sync::Mutex};

use ghostdesk_application::AppError;
use image::{
    ExtendedColorType, ImageEncoder, RgbaImage,
    codecs::png::PngEncoder,
    imageops::{FilterType, resize},
};
use windows::{
    Win32::{
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
            GetDIBits, GetObjectW, HBITMAP, HDC, ReleaseDC,
        },
        UI::{
            Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW},
            WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO},
        },
    },
    core::PCWSTR,
};

const CACHE_LIMIT: usize = 256;
const PNG_LIMIT: usize = 32 * 1024;
static CACHE: Mutex<VecDeque<(String, Vec<u8>)>> = Mutex::new(VecDeque::new());

pub fn extract_app_icon_png(executable_path: &str) -> Result<Option<Vec<u8>>, AppError> {
    let path = super::validate_launch_path(executable_path)?;
    if !Path::new(path).is_absolute() || path.starts_with(['\\', '/']) || !Path::new(path).is_file()
    {
        return Ok(None);
    }
    let canonical = Path::new(path)
        .canonicalize()
        .map_err(|err| AppError::Storage(err.to_string()))?;
    let key = super::normalize_win_path(&canonical.to_string_lossy()).to_lowercase();
    {
        let mut cache = CACHE.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(index) = cache.iter().position(|(name, _)| name == &key)
            && let Some(entry) = cache.remove(index)
        {
            let bytes = entry.1.clone();
            cache.push_back(entry);
            return Ok(Some(bytes));
        }
    }
    let Some(image) = shell_image(path) else {
        return Ok(None);
    };
    let image = resize(&image, 32, 32, FilterType::Lanczos3);
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&image, 32, 32, ExtendedColorType::Rgba8)
        .map_err(|err| AppError::Internal(format!("Failed to encode the app icon: {err}")))?;
    if png.len() > PNG_LIMIT {
        return Ok(None);
    }
    let mut cache = CACHE.lock().unwrap_or_else(|err| err.into_inner());
    cache.retain(|(name, _)| name != &key);
    if cache.len() >= CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back((key, png.clone()));
    Ok(Some(png))
}

#[derive(Default)]
struct IconResources {
    icon: HICON,
    info: ICONINFO,
    dc: HDC,
}

impl Drop for IconResources {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_invalid() {
                ReleaseDC(None, self.dc);
            }
            for bitmap in [self.info.hbmMask, self.info.hbmColor] {
                if !bitmap.is_invalid() && !DeleteObject(bitmap.into()).as_bool() {
                    tracing::warn!("Failed to release the app icon bitmap");
                }
            }
            if !self.icon.is_invalid()
                && let Err(err) = DestroyIcon(self.icon)
            {
                tracing::warn!("Failed to release the app icon: {err}");
            }
        }
    }
}

fn shell_image(path: &str) -> Option<RgbaImage> {
    let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
    let mut file = SHFILEINFOW::default();
    let mut resources = IconResources::default();
    unsafe {
        if SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            Default::default(),
            Some(&mut file),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        ) == 0
        {
            return None;
        }
        resources.icon = file.hIcon;
        GetIconInfo(resources.icon, &mut resources.info).ok()?;
        resources.dc = GetDC(None);
    }
    if resources.dc.is_invalid() {
        return None;
    }
    let mut color = read_dib(resources.dc, resources.info.hbmColor)?;
    if color.pixels().all(|pixel| pixel[3] == 0) {
        let mask = read_dib(resources.dc, resources.info.hbmMask)?;
        if mask.dimensions() != color.dimensions() {
            return None;
        }
        for (pixel, alpha) in color.pixels_mut().zip(mask.pixels()) {
            pixel[3] = 255 - alpha[0];
        }
    }
    for pixel in color.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(color)
}

fn read_dib(dc: HDC, bitmap: HBITMAP) -> Option<RgbaImage> {
    let mut desc = BITMAP::default();
    if bitmap.is_invalid()
        || unsafe {
            GetObjectW(
                bitmap.into(),
                size_of::<BITMAP>() as i32,
                Some((&raw mut desc).cast()),
            )
        } == 0
    {
        return None;
    }
    let (width, height) = (desc.bmWidth, desc.bmHeight);
    if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
        return None;
    }
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut image = RgbaImage::new(width as u32, height as u32);
    let rows = unsafe {
        GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(image.as_mut_ptr().cast()),
            &mut header,
            DIB_RGB_COLORS,
        )
    };
    (rows == height).then_some(image)
}
