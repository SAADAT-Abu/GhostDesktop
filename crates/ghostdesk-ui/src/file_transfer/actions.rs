//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_domain::TransferId;
use gpui_kit::{Context, Focusable as _, Window};

use crate::{
    console::NoticeKind,
    file_transfer::{
        FileTransferView,
        state::{FilePaneSide, FilePaneState},
    },
};

impl FileTransferView {
    pub(crate) fn show_notice(
        &mut self,
        kind: NoticeKind,
        text: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.notice_generation = self.notice_generation.saturating_add(1);
        let generation = self.notice_generation;
        self.notice = Some((generation, kind, text.into()));
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2600))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.notice.as_ref().is_some_and(|n| n.0 == generation) {
                    view.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn navigate_to(
        &mut self,
        side: FilePaneSide,
        target_path: String,
        push_history: bool,
        cx: &mut Context<Self>,
    ) {
        let req_gen = self.pane_mut(side).begin_navigation();
        cx.notify();

        let bridge = Arc::clone(&self.bridge);
        let device_id = self.device_id;
        let path_for_bg = target_path.clone();
        let is_root = target_path.is_empty();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match side {
                        FilePaneSide::Local => {
                            if is_root {
                                bridge.list_local_roots()
                            } else {
                                bridge.list_local_dir(&path_for_bg)
                            }
                        }
                        FilePaneSide::Remote => {
                            if is_root {
                                bridge.list_remote_roots(device_id)
                            } else {
                                bridge.list_remote_dir(device_id, &path_for_bg)
                            }
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(listing) => {
                        if req_gen != view.pane(side).nav_generation {
                            return;
                        }
                        if is_root {
                            match side {
                                FilePaneSide::Local => view.local_roots = listing.entries.clone(),
                                FilePaneSide::Remote => view.remote_roots = listing.entries.clone(),
                            }
                        }
                        view.pane_mut(side).apply_listing_for_generation(
                            req_gen,
                            listing,
                            push_history,
                        );
                    }
                    Err(err) => {
                        if !view.pane_mut(side).apply_error_for_generation(req_gen, err) {
                            return;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn go_back(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        if let Some(target) = self.pane_mut(side).pop_back_target() {
            self.navigate_to(side, target, false, cx);
        }
    }

    pub(crate) fn go_up(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        if let Some(target) = self.pane(side).up_target() {
            self.navigate_to(side, target, true, cx);
        }
    }

    pub(crate) fn refresh_pane(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        let current = self.pane(side).current_path.clone();
        self.navigate_to(side, current, false, cx);
    }

    pub(crate) fn clear_pane_error(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        self.pane_mut(side).error = None;
        cx.notify();
    }

    pub(crate) fn toggle_quick_jump(
        &mut self,
        side: FilePaneSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match side {
            FilePaneSide::Local => {
                self.local_quick_jump_open = !self.local_quick_jump_open;
                self.remote_quick_jump_open = false;
            }
            FilePaneSide::Remote => {
                self.remote_quick_jump_open = !self.remote_quick_jump_open;
                self.local_quick_jump_open = false;
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn close_quick_jump(&mut self, cx: &mut Context<Self>) {
        if self.local_quick_jump_open || self.remote_quick_jump_open {
            self.local_quick_jump_open = false;
            self.remote_quick_jump_open = false;
            cx.notify();
        }
    }

    pub(crate) fn toggle_new_folder_bar(
        &mut self,
        side: FilePaneSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane(side).is_at_root() || self.pane(side).creating_folder_busy {
            return;
        }
        let next = !self.pane(side).creating_folder;
        self.pane_mut(side).creating_folder = next;
        if next {
            let input = match side {
                FilePaneSide::Local => &self.local_new_folder_input,
                FilePaneSide::Remote => &self.remote_new_folder_input,
            };
            input.update(cx, |state, cx| {
                state.set_value(String::new(), window, cx);
            });
            let focus = input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(crate) fn cancel_new_folder(
        &mut self,
        side: FilePaneSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane(side).creating_folder_busy {
            return;
        }
        self.pane_mut(side).creating_folder = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn submit_new_folder(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        if self.pane(side).creating_folder_busy {
            return;
        }
        let parent_path = self.pane(side).current_path.clone();
        if parent_path.is_empty() {
            self.show_notice(
                NoticeKind::Error,
                "Please open the target disk or directory before creating a folder",
                cx,
            );
            return;
        }
        let input = match side {
            FilePaneSide::Local => &self.local_new_folder_input,
            FilePaneSide::Remote => &self.remote_new_folder_input,
        };
        let folder_name = input.read(cx).value().trim().to_owned();
        if folder_name.is_empty() {
            self.show_notice(NoticeKind::Error, "The folder name cannot be empty", cx);
            return;
        }

        self.pane_mut(side).creating_folder_busy = true;
        let pending_notice = match side {
            FilePaneSide::Local => "Creating local directory…",
            FilePaneSide::Remote => "Creating remote directory…",
        };
        self.show_notice(NoticeKind::Info, pending_notice, cx);

        let bridge = Arc::clone(&self.bridge);
        let device_id = self.device_id;
        let parent_for_bg = parent_path.clone();
        let name_for_bg = folder_name.clone();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match side {
                        FilePaneSide::Local => {
                            bridge.create_local_dir(&parent_for_bg, &name_for_bg)
                        }
                        FilePaneSide::Remote => {
                            bridge.create_remote_dir(device_id, &parent_for_bg, &name_for_bg)
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.pane_mut(side).creating_folder_busy = false;
                match result {
                    Ok(_) => {
                        if view.pane(side).current_path == parent_path {
                            view.pane_mut(side).creating_folder = false;
                            view.pending_root_focus = true;
                            view.refresh_pane(side, cx);
                        }
                        view.show_notice(
                            NoticeKind::Success,
                            format!("Created folder “{folder_name}”"),
                            cx,
                        );
                    }
                    Err(err) => view.show_notice(NoticeKind::Error, err, cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_entry_selection(
        &mut self,
        side: FilePaneSide,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        self.pane_mut(side).toggle_select(path);
        cx.notify();
    }

    pub(crate) fn select_single_entry(
        &mut self,
        side: FilePaneSide,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        self.pane_mut(side).select_only(path);
        cx.notify();
    }

    pub(crate) fn toggle_select_all(&mut self, side: FilePaneSide, cx: &mut Context<Self>) {
        self.pane_mut(side).toggle_select_all();
        cx.notify();
    }

    pub(crate) fn send_selected_from(&mut self, source: FilePaneSide, cx: &mut Context<Self>) {
        let (selected, target_dir) = match source {
            FilePaneSide::Local => (
                self.local_pane.selected_list(),
                self.remote_pane.current_path.clone(),
            ),
            FilePaneSide::Remote => (
                self.remote_pane.selected_list(),
                self.local_pane.current_path.clone(),
            ),
        };
        if selected.is_empty() {
            self.show_notice(
                NoticeKind::Info,
                "Please check at least one file or folder to send",
                cx,
            );
            return;
        }
        if target_dir.is_empty() {
            self.show_notice(
                NoticeKind::Info,
                "Please open the target disk or folder on the other side first",
                cx,
            );
            return;
        }

        self.show_notice(NoticeKind::Info, "Starting transfer…", cx);

        let bridge = Arc::clone(&self.bridge);
        let device_id = self.device_id;

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let started = match source {
                        FilePaneSide::Local => {
                            bridge.start_file_upload_to_dir(device_id, selected, target_dir)
                        }
                        FilePaneSide::Remote => {
                            bridge.start_file_download_to_dir(device_id, selected, target_dir)
                        }
                    };
                    started.map(|items| (items.len(), bridge.transfers()))
                })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok((count, transfers)) => {
                    view.pane_mut(source).selected_paths.clear();
                    view.apply_transfer_snapshot(transfers, cx);
                    let label = match source {
                        FilePaneSide::Local => format!("Added {count} upload tasks"),
                        FilePaneSide::Remote => format!("Added {count} download tasks"),
                    };
                    view.show_notice(NoticeKind::Success, label, cx);
                }
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn pause_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { bridge.pause_transfer(id).map(|()| bridge.transfers()) })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(items) => view.apply_transfer_snapshot(items, cx),
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn resume_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { bridge.resume_transfer(id).map(|()| bridge.transfers()) })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(items) => view.apply_transfer_snapshot(items, cx),
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn cancel_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        self.confirming_cancel_transfer = None;
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { bridge.cancel_transfer(id).map(|()| bridge.transfers()) })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(items) => {
                    view.apply_transfer_snapshot(items, cx);
                    view.show_notice(NoticeKind::Info, "Transfer task cancelled", cx);
                }
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn retry_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        self.show_notice(NoticeKind::Info, "Retrying transfer…", cx);

        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { bridge.retry_transfer(id).map(|_| bridge.transfers()) })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(transfers) => {
                    view.seen_completed_transfers.remove(&id);
                    view.apply_transfer_snapshot(transfers, cx);
                    view.show_notice(NoticeKind::Success, "Added back to the transfer queue", cx);
                }
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn pause_all_transfers(&mut self, cx: &mut Context<Self>) {
        match self.bridge.pause_all_transfers() {
            Ok(()) => {
                self.transfers = self.bridge.transfers();
                self.show_notice(NoticeKind::Info, "Paused all running transfer tasks", cx);
            }
            Err(err) => self.show_notice(NoticeKind::Error, err, cx),
        }
    }

    pub(crate) fn resume_all_transfers(&mut self, cx: &mut Context<Self>) {
        match self.bridge.resume_all_transfers() {
            Ok(()) => {
                self.transfers = self.bridge.transfers();
                self.show_notice(NoticeKind::Info, "Resumed all paused tasks", cx);
            }
            Err(err) => self.show_notice(NoticeKind::Error, err, cx),
        }
    }

    pub(crate) fn cancel_all_transfers(&mut self, cx: &mut Context<Self>) {
        self.confirming_cancel_all = false;
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { bridge.cancel_all_transfers().map(|()| bridge.transfers()) })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(items) => {
                    view.apply_transfer_snapshot(items, cx);
                    view.show_notice(
                        NoticeKind::Info,
                        "Cancelled all unfinished transfer tasks",
                        cx,
                    );
                }
                Err(err) => view.show_notice(NoticeKind::Error, err, cx),
            });
        })
        .detach();
    }

    pub(crate) fn clear_finished_transfers(&mut self, cx: &mut Context<Self>) {
        match self.bridge.clear_finished_transfers() {
            Ok(()) => {
                self.transfers = self.bridge.transfers();
                self.seen_completed_transfers
                    .retain(|id| self.transfers.iter().any(|item| item.task.id == *id));
                self.show_notice(NoticeKind::Info, "Cleared finished task records", cx);
            }
            Err(err) => self.show_notice(NoticeKind::Error, err, cx),
        }
    }

    pub(crate) fn copy_transfer_path(&mut self, path: &str, cx: &mut Context<Self>) {
        match self.bridge.copy_to_clipboard(path) {
            Ok(()) => self.show_notice(NoticeKind::Success, format!("Copied path: {path}"), cx),
            Err(err) => self.show_notice(
                NoticeKind::Error,
                format!("Could not copy the path: {err}"),
                cx,
            ),
        }
    }

    fn pane(&self, side: FilePaneSide) -> &FilePaneState {
        match side {
            FilePaneSide::Local => &self.local_pane,
            FilePaneSide::Remote => &self.remote_pane,
        }
    }

    fn pane_mut(&mut self, side: FilePaneSide) -> &mut FilePaneState {
        match side {
            FilePaneSide::Local => &mut self.local_pane,
            FilePaneSide::Remote => &mut self.remote_pane,
        }
    }
}
