//! @author kongweiguang

use ghostdesk_infrastructure::{HostHardwareCodecModeDto, HostServiceSnapshot};
use ghostdesk_ui::{HardwareCodecMode, HardwareCodecStatusSnapshot, bridge::HardwareCodecSource};

fn local_decoder_ready(local: &HardwareCodecStatusSnapshot) -> bool {
    local.mode == HardwareCodecMode::Active && local.hw_decoder
}

fn disconnected_delegated_snapshot(
    local: &HardwareCodecStatusSnapshot,
    local_hw_decoder: bool,
) -> HardwareCodecStatusSnapshot {
    HardwareCodecStatusSnapshot {
        mode: local.mode,
        hw_encoder: false,
        hw_decoder: local_hw_decoder,
        fault_code_hex: local.fault_code_hex.clone(),
        fault_reason: local.fault_reason.clone(),
        freshly_tripped_fault: local.freshly_tripped_fault,
        source: local.source,
        service_delegated: true,
        service_connected: false,
        service_legacy_no_codec_dto: false,
        fault_recorded_at_unix: local.fault_recorded_at_unix,
    }
}

fn legacy_online_delegated_snapshot(
    local: &HardwareCodecStatusSnapshot,
    local_hw_decoder: bool,
) -> HardwareCodecStatusSnapshot {
    HardwareCodecStatusSnapshot {
        mode: local.mode,
        hw_encoder: false,
        hw_decoder: local_hw_decoder,
        fault_code_hex: local.fault_code_hex.clone(),
        fault_reason: local.fault_reason.clone(),
        freshly_tripped_fault: local.freshly_tripped_fault,
        source: local.source,
        service_delegated: true,
        service_connected: true,
        service_legacy_no_codec_dto: true,
        fault_recorded_at_unix: local.fault_recorded_at_unix,
    }
}

fn disabled_by_user_snapshot(source: HardwareCodecSource) -> HardwareCodecStatusSnapshot {
    HardwareCodecStatusSnapshot {
        mode: HardwareCodecMode::DisabledByUser,
        hw_encoder: false,
        hw_decoder: false,
        fault_code_hex: None,
        fault_reason: None,
        freshly_tripped_fault: false,
        source,
        service_delegated: true,
        service_connected: true,
        service_legacy_no_codec_dto: false,
        fault_recorded_at_unix: None,
    }
}

pub fn merge_hardware_codec_status(
    local: &HardwareCodecStatusSnapshot,
    service_delegated: bool,
    service_online: bool,
    service_snapshot: Option<&HostServiceSnapshot>,
) -> HardwareCodecStatusSnapshot {
    if !service_delegated {
        return HardwareCodecStatusSnapshot {
            source: HardwareCodecSource::Local,
            service_delegated: false,
            service_connected: false,
            service_legacy_no_codec_dto: false,
            ..local.clone()
        };
    }
    let local_hw_decoder = local_decoder_ready(local);
    let service = if service_online {
        service_snapshot.and_then(|snap| snap.hardware_codec.as_ref())
    } else {
        None
    };
    let Some(service) = service else {
        if service_online && service_snapshot.is_some() {
            return legacy_online_delegated_snapshot(local, local_hw_decoder);
        }
        return disconnected_delegated_snapshot(local, local_hw_decoder);
    };

    let service_policy = service.mode == HostHardwareCodecModeDto::DisabledByPolicy;
    let local_policy = local.mode == HardwareCodecMode::DisabledByPolicy;
    let service_external =
        service_policy || service.mode == HostHardwareCodecModeDto::DisabledByEnvOrCli;
    let local_external = local_policy || local.mode == HardwareCodecMode::DisabledByEnvOrCli;
    if service_external || local_external {
        let source = match (service_external, local_external) {
            (true, true) => HardwareCodecSource::Both,
            (true, false) => HardwareCodecSource::HostService,
            (false, true) => HardwareCodecSource::Local,
            (false, false) => unreachable!(
                "The outer condition guarantees at least one side is disabled externally"
            ),
        };
        let service_hw_encoder =
            service.mode == HostHardwareCodecModeDto::Active && service.hw_encoder;
        let mode = if service_policy || local_policy {
            HardwareCodecMode::DisabledByPolicy
        } else {
            HardwareCodecMode::DisabledByEnvOrCli
        };
        return HardwareCodecStatusSnapshot {
            mode,
            hw_encoder: if service_external {
                false
            } else {
                service_hw_encoder
            },
            hw_decoder: if local_external {
                false
            } else {
                local_hw_decoder
            },
            fault_code_hex: None,
            fault_reason: None,
            freshly_tripped_fault: false,
            source,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: None,
        };
    }

    let service_user_disabled = service.mode == HostHardwareCodecModeDto::DisabledByUser;
    let local_user_disabled = local.mode == HardwareCodecMode::DisabledByUser;
    if service_user_disabled || local_user_disabled {
        let source = if service_user_disabled && local_user_disabled {
            HardwareCodecSource::Both
        } else if service_user_disabled {
            HardwareCodecSource::HostService
        } else {
            HardwareCodecSource::Local
        };
        return disabled_by_user_snapshot(source);
    }

    let service_platform_unsupported = service.platform_unsupported == Some(true);
    let local_platform_unsupported = local.mode == HardwareCodecMode::PlatformUnsupported;
    if service_platform_unsupported || local_platform_unsupported {
        let source = match (service_platform_unsupported, local_platform_unsupported) {
            (true, true) => HardwareCodecSource::Both,
            (true, false) => HardwareCodecSource::HostService,
            (false, true) => HardwareCodecSource::Local,
            (false, false) => unreachable!(
                "The outer condition guarantees at least one side's platform is unsupported"
            ),
        };
        return HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::PlatformUnsupported,
            hw_encoder: !service_platform_unsupported
                && service.mode == HostHardwareCodecModeDto::Active
                && service.hw_encoder,
            hw_decoder: !local_platform_unsupported && local_decoder_ready(local),
            fault_code_hex: None,
            fault_reason: None,
            freshly_tripped_fault: false,
            source,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: None,
        };
    }

    let service_hw_encoder = service.mode == HostHardwareCodecModeDto::Active && service.hw_encoder;
    let service_driver_fault = service.mode == HostHardwareCodecModeDto::DriverFaultFallback;
    let local_driver_fault = local.mode == HardwareCodecMode::DriverFaultFallback;

    if service_driver_fault {
        let source = if local_driver_fault {
            HardwareCodecSource::Both
        } else {
            HardwareCodecSource::HostService
        };
        return HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::DriverFaultFallback,
            hw_encoder: false,
            hw_decoder: local_hw_decoder,
            fault_code_hex: service.fault_code_hex.clone(),
            fault_reason: service.fault_reason.clone(),
            freshly_tripped_fault: service.freshly_tripped_fault
                || (local_driver_fault && local.freshly_tripped_fault),
            source,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: service.fault_recorded_at_unix,
        };
    }
    if local_driver_fault {
        let service_probe_unavailable = service.mode == HostHardwareCodecModeDto::ProbeUnavailable;
        let source = HardwareCodecSource::Local;
        return HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::DriverFaultFallback,
            hw_encoder: if service_probe_unavailable {
                false
            } else {
                service_hw_encoder
            },
            hw_decoder: false,
            fault_code_hex: local.fault_code_hex.clone(),
            fault_reason: local.fault_reason.clone(),
            freshly_tripped_fault: local.freshly_tripped_fault,
            source,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: local.fault_recorded_at_unix,
        };
    }
    if service.mode == HostHardwareCodecModeDto::ProbeUnavailable {
        let source = if local.mode == HardwareCodecMode::ProbeUnavailable {
            HardwareCodecSource::Both
        } else {
            HardwareCodecSource::HostService
        };
        return HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::ProbeUnavailable,
            hw_encoder: false,
            hw_decoder: local_hw_decoder,
            fault_code_hex: service.fault_code_hex.clone(),
            fault_reason: service.fault_reason.clone(),
            freshly_tripped_fault: service.freshly_tripped_fault,
            source,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: service.fault_recorded_at_unix,
        };
    }
    if local.mode == HardwareCodecMode::ProbeUnavailable {
        return HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::ProbeUnavailable,
            hw_encoder: service_hw_encoder,
            hw_decoder: false,
            fault_code_hex: local.fault_code_hex.clone(),
            fault_reason: local.fault_reason.clone(),
            freshly_tripped_fault: local.freshly_tripped_fault,
            source: HardwareCodecSource::Local,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: local.fault_recorded_at_unix,
        };
    }

    if service_hw_encoder || local_hw_decoder {
        HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::Active,
            hw_encoder: service_hw_encoder,
            hw_decoder: local_hw_decoder,
            fault_code_hex: None,
            fault_reason: None,
            freshly_tripped_fault: false,
            source: HardwareCodecSource::Local,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: None,
        }
    } else {
        HardwareCodecStatusSnapshot {
            mode: HardwareCodecMode::NoHardwareDetected,
            hw_encoder: false,
            hw_decoder: false,
            fault_code_hex: None,
            fault_reason: None,
            freshly_tripped_fault: false,
            source: HardwareCodecSource::Local,
            service_delegated: true,
            service_connected: true,
            service_legacy_no_codec_dto: false,
            fault_recorded_at_unix: None,
        }
    }
}
