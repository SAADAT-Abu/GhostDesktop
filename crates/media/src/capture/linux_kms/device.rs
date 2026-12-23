//! Read-only access to the kernel's display state (DRM/KMS): active displays, their planes and the
//! framebuffers on them.
//!
//! Limits: exporting framebuffers needs `CAP_SYS_ADMIN`; everything else works for members of the
//! `video` group.
//!
//! @author kongweiguang

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
};

use drm::{
    ClientCapability, Device as _,
    control::{Device as _, connector, crtc, framebuffer, plane, property},
};
use ghostdesk_application::{AppError, ports::media::DisplayInfo};

use super::plan::{PlaneKind, PlaneState, sort_bottom_to_top};

/// `O_CLOEXEC`: exported buffers must not leak into child processes.
const PRIME_FLAGS: u32 = libc::O_CLOEXEC as u32;

fn media_error(action: &str, err: impl std::fmt::Display) -> AppError {
    AppError::Media(format!("Kernel display capture failed to {action}: {err}"))
}

struct CardFile(File);

impl AsFd for CardFile {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for CardFile {}
impl drm::control::Device for CardFile {}

/// An active output of a graphics card.
#[derive(Clone, Debug)]
pub struct KmsOutput {
    pub card_path: PathBuf,
    crtc: crtc::Handle,
    pub info: DisplayInfo,
}

/// A framebuffer exported as DMA-BUF file descriptors.
pub struct ExportedFramebuffer {
    pub size: (u32, u32),
    pub fourcc: u32,
    pub modifier: Option<u64>,
    pub layers: Vec<ExportedLayer>,
}

pub struct ExportedLayer {
    pub fd: OwnedFd,
    pub offset: u32,
    pub pitch: u32,
}

/// One opened graphics card.
pub struct KmsCard {
    file: CardFile,
    plane_properties: HashMap<plane::Handle, HashMap<String, property::Handle>>,
}

impl KmsCard {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|err| media_error(&format!("open {}", path.display()), err))?;
        let file = CardFile(file);
        // The first process to open an idle card becomes its master, which would keep the login
        // screen from starting. A refusal only means that somebody else already is the master.
        if let Err(err) = file.release_master_lock() {
            tracing::trace!("No display master lock to release: {err}");
        }
        file.set_client_capability(ClientCapability::UniversalPlanes, true)
            .map_err(|err| media_error("list all planes", err))?;
        file.set_client_capability(ClientCapability::Atomic, true)
            .map_err(|err| media_error("read plane positions", err))?;

        let mut plane_properties = HashMap::new();
        for handle in file
            .plane_handles()
            .map_err(|err| media_error("list planes", err))?
        {
            let values = file
                .get_properties(handle)
                .map_err(|err| media_error("read plane properties", err))?;
            let mut names = HashMap::new();
            for (property, _) in values.iter() {
                let info = file
                    .get_property(*property)
                    .map_err(|err| media_error("read a plane property", err))?;
                names.insert(info.name().to_string_lossy().into_owned(), *property);
            }
            plane_properties.insert(handle, names);
        }
        Ok(Self {
            file,
            plane_properties,
        })
    }

    /// Lists the outputs that currently show a picture.
    fn active_outputs(&self, card_path: &Path) -> Result<Vec<KmsOutput>, AppError> {
        let resources = self
            .file
            .resource_handles()
            .map_err(|err| media_error("list displays", err))?;
        let mut names: HashMap<crtc::Handle, String> = HashMap::new();
        for handle in resources.connectors() {
            // `false`: use the cached state; a forced probe can make some screens flicker.
            let connector = self
                .file
                .get_connector(*handle, false)
                .map_err(|err| media_error("read a connector", err))?;
            if connector.state() != connector::State::Connected {
                continue;
            }
            let Some(encoder) = connector.current_encoder() else {
                continue;
            };
            let encoder = self
                .file
                .get_encoder(encoder)
                .map_err(|err| media_error("read an encoder", err))?;
            if let Some(crtc) = encoder.crtc() {
                names.insert(crtc, connector.to_string());
            }
        }

        let mut outputs = Vec::new();
        for handle in resources.crtcs() {
            let crtc = self
                .file
                .get_crtc(*handle)
                .map_err(|err| media_error("read a display", err))?;
            let Some(mode) = crtc.mode() else {
                continue;
            };
            if self.planes(*handle)?.is_empty() {
                continue;
            }
            let (width, height) = mode.size();
            let name = names
                .remove(handle)
                .unwrap_or_else(|| format!("Display {}", outputs.len() + 1));
            outputs.push(KmsOutput {
                card_path: card_path.to_owned(),
                crtc: *handle,
                info: DisplayInfo {
                    id: 0,
                    model_name: crate::capture::normalize_monitor_model_name(&name),
                    name,
                    width: u32::from(width),
                    height: u32::from(height),
                    refresh_hz: u16::try_from(mode.vrefresh()).unwrap_or(60).max(1),
                    x: 0,
                    y: 0,
                    is_primary: false,
                    is_virtual: false,
                    scale_percent: 100,
                    dpi_scale_percent: 100,
                },
            });
        }
        Ok(outputs)
    }

    /// Size of the active mode, or `None` when the output is switched off.
    pub fn output_size(&self, output: &KmsOutput) -> Result<Option<(u32, u32)>, AppError> {
        let crtc = self
            .file
            .get_crtc(output.crtc)
            .map_err(|err| media_error("read a display", err))?;
        Ok(crtc.mode().map(|mode| {
            let (width, height) = mode.size();
            (u32::from(width), u32::from(height))
        }))
    }

    pub fn output_planes(&self, output: &KmsOutput) -> Result<Vec<PlaneState>, AppError> {
        self.planes(output.crtc)
    }

    fn planes(&self, crtc: crtc::Handle) -> Result<Vec<PlaneState>, AppError> {
        let mut planes = Vec::new();
        for (handle, names) in &self.plane_properties {
            let info = self
                .file
                .get_plane(*handle)
                .map_err(|err| media_error("read a plane", err))?;
            let (Some(current), Some(framebuffer)) = (info.crtc(), info.framebuffer()) else {
                continue;
            };
            if current != crtc {
                continue;
            }
            let values: HashMap<property::Handle, u64> = self
                .file
                .get_properties(*handle)
                .map_err(|err| media_error("read plane properties", err))?
                .iter()
                .map(|(property, value)| (*property, *value))
                .collect();
            let value = |name: &str| names.get(name).and_then(|id| values.get(id)).copied();
            // The kernel stores signed positions sign-extended to 64 bits and sizes as u32.
            let signed = |name: &str| value(name).unwrap_or(0) as i64 as i32;
            let unsigned = |name: &str| value(name).unwrap_or(0) as u32;
            planes.push(PlaneState {
                kind: PlaneKind::from_property(value("type").unwrap_or(0)),
                plane_id: u32::from(*handle),
                framebuffer_id: u32::from(framebuffer),
                zpos: value("zpos").unwrap_or(0),
                dst: (
                    signed("CRTC_X"),
                    signed("CRTC_Y"),
                    unsigned("CRTC_W"),
                    unsigned("CRTC_H"),
                ),
                src: (
                    unsigned("SRC_X"),
                    unsigned("SRC_Y"),
                    unsigned("SRC_W"),
                    unsigned("SRC_H"),
                ),
            });
        }
        sort_bottom_to_top(&mut planes);
        Ok(planes)
    }

    /// Exports a framebuffer. Returns `None` when it was replaced since the plane was read.
    pub fn export(&self, framebuffer_id: u32) -> Result<Option<ExportedFramebuffer>, AppError> {
        let Some(handle) = drm::control::from_u32::<framebuffer::Handle>(framebuffer_id) else {
            return Ok(None);
        };
        let info = match self.file.get_planar_framebuffer(handle) {
            Ok(info) => info,
            Err(drm::control::GetPlanarFramebufferError::Io(err))
                if err.raw_os_error() == Some(libc::ENOENT) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(media_error("read a framebuffer", err)),
        };
        let buffers = info.buffers();
        if buffers[0].is_none() {
            return Err(AppError::PermissionDenied(
                "Reading the screen directly needs administrator rights (CAP_SYS_ADMIN)".to_owned(),
            ));
        }

        let mut exported = Vec::new();
        for (index, buffer) in buffers.iter().enumerate() {
            let Some(buffer) = buffer else { continue };
            exported.push(
                self.file
                    .buffer_to_prime_fd(*buffer, PRIME_FLAGS)
                    .map(|fd| ExportedLayer {
                        fd,
                        offset: info.offsets()[index],
                        pitch: info.pitches()[index],
                    }),
            );
        }
        // Reading a framebuffer opens new handles every time; several layers may share one.
        let mut handles: Vec<_> = buffers.into_iter().flatten().collect();
        handles.sort_by_key(|handle| u32::from(*handle));
        handles.dedup();
        for handle in handles {
            self.file
                .close_buffer(handle)
                .map_err(|err| media_error("release a framebuffer", err))?;
        }
        let layers = exported
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| media_error("export a framebuffer", err))?;
        Ok(Some(ExportedFramebuffer {
            size: info.size(),
            fourcc: info.pixel_format() as u32,
            modifier: info.modifier().map(u64::from),
            layers,
        }))
    }
}

/// Paths of all graphics cards, in stable order.
fn card_paths() -> Result<Vec<PathBuf>, AppError> {
    let entries = std::fs::read_dir("/dev/dri").map_err(|err| media_error("list cards", err))?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(|err| media_error("list cards", err))?.path();
        let is_card = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("card"))
            .is_some_and(|number| number.parse::<u32>().is_ok());
        if is_card {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// Lists every display that currently shows a picture, across all cards.
///
/// The kernel does not know how a desktop arranges several displays, so they are placed side by
/// side in kernel order.
pub fn enumerate_outputs() -> Result<Vec<KmsOutput>, AppError> {
    let mut outputs = Vec::new();
    let mut last_error = None;
    for path in card_paths()? {
        // Cards without display outputs (render-only, compute) refuse these requests.
        match KmsCard::open(&path).and_then(|card| card.active_outputs(&path)) {
            Ok(found) => outputs.extend(found),
            Err(err) => {
                tracing::debug!(card = %path.display(), "Skipping a graphics card: {err}");
                last_error = Some(err);
            }
        }
    }
    if outputs.is_empty()
        && let Some(err) = last_error
    {
        return Err(err);
    }
    let mut x = 0_i32;
    for (index, output) in outputs.iter_mut().enumerate() {
        output.info.id = u16::try_from(index).unwrap_or(u16::MAX);
        output.info.is_primary = index == 0;
        output.info.x = x;
        x = x.saturating_add(i32::try_from(output.info.width).unwrap_or(0));
    }
    Ok(outputs)
}
