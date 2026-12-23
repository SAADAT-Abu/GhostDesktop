// @author kongweiguang

#[derive(Clone)]
pub(crate) struct HostProfileUpdate {
    pub(crate) generation: u64,
    pub(crate) tx: ghostdesk_application::HostMediaProfileTransaction,
}

impl HostProfileUpdate {
    pub(crate) fn new(
        generation: u64,
        tx: ghostdesk_application::HostMediaProfileTransaction,
    ) -> Self {
        Self { generation, tx }
    }
}

pub(crate) fn commit_profile_negotiation(
    orchestrator: &ghostdesk_application::HostSessionOrchestrator,
    session_id: ghostdesk_domain::SessionId,
    update: &HostProfileUpdate,
    negotiation: ghostdesk_application::StreamNegotiation,
) -> Result<ghostdesk_application::StreamNegotiation, ghostdesk_application::AppError> {
    let committed = orchestrator.commit_effective_stream_for_revision(
        session_id,
        update.generation,
        update.tx.candidate_revision,
        negotiation,
    )?;
    if let Some(snapshot) = orchestrator
        .committed_host_media_profile(session_id)
        .filter(|snapshot| snapshot.revision == update.tx.candidate_revision)
    {
        let _ = orchestrator.commit_host_media_profile(
            session_id,
            update.tx.candidate_revision,
            snapshot.effective_fallback,
        );
    }
    Ok(committed)
}

pub(crate) fn rollback_profile_update(
    orchestrator: &ghostdesk_application::HostSessionOrchestrator,
    session_id: ghostdesk_domain::SessionId,
    update: &HostProfileUpdate,
) -> bool {
    orchestrator.rollback_host_media_profile_transaction(session_id, &update.tx)
}

pub(crate) fn commit_recovery_negotiation(
    orchestrator: &ghostdesk_application::HostSessionOrchestrator,
    session_id: ghostdesk_domain::SessionId,
    expected_generation: u64,
    expected_committed_profile: &ghostdesk_domain::StreamProfile,
    negotiation: ghostdesk_application::StreamNegotiation,
) -> Result<ghostdesk_application::StreamNegotiation, ghostdesk_application::AppError> {
    orchestrator.update_effective_stream_without_promoting_profile(
        session_id,
        expected_generation,
        expected_committed_profile,
        negotiation,
    )
}
