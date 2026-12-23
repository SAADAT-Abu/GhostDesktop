//! @author kongweiguang

use std::time::Duration;

use ghostdesk_infrastructure::{HostServiceRequest, HostServiceResponse, HostServiceSnapshot};

use super::{ServiceHostClient, ipc, lock_unpoison};

pub(super) enum AdoptFlow {
    NotNeeded,
    Restarting,
    Updated(Box<HostServiceSnapshot>),
    Failed(String),
}

impl ServiceHostClient {
    pub(super) fn has_pending_adopt(&self) -> bool {
        lock_unpoison(&self.pending_adopt).is_some()
    }

    pub(super) fn clear_pending_adopt(&self) {
        *lock_unpoison(&self.pending_adopt) = None;
    }

    pub(super) async fn adopt_pending_if_needed_locked(
        &self,
        snapshot: &HostServiceSnapshot,
    ) -> AdoptFlow {
        if snapshot.identity_adopted {
            if snapshot.endpoint_id == self.expected_endpoint_id {
                self.clear_pending_adopt();
                return AdoptFlow::NotNeeded;
            }
            return AdoptFlow::Failed(format!(
                "Service Endpoint {} does not match target {}; refusing the identity handover confirmation",
                snapshot.endpoint_id.short_label(),
                self.expected_endpoint_id.short_label()
            ));
        }
        let pending = lock_unpoison(&self.pending_adopt).clone();
        let Some(mut payload) = pending else {
            return AdoptFlow::NotNeeded;
        };
        payload.config = {
            let mut connection = lock_unpoison(&self.connected_online);
            if connection.desired.revisioned
                && let Some(service_rev) = snapshot.config_revision
                && service_rev >= connection.desired.desired_config_revision
            {
                connection.desired.desired_config_revision = service_rev.saturating_add(1);
                connection.retry = Default::default();
            }
            connection.desired.full_patch()
        };
        *lock_unpoison(&self.pending_adopt) = Some(payload.clone());
        let mut wire_payload = payload.clone();
        if snapshot.config_revision.is_none() && self.allow_legacy_fallback {
            wire_payload.config = wire_payload.config.into_legacy_clear_compatible();
        }
        let send_res = match ipc::send_request(
            &self.pipe_name,
            &HostServiceRequest::AdoptAndSync(wire_payload.clone()),
            Duration::from_secs(3),
        )
        .await
        {
            Ok(HostServiceResponse::Error { message })
                if self.allow_legacy_fallback
                    && (wire_payload.config.unattended_secret_b64.is_unchanged()
                        || wire_payload.config.account_session_json.is_unchanged())
                    && (message
                        .contains("a versioned sync must carry the full config snapshot")
                        || message
                            .contains("Versioned sync must carry a full config snapshot")) =>
            {
                lock_unpoison(&self.connected_online).desired.revisioned = false;
                let mut legacy_payload = payload;
                legacy_payload.config = legacy_payload.config.into_legacy_clear_compatible();
                legacy_payload.config.config_revision = None;
                ipc::send_request(
                    &self.pipe_name,
                    &HostServiceRequest::AdoptAndSync(legacy_payload),
                    Duration::from_secs(3),
                )
                .await
            }
            other => other,
        };
        match send_res {
            Ok(HostServiceResponse::AdoptedRestarting) => AdoptFlow::Restarting,
            Ok(HostServiceResponse::Snapshot(updated)) => AdoptFlow::Updated(updated),
            Ok(HostServiceResponse::Error { message }) => AdoptFlow::Failed(message),
            Ok(other) => AdoptFlow::Failed(format!(
                "The system service returned an unexpected AdoptAndSync result: {other:?}"
            )),
            Err(err) => AdoptFlow::Failed(format!(
                "Failed to send AdoptAndSync to the system service: {err}"
            )),
        }
    }
}
