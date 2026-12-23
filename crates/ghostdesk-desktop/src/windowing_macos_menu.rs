//! @author kongweiguang

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::App;

use super::WindowRegistry;
use crate::single_instance::SingleInstanceShutdownHandle;

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    use gpui_pre as gpui;
    use gpui_pre::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType};

    use super::WindowRegistry;
    use crate::single_instance::SingleInstanceShutdownHandle;

    gpui::actions!(
        ghostdesk_app,
        [
            QuitApp,
            CloseActiveWindow,
            MinimizeActiveWindow,
            HideApp,
            EditUndo,
            EditRedo,
            EditCut,
            EditCopy,
            EditPaste,
            EditSelectAll
        ]
    );

    pub(super) fn install(
        registry: Rc<RefCell<WindowRegistry>>,
        quitting: Rc<Cell<bool>>,
        tray_active: bool,
        single_instance_shutdown: Option<SingleInstanceShutdownHandle>,
        cx: &mut App,
    ) {
        cx.bind_keys([
            KeyBinding::new("cmd-q", QuitApp, None),
            KeyBinding::new("cmd-w", CloseActiveWindow, None),
            KeyBinding::new("cmd-m", MinimizeActiveWindow, None),
            KeyBinding::new("cmd-h", HideApp, None),
        ]);

        let quit_flag = Rc::clone(&quitting);
        let si_handle = single_instance_shutdown.clone();
        cx.on_action(move |_: &QuitApp, cx: &mut App| {
            if let Some(h) = &si_handle {
                h.begin_shutdown();
            }
            quit_flag.set(true);
            cx.quit();
        });

        let reg_close = Rc::clone(&registry);
        cx.on_action(move |_: &CloseActiveWindow, cx: &mut App| {
            let target = cx
                .active_window()
                .or_else(|| reg_close.borrow().console.as_ref().map(|(h, _)| *h))
                .or_else(|| cx.windows().into_iter().next());
            if let Some(active) = target {
                let is_console = reg_close
                    .borrow()
                    .console
                    .as_ref()
                    .is_some_and(|(h, _)| *h == active);
                let _ = active.update(cx, |_, window, _| {
                    if is_console && tray_active {
                        if !crate::win_window_ops::hide_console_window_to_tray(window) {
                            window.minimize_window();
                        }
                    } else {
                        window.remove_window();
                    }
                });
            }
        });

        let reg_min = Rc::clone(&registry);
        cx.on_action(move |_: &MinimizeActiveWindow, cx: &mut App| {
            let target = cx
                .active_window()
                .or_else(|| reg_min.borrow().console.as_ref().map(|(h, _)| *h))
                .or_else(|| cx.windows().into_iter().next());
            if let Some(active) = target {
                let _ = active.update(cx, |_, window, _| {
                    window.minimize_window();
                });
            }
        });

        cx.on_action(|_: &HideApp, cx: &mut App| {
            cx.hide();
        });

        cx.set_menus(vec![
            Menu::new("GhostDesk").items([
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide GhostDesk", HideApp),
                MenuItem::separator(),
                MenuItem::action("Quit GhostDesk", QuitApp),
            ]),
            Menu::new("Edit").items([
                MenuItem::os_action("Revoked", EditUndo, OsAction::Undo),
                MenuItem::os_action("Redo", EditRedo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", EditCut, OsAction::Cut),
                MenuItem::os_action("Copy", EditCopy, OsAction::Copy),
                MenuItem::os_action("Paste", EditPaste, OsAction::Paste),
                MenuItem::os_action("Select All", EditSelectAll, OsAction::SelectAll),
            ]),
            Menu::new("Window").items([
                MenuItem::action("Minimize", MinimizeActiveWindow),
                MenuItem::action("Close window", CloseActiveWindow),
            ]),
        ]);
    }
}

pub(super) fn install_platform_app_menus(
    registry: Rc<RefCell<WindowRegistry>>,
    quitting: Rc<Cell<bool>>,
    tray_active: bool,
    single_instance_shutdown: Option<SingleInstanceShutdownHandle>,
    cx: &mut App,
) {
    #[cfg(target_os = "macos")]
    macos::install(
        registry,
        quitting,
        tray_active,
        single_instance_shutdown,
        cx,
    );
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (
            registry,
            quitting,
            tray_active,
            single_instance_shutdown,
            cx,
        );
    }
}
