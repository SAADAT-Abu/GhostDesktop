//! @author kongweiguang

use std::{
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::ShutdownDeadline;
use ghostdesk_domain::VideoCodecKind;
use ghostdesk_host::{
    HeadlessHostConfig, HeadlessHostRuntime,
    control_ipc::{
        apply_hardware_codec_reprobe_report_for_platform, build_snapshot, execute_control_request,
    },
};
use ghostdesk_infrastructure::{
    DataDirLayout, HostHardwareCodecModeDto, HostServiceConfigPatch, HostServiceRequest,
    HostServiceResponse, LocalSealedKeyFileProvider,
};
use ghostdesk_media::{
    CodecBackendKind, CodecDescriptor, CodecProbeReport, HardwareCodecFaultRecord,
    HardwareCodecGuardState, IsolatedCodecProbeOutcome, build_capabilities_from_descriptors,
    clear_admitted_native_nvenc_codecs, clear_hardware_codec_probe_unavailable,
    current_gpu_driver_fingerprint, set_guard_state_snapshot, set_hardware_codec_disabled_by_cli,
    set_hardware_codec_driver_fault, set_hardware_codec_probe_unavailable,
    set_hardware_codec_user_enabled, software_only_codec_probe_report,
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static HOST_RECOVERY_TEST_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

struct HostGuardResetOnDrop;

impl Drop for HostGuardResetOnDrop {
    fn drop(&mut self) {
        set_hardware_codec_driver_fault(None);
        set_hardware_codec_disabled_by_cli(false);
        set_hardware_codec_user_enabled(true);
        clear_hardware_codec_probe_unavailable();
        set_guard_state_snapshot(HardwareCodecGuardState::SoftwareOnlyNoHardware);
        clear_admitted_native_nvenc_codecs();
    }
}

fn hardware_probe_report() -> CodecProbeReport {
    let encoders = vec![
        CodecDescriptor {
            codec: VideoCodecKind::H264,
            backend: CodecBackendKind::MfQsv,
            friendly_name: "Test QSV H.264".to_owned(),
            is_hardware: true,
            score: CodecBackendKind::MfQsv.priority_score(),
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

fn apply_hardware_codec_reprobe_report(host: &HeadlessHostRuntime, report: &CodecProbeReport) {
    apply_hardware_codec_reprobe_report_for_platform(host, report, true);
}

fn trip_in_memory_driver_fault() {
    set_hardware_codec_driver_fault(Some(HardwareCodecFaultRecord {
        exit_code: Some(0xC000_0094u32 as i32),
        exit_code_hex: Some("0xC0000094".to_owned()),
        stage: "test_driver_crash".to_owned(),
        reason: "Simulated driver crash".to_owned(),
        gpu_fingerprint: current_gpu_driver_fingerprint(),
        recorded_at_unix: 1,
    }));
}

fn isolated_config(
    layout: DataDirLayout,
    prefer_hardware_encoder: bool,
    prefer_vram_zero_copy: bool,
) -> HeadlessHostConfig {
    let mut cfg = HeadlessHostConfig::production(layout.clone(), true);
    cfg.master_key_provider = Some(Arc::new(LocalSealedKeyFileProvider::new(
        layout.local_vault_key_path(),
    )));
    cfg.displays_override = Some(Vec::new());
    cfg.prefer_hardware_encoder = prefer_hardware_encoder;
    cfg.prefer_vram_zero_copy = prefer_vram_zero_copy;
    cfg.enable_audio_capture = false;
    cfg
}

async fn shutdown_host(host: &HeadlessHostRuntime) -> TestResult {
    host.shutdown(ShutdownDeadline::from_timeout(Duration::from_secs(4)))
        .await?;
    Ok(())
}

#[tokio::test]
async fn software_startup_recovers_vram_for_new_sessions() -> TestResult {
    let _lock = HOST_RECOVERY_TEST_LOCK.lock().await;
    let _reset = HostGuardResetOnDrop;
    set_hardware_codec_driver_fault(None);
    set_hardware_codec_disabled_by_cli(false);
    set_hardware_codec_user_enabled(true);
    clear_hardware_codec_probe_unavailable();
    clear_admitted_native_nvenc_codecs();
    let temp = TempDir::new()?;
    let layout = DataDirLayout::from_root(temp.path().to_path_buf())?;
    trip_in_memory_driver_fault();

    let cfg = isolated_config(layout, true, true);
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg).await?;
    assert!(host.configured_prefer_hardware_encoder());
    assert!(host.configured_prefer_vram_zero_copy());
    assert!(
        !host.effective_session_prefer_hardware_encoder(),
        "startup driver fault circuit-breaker must fall back to software encoding"
    );
    assert!(
        !host.effective_session_prefer_vram_zero_copy(),
        "VRAM zero-copy must be disabled together with hardware encoding during software fallback"
    );

    set_hardware_codec_driver_fault(None);
    assert!(
        !host.effective_session_prefer_hardware_encoder(),
        "must not re-enable hardware encoding after fault clears before reprobe completes"
    );
    let report = hardware_probe_report();
    apply_hardware_codec_reprobe_report(&host, &report);
    assert!(
        host.effective_session_prefer_hardware_encoder(),
        "next session must restore hardware encoding after in-process reprobe succeeds"
    );
    assert!(
        host.effective_session_prefer_vram_zero_copy(),
        "in-process reprobe success must restore configured VRAM zero-copy instead of keeping it permanently blocked by startup fallback"
    );

    shutdown_host(&host).await?;
    set_hardware_codec_driver_fault(None);
    clear_admitted_native_nvenc_codecs();
    Ok(())
}

#[tokio::test]
async fn explicit_vram_disable_survives_reprobe() -> TestResult {
    let _lock = HOST_RECOVERY_TEST_LOCK.lock().await;
    let _reset = HostGuardResetOnDrop;
    set_hardware_codec_driver_fault(None);
    set_hardware_codec_disabled_by_cli(false);
    set_hardware_codec_user_enabled(true);
    clear_hardware_codec_probe_unavailable();
    clear_admitted_native_nvenc_codecs();
    let temp = TempDir::new()?;
    let layout = DataDirLayout::from_root(temp.path().to_path_buf())?;
    trip_in_memory_driver_fault();

    let cfg = isolated_config(layout, true, false);
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg).await?;
    assert!(host.configured_prefer_hardware_encoder());
    assert!(!host.configured_prefer_vram_zero_copy());
    assert!(!host.effective_session_prefer_hardware_encoder());
    assert!(!host.effective_session_prefer_vram_zero_copy());

    set_hardware_codec_driver_fault(None);
    let report = hardware_probe_report();
    apply_hardware_codec_reprobe_report(&host, &report);
    assert!(host.effective_session_prefer_hardware_encoder());
    assert!(
        !host.effective_session_prefer_vram_zero_copy(),
        "explicit VRAM zero-copy disable config must persist across reprobe"
    );

    shutdown_host(&host).await?;
    set_hardware_codec_driver_fault(None);
    clear_admitted_native_nvenc_codecs();
    Ok(())
}

#[tokio::test]
async fn probe_unavailable_recovery_restores_effective_session_hardware_and_vram() -> TestResult {
    let _lock = HOST_RECOVERY_TEST_LOCK.lock().await;
    let _reset = HostGuardResetOnDrop;
    set_hardware_codec_driver_fault(None);
    set_hardware_codec_disabled_by_cli(false);
    set_hardware_codec_user_enabled(true);
    clear_hardware_codec_probe_unavailable();
    clear_admitted_native_nvenc_codecs();
    set_hardware_codec_probe_unavailable(
        "hardware_encoder_admission".to_owned(),
        "Simulated temporary probe timeout".to_owned(),
    );

    let temp = TempDir::new()?;
    let layout = DataDirLayout::from_root(temp.path().to_path_buf())?;
    let cfg = isolated_config(layout, true, true);
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg).await?;
    assert!(
        !host.effective_session_prefer_hardware_encoder(),
        "hardware encoding must be forced off for the next session during ProbeUnavailable"
    );
    assert!(
        !host.effective_session_prefer_vram_zero_copy(),
        "VRAM zero-copy must be disabled together during ProbeUnavailable"
    );

    clear_hardware_codec_probe_unavailable();
    let report = hardware_probe_report();
    apply_hardware_codec_reprobe_report(&host, &report);
    assert!(
        host.effective_session_prefer_hardware_encoder(),
        "next session must restore hardware encoding after recovery report is published"
    );
    assert!(
        host.effective_session_prefer_vram_zero_copy(),
        "configured VRAM zero-copy must be restored after recovery report is published"
    );

    shutdown_host(&host).await?;
    Ok(())
}

#[tokio::test]
async fn configured_hardware_disable_survives_reprobe() -> TestResult {
    let _lock = HOST_RECOVERY_TEST_LOCK.lock().await;
    let _reset = HostGuardResetOnDrop;
    set_hardware_codec_driver_fault(None);
    set_hardware_codec_disabled_by_cli(false);
    set_hardware_codec_user_enabled(true);
    clear_hardware_codec_probe_unavailable();
    clear_admitted_native_nvenc_codecs();
    let temp = TempDir::new()?;
    let layout = DataDirLayout::from_root(temp.path().to_path_buf())?;

    let cfg = isolated_config(layout, false, true);
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg).await?;
    assert!(!host.configured_prefer_hardware_encoder());
    assert!(host.configured_prefer_vram_zero_copy());
    assert!(!host.effective_session_prefer_hardware_encoder());
    assert!(!host.effective_session_prefer_vram_zero_copy());

    let report = hardware_probe_report();
    apply_hardware_codec_reprobe_report(&host, &report);
    assert!(
        !host.effective_session_prefer_hardware_encoder(),
        "host with hardware encoding explicitly disabled must not re-enable it on reprobe report"
    );
    assert!(!host.effective_session_prefer_vram_zero_copy());

    let (response, _) = ghostdesk_host::control_ipc::execute_control_request(
        &host,
        HostServiceRequest::ReprobeHardwareCodecs,
    )
    .await;
    assert_eq!(response, HostServiceResponse::Ok);
    assert!(!host.effective_session_prefer_hardware_encoder());
    assert!(!host.effective_session_prefer_vram_zero_copy());

    shutdown_host(&host).await?;
    Ok(())
}

#[tokio::test]
async fn platform_unsupported_dto_and_reenable_short_circuit_are_published() -> TestResult {
    let _lock = HOST_RECOVERY_TEST_LOCK.lock().await;
    let _reset = HostGuardResetOnDrop;
    set_hardware_codec_driver_fault(None);
    set_hardware_codec_disabled_by_cli(false);
    set_hardware_codec_user_enabled(true);
    clear_hardware_codec_probe_unavailable();
    trip_in_memory_driver_fault();

    let temp = TempDir::new()?;
    let layout = DataDirLayout::from_root(temp.path().to_path_buf())?;
    let mut cfg = isolated_config(layout, true, false);
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let calls_for_probe = Arc::clone(&probe_calls);
    cfg.codec_probe_override = Some(Arc::new(move |_| {
        calls_for_probe.fetch_add(1, Ordering::SeqCst);
        IsolatedCodecProbeOutcome {
            report: software_only_codec_probe_report(),
            guard_state: HardwareCodecGuardState::PlatformUnsupported,
            freshly_tripped_fault: false,
        }
    }));
    let host = HeadlessHostRuntime::start(&tokio::runtime::Handle::current(), cfg).await?;

    let (response, _) =
        execute_control_request(&host, HostServiceRequest::ReprobeHardwareCodecs).await;
    assert_eq!(response, HostServiceResponse::Ok);
    let published = build_snapshot(&host)
        .hardware_codec
        .expect("platform result must publish a codec DTO");
    assert_eq!(
        published.mode,
        HostHardwareCodecModeDto::SoftwareOnlyNoHardware
    );
    assert_eq!(published.platform_unsupported, Some(true));
    assert!(!published.hw_encoder);
    let calls_after_probe = probe_calls.load(Ordering::SeqCst);

    let (response, _) = execute_control_request(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            hardware_codec_enabled: Some(false),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(response, HostServiceResponse::Ok);
    let disabled = build_snapshot(&host)
        .hardware_codec
        .expect("disabled codec DTO");
    assert_eq!(disabled.mode, HostHardwareCodecModeDto::DisabledByUser);

    let (response, _) = execute_control_request(
        &host,
        HostServiceRequest::UpdateConfig(HostServiceConfigPatch {
            hardware_codec_enabled: Some(true),
            ..HostServiceConfigPatch::default()
        }),
    )
    .await;
    assert_eq!(response, HostServiceResponse::Ok);
    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        calls_after_probe,
        "re-enabling an unsupported platform must not start another probe"
    );
    let enabled = build_snapshot(&host)
        .hardware_codec
        .expect("re-enabled codec DTO");
    assert_eq!(
        enabled.mode,
        HostHardwareCodecModeDto::SoftwareOnlyNoHardware
    );
    assert_eq!(enabled.platform_unsupported, Some(true));

    shutdown_host(&host).await?;
    Ok(())
}
