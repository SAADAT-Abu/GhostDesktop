//! Fetches icons for visible rows and keeps a same-size semantic placeholder on decode failure.
//! @author kongweiguang

use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
    sync::Arc,
};

use ghostdesk_domain::DeviceId;
use gpui_kit::{
    AnyElement, Context, Pixels, RenderImage, assets::IconName, component::Icon, div, img,
    prelude::*,
};
use image::{ImageDecoder, codecs::png::PngDecoder};

use super::MainConsoleView;
use crate::theme::ThemeTokens;

#[cfg(test)]
#[path = "../../tests/suites/quick_apps_icons.rs"]
mod tests;

#[derive(Default)]
pub(super) struct AppIcons {
    images: HashMap<(DeviceId, String), Arc<RenderImage>>,
    requested: HashSet<(DeviceId, String)>,
    busy: bool,
}

fn decode_icon(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let decoder = PngDecoder::new(Cursor::new(bytes)).ok()?;
    if decoder.dimensions() != (32, 32) {
        return None;
    }
    let mut pixels = image::DynamicImage::from_decoder(decoder)
        .ok()?
        .into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

impl MainConsoleView {
    pub(super) fn request_icons(
        &mut self,
        device: DeviceId,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if self.app_icons.busy || !self.apps_online(device) {
            return;
        }
        let paths: Vec<_> = paths
            .into_iter()
            .filter(|path| {
                let key = (device, path.clone());
                !self.app_icons.images.contains_key(&key) && self.app_icons.requested.insert(key)
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        self.app_icons.busy = true;
        let bridge = self.bridge.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    bridge.fetch_remote_app_icons(device, paths).map(|icons| {
                        icons
                            .into_iter()
                            .filter_map(|(path, png)| {
                                decode_icon(&png).map(|image| ((device, path), image))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.app_icons.busy = false;
                match result {
                    Ok(images) => {
                        for (key, image) in images {
                            if view.app_icons.images.len() >= 512
                                && let Some(old) = view.app_icons.images.keys().next().cloned()
                            {
                                view.app_icons.images.remove(&old);
                                view.app_icons.requested.remove(&old);
                            }
                            view.app_icons.images.insert(key, image);
                        }
                    }
                    Err(error) => tracing::debug!(%error, "App icon unavailable; keeping the semantic placeholder"),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl AppIcons {
    pub fn retry(&mut self, device: DeviceId) {
        self.requested.retain(|(id, _)| *id != device);
    }

    pub fn slot(
        &self,
        device: DeviceId,
        path: &str,
        name: &str,
        hint: Option<&str>,
        size: Pixels,
        theme: ThemeTokens,
    ) -> AnyElement {
        let slot = div()
            .size(size)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        if let Some(image) = self.images.get(&(device, path.to_owned())) {
            return slot
                .child(img(image.clone()).size_full())
                .into_any_element();
        }
        let probe = format!("{} {name} {path}", hint.unwrap_or_default()).to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| probe.contains(word));
        let icon = if has(&["edge", "chrome", "firefox", "safari", "browser"]) {
            IconName::Globe
        } else if has(&["code", "studio", "idea", "rustrover", "cursor"]) {
            IconName::Code
        } else if has(&["terminal", "powershell", "pwsh", "cmd", "bash", "iterm"]) {
            IconName::SquareTerminal
        } else if has(&["steam", "game", "epic"]) {
            IconName::Gamepad2
        } else if has(&[
            "wechat", "weixin", "qq", "slack", "discord", "teams", "feishu",
        ]) {
            IconName::MessageSquare
        } else if has(&["music", "spotify"]) {
            IconName::Music
        } else if has(&["obs", "vlc", "video"]) {
            IconName::Film
        } else if has(&["explorer", "finder", "folder"]) {
            IconName::Folder
        } else {
            IconName::AppWindow
        };
        slot.rounded(theme.radius_ctrl)
            .bg(theme.accent_soft)
            .child(Icon::new(icon).size(size * 0.65).text_color(theme.accent))
            .into_any_element()
    }
}
