//! @author kongweiguang

use std::{sync::Arc, time::Duration};

use ghostdesk_domain::VideoCodecKind;
use ghostdesk_host::HeadlessHostRuntime;
use ghostdesk_infrastructure::{
    DataDirLayout, HostHardwareCodecModeDto, HostServiceConfigPatch, HostServiceRequest,
    HostServiceResponse,
};
use ghostdesk_media::{
    CodecBackendKind, CodecDescriptor, CodecProbeReport, HardwareCodecGuardState,
    IsolatedCodecProbeOutcome, build_capabilities_from_descriptors,
};
use tempfile::tempdir;

use super::{CONTROL_IPC_TEST_LOCK, execute_wire, shutdown, test_config};

fn hardware_probe_report() -> CodecProbeReport {
    let encoders = vec![
        CodecDescriptor {
            codec: VideoCodecKind::H264,
            backend: CodecBackendKind::NvencNative,
            friendly_name: "Test NVENC H.264".to_owned(),
            is_hardware: true,
            score: CodecBackendKind::NvencNative.priority_score(),
        },
        CodecDescriptor {
            codec: VideoCodecKind::H264,
            backend: CodecBackendKind::OpenH264Software,
            friendly_name: "OpenH264 Software Encoder".to_owned(),
            is_hardware: false,
            score: CodecBackendKind::OpenH264Software.priority_score(),
        },
    ];
    let decoders = vec![CodecDescriptor {
        codec: VideoCodecKind::H264,
        backend: CodecBackendKind::D3d11vaNative,
        friendly_name: "Test D3D11VA H.264".to_owned(),
        is_hardware: true,
        score: CodecBackendKind::D3d11vaNative.priority_score(),
    }];
    let capabilities = build_capabilities_from_descriptors(&encoders, &decoders);
    CodecProbeReport {
        encoders,
        decoders,
        capabilities,
        preprobed_format_support: None,
    }
}

pub(super) struct CodecGuardReset;

impl CodecGuardReset {
    pub(super) fn new() -> Self {
        Self::reset();
        Self
    }

    fn reset() {
        ghostdesk_media::set_hardware_codec_driver_fault(None);
        ghostdesk_media::set_hardware_codec_disabled_by_cli(false);
        ghostdesk_media::set_hardware_codec_user_enabled(true);
        ghostdesk_media::clear_hardware_codec_probe_unavailable();
        ghostdesk_media::set_guard_state_snapshot(HardwareCodecGuardState::SoftwareOnlyNoHardware);
        ghostdesk_media::clear_admitted_native_nvenc_codecs();
    }
}

impl Drop for CodecGuardReset {
    fn drop(&mut self) {
        Self::reset();
    }
}

#[tokio::test]
async fn stale_active_probe_cannot_override_disable_and_ordinary_update_stays_unblocked() {
    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;
    let _guard_reset = CodecGuardReset::new();
    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let mut config = test_config(&layout);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let probe_barrier = Arc::clone(&barrier);
    config.codec_probe_override = Some(Arc::new(move |_| {
        probe_barrier.wait();
        probe_barrier.wait();
        let report = hardware_probe_report();
        let guard_state = HardwareCodecGuardState::Active {
            hw_encoder: report.has_hardware_encoder(),
            hw_decoder: report.has_hardware_decoder(),
        };
        IsolatedCodecProbeOutcome {
            report,
            guard_state,
            freshly_tripped_fault: false,
        }
    }));
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), config)
        .await
        .expect("start host");

    let (initial_disable, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            hardware_codec_enabled: Some(false),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(initial_disable, HostServiceResponse::Ok);
    let (enabling, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            hardware_codec_enabled: Some(true),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(enabling, HostServiceResponse::Ok);
    let started = Arc::clone(&barrier);
    tokio::task::spawn_blocking(move || started.wait())
        .await
        .expect("wait until probe starts");

    let (transition, _) = execute_wire(&host, HostServiceRequest::GetSnapshot).await;
    let HostServiceResponse::Snapshot(transition) = transition else {
        panic!("expected snapshot");
    };
    let transition_hw = transition.hardware_codec.expect("transition codec DTO");
    assert!(transition_hw.user_enabled);
    assert_eq!(
        transition_hw.mode,
        HostHardwareCodecModeDto::SoftwareOnlyNoHardware
    );
    assert_eq!(transition_hw.fault_stage, None);
    assert_eq!(transition_hw.fault_reason, None);

    let ordinary = tokio::time::timeout(
        Duration::from_secs(1),
        execute_wire(
            &host,
            HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
                device_name: Some("Unblocked-Name".to_owned()),
                keep_virtual_displays_on_disconnect: Some(true),
                ..HostServiceConfigPatch::default()
            }),
        ),
    )
    .await
    .expect("ordinary UpdateConfig was blocked by hardware codec probe");
    assert_eq!(ordinary.0, HostServiceResponse::Ok);

    let (disabled, _) = tokio::time::timeout(
        Duration::from_secs(1),
        execute_wire(
            &host,
            HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
                hardware_codec_enabled: Some(false),
                ..HostServiceConfigPatch::default()
            }),
        ),
    )
    .await
    .expect("concurrent disable was blocked by stale probe");
    assert_eq!(disabled, HostServiceResponse::Ok);
    let expected_software_caps =
        ghostdesk_media::software_only_codec_probe_report().host_capabilities();
    assert_eq!(
        host.orchestrator().host_capabilities(),
        expected_software_caps
    );
    assert!(!host.prefer_hardware_encoder());
    assert!(!ghostdesk_media::is_native_nvenc_admitted_for(
        VideoCodecKind::H264
    ));

    let release = Arc::clone(&barrier);
    tokio::task::spawn_blocking(move || release.wait())
        .await
        .expect("release probe");
    host.wait_for_codec_mutation_idle().await;
    assert!(!host.prefer_hardware_encoder());
    assert_eq!(
        host.orchestrator().host_capabilities(),
        expected_software_caps
    );
    assert!(!ghostdesk_media::is_native_nvenc_admitted_for(
        VideoCodecKind::H264
    ));
    let (final_response, _) = execute_wire(&host, HostServiceRequest::GetSnapshot).await;
    let HostServiceResponse::Snapshot(final_snapshot) = final_response else {
        panic!("expected snapshot");
    };
    assert_eq!(final_snapshot.host_name, "Unblocked-Name");
    let final_hw = final_snapshot.hardware_codec.expect("final codec DTO");
    assert!(!final_hw.user_enabled);
    assert_eq!(final_hw.mode, HostHardwareCodecModeDto::DisabledByUser);
    assert!(!final_hw.hw_encoder);
    assert_eq!(final_hw.fault_stage, None);
    assert_eq!(final_hw.fault_reason, None);
    shutdown(&host).await;
}

#[tokio::test]
async fn await_hardware_codec_probe_waits_for_inflight_probe_and_exposes_settled_snapshot() {
    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;
    let _guard_reset = CodecGuardReset::new();
    let dir = tempdir().expect("tempdir");
    let layout = DataDirLayout::from_root(dir.path().to_path_buf()).expect("layout");
    let mut config = test_config(&layout);
    let entered = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let probe_entered = Arc::clone(&entered);
    let probe_release = Arc::clone(&release);
    config.codec_probe_override = Some(Arc::new(move |_| {
        probe_entered.wait();
        probe_release.wait();
        let report = hardware_probe_report();
        let guard_state = HardwareCodecGuardState::Active {
            hw_encoder: report.has_hardware_encoder(),
            hw_decoder: report.has_hardware_decoder(),
        };
        IsolatedCodecProbeOutcome {
            report,
            guard_state,
            freshly_tripped_fault: false,
        }
    }));
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), config)
        .await
        .expect("start host");

    let (initial_disable, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            hardware_codec_enabled: Some(false),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(initial_disable, HostServiceResponse::Ok);

    let (enabling, _) = execute_wire(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            hardware_codec_enabled: Some(true),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(enabling, HostServiceResponse::Ok);

    let wait_entered = Arc::clone(&entered);
    tokio::task::spawn_blocking(move || wait_entered.wait())
        .await
        .expect("wait probe entered");

    let host_for_await = Arc::clone(&host);
    let await_task = tokio::spawn(async move {
        execute_wire(&host_for_await, HostServiceRequest::AwaitHardwareCodecProbe).await
    });
    tokio::task::yield_now().await;
    assert!(
        !await_task.is_finished(),
        "AwaitHardwareCodecProbe must not return early before in-flight hardware probe completes"
    );

    let release_probe = Arc::clone(&release);
    tokio::task::spawn_blocking(move || release_probe.wait())
        .await
        .expect("release probe");

    let (await_resp, _) = tokio::time::timeout(Duration::from_secs(3), await_task)
        .await
        .expect("AwaitHardwareCodecProbe completes")
        .expect("await_task join");
    assert_eq!(await_resp, HostServiceResponse::Ok);

    let (final_resp, _) = execute_wire(&host, HostServiceRequest::GetSnapshot).await;
    let HostServiceResponse::Snapshot(final_snap) = final_resp else {
        panic!("expected snapshot");
    };
    let final_hw = final_snap.hardware_codec.expect("final codec DTO");
    assert_eq!(final_hw.mode, HostHardwareCodecModeDto::Active);
    assert!(final_hw.hw_encoder);
    shutdown(&host).await;
}

#[tokio::test]
async fn hardware_codec_allowed_guard_blocks_when_user_disabled() {
    let _lock = CONTROL_IPC_TEST_LOCK.lock().await;
    let _guard_reset = CodecGuardReset::new();
    ghostdesk_media::set_hardware_codec_user_enabled(true);
    assert!(ghostdesk_media::is_hardware_codec_allowed());
    ghostdesk_media::set_hardware_codec_user_enabled(false);
    assert!(!ghostdesk_media::is_hardware_codec_allowed());
}
