//! @author kongweiguang

use gpui_kit::Context;

use crate::console::{MainConsoleView, NoticeKind, SettingsSyncOperation, settings_hw_codec};

impl MainConsoleView {
    pub(crate) fn last_settings_error(&self) -> Option<&str> {
        crate::console::settings_view::resolve_last_settings_error(
            self.settings_save_error.as_deref(),
            self.settings_sync_error.as_deref(),
        )
    }

    pub(crate) fn set_settings_sync_error_for_config(&mut self, error: String) {
        let revision = self.bridge.host_service_status().desired_config_revision;
        self.set_settings_sync_error_for_revision(revision, error);
    }

    pub(crate) fn set_settings_sync_error_for_revision(&mut self, revision: u64, error: String) {
        self.settings_sync_error_operation =
            (revision > 0).then_some(SettingsSyncOperation::ConfigRevision(revision));
        self.settings_sync_error = Some(error);
    }

    pub(crate) fn set_settings_sync_error_for_operation(
        &mut self,
        error: String,
        operation: SettingsSyncOperation,
    ) {
        self.settings_sync_error_operation = Some(operation);
        self.settings_sync_error = Some(error);
    }

    pub(crate) fn clear_settings_sync_error(&mut self) {
        self.settings_sync_error = None;
        self.settings_sync_error_operation = None;
    }

    pub(crate) fn complete_settings_sync_operation(
        &mut self,
        operation: SettingsSyncOperation,
    ) -> bool {
        let host_service = self.bridge.host_service_status();
        if settings_hw_codec::settings_sync_error_cleared_by_operation(
            self.settings_sync_error_operation,
            operation,
            &host_service,
        ) {
            self.clear_settings_sync_error();
            true
        } else {
            false
        }
    }

    pub(crate) fn recover_settings_sync_error_if_converged(&mut self) -> bool {
        let revision = self.bridge.host_service_status().desired_config_revision;
        self.complete_settings_sync_operation(SettingsSyncOperation::ConfigRevision(revision))
    }

    pub fn apply_config_sync_result(
        &mut self,
        revision: u64,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => self.refresh_snapshots(cx),
            Err(err) => {
                if settings_hw_codec::config_sync_error_is_stale(
                    &self.bridge.host_service_status(),
                    revision,
                ) {
                    self.refresh_snapshots(cx);
                    return;
                }
                self.settings_status_note = None;
                self.set_settings_sync_error_for_revision(revision, err.clone());
                self.show_notice(NoticeKind::Error, err, cx);
                cx.notify();
            }
        }
    }

    pub fn apply_settings_save_rollback_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.refresh_snapshots(cx);
        self.settings_status_note = None;
        self.settings_save_error = Some(error.clone());
        self.show_notice(NoticeKind::Error, error, cx);
        cx.notify();
    }
}
