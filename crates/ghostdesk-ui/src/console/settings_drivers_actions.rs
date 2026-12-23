//! @author kongweiguang

use std::sync::Arc;

use gpui_kit::{
    Context, Entity, Subscription, Window,
    component::{
        IndexPath,
        select::{SelectEvent, SelectState},
    },
    prelude::*,
};

use crate::console::{
    MainConsoleView, NoticeKind,
    settings_drivers::{
        DRIVER_AUTO_VALUE, DriverActionTarget, DriverBusyState, DriverSelectItem,
        build_audio_driver_select_items, build_display_driver_select_items,
    },
};

pub(crate) type DriverSelectEntity = Entity<SelectState<Vec<DriverSelectItem>>>;

pub(crate) fn init_driver_select_controls(
    snapshot: &crate::bridge::PeripheralDriverSnapshot,
    prefs: &crate::bridge::UiExtraPreferences,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) -> (DriverSelectEntity, DriverSelectEntity, Vec<Subscription>) {
    let (display_items, display_selected) = build_display_driver_select_items(
        &snapshot.virtual_display,
        prefs.preferred_virtual_display_driver.as_deref(),
    );
    let display_ix = find_item_index(&display_items, &display_selected);
    let display_select = cx.new(|cx| SelectState::new(display_items, display_ix, window, cx));

    let (audio_items, audio_selected) = build_audio_driver_select_items(
        &snapshot.virtual_audio,
        prefs.preferred_virtual_audio_driver.as_deref(),
    );
    let audio_ix = find_item_index(&audio_items, &audio_selected);
    let audio_select = cx.new(|cx| SelectState::new(audio_items, audio_ix, window, cx));

    let display_sub = cx.subscribe_in(
        &display_select,
        window,
        |view, _, event: &SelectEvent<Vec<DriverSelectItem>>, window, cx| {
            let SelectEvent::Confirm(Some(chosen)) = event else {
                return;
            };
            let next = normalize_confirmed_choice(chosen);
            if view.ui_prefs.preferred_virtual_display_driver == next {
                return;
            }
            view.driver_snapshot_generation = view.driver_snapshot_generation.wrapping_add(1);
            if view
                .commit_ui_prefs_change(|p| p.preferred_virtual_display_driver = next.clone(), cx)
            {
                view.peripheral_drivers = view.bridge.peripheral_driver_snapshot();
                sync_driver_select_states(view, window, cx);
                let msg = if next.is_none() {
                    "Virtual display driver switched to automatic selection (recommended)"
                } else {
                    "Preferred virtual display driver updated; it takes effect for new virtual displays immediately"
                };
                view.show_notice(NoticeKind::Success, msg, cx);
            } else {
                sync_driver_select_states(view, window, cx);
            }
        },
    );

    let audio_sub = cx.subscribe_in(
        &audio_select,
        window,
        |view, _, event: &SelectEvent<Vec<DriverSelectItem>>, window, cx| {
            let SelectEvent::Confirm(Some(chosen)) = event else {
                return;
            };
            let next = normalize_confirmed_choice(chosen);
            if view.ui_prefs.preferred_virtual_audio_driver == next {
                return;
            }
            view.driver_snapshot_generation = view.driver_snapshot_generation.wrapping_add(1);
            if view.commit_ui_prefs_change(|p| p.preferred_virtual_audio_driver = next.clone(), cx)
            {
                view.peripheral_drivers = view.bridge.peripheral_driver_snapshot();
                sync_driver_select_states(view, window, cx);
                let msg = if next.is_none() {
                    "Virtual microphone sound card switched to automatic selection (recommended)"
                } else {
                    "Preferred virtual microphone sound card updated; it takes effect the next time the virtual microphone is enabled"
                };
                view.show_notice(NoticeKind::Success, msg, cx);
            } else {
                sync_driver_select_states(view, window, cx);
            }
        },
    );

    (display_select, audio_select, vec![display_sub, audio_sub])
}

pub(crate) fn sync_driver_select_states(
    view: &MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    let (display_items, display_selected) = build_display_driver_select_items(
        &view.peripheral_drivers.virtual_display,
        view.ui_prefs.preferred_virtual_display_driver.as_deref(),
    );
    let display_ix = find_item_index(&display_items, &display_selected);
    view.display_driver_select.update(cx, |state, cx| {
        state.set_items(display_items, window, cx);
        state.set_selected_index(display_ix, window, cx);
    });

    let (audio_items, audio_selected) = build_audio_driver_select_items(
        &view.peripheral_drivers.virtual_audio,
        view.ui_prefs.preferred_virtual_audio_driver.as_deref(),
    );
    let audio_ix = find_item_index(&audio_items, &audio_selected);
    view.audio_driver_select.update(cx, |state, cx| {
        state.set_items(audio_items, window, cx);
        state.set_selected_index(audio_ix, window, cx);
    });
}

pub(crate) fn trigger_silent_refresh_peripheral_drivers(
    view: &mut MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.peripheral_driver_busy.is_some() || view.driver_silent_refresh_in_flight {
        return;
    }
    view.driver_silent_refresh_in_flight = true;
    let expected_gen = view.driver_snapshot_generation;
    let bridge = Arc::clone(&view.bridge);
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { bridge.refresh_peripheral_drivers() })
            .await;
        let _ = this.update_in(cx, |view, window, cx| {
            view.driver_silent_refresh_in_flight = false;
            if view.peripheral_driver_busy.is_some() {
                return;
            }
            if let Ok(snapshot) = result {
                view.peripheral_drivers = if view.driver_snapshot_generation == expected_gen {
                    snapshot
                } else {
                    view.bridge.peripheral_driver_snapshot()
                };
                sync_driver_select_states(view, window, cx);
                cx.notify();
            }
        });
    })
    .detach();
}

pub(crate) fn trigger_refresh_peripheral_drivers(
    view: &mut MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.peripheral_driver_busy.is_some() {
        return;
    }
    view.driver_snapshot_generation = view.driver_snapshot_generation.wrapping_add(1);
    view.peripheral_driver_busy = Some(DriverBusyState::new(
        DriverActionTarget::Refresh,
        "Detecting…",
    ));
    cx.notify();

    let bridge = Arc::clone(&view.bridge);
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { bridge.refresh_peripheral_drivers() })
            .await;
        let _ = this.update_in(cx, |view, window, cx| {
            view.peripheral_driver_busy = None;
            match result {
                Ok(snapshot) => {
                    view.peripheral_drivers = snapshot;
                    sync_driver_select_states(view, window, cx);
                    view.show_notice(
                        NoticeKind::Info,
                        "Virtual peripheral driver status refreshed",
                        cx,
                    );
                }
                Err(err) => {
                    view.peripheral_drivers.last_error = Some(err.clone());
                    view.show_notice(NoticeKind::Error, err, cx);
                }
            }
        });
    })
    .detach();
}

pub(crate) fn trigger_install_virtual_display_driver(
    view: &mut MainConsoleView,
    is_repair: bool,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.peripheral_driver_busy.is_some() {
        return;
    }
    view.driver_snapshot_generation = view.driver_snapshot_generation.wrapping_add(1);
    view.peripheral_driver_busy = Some(DriverBusyState::new(
        DriverActionTarget::VirtualDisplay,
        if is_repair {
            "Repairing…"
        } else {
            "Installing…"
        },
    ));
    view.peripheral_drivers.last_error = None;
    view.show_notice(
        NoticeKind::Info,
        if is_repair {
            "Repairing the virtual display driver…"
        } else {
            "Installing the virtual display driver…"
        },
        cx,
    );

    let bridge = Arc::clone(&view.bridge);
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                let outcome = bridge.install_virtual_display_driver();
                let snapshot = bridge.peripheral_driver_snapshot();
                (outcome, snapshot)
            })
            .await;
        let _ = this.update_in(cx, |view, window, cx| {
            view.peripheral_driver_busy = None;
            let (outcome, mut snapshot) = result;
            match outcome {
                Ok(msg) => {
                    snapshot.last_error = None;
                    view.peripheral_drivers = snapshot;
                    sync_driver_select_states(view, window, cx);
                    view.show_notice(NoticeKind::Success, msg, cx);
                }
                Err(err) => {
                    snapshot.last_error = Some(err.clone());
                    view.peripheral_drivers = snapshot;
                    sync_driver_select_states(view, window, cx);
                    view.show_notice(NoticeKind::Error, err, cx);
                }
            }
        });
    })
    .detach();
}

pub(crate) fn trigger_enable_steam_virtual_audio(
    view: &mut MainConsoleView,
    window: &mut Window,
    cx: &mut Context<MainConsoleView>,
) {
    if view.peripheral_driver_busy.is_some() {
        return;
    }
    view.driver_snapshot_generation = view.driver_snapshot_generation.wrapping_add(1);
    view.peripheral_driver_busy = Some(DriverBusyState::new(
        DriverActionTarget::VirtualAudio,
        "Enabling…",
    ));
    view.peripheral_drivers.last_error = None;
    view.show_notice(
        NoticeKind::Info,
        "Enabling the Steam virtual sound card…",
        cx,
    );

    let bridge = Arc::clone(&view.bridge);
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                let outcome = bridge.enable_steam_virtual_audio();
                let snapshot = bridge.peripheral_driver_snapshot();
                (outcome, snapshot)
            })
            .await;
        let _ = this.update_in(cx, |view, window, cx| {
            view.peripheral_driver_busy = None;
            let (outcome, mut snapshot) = result;
            match outcome {
                Ok(msg) => {
                    snapshot.last_error = None;
                    view.peripheral_drivers = snapshot;
                    sync_driver_select_states(view, window, cx);
                    view.show_notice(NoticeKind::Success, msg, cx);
                }
                Err(err) => {
                    snapshot.last_error = Some(err.clone());
                    view.peripheral_drivers = snapshot;
                    sync_driver_select_states(view, window, cx);
                    view.show_notice(NoticeKind::Error, err, cx);
                }
            }
        });
    })
    .detach();
}

pub(crate) fn trigger_open_driver_url(
    view: &mut MainConsoleView,
    url: String,
    success_notice: &'static str,
    cx: &mut Context<MainConsoleView>,
) {
    match view.bridge.open_external_driver_url(&url) {
        Ok(()) => {
            view.peripheral_drivers.last_error = None;
            view.show_notice(NoticeKind::Info, success_notice, cx);
        }
        Err(err) => {
            view.peripheral_drivers.last_error = Some(err.clone());
            view.show_notice(NoticeKind::Error, err, cx);
        }
    }
}

fn normalize_confirmed_choice(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(DRIVER_AUTO_VALUE) {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn find_item_index(items: &[DriverSelectItem], value: &str) -> Option<IndexPath> {
    if value.is_empty() {
        return None;
    }
    items
        .iter()
        .position(|item| item.value.eq_ignore_ascii_case(value))
        .map(|row| IndexPath::default().row(row))
}
