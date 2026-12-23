//! @author kongweiguang

#[cfg(target_os = "macos")]
use std::sync::Arc;

use ghostdesk_application::ports::media::{EncoderConfig, H264ProfileHint};
use ghostdesk_domain::VideoCodecKind;
#[cfg(any(windows, target_os = "macos"))]
use ghostdesk_media::EffectiveVideoFormat;
#[cfg(any(windows, target_os = "macos"))]
use ghostdesk_media::HostMediaRunner;
use ghostdesk_media::{FrameBufferPool, HostMediaConfig};
#[cfg(any(windows, target_os = "macos"))]
use tracing::{info, warn};

use super::StartedHostMedia;

#[cfg(any(windows, target_os = "macos"))]
fn hardware_effective_format(
    codec: VideoCodecKind,
    enc_cfg: &EncoderConfig,
) -> EffectiveVideoFormat {
    let mut effective = EffectiveVideoFormat::baseline_for(codec, enc_cfg);
    effective.hw_accelerated = true;
    effective
}

pub(super) fn try_spawn_zero_copy_host_runner(
    prefer_vram: bool,
    prefer_hw: bool,
    codec: VideoCodecKind,
    enc_cfg: &EncoderConfig,
    h264_hint: H264ProfileHint,
    media_config: &HostMediaConfig,
    pool: &FrameBufferPool,
) -> Option<StartedHostMedia> {
    if !prefer_vram || !prefer_hw || !ghostdesk_media::is_hardware_codec_allowed() {
        return None;
    }

    #[cfg(windows)]
    if !ghostdesk_media::is_windows_remote_session() {
        let mut skip_mf_vram = false;
        if let Some(created) = ghostdesk_media::try_native_nvenc_if_admitted(
            codec,
            ghostdesk_media::is_native_nvenc_dll_available,
            || {
                ghostdesk_media::NvencNativeEncoder::new_with_profile_hint(
                    codec,
                    enc_cfg.clone(),
                    h264_hint,
                )
            },
        ) {
            match created {
                Ok(native_encoder) => {
                    match HostMediaRunner::spawn_native_nvenc_zero_copy(
                        native_encoder,
                        media_config.clone(),
                        pool.clone(),
                    ) {
                        Ok(runner) => {
                            info!(
                                ?codec,
                                width = enc_cfg.width,
                                height = enc_cfg.height,
                                fps = enc_cfg.target_fps,
                                "The headless host enabled the native NVIDIA NVENC zero-copy video memory encoding pipeline"
                            );
                            return Some(StartedHostMedia {
                                runner,
                                effective: hardware_effective_format(codec, enc_cfg),
                                encoder_config: enc_cfg.clone(),
                                hw_encode: true,
                                capture_backend: "DXGI",
                            });
                        }
                        Err(err) => {
                            if ghostdesk_media::is_dxgi_capture_unsupported_error(&err) {
                                skip_mf_vram = true;
                                warn!(
                                    "Native NVENC zero-copy failed because DXGI capture is unsupported; falling back directly to the standard capture encoding path: {err}"
                                );
                            } else {
                                warn!(
                                    "The native NVENC zero-copy video memory pipeline failed to start; falling back to MF hardware zero-copy: {err}"
                                );
                            }
                        }
                    }
                }
                Err(err) => warn!(
                    "Native NVENC initialization failed; falling back to MF hardware zero-copy: {err}"
                ),
            }
        }

        if !skip_mf_vram {
            match ghostdesk_media::MfHardwareEncoder::new_with_profile_hint(
                codec,
                enc_cfg.clone(),
                h264_hint,
            ) {
                Ok(hw_encoder) => {
                    match HostMediaRunner::spawn_vram_zero_copy(
                        hw_encoder,
                        media_config.clone(),
                        pool.clone(),
                    ) {
                        Ok(runner) => {
                            info!(
                                ?codec,
                                width = enc_cfg.width,
                                height = enc_cfg.height,
                                fps = enc_cfg.target_fps,
                                "The headless host enabled the Windows MF hardware MFT zero-copy video memory encoding pipeline"
                            );
                            return Some(StartedHostMedia {
                                runner,
                                effective: hardware_effective_format(codec, enc_cfg),
                                encoder_config: enc_cfg.clone(),
                                hw_encode: true,
                                capture_backend: "DXGI",
                            });
                        }
                        Err(err) => {
                            warn!(
                                "The MF hardware MFT zero-copy pipeline failed to start; falling back to the standard capture encoding path: {err}"
                            );
                        }
                    }
                }
                Err(err) => warn!(
                    "Media Foundation hardware encoder initialization failed; falling back to the standard encoder factory: {err}"
                ),
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let bp_probe: Option<ghostdesk_media::MacEncodeBackpressureProbe> =
            media_config.backpressure_hook.clone().map(|hook| {
                Arc::new(move || hook.is_backpressured())
                    as ghostdesk_media::MacEncodeBackpressureProbe
            });
        match HostMediaRunner::spawn_mac_zero_copy_with_backpressure(
            codec,
            enc_cfg.clone(),
            h264_hint,
            media_config.clone(),
            pool.clone(),
            bp_probe,
        ) {
            Ok(runner) => {
                info!(
                    ?codec,
                    width = enc_cfg.width,
                    height = enc_cfg.height,
                    fps = enc_cfg.target_fps,
                    "The headless host enabled the macOS ScreenCaptureKit + VideoToolbox IOSurface zero-copy hardware encoding pipeline"
                );
                return Some(StartedHostMedia {
                    runner,
                    effective: hardware_effective_format(codec, enc_cfg),
                    encoder_config: enc_cfg.clone(),
                    hw_encode: true,
                    capture_backend: "SCK",
                });
            }
            Err(err) => {
                warn!(
                    "The macOS IOSurface zero-copy pipeline failed to start; falling back to the standard capture encoding path: {err}"
                );
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (codec, enc_cfg, h264_hint, media_config, pool);

    None
}
