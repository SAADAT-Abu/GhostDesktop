//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::LinkDiagReport;
use ghostdesk_domain::TransportPathKind;
use gpui_kit::Context;

use crate::{
    link_diagnostics_panel::{
        DIAG_COPY_FEEDBACK_DURATION, DiagCopyTarget, LinkDiagPanelModel,
        build_ai_prompt_clipboard_text, build_proxy_rules_clipboard_text,
        synthesize_passive_link_report,
    },
    session::{
        RemoteSessionView, input_bridge::current_local_os,
        network_popover::format_local_os_label_for,
    },
};

impl RemoteSessionView {
    pub(crate) fn current_link_diag_report(&self) -> LinkDiagReport {
        self.link_diag.last_report.clone().unwrap_or_else(|| {
            synthesize_passive_link_report(
                Some(&self.snapshot.telemetry),
                self.bridge.local_net_env_snapshot(),
            )
        })
    }

    pub(crate) fn build_session_link_diag_model(&self) -> LinkDiagPanelModel {
        let model = if let Some(report) = &self.link_diag.last_report {
            LinkDiagPanelModel::build(
                report,
                true,
                self.link_diag.running,
                self.link_diag.last_error.as_deref(),
            )
        } else {
            let passive = self.current_link_diag_report();
            LinkDiagPanelModel::build_passive_session(
                &passive,
                self.link_diag.running,
                self.link_diag.last_error.as_deref(),
            )
        };
        model.with_copy_feedback(self.link_diag.active_copied_target())
    }

    pub(crate) fn toggle_session_link_diag(&mut self, cx: &mut Context<Self>) {
        self.link_diag.toggle_expanded();
        cx.notify();
    }

    pub(crate) fn trigger_session_link_diag(&mut self, cx: &mut Context<Self>) {
        let Some(req_gen) = self.link_diag.begin_probe() else {
            return;
        };
        cx.notify();
        let bridge = Arc::clone(&self.bridge);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { bridge.run_link_diagnostics() })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.link_diag.finish_probe(req_gen, result) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn collect_session_direct_endpoints(&self) -> Vec<String> {
        let mut endpoints = self.bridge.diagnostic_direct_endpoints();
        if !matches!(
            self.snapshot.telemetry.path_kind,
            TransportPathKind::Relay | TransportPathKind::Connecting
        ) && let Some(remote_addr) = self.snapshot.telemetry.remote_addr.clone()
        {
            endpoints.push(remote_addr);
        }
        endpoints
    }

    fn record_session_diag_copy_feedback(
        &mut self,
        target: DiagCopyTarget,
        cx: &mut Context<Self>,
    ) {
        let copy_gen = self.link_diag.mark_copied(target);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(DIAG_COPY_FEEDBACK_DURATION)
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.link_diag.clear_copied(copy_gen) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn copy_session_proxy_rules(&mut self, cx: &mut Context<Self>) {
        let endpoints = self.collect_session_direct_endpoints();
        let rules = build_proxy_rules_clipboard_text(&endpoints);
        match self.bridge.copy_to_clipboard(&rules) {
            Ok(()) => {
                self.record_session_diag_copy_feedback(DiagCopyTarget::ProxyRules, cx);
                self.show_banner_note(
                    "Copied the proxy software DIRECT + fake-ip-filter direct rules",
                    cx,
                );
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }

    pub(crate) fn copy_session_ai_prompt(&mut self, cx: &mut Context<Self>) {
        let report = self.current_link_diag_report();
        let endpoints = self.collect_session_direct_endpoints();
        let os_label = format_local_os_label_for(current_local_os(), std::env::consts::ARCH);
        let prompt = build_ai_prompt_clipboard_text(&report, &endpoints, &os_label);
        match self.bridge.copy_to_clipboard(&prompt) {
            Ok(()) => {
                self.record_session_diag_copy_feedback(DiagCopyTarget::AiPrompt, cx);
                self.show_banner_note(
                    "Copied the AI troubleshooting prompt; paste it into an AI assistant",
                    cx,
                );
            }
            Err(err) => self.show_error_banner(err, cx),
        }
    }
}
