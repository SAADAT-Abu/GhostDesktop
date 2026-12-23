//! @author kongweiguang

use ghostdesk_application::RemotePowerAction;
use ghostdesk_domain::{DeviceId, DeviceOs};
use gpui_kit::{
    AnyElement, Context, FocusHandle, Focusable as _, FontWeight, Hsla, Pixels, SharedString,
    Window,
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
    },
    div,
    prelude::*,
    px,
};

use crate::{
    console::{
        MainConsoleView, NoticeKind, port_forward_drawer, quick_apps_manage, quick_apps_picker,
        quick_assist_lan_connect,
    },
    theme::{ThemeTokens, ui_popup::popup_surface},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConsoleModal {
    RenameDevice {
        device_id: DeviceId,
    },
    RenameLocalDevice,
    ConfirmDeleteDevice {
        device_id: DeviceId,
        device_name: String,
    },
    ConfirmPowerAction {
        device_id: DeviceId,
        device_name: String,
        action: RemotePowerAction,
    },
    QuickAppPicker {
        device_id: DeviceId,
    },
    QuickAppManager {
        device_id: DeviceId,
    },
    PortForward {
        device_id: Option<DeviceId>,
    },
    ConnectLanPeer {
        peer_name: String,
        peer_address_label: String,
        peer_os: DeviceOs,
        target_ticket: String,
    },
    ConfirmDisableHostService,
    ConfirmClearUnattendedPassword {
        fallback_to_pin_only: bool,
    },
}

pub(crate) fn is_confirm_modal(modal: &ConsoleModal) -> bool {
    matches!(
        modal,
        ConsoleModal::ConfirmDeleteDevice { .. }
            | ConsoleModal::ConfirmPowerAction { .. }
            | ConsoleModal::ConfirmDisableHostService
            | ConsoleModal::ConfirmClearUnattendedPassword { .. }
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ModalInputScope {
    None,
    QuickApps,
    Rename,
    PortForward,
    LanConnect,
}

impl ModalInputScope {
    pub(crate) const fn ime_input_labels(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::QuickApps => &[
                "quick_app_search",
                "quick_app_name_input",
                "quick_app_path_input",
            ],
            Self::Rename => &["rename_device_input"],
            Self::PortForward => &[
                "pf_rule_name_input",
                "pf_local_port_input",
                "pf_remote_host_input",
                "pf_remote_port_input",
            ],
            Self::LanConnect => &["lan_connect_credential_input"],
        }
    }
}

pub(crate) fn modal_input_scope(modal: &ConsoleModal) -> ModalInputScope {
    match modal {
        ConsoleModal::QuickAppPicker { .. } | ConsoleModal::QuickAppManager { .. } => {
            ModalInputScope::QuickApps
        }
        ConsoleModal::RenameDevice { .. } | ConsoleModal::RenameLocalDevice => {
            ModalInputScope::Rename
        }
        ConsoleModal::PortForward { .. } => ModalInputScope::PortForward,
        ConsoleModal::ConnectLanPeer { .. } => ModalInputScope::LanConnect,
        ConsoleModal::ConfirmDeleteDevice { .. }
        | ConsoleModal::ConfirmPowerAction { .. }
        | ConsoleModal::ConfirmDisableHostService
        | ConsoleModal::ConfirmClearUnattendedPassword { .. } => ModalInputScope::None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsoleModalFocusPolicy {
    kind: &'static str,
    confirm: bool,
    dialog_focus_containment: bool,
    wrapper_mounts_end_sentinel: bool,
    child_embeds_end_sentinel: bool,
    unified_tab_containment: bool,
    unified_escape_close: bool,
    ime_guarded_escape: bool,
    picker_shortcuts: bool,
    ime_guard_inputs: &'static [&'static str],
}

impl ConsoleModalFocusPolicy {
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    pub fn is_confirm(&self) -> bool {
        self.confirm
    }

    pub fn wraps_dialog_focus(&self) -> bool {
        self.dialog_focus_containment
    }

    pub fn wrapper_mounts_end_sentinel(&self) -> bool {
        self.wrapper_mounts_end_sentinel
    }

    pub fn child_embeds_end_sentinel(&self) -> bool {
        self.child_embeds_end_sentinel
    }

    pub fn mounts_end_sentinel(&self) -> bool {
        self.wrapper_mounts_end_sentinel || self.child_embeds_end_sentinel
    }

    pub fn contains_tab_focus(&self) -> bool {
        self.unified_tab_containment
    }

    pub fn closes_on_escape(&self) -> bool {
        self.unified_escape_close
    }

    pub fn guards_escape_ime(&self) -> bool {
        self.ime_guarded_escape
    }

    pub fn uses_picker_shortcuts(&self) -> bool {
        self.picker_shortcuts
    }

    pub fn ime_guard_inputs(&self) -> &'static [&'static str] {
        self.ime_guard_inputs
    }
}

fn modal_kind(modal: &ConsoleModal) -> &'static str {
    match modal {
        ConsoleModal::RenameDevice { .. } => "RenameDevice",
        ConsoleModal::RenameLocalDevice => "RenameLocalDevice",
        ConsoleModal::ConfirmDeleteDevice { .. } => "ConfirmDeleteDevice",
        ConsoleModal::ConfirmPowerAction { .. } => "ConfirmPowerAction",
        ConsoleModal::QuickAppPicker { .. } => "QuickAppPicker",
        ConsoleModal::QuickAppManager { .. } => "QuickAppManager",
        ConsoleModal::PortForward { .. } => "PortForward",
        ConsoleModal::ConnectLanPeer { .. } => "ConnectLanPeer",
        ConsoleModal::ConfirmDisableHostService => "ConfirmDisableHostService",
        ConsoleModal::ConfirmClearUnattendedPassword { .. } => "ConfirmClearUnattendedPassword",
    }
}

pub(crate) fn modal_focus_policy(modal: &ConsoleModal) -> ConsoleModalFocusPolicy {
    let is_quick_app = matches!(
        modal,
        ConsoleModal::QuickAppPicker { .. } | ConsoleModal::QuickAppManager { .. }
    );
    ConsoleModalFocusPolicy {
        kind: modal_kind(modal),
        confirm: is_confirm_modal(modal),
        dialog_focus_containment: true,
        wrapper_mounts_end_sentinel: !is_quick_app,
        child_embeds_end_sentinel: is_quick_app,
        unified_tab_containment: true,
        unified_escape_close: true,
        ime_guarded_escape: true,
        picker_shortcuts: matches!(modal, ConsoleModal::QuickAppPicker { .. }),
        ime_guard_inputs: modal_input_scope(modal).ime_input_labels(),
    }
}

impl MainConsoleView {
    pub(crate) fn begin_modal_focus(
        &mut self,
        focus_target: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_root_focus = false;
        self.app_return_focus = window.focused(cx);
        window.focus(focus_target, cx);
    }

    pub(crate) fn defer_port_forward_modal_focus(&mut self) {
        self.pending_root_focus = true;
    }

    pub fn console_modal_focus_policies() -> Vec<ConsoleModalFocusPolicy> {
        let device_id = DeviceId::new();
        [
            ConsoleModal::RenameDevice { device_id },
            ConsoleModal::RenameLocalDevice,
            ConsoleModal::ConfirmDeleteDevice {
                device_id,
                device_name: "Test device".to_owned(),
            },
            ConsoleModal::ConfirmPowerAction {
                device_id,
                device_name: "Test device".to_owned(),
                action: RemotePowerAction::Restart,
            },
            ConsoleModal::QuickAppPicker { device_id },
            ConsoleModal::QuickAppManager { device_id },
            ConsoleModal::PortForward {
                device_id: Some(device_id),
            },
            ConsoleModal::ConnectLanPeer {
                peer_name: "Test device".to_owned(),
                peer_address_label: "192.168.1.20".to_owned(),
                peer_os: DeviceOs::Windows,
                target_ticket: "gd1:test-peer".to_owned(),
            },
            ConsoleModal::ConfirmDisableHostService,
            ConsoleModal::ConfirmClearUnattendedPassword {
                fallback_to_pin_only: false,
            },
        ]
        .iter()
        .map(modal_focus_policy)
        .collect()
    }

    pub(crate) fn open_confirm_modal(
        &mut self,
        modal: ConsoleModal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_modal = Some(modal);
        let focus_target = self.app_modal_focus.clone();
        self.begin_modal_focus(&focus_target, window, cx);
        cx.notify();
    }

    pub(crate) fn open_rename_modal(
        &mut self,
        device_id: DeviceId,
        current_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = current_name.to_owned();
        self.rename_device_input.update(cx, |state, cx| {
            state.set_value(initial, window, cx);
            state.select_all(window, cx);
        });
        self.rename_error = None;
        self.active_modal = Some(ConsoleModal::RenameDevice { device_id });
        let input_focus = self.rename_device_input.read(cx).focus_handle(cx);
        self.begin_modal_focus(&input_focus, window, cx);
        cx.notify();
    }

    pub(crate) fn submit_rename_device(&mut self, device_id: DeviceId, cx: &mut Context<Self>) {
        let next_name = self.rename_device_input.read(cx).value().trim().to_owned();
        if next_name.is_empty() {
            self.rename_error = Some("The device name cannot be empty".to_owned());
            cx.notify();
            return;
        }
        match self.bridge.rename_device(device_id, next_name) {
            Ok(updated) => {
                self.close_modal(cx);
                self.refresh_snapshots(cx);
                self.show_notice(
                    NoticeKind::Success,
                    format!("Renamed to “{}”", updated.name),
                    cx,
                );
            }
            Err(err) => {
                self.rename_error = Some(err);
                cx.notify();
            }
        }
    }

    pub(crate) fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.active_modal = None;
        self.rename_error = None;
        self.lan_connect_error = None;
        self.picker = Default::default();
        self.port_forward_error = None;
        self.pending_root_focus = true;
        cx.notify();
    }
}

pub(super) fn render_modal_header(
    theme: ThemeTokens,
    icon: IconName,
    icon_color: Hsla,
    title: &'static str,
    close_id: &'static str,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(Icon::new(icon).small().text_color(icon_color))
                .child(
                    div()
                        .text_size(theme.text_heading)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                ),
        )
        .child(
            Button::new(close_id)
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_modal_and_clear_lan_credential(window, cx);
                })),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_confirm_modal(
    theme: ThemeTokens,
    width: Pixels,
    icon_color: Hsla,
    title: &'static str,
    body: impl Into<SharedString>,
    close_id: &'static str,
    cancel_id: &'static str,
    confirm_id: &'static str,
    confirm_label: &'static str,
    confirm_disabled: bool,
    on_confirm: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    popup_surface(theme, width)
        .p(px(18.0))
        .gap(px(12.0))
        .child(render_modal_header(
            theme,
            IconName::TriangleAlert,
            icon_color,
            title,
            close_id,
            cx,
        ))
        .child(
            div()
                .text_size(theme.text_sm)
                .text_color(theme.muted)
                .child(body.into()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .pt(px(4.0))
                .child(
                    Button::new(cancel_id)
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.close_modal(cx);
                        })),
                )
                .child(
                    Button::new(confirm_id)
                        .danger()
                        .small()
                        .disabled(confirm_disabled)
                        .label(confirm_label)
                        .on_click(on_confirm),
                ),
        )
        .into_any_element()
}

pub fn render_console_modal(
    view: &MainConsoleView,
    modal: &ConsoleModal,
    theme: ThemeTokens,
    window: &Window,
    cx: &mut Context<MainConsoleView>,
) -> AnyElement {
    let card: AnyElement = match modal {
        ConsoleModal::RenameDevice { device_id } => {
            let target_id = *device_id;
            let error_note = view.rename_error.clone();
            popup_surface(theme, px(384.0))
                .p(px(18.0))
                .gap(px(12.0))
                .child(render_modal_header(
                    theme,
                    IconName::Pencil,
                    theme.accent,
                    "Rename device",
                    "modal-rename-close",
                    cx,
                ))
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child("Press Enter to save, press Esc or click the close button at the top right to cancel."),
                )
                .child(Input::new(&view.rename_device_input))
                .when_some(error_note, |box_el, err| {
                    box_el.child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.danger)
                            .child(err),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            Button::new("modal-rename-cancel")
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.close_modal(cx);
                                })),
                        )
                        .child(
                            Button::new("modal-rename-save")
                                .primary()
                                .small()
                                .label("Save")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.submit_rename_device(target_id, cx);
                                })),
                        ),
                )
                .into_any_element()
        }
        ConsoleModal::RenameLocalDevice => {
            let error_note = view.rename_error.clone();
            popup_surface(theme, px(384.0))
                .p(px(18.0))
                .gap(px(12.0))
                .child(render_modal_header(
                    theme,
                    IconName::Pencil,
                    theme.accent,
                    "Change computer name",
                    "modal-rename-local-close",
                    cx,
                ))
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child("This also updates this computer's assist card, LAN broadcast and cloud device list."),
                )
                .child(Input::new(&view.rename_device_input))
                .when_some(error_note, |box_el, err| {
                    box_el.child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.danger)
                            .child(err),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            Button::new("modal-rename-local-cancel")
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|view, _, _, cx| view.close_modal(cx))),
                        )
                        .child(
                            Button::new("modal-rename-local-save")
                                .primary()
                                .small()
                                .label("Save")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.submit_rename_local_device(cx);
                                })),
                        ),
                )
                .into_any_element()
        }
        ConsoleModal::ConfirmDeleteDevice {
            device_id,
            device_name,
        } => {
            let target_id = *device_id;
            let display_name = device_name.clone();
            render_confirm_modal(
                theme,
                px(384.0),
                theme.danger,
                "Remove device",
                format!(
                    "Remove “{display_name}” from the device list? To control it again after removal you will need an assist ticket or LAN rediscovery."
                ),
                "modal-del-close",
                "modal-del-cancel",
                "modal-del-confirm",
                "Confirm removal",
                false,
                cx.listener(move |view, _, _, cx| {
                    view.close_modal(cx);
                    if view.bridge.active_session_count(&target_id) > 0 {
                        view.show_notice(
                            NoticeKind::Info,
                            "This device is under remote control. Disconnect first, then remove it",
                            cx,
                        );
                        return;
                    }
                    match view.bridge.remove_device(target_id) {
                        Ok(()) => {
                            view.refresh_snapshots(cx);
                            view.show_notice(
                                NoticeKind::Info,
                                format!("Removed device “{display_name}”"),
                                cx,
                            );
                        }
                        Err(err) => view.show_notice(NoticeKind::Error, err, cx),
                    }
                }),
                cx,
            )
        }
        ConsoleModal::ConfirmPowerAction {
            device_id,
            device_name,
            action,
        } => {
            let target_id = *device_id;
            let power_action = *action;
            let (title, body, confirm_label, done_msg) = match power_action {
                RemotePowerAction::Restart => (
                    "Confirm restarting the remote device",
                    format!(
                        "A system restart command will be sent to “{device_name}”. Unsaved work on the remote may be lost and the current remote control connection will be interrupted."
                    ),
                    "Confirm restart",
                    "Restart command sent to the remote",
                ),
                RemotePowerAction::Shutdown => (
                    "Confirm shutting down the remote device",
                    format!(
                        "A shutdown command will be sent to “{device_name}”. After shutdown it must be powered on physically or through Wake on LAN (WoL) before you can reconnect."
                    ),
                    "Confirm shutdown",
                    "Shutdown command sent to the remote",
                ),
                RemotePowerAction::LockScreen => (
                    "Confirm locking the remote screen",
                    format!("The operating system desktop of “{device_name}” will be locked."),
                    "Confirm lock",
                    "Lock command sent to the remote",
                ),
                RemotePowerAction::SignOut => (
                    "Confirm signing out the remote session",
                    format!(
                        "The current operating system login session of “{device_name}” will be signed out. Unsaved app data may be lost."
                    ),
                    "Confirm sign out",
                    "Sign out command sent to the remote",
                ),
                RemotePowerAction::SendCtrlAltDel => (
                    "Confirm sending Ctrl+Alt+Del",
                    format!(
                        "The secure key combination Ctrl+Alt+Del will be sent to “{device_name}”."
                    ),
                    "Confirm send",
                    "Ctrl+Alt+Del sent",
                ),
            };
            render_confirm_modal(
                theme,
                px(392.0),
                theme.danger,
                title,
                body,
                "modal-power-close",
                "modal-power-cancel",
                "modal-power-confirm",
                confirm_label,
                false,
                cx.listener(move |view, _, _, cx| {
                    view.close_modal(cx);
                    match view.bridge.send_power_action(target_id, power_action) {
                        Ok(()) => {
                            view.show_notice(NoticeKind::Info, done_msg, cx);
                        }
                        Err(err) => view.show_notice(NoticeKind::Error, err, cx),
                    }
                }),
                cx,
            )
        }
        ConsoleModal::ConnectLanPeer {
            peer_name,
            peer_address_label,
            peer_os,
            ..
        } => quick_assist_lan_connect::render_lan_connect_modal(
            view,
            peer_name,
            peer_address_label,
            *peer_os,
            theme,
            cx,
        ),
        ConsoleModal::QuickAppManager { device_id } => {
            quick_apps_manage::render(view, *device_id, theme, window, cx)
        }
        ConsoleModal::QuickAppPicker { device_id } => {
            quick_apps_picker::render(view, *device_id, theme, window, cx)
        }
        ConsoleModal::PortForward { device_id } => {
            port_forward_drawer::render_port_forward_modal_card(view, *device_id, theme, window, cx)
        }
        ConsoleModal::ConfirmDisableHostService => {
            let body = if view.host_service_status.delegated_active {
                "After disabling and uninstalling the Windows background system service, this computer switches back to normal mode. Remote unlock from the lock screen, wake from screen-off and control of UAC administrator windows will be unavailable, and unattended connections will not work after the app is closed. Administrator confirmation is required, and the app restarts automatically when done."
            } else {
                "After disabling and uninstalling the Windows background system service, this computer switches back to normal mode. Remote unlock from the lock screen, wake from screen-off and control of UAC administrator windows will be unavailable, and unattended connections will not work after the app is closed. Administrator confirmation is required."
            };
            render_confirm_modal(
                theme,
                px(384.0),
                theme.warning,
                "Disable the background system service?",
                body,
                "modal-disable-service-close",
                "modal-disable-service-cancel",
                "modal-disable-service-confirm",
                "Disable service",
                view.host_service_busy.is_some(),
                cx.listener(|view, _, window, cx| {
                    view.close_modal(cx);
                    view.disable_host_service_async(window, cx);
                }),
                cx,
            )
        }
        ConsoleModal::ConfirmClearUnattendedPassword {
            fallback_to_pin_only,
        } => {
            let fallback = *fallback_to_pin_only;
            let body = if fallback {
                "The current external verification method is “Unattended password only”. After clearing the password it switches to “Temporary PIN only” automatically so external devices can still verify connections."
            } else {
                "After clearing, external devices can no longer connect to this computer with the fixed unattended password."
            };
            render_confirm_modal(
                theme,
                px(384.0),
                theme.warning,
                "Clear the unattended password?",
                body,
                "modal-clear-unattended-close",
                "modal-clear-unattended-cancel",
                "modal-clear-unattended-confirm",
                "Clear password",
                view.unattended_password_pending.is_some(),
                cx.listener(move |view, _, window, cx| {
                    view.close_modal(cx);
                    view.clear_unattended_password_operation(fallback, window, cx);
                }),
                cx,
            )
        }
    };

    let focus_policy = modal_focus_policy(modal);
    div()
        .id("console-modal-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .p(px(16.0))
        .bg(theme.scrim)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("console-modal-card-wrapper")
                .occlude()
                .when(focus_policy.dialog_focus_containment, |wrapper| {
                    wrapper
                        .track_focus(&view.app_modal_focus)
                        .tab_group()
                        .role(gpui_kit::Role::Dialog)
                })
                .child(card)
                .when(focus_policy.wrapper_mounts_end_sentinel, |wrapper| {
                    wrapper.child(div().absolute().track_focus(&view.app_modal_end))
                }),
        )
        .into_any_element()
}
