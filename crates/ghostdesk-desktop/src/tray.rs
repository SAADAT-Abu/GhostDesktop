//! @author kongweiguang

use image::{ImageFormat, imageops::FilterType};
use tracing::warn;
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};
#[cfg(not(target_os = "macos"))]
use tray_icon::{MouseButton, MouseButtonState};

const TRAY_MENU_SHOW_ID: &str = "ghostdesk.tray.show";
const TRAY_MENU_QUIT_ID: &str = "ghostdesk.tray.quit";

pub const BRAND_TRAY_ICON_PNG: &[u8] = include_bytes!("../../../resources/icons/ghostdesk-256.png");

pub const TRAY_ICON_SIZE: u32 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayAction {
    ShowConsole,
    Quit,
}

pub struct DesktopTray {
    _tray: TrayIcon,
    show_id: MenuId,
    quit_id: MenuId,
}

impl DesktopTray {
    pub fn try_create() -> Option<Self> {
        let icon = match build_brand_tray_icon() {
            Ok(icon) => icon,
            Err(err) => {
                warn!("Failed to build the system tray icon; degraded to no-tray mode: {err}");
                return None;
            }
        };

        let menu = Menu::new();
        let show_item = MenuItem::with_id(TRAY_MENU_SHOW_ID, "Show main console", true, None);
        let separator = PredefinedMenuItem::separator();
        let quit_item = MenuItem::with_id(TRAY_MENU_QUIT_ID, "Quit GhostDesk", true, None);
        let show_id = show_item.id().clone();
        let quit_id = quit_item.id().clone();

        if let Err(err) = menu.append_items(&[&show_item, &separator, &quit_item]) {
            warn!("Failed to assemble the system tray menu; degraded to no-tray mode: {err}");
            return None;
        }

        match TrayIconBuilder::new()
            .with_tooltip("GhostDesk remote desktop (running in background)")
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .build()
        {
            Ok(tray) => Some(Self {
                _tray: tray,
                show_id,
                quit_id,
            }),
            Err(err) => {
                warn!(
                    "Failed to initialize the system tray (possibly no desktop or no StatusNotifier environment); continuing in degraded mode: {err}"
                );
                None
            }
        }
    }

    pub fn poll_action(&self) -> Option<TrayAction> {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.show_id {
                return Some(TrayAction::ShowConsole);
            }
            if event.id == self.quit_id {
                return Some(TrayAction::Quit);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            match event {
                TrayIconEvent::DoubleClick { .. } => return Some(TrayAction::ShowConsole),
                #[cfg(not(target_os = "macos"))]
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } => return Some(TrayAction::ShowConsole),
                _ => {}
            }
        }
        None
    }
}

pub fn decode_tray_icon_rgba(png_bytes: &[u8], target_size: u32) -> Result<Vec<u8>, String> {
    if target_size == 0 {
        return Err("The tray icon target size must be greater than 0".to_owned());
    }
    let decoded = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .map_err(|err| format!("Failed to decode the brand PNG tray icon: {err}"))?;
    let resized = decoded.resize_exact(target_size, target_size, FilterType::Lanczos3);
    Ok(resized.into_rgba8().into_raw())
}

pub fn build_brand_tray_icon() -> Result<Icon, String> {
    match decode_tray_icon_rgba(BRAND_TRAY_ICON_PNG, TRAY_ICON_SIZE).and_then(|rgba| {
        Icon::from_rgba(rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE).map_err(|err| err.to_string())
    }) {
        Ok(icon) => Ok(icon),
        Err(err) => {
            warn!(
                "Failed to load the brand 2B high resolution PNG tray icon; fell back to the programmatic icon: {err}"
            );
            build_procedural_tray_icon()
        }
    }
}

fn build_procedural_tray_icon() -> Result<Icon, String> {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            let in_corner_cut = !(4..SIZE - 4).contains(&x) && !(4..SIZE - 4).contains(&y) && {
                let cx = if x < 4 {
                    4.0 - x as f32
                } else {
                    (x - (SIZE - 5)) as f32
                };
                let cy = if y < 4 {
                    4.0 - y as f32
                } else {
                    (y - (SIZE - 5)) as f32
                };
                cx * cx + cy * cy > 18.0
            };
            if in_corner_cut {
                continue;
            }

            let bg_r = 59u8.saturating_add(((y * 17) / SIZE) as u8);
            let bg_g = 91u8.saturating_add(((y * 19) / SIZE) as u8);
            let bg_b = 219u8.saturating_add(((y * 26) / SIZE) as u8);

            let in_n_box = (8..=23).contains(&x) && (8..=23).contains(&y);
            let on_left_bar = in_n_box && (8..=11).contains(&x);
            let on_right_bar = in_n_box && (20..=23).contains(&x);
            let on_diag = in_n_box && {
                let expected_x = 10 + ((y - 8) * 11) / 15;
                x.abs_diff(expected_x) <= 1
            };

            if on_left_bar || on_right_bar || on_diag {
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = bg_r;
                rgba[idx + 1] = bg_g;
                rgba[idx + 2] = bg_b;
                rgba[idx + 3] = 255;
            }
        }
    }

    Icon::from_rgba(rgba, SIZE, SIZE).map_err(|err| err.to_string())
}
