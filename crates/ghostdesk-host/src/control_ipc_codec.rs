//! @author kongweiguang

use std::sync::{Arc, atomic::Ordering};

use ghostdesk_infrastructure::{HostHardwareCodecDto, HostHardwareCodecModeDto};
use ghostdesk_media::{
    CodecProbeReport, HardwareCodecGuardState, IsolatedCodecProbeOutcome,
    is_hardware_codec_disabled_by_cli, is_hardware_codec_disabled_by_env,
    platform_supports_hardware_codecs,
};

use crate::headless_host::HeadlessHostRuntime;

pub(crate) fn guard_state_from_probe_report(
    report: &CodecProbeReport,
    platform_supported: bool,
) -> HardwareCodecGuardState {
    if !platform_supported {
        return HardwareCodecGuardState::PlatformUnsupported;
    }
    let hw_encoder = report.has_hardware_encoder();
    let hw_decoder = report.has_hardware_decoder();
    if hw_encoder || hw_decoder {
        HardwareCodecGuardState::Active {
            hw_encoder,
            hw_decoder,
        }
    } else {
        HardwareCodecGuardState::SoftwareOnlyNoHardware
    }
}

pub(crate) fn host_hardware_codec_dto(
    guard_state: &HardwareCodecGuardState,
    user_enabled: bool,
    configured_prefer_hardware_encoder: bool,
    freshly_tripped_fault: bool,
) -> HostHardwareCodecDto {
    host_hardware_codec_dto_for_platform(
        guard_state,
        user_enabled,
        configured_prefer_hardware_encoder,
        freshly_tripped_fault,
        platform_supports_hardware_codecs(),
    )
}

fn host_hardware_codec_dto_for_platform(
    guard_state: &HardwareCodecGuardState,
    user_enabled: bool,
    configured_prefer_hardware_encoder: bool,
    freshly_tripped_fault: bool,
    platform_supported: bool,
) -> HostHardwareCodecDto {
    let base = HostHardwareCodecDto {
        mode: HostHardwareCodecModeDto::DisabledByEnvOrCli,
        user_enabled,
        hw_encoder: false,
        fault_code_hex: None,
        fault_stage: None,
        fault_reason: None,
        fault_recorded_at_unix: None,
        freshly_tripped_fault: false,
        platform_unsupported: None,
    };
    if matches!(
        guard_state,
        HardwareCodecGuardState::DisabledByEnv | HardwareCodecGuardState::DisabledByCli
    ) {
        return HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::DisabledByEnvOrCli,
            ..base
        };
    }
    if matches!(guard_state, HardwareCodecGuardState::DisabledByPolicy)
        || !configured_prefer_hardware_encoder
    {
        return HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::DisabledByPolicy,
            ..base
        };
    }
    if !user_enabled || matches!(guard_state, HardwareCodecGuardState::DisabledByUser) {
        return HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::DisabledByUser,
            ..base
        };
    }
    if !platform_supported {
        return HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::SoftwareOnlyNoHardware,
            hw_encoder: false,
            platform_unsupported: Some(true),
            ..base
        };
    }
    match guard_state {
        HardwareCodecGuardState::Active { hw_encoder, .. } => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::Active,
            hw_encoder: *hw_encoder,
            ..base
        },
        HardwareCodecGuardState::PlatformUnsupported => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::SoftwareOnlyNoHardware,
            hw_encoder: false,
            platform_unsupported: Some(true),
            ..base
        },
        HardwareCodecGuardState::SoftwareOnlyNoHardware => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::SoftwareOnlyNoHardware,
            ..base
        },
        HardwareCodecGuardState::TrippedByDriverFault(fault) => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::DriverFaultFallback,
            fault_code_hex: fault.exit_code_hex.clone(),
            fault_stage: Some(fault.stage.clone()),
            fault_reason: Some(fault.reason.clone()),
            fault_recorded_at_unix: Some(fault.recorded_at_unix),
            freshly_tripped_fault,
            ..base
        },
        HardwareCodecGuardState::ProbeUnavailable { stage, reason } => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::ProbeUnavailable,
            fault_stage: Some(stage.clone()),
            fault_reason: Some(reason.clone()),
            ..base
        },
        HardwareCodecGuardState::DisabledByEnv
        | HardwareCodecGuardState::DisabledByCli
        | HardwareCodecGuardState::DisabledByUser => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::DisabledByEnvOrCli,
            ..base
        },
        HardwareCodecGuardState::DisabledByPolicy => HostHardwareCodecDto {
            mode: HostHardwareCodecModeDto::DisabledByPolicy,
            ..base
        },
    }
}

fn publish_hardware_codec_outcome_locked(
    host: &HeadlessHostRuntime,
    user_enabled: bool,
    outcome: IsolatedCodecProbeOutcome,
    capabilities: ghostdesk_protocol::CodecCapabilities,
    platform_supported: bool,
) {
    let allow_hardware_encoder = host.configured_prefer_hardware_encoder
        && user_enabled
        && (host.has_encoder_override()
            || (platform_supported
                && !matches!(
                    outcome.guard_state,
                    HardwareCodecGuardState::PlatformUnsupported
                )
                && outcome.report.has_hardware_encoder()));
    host.prefer_hardware_encoder
        .store(allow_hardware_encoder, Ordering::Relaxed);
    host.orchestrator.update_host_capabilities(capabilities);
    ghostdesk_media::update_admitted_native_nvenc_codecs_from_report(&outcome.report);
    let dto = host_hardware_codec_dto_for_platform(
        &outcome.guard_state,
        user_enabled,
        host.configured_prefer_hardware_encoder,
        outcome.freshly_tripped_fault,
        platform_supported,
    );
    *host
        .hardware_codec_status
        .write()
        .unwrap_or_else(|p| p.into_inner()) = dto;
}

fn effective_platform_supports_hardware_codecs(host: &HeadlessHostRuntime) -> bool {
    platform_supports_hardware_codecs() || host.codec_probe_override.is_some()
}

pub(crate) fn publish_hardware_codec_outcome(
    host: &HeadlessHostRuntime,
    outcome: IsolatedCodecProbeOutcome,
) {
    let capabilities = outcome.report.host_capabilities();
    let prefs = host.runtime_prefs.lock().unwrap_or_else(|p| p.into_inner());
    publish_hardware_codec_outcome_locked(
        host,
        prefs.hardware_codec_enabled,
        outcome,
        capabilities,
        effective_platform_supports_hardware_codecs(host),
    );
}

fn publish_hardware_codec_outcome_if_generation(
    host: &HeadlessHostRuntime,
    generation: u64,
    deferred: ghostdesk_media::DeferredCodecProbeOutcome,
) -> bool {
    if host.codec_pref_generation.load(Ordering::Acquire) != generation {
        return false;
    }
    let capabilities = deferred.report().host_capabilities();
    let prefs = host.runtime_prefs.lock().unwrap_or_else(|p| p.into_inner());
    if host.codec_pref_generation.load(Ordering::Acquire) != generation {
        return false;
    }
    let outcome = ghostdesk_media::publish_deferred_codec_probe_outcome(deferred);
    publish_hardware_codec_outcome_locked(
        host,
        prefs.hardware_codec_enabled,
        outcome,
        capabilities,
        effective_platform_supports_hardware_codecs(host),
    );
    true
}

fn clear_fault_fields(status: &mut HostHardwareCodecDto) {
    status.fault_code_hex = None;
    status.fault_stage = None;
    status.fault_reason = None;
    status.fault_recorded_at_unix = None;
    status.freshly_tripped_fault = false;
}

fn converge_software_runtime(host: &HeadlessHostRuntime) {
    let report = ghostdesk_media::software_only_codec_probe_report();
    host.prefer_hardware_encoder.store(false, Ordering::Relaxed);
    host.orchestrator
        .update_host_capabilities(report.host_capabilities());
    ghostdesk_media::update_admitted_native_nvenc_codecs_from_report(&report);
}

pub(crate) fn apply_hardware_codec_preference(
    host: &Arc<HeadlessHostRuntime>,
    hw_enabled: bool,
    hw_pref_changed: bool,
    committed_generation: u64,
) {
    let prefs = host.runtime_prefs.lock().unwrap_or_else(|p| p.into_inner());
    if prefs.hardware_codec_enabled != hw_enabled
        || host.codec_pref_generation.load(Ordering::Acquire) != committed_generation
    {
        tracing::debug!(
            committed_generation,
            "Skipping the expired hardware encoding preference instant publish"
        );
        return;
    }
    let published = host
        .hardware_codec_status
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if hw_enabled
        && (!effective_platform_supports_hardware_codecs(host)
            || published.platform_unsupported == Some(true))
    {
        let externally_disabled = matches!(
            published.mode,
            ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByEnvOrCli
                | ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByPolicy
        );
        {
            let mut status = host
                .hardware_codec_status
                .write()
                .unwrap_or_else(|p| p.into_inner());
            status.user_enabled = true;
            status.hw_encoder = false;
            if !externally_disabled {
                status.mode =
                    ghostdesk_infrastructure::HostHardwareCodecModeDto::SoftwareOnlyNoHardware;
                status.platform_unsupported = Some(true);
            }
            clear_fault_fields(&mut status);
        }
        drop(prefs);
        converge_software_runtime(host);
        return;
    }
    if !hw_enabled {
        {
            let mut status = host
                .hardware_codec_status
                .write()
                .unwrap_or_else(|p| p.into_inner());
            let externally_disabled = matches!(
                status.mode,
                ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByEnvOrCli
                    | ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByPolicy
            );
            status.user_enabled = false;
            status.hw_encoder = false;
            if !externally_disabled {
                status.mode = ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByUser;
            }
            clear_fault_fields(&mut status);
        }
        drop(prefs);
        converge_software_runtime(host);
        return;
    }

    let unpublished_divergence = published.user_enabled != hw_enabled;
    let probe_unavailable_recovery = matches!(
        published.mode,
        ghostdesk_infrastructure::HostHardwareCodecModeDto::ProbeUnavailable
    );
    if !hw_pref_changed && !unpublished_divergence && !probe_unavailable_recovery {
        return;
    }
    let transitioning_from_disabled = hw_pref_changed
        || !published.user_enabled
        || published.mode == ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByUser;
    {
        let mut status = host
            .hardware_codec_status
            .write()
            .unwrap_or_else(|p| p.into_inner());
        status.user_enabled = true;
        let externally_disabled = matches!(
            status.mode,
            ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByEnvOrCli
                | ghostdesk_infrastructure::HostHardwareCodecModeDto::DisabledByPolicy
        );
        if transitioning_from_disabled && !externally_disabled {
            status.mode =
                ghostdesk_infrastructure::HostHardwareCodecModeDto::SoftwareOnlyNoHardware;
            status.hw_encoder = false;
            clear_fault_fields(&mut status);
        }
    }
    host.prefer_hardware_encoder.store(false, Ordering::Relaxed);
    drop(prefs);
    if transitioning_from_disabled {
        converge_software_runtime(host);
    }
    struct CodecProbeInflightGuard(Arc<HeadlessHostRuntime>);
    impl Drop for CodecProbeInflightGuard {
        fn drop(&mut self) {
            if self.0.codec_probe_inflight.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.0.codec_probe_settled.notify_waiters();
            }
        }
    }

    host.codec_probe_inflight.fetch_add(1, Ordering::AcqRel);
    let host_bg = Arc::clone(host);
    tokio::spawn(async move {
        let _inflight_guard = CodecProbeInflightGuard(Arc::clone(&host_bg));
        let _codec_guard = host_bg.codec_mutation_lock.lock().await;
        if let Err(err) = reprobe_hardware_codecs_and_refresh(&host_bg, false).await {
            tracing::warn!("Background hardware encoding probe failed: {err}");
        }
    });
}

fn reprobe_short_circuit_guard_state(
    configured_pref: bool,
    hw_pref: bool,
    platform_supported: bool,
) -> Option<HardwareCodecGuardState> {
    if is_hardware_codec_disabled_by_env() {
        Some(HardwareCodecGuardState::DisabledByEnv)
    } else if is_hardware_codec_disabled_by_cli() {
        Some(HardwareCodecGuardState::DisabledByCli)
    } else if !configured_pref {
        Some(HardwareCodecGuardState::DisabledByPolicy)
    } else if !hw_pref {
        Some(HardwareCodecGuardState::DisabledByUser)
    } else if !platform_supported {
        Some(HardwareCodecGuardState::PlatformUnsupported)
    } else {
        None
    }
}

pub(crate) async fn reprobe_hardware_codecs_and_refresh(
    host: &HeadlessHostRuntime,
    force_reprobe: bool,
) -> Result<(), String> {
    let loopback_only = host.loopback_only;
    let platform_supported = effective_platform_supports_hardware_codecs(host);
    let (generation, hw_pref) = {
        let prefs = host.runtime_prefs.lock().unwrap_or_else(|p| p.into_inner());
        let hw_pref = prefs.hardware_codec_enabled;
        if !loopback_only {
            ghostdesk_media::set_hardware_codec_user_enabled(hw_pref);
        }
        (host.codec_pref_generation.load(Ordering::Acquire), hw_pref)
    };
    let configured_pref = host.configured_prefer_hardware_encoder;
    if let Some(guard_state) =
        reprobe_short_circuit_guard_state(configured_pref, hw_pref, platform_supported)
    {
        let deferred = ghostdesk_media::DeferredCodecProbeOutcome::new(IsolatedCodecProbeOutcome {
            report: ghostdesk_media::software_only_codec_probe_report(),
            guard_state,
            freshly_tripped_fault: false,
        });
        if !publish_hardware_codec_outcome_if_generation(host, generation, deferred) {
            tracing::debug!(
                generation,
                "Discarding the expired hardware encoding short-circuit result"
            );
        }
        return Ok(());
    }

    let root = host.layout.root().to_path_buf();
    let probe_override = host.codec_probe_override.clone();
    let deferred = tokio::task::spawn_blocking(move || {
        if let Some(probe) = probe_override {
            return ghostdesk_media::DeferredCodecProbeOutcome::new(probe(force_reprobe));
        }
        if loopback_only {
            let report = ghostdesk_media::probe_local_codecs_unpublished();
            let guard_state =
                guard_state_from_probe_report(&report, platform_supports_hardware_codecs());
            return ghostdesk_media::DeferredCodecProbeOutcome::new(IsolatedCodecProbeOutcome {
                report,
                guard_state,
                freshly_tripped_fault: false,
            });
        }
        ghostdesk_media::probe_local_codecs_isolated_deferred(Some(&root), force_reprobe)
    })
    .await
    .map_err(|err| {
        format!("The background hardware codec probe task terminated abnormally: {err}")
    })?;
    if !publish_hardware_codec_outcome_if_generation(host, generation, deferred) {
        tracing::debug!(
            generation,
            "Discarding the expired hardware encoding probe result"
        );
    }
    Ok(())
}

pub fn apply_hardware_codec_reprobe_report(host: &HeadlessHostRuntime, report: &CodecProbeReport) {
    apply_hardware_codec_reprobe_report_for_platform(
        host,
        report,
        platform_supports_hardware_codecs(),
    );
}

#[doc(hidden)]
pub fn apply_hardware_codec_reprobe_report_for_platform(
    host: &HeadlessHostRuntime,
    report: &CodecProbeReport,
    platform_supported: bool,
) {
    let guard_state = guard_state_from_probe_report(report, platform_supported);
    let outcome = IsolatedCodecProbeOutcome {
        report: report.clone(),
        guard_state,
        freshly_tripped_fault: false,
    };
    let capabilities = outcome.report.host_capabilities();
    let prefs = host.runtime_prefs.lock().unwrap_or_else(|p| p.into_inner());
    publish_hardware_codec_outcome_locked(
        host,
        prefs.hardware_codec_enabled,
        outcome,
        capabilities,
        platform_supported,
    );
}
