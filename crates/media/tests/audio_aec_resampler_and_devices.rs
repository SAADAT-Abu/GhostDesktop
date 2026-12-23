//! Regression tests for the stateful phase-continuous resampler (`StatefulResampler`), controller
//! microphone WebRTC AEC3 echo cancellation
//! (`MicrophoneAecProcessor` + `AudioRenderReferenceTap`), and audio device enumeration with
//! privacy protection against covert capture.
//!
//! @author kongweiguang
#![cfg(feature = "desktop")]

use std::{collections::HashSet, f32::consts::TAU, sync::Arc};

use ghostdesk_media::audio::{
    AudioDeviceBrief, AudioRenderReferenceTap, MicrophoneAecProcessor,
    OPUS_FRAME_SAMPLES_PER_CHANNEL, STREAM_AUDIO_SAMPLE_RATE, StatefulResampler,
    VirtualAudioFamily,
    devices::{
        classify_virtual_audio_family, deduplicate_audio_devices, enumerate_audio_input_devices,
        enumerate_audio_output_devices, is_virtual_mic_render_endpoint_name,
        is_virtual_speaker_endpoint_name, normalize_device_selector, resolve_input_device,
        resolve_output_device, resolve_paired_virtual_mic_devices,
    },
};

/// Computes the signal root mean square (RMS).
fn rms(buf: &[f32]) -> f32 {
    if buf.is_empty() {
        return 0.0;
    }
    let energy: f64 = buf.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    (energy / (buf.len() as f64)).sqrt() as f32
}

/// Verifies `StatefulResampler` keeps strict phase continuity across hundreds of irregular small
/// `44.1kHz -> 48kHz` callback chunks,
/// with per-sample error `< 1e-5` against resampling the whole segment at once, fully removing the
/// callback boundary noise floor the old stateless resampler created hundreds of times per second.
#[test]
fn stateful_resampler_preserves_phase_continuity_across_chunk_boundaries() {
    let src_rate = 44_100u32;
    let dst_rate = STREAM_AUDIO_SAMPLE_RATE;
    let total_src_frames = 44_100usize;

    let mut full_input = Vec::with_capacity(total_src_frames * 2);
    for i in 0..total_src_frames {
        let t = (i as f32) / (src_rate as f32);
        full_input.push((TAU * 440.0 * t).sin() * 0.8);
        full_input.push((TAU * 1_000.0 * t).cos() * 0.6);
    }

    // Baseline reference: the whole continuous 1 second is fed into a single `StatefulResampler`.
    let mut one_shot_resampler = StatefulResampler::new(src_rate, 2, dst_rate, 2);
    let mut reference_out = Vec::new();
    one_shot_resampler.process(&full_input, &mut reference_out);

    // Streaming chunks: the input is cut cyclically with very short chunks (1 frame, 7 frames) and
    // common non-dividing WASAPI chunks (441, 448, 137 frames).
    let chunk_frame_sizes = [1usize, 7, 441, 448, 13, 220, 99, 512, 3];
    let mut chunked_resampler = StatefulResampler::new(src_rate, 2, dst_rate, 2);
    let mut chunked_out = Vec::with_capacity(reference_out.len());
    let mut scratch = Vec::new();

    let mut cursor_frames = 0usize;
    let mut pattern_idx = 0usize;
    while cursor_frames < total_src_frames {
        let take_frames = chunk_frame_sizes[pattern_idx % chunk_frame_sizes.len()]
            .min(total_src_frames - cursor_frames);
        pattern_idx += 1;
        let slice = &full_input[cursor_frames * 2..(cursor_frames + take_frames) * 2];
        chunked_resampler.process(slice, &mut scratch);
        chunked_out.extend_from_slice(&scratch);
        cursor_frames += take_frames;
    }

    assert_eq!(
        chunked_out.len(),
        reference_out.len(),
        "total output samples across 100 chunked resamplings must strictly match continuous full-buffer resampling"
    );

    let max_diff = chunked_out
        .iter()
        .zip(reference_out.iter())
        .map(|(&a, &b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff < 1e-5,
        "max deviation between stateful chunked resampling across callback boundaries and continuous reference waveform must be < 1e-5, got {max_diff}"
    );

    // Verifies there are no slope jump spikes between adjacent frames (the theoretical maximum
    // single-step difference of a 1000Hz cosine @ 48kHz = 0.6 * 2pi * 1000 / 48000 ~ 0.0785).
    let max_right_step = chunked_out
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| f[1])
        .collect::<Vec<f32>>()
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_right_step < 0.085,
        "resampled 1kHz signal must have no phase discontinuity spikes across callback boundaries, max step={max_right_step}"
    );

    // Verifies that downmixing a stereo microphone (left channel silent, only the right channel has
    // sound) to mono keeps the signal with equal weights rather than dropping the right channel.
    let mut stereo_to_mono = StatefulResampler::new(48_000, 2, 48_000, 1);
    let right_only = [0.0_f32, 0.8, 0.0, -0.8, 0.0, 0.4];
    let mut mono_out = Vec::new();
    stereo_to_mono.process(&right_only, &mut mono_out);
    assert_eq!(mono_out.len(), 3);
    assert!((mono_out[0] - 0.4).abs() < 1e-6);
    assert!((mono_out[1] + 0.4).abs() < 1e-6);
}

/// Verifies that after the controller's loudspeaker reference stream (`AudioRenderReferenceTap`) is
/// bridged to `MicrophoneAecProcessor` (WebRTC AEC3),
/// under simulated 20ms sound card batch callback jitter and a 50ms spatial acoustic delay, it
/// aligns the reference stream accurately and suppresses speaker echo by `>= 15 dB`.
#[test]
fn microphone_aec3_cancels_speaker_playback_echo_via_reference_tap() {
    let tap = Arc::new(AudioRenderReferenceTap::new());
    let mut aec = MicrophoneAecProcessor::new(Some(Arc::clone(&tap)));
    let mut reference_producer = tap
        .take_producer()
        .expect("test exclusive AEC reference producer");
    assert!(tap.prepare_render(STREAM_AUDIO_SAMPLE_RATE));

    // Simulates a 3 second wideband modulated signal (full-band consonant noise + speech envelope,
    // matching the spectral excitation of a real loudspeaker meeting).
    let total_frames = 300usize;
    let total_samples = total_frames * OPUS_FRAME_SAMPLES_PER_CHANNEL;
    let echo_delay_samples = 2_400usize;
    let echo_gain = 0.35_f32;

    let mut prng: u64 = 0x9E37_79B9_7F4A_7C15;
    let far_end_mono: Vec<f32> = (0..total_samples)
        .map(|n| {
            prng ^= prng << 13;
            prng ^= prng >> 7;
            prng ^= prng << 17;
            let white = ((prng >> 40) as f32 / ((1u64 << 24) as f32)) - 0.5;
            let t = (n as f32) / 48_000.0;
            let envelope = 0.65 + 0.35 * (TAU * 4.0 * t).sin();
            white * 0.8 * envelope
        })
        .collect();

    let mut clean_out = Vec::new();
    let mut tail_input_echo = Vec::new();
    let mut tail_residual_out = Vec::new();

    for frame_idx in 0..total_frames {
        // Simulates the async chunk callback jitter of a real sound card every 20ms (pushing 2
        // frames = 960 stereo frames on even beats, nothing on odd beats),
        // verifying in sync that the 1:1 reference frame dejitter phase lock of
        // `MicrophoneAecProcessor` inserts no fake zero holes.
        if frame_idx % 2 == 0 && frame_idx + 2 <= total_frames {
            let chunk_start = frame_idx * OPUS_FRAME_SAMPLES_PER_CHANNEL;
            let chunk_end = (frame_idx + 2) * OPUS_FRAME_SAMPLES_PER_CHANNEL;
            let mut stereo_20ms = Vec::with_capacity((chunk_end - chunk_start) * 2);
            for &s in &far_end_mono[chunk_start..chunk_end] {
                stereo_20ms.push(s);
                stereo_20ms.push(s);
            }
            reference_producer.push_downmixed_mono(&stereo_20ms, 2);
        }

        let start = frame_idx * OPUS_FRAME_SAMPLES_PER_CHANNEL;
        let mic_echo: Vec<f32> = (start..start + OPUS_FRAME_SAMPLES_PER_CHANNEL)
            .map(|n| {
                if n >= echo_delay_samples {
                    far_end_mono[n - echo_delay_samples] * echo_gain
                } else {
                    0.0
                }
            })
            .collect();

        aec.process_capture_frame_48k_mono(&mic_echo, &mut clean_out)
            .expect("AEC3 processing of microphone frame should succeed");
        assert_eq!(clean_out.len(), OPUS_FRAME_SAMPLES_PER_CHANNEL);

        // Measures the input echo and output residual energy over the last 1 second (the converged
        // steady state of the matched filter and adaptive FIR).
        if frame_idx >= 200 {
            tail_input_echo.extend_from_slice(&mic_echo);
            tail_residual_out.extend_from_slice(&clean_out);
        }
    }

    let in_rms = rms(&tail_input_echo);
    let out_rms = rms(&tail_residual_out);
    let attenuation_db = 20.0 * (in_rms / out_rms.max(1e-6)).log10();
    assert!(
        attenuation_db >= 15.0,
        "converged WebRTC AEC3 suppression of loudspeaker echo must be >= 15 dB, got in_rms={in_rms:.4}, out_rms={out_rms:.4}, attenuation={attenuation_db:.1} dB"
    );
}

/// Verifies audio input/output enumeration, selector normalization, and that the output selector
/// strictly isolates the input direction (preventing a fallback that covertly captures the physical
/// microphone).
#[test]
fn audio_device_selectors_isolate_output_from_microphone_and_enumerate_cleanly() {
    assert_eq!(normalize_device_selector(None), None);
    assert_eq!(normalize_device_selector(Some("   ")), None);
    assert_eq!(normalize_device_selector(Some("Default")), None);
    assert_eq!(
        normalize_device_selector(Some(" Speakers (USB) ")),
        Some("Speakers (USB)".to_owned())
    );

    assert!(is_virtual_speaker_endpoint_name(
        "GhostDesk Virtual Speaker"
    ));
    assert!(is_virtual_speaker_endpoint_name(
        "CABLE Input (VB-Audio Virtual Cable)"
    ));
    assert!(is_virtual_speaker_endpoint_name(
        "UU Remote Virtual Audio Device"
    ));
    assert!(is_virtual_mic_render_endpoint_name(
        "UU Remote Virtual Audio Device"
    ));
    assert!(is_virtual_mic_render_endpoint_name("Virtual Mic Input"));
    assert!(!is_virtual_speaker_endpoint_name(
        "Microphone Array (Realtek Audio)"
    ));
    assert!(!is_virtual_mic_render_endpoint_name(
        "Speakers (Realtek High Definition Audio)"
    ));

    let outputs = enumerate_audio_output_devices();
    let inputs = enumerate_audio_input_devices();
    // Verifies the real device enumeration output and input lists have no duplicate IDs or
    // duplicate normalized names (fixing at the root duplicate audio entries from multiple
    // same-named DP displays).
    let mut seen_out_names = HashSet::new();
    let mut seen_out_ids = HashSet::new();
    for dev in &outputs {
        assert!(
            seen_out_ids.insert(dev.id.to_lowercase()),
            "output device list must not contain duplicate ID: `{}`",
            dev.id
        );
        assert!(
            seen_out_names.insert(dev.name.to_lowercase()),
            "output device list must not contain duplicate display name: `{}`",
            dev.name
        );
    }
    let mut seen_in_names = HashSet::new();
    for dev in &inputs {
        assert!(
            seen_in_names.insert(dev.name.to_lowercase()),
            "input device list must not contain duplicate display name: `{}`",
            dev.name
        );
    }
    if outputs.len() > 1 {
        assert!(
            outputs[0].is_default || outputs.iter().all(|d| !d.is_default),
            "if a default output device exists, it should be first in the enumerated list"
        );
    }

    let host = ghostdesk_media::audio::default_audio_host();
    // Passing a nonexistent output device identifier must fail, strictly forbidding a silent
    // fallback.
    assert!(resolve_output_device(&host, Some("__nonexistent_output_endpoint_id__")).is_err());
    assert!(resolve_input_device(&host, Some("__nonexistent_mic_endpoint_id__")).is_err());

    // If a physical microphone input device exists on this machine, passing its name/ID to
    // `resolve_output_device` must be rejected (unless a same-named virtual cable also exists in
    // the output list).
    for mic in &inputs {
        let same_in_outputs = outputs
            .iter()
            .any(|o| o.id.eq_ignore_ascii_case(&mic.id) || o.name.eq_ignore_ascii_case(&mic.name));
        if !same_in_outputs {
            assert!(
                resolve_output_device(&host, Some(&mic.id)).is_err(),
                "pure microphone input endpoint `{}` must never be opened via output/loopback device selector",
                mic.name
            );
        }
    }
}

/// Verifies `deduplicate_audio_devices` deduplicates same-named multi-Pin NVIDIA HDA display
/// endpoints (such as two `PHL 279P1`) and duplicate IDs while keeping order,
/// and when the later same-named entry is the system default device, it automatically keeps the
/// real GUID of the active default endpoint and pins it stably to the top.
#[test]
fn deduplicate_audio_devices_removes_duplicate_nvidia_hda_endpoints_and_keeps_active_default() {
    let raw = vec![
        AudioDeviceBrief {
            id: "{0.0.0.00000000}.{dead-dp-pin-1}".to_owned(),
            name: "PHL 279P1 (NVIDIA High Definition Audio)".to_owned(),
            is_default: false,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{0.0.0.00000000}.{uu-virtual-01}".to_owned(),
            name: "UU Remote Virtual Audio Device".to_owned(),
            is_default: false,
            is_virtual: is_virtual_speaker_endpoint_name("UU Remote Virtual Audio Device"),
        },
        AudioDeviceBrief {
            id: "{0.0.0.00000000}.{active-dp-pin-2}".to_owned(),
            name: "  PHL   279P1 (NVIDIA High Definition Audio) ".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "{0.0.0.00000000}.{realtek-spk}".to_owned(),
            name: "Speakers (Realtek(R) Audio)".to_owned(),
            is_default: false,
            is_virtual: false,
        },
        // Duplicate reported entries with exactly the same ID
        AudioDeviceBrief {
            id: "{0.0.0.00000000}.{realtek-spk}".to_owned(),
            name: "Speakers (Realtek(R) Audio)".to_owned(),
            is_default: false,
            is_virtual: false,
        },
    ];

    let deduped = deduplicate_audio_devices(raw);
    assert_eq!(
        deduped.len(),
        3,
        "5 entries with same-named dual pins and duplicate ID should deduplicate to exactly 3 entries"
    );

    // The default device is pinned to the top and must inherit the real GUID of the 2nd, active
    // default Pin, not the 1st non-default dead Pin.
    assert_eq!(deduped[0].name, "PHL 279P1 (NVIDIA High Definition Audio)");
    assert_eq!(deduped[0].id, "{0.0.0.00000000}.{active-dp-pin-2}");
    assert!(deduped[0].is_default);
    assert!(!deduped[0].is_virtual);

    assert_eq!(deduped[1].name, "UU Remote Virtual Audio Device");
    assert!(deduped[1].is_virtual);
    assert_eq!(deduped[2].name, "Speakers (Realtek(R) Audio)");
    assert!(!deduped[2].is_virtual);
}

#[test]
fn paired_virtual_mic_resolver_prevents_cross_family_mute_and_single_sided_false_positive() {
    assert_eq!(
        classify_virtual_audio_family("VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"),
        Some(VirtualAudioFamily::Voicemeeter)
    );
    assert_eq!(
        classify_virtual_audio_family("CABLE Input (VB-Audio Virtual Cable)"),
        Some(VirtualAudioFamily::VbCable)
    );
    assert_eq!(
        classify_virtual_audio_family("UU Remote Virtual Audio Device"),
        Some(VirtualAudioFamily::UuRemote)
    );
    assert_eq!(
        classify_virtual_audio_family("Speakers (Realtek High Definition Audio)"),
        None
    );

    let renders = vec![
        AudioDeviceBrief {
            id: "phys-out".to_owned(),
            name: "Speakers (Realtek High Definition Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "uu-out".to_owned(),
            name: "UU Remote Virtual Audio Device".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "vb-a-in".to_owned(),
            name: "CABLE-A Input (VB-Audio Cable A)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "vb-main-in".to_owned(),
            name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "steam-mic-in".to_owned(),
            name: "Steam Streaming Microphone".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let captures = vec![
        AudioDeviceBrief {
            id: "phys-in".to_owned(),
            name: "Microphone (Realtek High Definition Audio)".to_owned(),
            is_default: true,
            is_virtual: false,
        },
        AudioDeviceBrief {
            id: "uu-in".to_owned(),
            name: "Microphone (UU Remote Virtual Audio Device)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "vb-a-out".to_owned(),
            name: "CABLE-A Output (VB-Audio Cable A)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "vb-main-out".to_owned(),
            name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "steam-mic-out".to_owned(),
            name: "Microphone (Steam Streaming Microphone)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];

    // By default VB-Cable is chosen by family priority, and the sub-channel CABLE-A pairs exactly
    // with CABLE-A
    let default_pair = resolve_paired_virtual_mic_devices(&renders, &captures, None)
        .expect("multi-virtual-sound-card environment should auto-select paired VB-Cable");
    assert_eq!(default_pair.family, VirtualAudioFamily::VbCable);
    assert_eq!(default_pair.render_device_id, "vb-a-in");
    assert_eq!(default_pair.capture_device_id, "vb-a-out");

    // When preferred points at the main VB-Cable Output it should pair exactly with the main
    // VB-Cable Input
    let main_vb = resolve_paired_virtual_mic_devices(
        &renders,
        &captures,
        Some("CABLE Output (VB-Audio Virtual Cable)"),
    )
    .expect("should match the main VB-Cable pair accurately");
    assert_eq!(main_vb.family, VirtualAudioFamily::VbCable);
    assert_eq!(main_vb.render_device_id, "vb-main-in");
    assert_eq!(main_vb.capture_device_id, "vb-main-out");

    // When preferred points at a UU Remote name substring: both the render and recording sides land
    // in the UuRemote family
    let uu_pair = resolve_paired_virtual_mic_devices(&renders, &captures, Some("UU Remote"))
        .expect("preferred pointing at UU Remote should match UuRemote pair");
    assert_eq!(uu_pair.family, VirtualAudioFamily::UuRemote);
    assert_eq!(uu_pair.render_device_id, "uu-out");
    assert_eq!(uu_pair.capture_device_id, "uu-in");

    // When preferred points at Steam: both land in the SteamStreaming family
    let steam_pair = resolve_paired_virtual_mic_devices(&renders, &captures, Some("Steam"))
        .expect("preferred pointing at Steam should match SteamStreaming pair");
    assert_eq!(steam_pair.family, VirtualAudioFamily::SteamStreaming);
    assert_eq!(steam_pair.render_device_id, "steam-mic-in");
    assert_eq!(steam_pair.capture_device_id, "steam-mic-out");

    // When preferred points at a physical microphone it never returns the physical device, falling
    // back instead to a high priority paired virtual sound card
    let phys_pref =
        resolve_paired_virtual_mic_devices(&renders, &captures, Some("Microphone (Realtek"))
            .expect("physical mic preferred should safely fall back to paired virtual sound card");
    assert_eq!(phys_pref.family, VirtualAudioFamily::VbCable);

    // Only physical speakers/microphones, or only a virtual speaker with no matching recording side
    // -> must return None
    assert!(
        resolve_paired_virtual_mic_devices(&renders[..1], &captures[..1], None).is_none(),
        "physical-only devices must never be misclassified as a virtual microphone"
    );
    assert!(
        resolve_paired_virtual_mic_devices(&renders[1..2], &captures[2..3], None).is_none(),
        "UU render + VB-Cable capture only (cross-family single-sided) must never be misclassified as a usable virtual microphone"
    );

    // When the preference matches both a one-sided virtual device and another paired virtual sound
    // card, it should keep matching later paired preference families without falling back to the
    // wrong family
    let pref_renders = vec![
        AudioDeviceBrief {
            id: "vb-r".to_owned(),
            name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "todesk-r".to_owned(),
            name: "ToDesk Virtual Audio".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let pref_captures = vec![
        AudioDeviceBrief {
            id: "orphan-cap".to_owned(),
            name: "Virtual Audio Cable (Line 1)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "todesk-c".to_owned(),
            name: "ToDesk Virtual Audio".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "vb-c".to_owned(),
            name: "CABLE Output (VB-Audio Virtual Cable)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let matched_second_pref =
        resolve_paired_virtual_mic_devices(&pref_renders, &pref_captures, Some("Virtual Audio"))
            .expect("must keep trying later paired preferred devices when first match is a single-sided virtual capture");
    assert_eq!(matched_second_pref.family, VirtualAudioFamily::ToDesk);
    assert_eq!(matched_second_pref.render_device_id, "todesk-r");
    assert_eq!(matched_second_pref.capture_device_id, "todesk-c");

    // Aligned with ghostdesk-infrastructure: when a generic virtual sound card family has both a
    // virtual speaker and a virtual microphone render side,
    // the virtual microphone render side must be chosen first rather than the virtual speaker
    // listed earlier.
    let generic_renders = vec![
        AudioDeviceBrief {
            id: "{generic-spk}".to_owned(),
            name: "Virtual Speaker (Acme)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
        AudioDeviceBrief {
            id: "{generic-mic-render}".to_owned(),
            name: "Virtual Microphone (Acme)".to_owned(),
            is_default: false,
            is_virtual: true,
        },
    ];
    let generic_captures = vec![AudioDeviceBrief {
        id: "{generic-mic-cap}".to_owned(),
        name: "Virtual Microphone (Acme)".to_owned(),
        is_default: false,
        is_virtual: true,
    }];
    let generic_pair =
        resolve_paired_virtual_mic_devices(&generic_renders, &generic_captures, None)
            .expect("generic virtual sound card should match as a pair");
    assert_eq!(generic_pair.family, VirtualAudioFamily::GenericVirtual);
    assert_eq!(generic_pair.render_device_id, "{generic-mic-render}");
    assert_eq!(generic_pair.capture_device_id, "{generic-mic-cap}");
}

/// Windows real device smoke test: verifies native WASAPI Loopback in a silent environment keeps
/// producing real Opus frames without breaking the stream, relying on silent keepalive +
/// zero-filling on a 10ms timeout.
#[cfg(windows)]
#[test]
fn windows_wasapi_loopback_emits_continuous_10ms_opus_frames_even_when_silent() {
    use ghostdesk_application::ports::media::AudioCapturer;
    use ghostdesk_media::{CpalAudioCapturer, audio::has_audio_capture_endpoint};

    if !has_audio_capture_endpoint() {
        eprintln!(
            "skip: no available audio output endpoint in current Windows environment, skipping WASAPI Loopback continuous frame smoke test"
        );
        return;
    }

    let mut capturer = CpalAudioCapturer::new_system_loopback()
        .expect("opening Windows native WASAPI Loopback should succeed");
    assert!(
        capturer.wasapi_loopback_mode().is_some(),
        "Windows loopback capturer should activate native WASAPI Loopback engine"
    );

    let mut frames_collected = 0usize;
    for _ in 0..8 {
        if let Some(frame) = capturer
            .capture_next(60)
            .expect("WASAPI silent keepalive capture should not error")
        {
            assert_eq!(frame.sample_rate, 48_000);
            assert_eq!(frame.channels, 2);
            assert_eq!(frame.frame_ms, 10);
            assert!(
                !frame.payload.is_empty() && frame.payload.len() < 400,
                "loopback capture must produce compact real Opus compressed frames, got {} bytes",
                frame.payload.len()
            );
            frames_collected += 1;
            if frames_collected >= 3 {
                break;
            }
        }
    }
    assert!(
        frames_collected >= 3,
        "even when no desktop app is playing audio, WASAPI Loopback must continuously produce frames under 10ms keepalive (got {frames_collected} frames)"
    );
}
