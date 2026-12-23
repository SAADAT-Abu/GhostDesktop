//! @author kongweiguang

use ghostdesk_infrastructure::HostServiceConfigPatch;

use crate::headless_host::HeadlessHostRuntime;

pub(crate) fn validate_request(
    host: &HeadlessHostRuntime,
    patch: &HostServiceConfigPatch,
) -> Result<Option<u64>, String> {
    let Some(revision) = patch.config_revision else {
        return Ok(None);
    };
    if !patch.is_complete_config_snapshot() {
        return Err(format!(
            "Rejecting a partial config that claims revision #{revision}: Versioned sync must carry a full config snapshot"
        ));
    }
    let current_revision = current(host);
    if revision < current_revision {
        return Err(format!(
            "Rejecting an expired config revision: requested #{revision}, service current #{current_revision}"
        ));
    }
    Ok(Some(revision))
}

pub(crate) fn confirm_applied(
    host: &HeadlessHostRuntime,
    revision: Option<u64>,
) -> Result<(), String> {
    let Some(revision) = revision else {
        return Ok(());
    };
    let mut prefs = host.runtime_prefs.lock().unwrap_or_else(|p| p.into_inner());
    if revision > prefs.config_revision {
        let mut candidate = prefs.clone();
        candidate.config_revision = revision;
        candidate.save_atomic(host.layout.root())?;
        *prefs = candidate;
    }
    Ok(())
}

pub(crate) fn current(host: &HeadlessHostRuntime) -> u64 {
    host.runtime_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .config_revision
}
