//! @author kongweiguang

use crate::{
    bridge::{UpdatePhase, UpdateStatusSnapshot},
    console::settings_update::format_version_tag,
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UpdatePanelUiState {
    open: bool,
    dismissed_token: Option<String>,
    keep_open_during_check: bool,
    pending_up_to_date_notice: bool,
}

impl UpdatePanelUiState {
    pub fn from_initial_snapshot(
        snapshot: &UpdateStatusSnapshot,
        suppress_auto_open: bool,
    ) -> Self {
        let mut state = Self::default();
        state.sync_with_snapshot(snapshot, suppress_auto_open);
        state
    }

    pub const fn is_open(&self) -> bool {
        self.open
    }

    pub const fn is_manual_check_in_progress(&self) -> bool {
        self.keep_open_during_check
    }

    pub fn dismissed_token(&self) -> Option<&str> {
        self.dismissed_token.as_deref()
    }

    pub fn take_up_to_date_notice(&mut self) -> bool {
        std::mem::take(&mut self.pending_up_to_date_notice)
    }

    pub fn begin_manual_check_from_panel(&mut self) {
        self.keep_open_during_check = true;
        self.pending_up_to_date_notice = false;
        self.dismissed_token = None;
        self.open = true;
    }

    pub fn stage_token(snapshot: &UpdateStatusSnapshot) -> Option<String> {
        if !snapshot.has_titlebar_indicator() {
            return None;
        }
        match &snapshot.phase {
            UpdatePhase::Available { version, .. } => {
                Some(format!("available:{}", format_version_tag(version)))
            }
            UpdatePhase::Downloading { version, .. } => {
                Some(format!("downloading:{}", format_version_tag(version)))
            }
            UpdatePhase::ReadyToInstall { version, .. } => {
                Some(format!("ready:{}", format_version_tag(version)))
            }
            UpdatePhase::Installing { version } => {
                Some(format!("installing:{}", format_version_tag(version)))
            }
            UpdatePhase::Error { message } => Some(format!("error:{}", message.trim())),
            UpdatePhase::Idle | UpdatePhase::Checking | UpdatePhase::UpToDate { .. } => None,
        }
    }

    pub fn sync_with_snapshot(
        &mut self,
        snapshot: &UpdateStatusSnapshot,
        suppress_auto_open: bool,
    ) {
        if matches!(snapshot.phase, UpdatePhase::Checking) && self.keep_open_during_check {
            self.open = !suppress_auto_open;
            return;
        }
        if matches!(snapshot.phase, UpdatePhase::UpToDate { .. }) && self.keep_open_during_check {
            self.keep_open_during_check = false;
            self.open = false;
            self.dismissed_token = None;
            self.pending_up_to_date_notice = true;
            return;
        }
        self.keep_open_during_check = false;

        let Some(token) = Self::stage_token(snapshot) else {
            self.open = false;
            self.dismissed_token = None;
            return;
        };
        if self.dismissed_token.as_deref() == Some(token.as_str()) {
            self.open = false;
            return;
        }
        self.dismissed_token = None;
        let should_auto_open = matches!(
            snapshot.phase,
            UpdatePhase::Available { .. }
                | UpdatePhase::ReadyToInstall { .. }
                | UpdatePhase::Error { .. }
        );
        if suppress_auto_open && should_auto_open {
            self.dismissed_token = Some(token);
            return;
        }
        if !self.open && should_auto_open {
            self.open = true;
        }
    }

    pub fn dismiss(&mut self, snapshot: &UpdateStatusSnapshot) {
        self.keep_open_during_check = false;
        self.dismissed_token = Self::stage_token(snapshot);
        self.open = false;
    }

    pub fn toggle_from_titlebar(&mut self, snapshot: &UpdateStatusSnapshot) {
        if !snapshot.has_titlebar_indicator() {
            self.open = false;
            self.keep_open_during_check = false;
            return;
        }
        if self.open {
            self.dismiss(snapshot);
        } else {
            self.dismissed_token = None;
            self.open = true;
        }
    }
}
