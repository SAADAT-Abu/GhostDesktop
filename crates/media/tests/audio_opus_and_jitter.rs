//! Regression tests for real Opus coding (system `Application::Audio` / voice `Application::Voip`,
//! DTX off, real in-band FEC + native PLC)
//! and the deadline-driven `AdaptiveJitterBuffer` (adaptive 40ms playout start / 5ms linear
//! crossfade against pops).
//!
//! @author kongweiguang
#![cfg(feature = "desktop")]

use std::f32::consts::TAU;

use ghostdesk_application::AppError;
use ghostdesk_media::audio::{
    AdaptiveJitterBuffer, DECLICK_CROSSFADE_MS, JitterPacketDecoder, OPUS_AUDIO_FRAME_MS,
    OPUS_FRAME_SAMPLES_PER_CHANNEL, OPUS_MONO_DEFAULT_BITRATE_BPS, OPUS_STEREO_DEFAULT_BITRATE_BPS,
    OpusAudioDecoder, OpusAudioEncoder, STREAM_AUDIO_SAMPLE_RATE,
};
use opus1::Application;

/// Computes the root mean square amplitude (RMS) of a float sample slice.
fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum_sq / (samples.len() as f64)).sqrt() as f32
}

/// Verifies real Opus stereo (112kbps, `Application::Audio`) and mono microphone (56kbps,
/// `Application::Voip`)
/// with 10ms frames, DTX off (preventing system audio/speech tails from being gated into pieces),
/// the in-band FEC config and high fidelity sine wave round trip decoding.
#[test]
fn true_opus_lowdelay_roundtrip_and_bitrate_budget() {
    let mut stereo_enc = OpusAudioEncoder::new_system_stereo()
        .expect("initializing system stereo Opus encoder should succeed");
    let mut stereo_dec =
        OpusAudioDecoder::new(2).expect("initializing stereo Opus decoder should succeed");
    assert_eq!(stereo_enc.application(), Application::Audio);
    assert_eq!(stereo_enc.bitrate_bps(), OPUS_STEREO_DEFAULT_BITRATE_BPS);
    assert!(stereo_enc.is_inband_fec_enabled());
    assert!(
        !stereo_enc.is_dtx_enabled(),
        "system audio must disable DTX to prevent music/tails from being chopped"
    );
    assert_eq!(OPUS_AUDIO_FRAME_MS, 10);

    let mut mono_enc = OpusAudioEncoder::new_microphone_mono()
        .expect("initializing microphone mono Opus encoder should succeed");
    let mut mono_dec =
        OpusAudioDecoder::new(1).expect("initializing mono Opus decoder should succeed");
    assert_eq!(mono_enc.application(), Application::Voip);
    assert_eq!(mono_enc.bitrate_bps(), OPUS_MONO_DEFAULT_BITRATE_BPS);
    assert!(mono_enc.is_inband_fec_enabled());
    assert!(
        !mono_enc.is_dtx_enabled(),
        "microphone speech must also disable DTX to prevent choppy speech tails"
    );

    let mut packet = Vec::new();
    let mut decoded = Vec::new();
    let mut total_stereo_bytes = 0usize;
    let mut last_decoded_rms = 0.0_f32;

    // Encodes 20 consecutive frames (200ms) of 440Hz / 880Hz stereo sine waves, verifying the
    // compressed packets are far smaller than the old 1920B raw PCM16.
    for frame_idx in 0..20usize {
        let mut pcm_stereo = Vec::with_capacity(OPUS_FRAME_SAMPLES_PER_CHANNEL * 2);
        let mut pcm_mono = Vec::with_capacity(OPUS_FRAME_SAMPLES_PER_CHANNEL);
        for s in 0..OPUS_FRAME_SAMPLES_PER_CHANNEL {
            let t = ((frame_idx * OPUS_FRAME_SAMPLES_PER_CHANNEL + s) as f32)
                / (STREAM_AUDIO_SAMPLE_RATE as f32);
            let left = (TAU * 440.0 * t).sin() * 0.6;
            let right = (TAU * 880.0 * t).sin() * 0.6;
            pcm_stereo.push(left);
            pcm_stereo.push(right);
            pcm_mono.push(left);
        }

        stereo_enc
            .encode_10ms_frame(&pcm_stereo, &mut packet)
            .expect("stereo 10ms Opus encoding should succeed");
        assert!(
            !packet.is_empty() && packet.len() < 320,
            "10ms @ 112kbps stereo real Opus packet size should be much smaller than raw PCM (got {} bytes)",
            packet.len()
        );
        total_stereo_bytes += packet.len();

        let frames_per_ch = stereo_dec
            .decode(&packet, &mut decoded)
            .expect("stereo Opus decoding should succeed");
        assert_eq!(frames_per_ch, OPUS_FRAME_SAMPLES_PER_CHANNEL);
        assert_eq!(decoded.len(), OPUS_FRAME_SAMPLES_PER_CHANNEL * 2);
        if frame_idx >= 5 {
            last_decoded_rms = compute_rms(&decoded);
        }

        mono_enc
            .encode_10ms_frame(&pcm_mono, &mut packet)
            .expect("mono 10ms Opus encoding should succeed");
        assert!(
            !packet.is_empty() && packet.len() < 180,
            "10ms @ 56kbps mono real Opus packet size should be in a compact range (got {} bytes)",
            packet.len()
        );
        let mono_frames = mono_dec
            .decode(&packet, &mut decoded)
            .expect("mono Opus decoding should succeed");
        assert_eq!(mono_frames, OPUS_FRAME_SAMPLES_PER_CHANNEL);
    }

    assert!(
        last_decoded_rms > 0.30 && last_decoded_rms < 0.55,
        "Opus round-trip decoded sine wave RMS energy should be faithfully preserved (theoretical 0.6/sqrt(2) ~= 0.424, got {last_decoded_rms})"
    );
    assert!(
        total_stereo_bytes < 4_500,
        "200ms stereo real Opus total bytes ({total_stereo_bytes} B) must reduce size by >85% compared to raw PCM (38,400 B)"
    );
}

/// Verifies Opus packet loss concealment (PLC) and in-band forward error correction (in-band FEC)
/// generate continuous transitional audio on frame loss instead of popping to zero,
/// and that FEC success is only reported when the following packet really carries LBRR redundancy
/// (a CELT-only fallback never misreports).
#[test]
fn opus_plc_and_inband_fec_conceal_packet_loss_smoothly() {
    let mut enc = OpusAudioEncoder::new_with_application(1, 64_000, Application::Voip, 25)
        .expect("initializing mono encoder with SILK LBRR FEC should succeed");
    let mut dec = OpusAudioDecoder::new(1).expect("initializing decoder should succeed");

    let mut packets = Vec::with_capacity(12);
    for frame_idx in 0..12usize {
        let pcm: Vec<f32> = (0..OPUS_FRAME_SAMPLES_PER_CHANNEL)
            .map(|i| {
                let t = ((frame_idx * OPUS_FRAME_SAMPLES_PER_CHANNEL + i) as f32) / 48_000.0;
                (TAU * 320.0 * t).sin() * 0.55
            })
            .collect();
        let mut pkt = Vec::new();
        enc.encode_10ms_frame(&pcm, &mut pkt)
            .expect("encoding should succeed");
        packets.push(pkt);
    }

    let mut out = Vec::new();
    for pkt in &packets[..6] {
        dec.decode(pkt, &mut out)
            .expect("leading frame should decode normally");
    }
    let last_good_sample = *out.last().expect("samples should exist");

    // Simulates the 6th frame being lost, calling native PLC directly to synthesize 480 samples.
    let plc_len = dec
        .decode_plc(OPUS_FRAME_SAMPLES_PER_CHANNEL, &mut out)
        .expect("native PLC synthesis should succeed");
    assert_eq!(plc_len, OPUS_FRAME_SAMPLES_PER_CHANNEL);
    let plc_rms = compute_rms(&out);
    assert!(
        plc_rms > 0.15,
        "single-frame loss PLC during active speech must preserve continuous pitch energy rather than abrupt silence, got RMS={plc_rms}"
    );
    let boundary_jump = (out[0] - last_good_sample).abs();
    assert!(
        boundary_jump < 0.25,
        "Opus native PLC first sample transition should be smooth without abrupt jumps, got jump={boundary_jump}"
    );

    // Simulates the 8th frame being lost, using the 9th frame arriving right after it to call
    // `decode_fec` to recover the 8th, then decoding the 9th normally.
    dec.decode(&packets[7], &mut out).expect("decode frame 7");
    assert!(
        OpusAudioDecoder::packet_has_inband_fec(&packets[9]),
        "in Voip mode with 25% expected packet loss, frame 9 should genuinely carry LBRR FEC redundancy"
    );
    let fec_len = dec
        .decode_fec(&packets[9], OPUS_FRAME_SAMPLES_PER_CHANNEL, &mut out)
        .expect("calling decode_fec to recover frame 8 should succeed");
    assert_eq!(fec_len, OPUS_FRAME_SAMPLES_PER_CHANNEL);
    assert!(
        compute_rms(&out) > 0.10,
        "FEC/concealment recovered frame should contain valid speech energy"
    );
    dec.decode(&packets[9], &mut out)
        .expect("subsequent normal decode of frame 9 should succeed");

    // Calling decode_fec on a CELT-only packet without LBRR must honestly return 0 (never silently
    // degrading to PLC posing as FEC).
    let mut celt_enc =
        OpusAudioEncoder::new_system_stereo().expect("initialize system stereo encoder");
    let pcm = vec![0.2_f32; OPUS_FRAME_SAMPLES_PER_CHANNEL * 2];
    let mut celt_packet = Vec::new();
    celt_enc
        .encode_10ms_frame(&pcm, &mut celt_packet)
        .expect("encoding system audio frame should succeed");
    if !OpusAudioDecoder::packet_has_inband_fec(&celt_packet) {
        let mut celt_dec = OpusAudioDecoder::new(2).expect("initialize stereo decoder");
        let mut fec_out = Vec::new();
        let recovered = celt_dec
            .decode_fec(&celt_packet, OPUS_FRAME_SAMPLES_PER_CHANNEL, &mut fec_out)
            .expect("decode_fec should honestly return 0 when no LBRR is present");
        assert_eq!(recovered, 0);
        assert!(fec_out.is_empty());
    }
}

/// Deterministic test passthrough float payload decoder (restoring `f32` little-endian bytes
/// losslessly, for precisely checking JitterBuffer reordering and the 5ms declick waveform slope).
struct ExactFloatTestDecoder {
    channels: usize,
    last_sample: f32,
}

impl JitterPacketDecoder for ExactFloatTestDecoder {
    fn decode_packet(&mut self, payload: &[u8], out: &mut Vec<f32>) -> Result<(), AppError> {
        out.clear();
        for chunk in payload.as_chunks::<4>().0 {
            let v = f32::from_le_bytes(*chunk);
            self.last_sample = v;
            out.push(v);
        }
        Ok(())
    }

    fn decode_inband_fec(
        &mut self,
        _next_payload: &[u8],
        _frame_samples_per_ch: usize,
        _out: &mut Vec<f32>,
    ) -> Result<bool, AppError> {
        Ok(false)
    }

    fn decode_plc(
        &mut self,
        frame_samples_per_ch: usize,
        out: &mut Vec<f32>,
    ) -> Result<(), AppError> {
        out.clear();
        out.resize(frame_samples_per_ch * self.channels, self.last_sample);
        Ok(())
    }
}

fn pack_f32_payload(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

/// Verifies the deadline-driven `AdaptiveJitterBuffer`:
/// 1. the 40ms adaptive playout prebuffer and reordering of out-of-order `seq` packets;
/// 2. no early PLC and no advancing the expected sequence before the deadline; on real loss a
///    bounded PLC first, then after a persistent outage a smooth 5ms fade out to zero, with no
///    steps throughout;
/// 3. exceeding the adaptive cap `max(target+60ms,120ms)` triggers a smooth crossfade trim with no
///    pop even on polarity reversal.
#[test]
fn adaptive_jitter_buffer_reorders_and_enforces_5ms_declick_on_underrun_and_overrun() {
    // Uses a fixed 40ms cap watermark to isolate adaptive expansion, deterministically verifying
    // the deadline/PLC/fade-out timing.
    let mut jb = AdaptiveJitterBuffer::with_watermarks(48_000, 1, 20, 40, 35);
    assert_eq!(
        jb.declick_fade_frames(),
        240,
        "5ms declick window at 48kHz must strictly equal 240 samples"
    );
    assert_eq!(DECLICK_CROSSFADE_MS, 5);
    assert_eq!(
        jb.target_delay_frames(),
        1920,
        "initial target delay should be 40ms"
    );
    let mut dec = ExactFloatTestDecoder {
        channels: 1,
        last_sample: 0.0,
    };

    // Builds constant high level `0.80` test frames (the easiest way to expose vertical steps at
    // playout start, underrun to zero or hard trimming!).
    let dc_high = pack_f32_payload(&vec![0.80_f32; 480]);

    // 1. Only 1 frame is pushed (10ms < the 40ms target prebuffer watermark), so pop should stay
    //    silent and not start playing early.
    jb.push_packet_at(101, 10, &dc_high, 0, &mut dec)
        .expect("push out-of-order packet 101");
    let mut out_10ms = vec![0.0_f32; 480];
    let produced = jb
        .pop_available_at(&mut out_10ms, 0, &mut dec)
        .expect("prebuffer read");
    assert_eq!(produced, 0);
    assert!(out_10ms.iter().all(|&x| x == 0.0));

    // The out-of-order early packet 100 and the following 102 and 103 are filled in: the 40ms
    // prebuffer is full at t=30ms, but anchor_playout=40ms has not arrived yet.
    jb.push_packet_at(100, 10, &dc_high, 10_000, &mut dec)
        .expect("fill in packet 100");
    jb.push_packet_at(102, 10, &dc_high, 20_000, &mut dec)
        .expect("push packet 102");
    jb.push_packet_at(103, 10, &dc_high, 30_000, &mut dec)
        .expect("push packet 103");
    assert!(jb.stats().reordered_packets >= 1);
    assert_eq!(jb.buffered_pcm_frames(), 1920);
    let before_deadline = jb
        .pop_available_at(&mut out_10ms, 39_999, &mut dec)
        .expect("read before deadline");
    assert_eq!(
        before_deadline, 0,
        "must keep waiting before playout window rather than consuming early"
    );

    // 2. Reading on a 10ms beat from t=40ms: after 4 frames of valid audio (40ms) the stream
    //    breaks, then 3 frames of bounded PLC + a persistent underrun fade-out to silence are read.
    let mut stream_out = Vec::new();
    let mut next_produced = Vec::new();
    for step in 0..9u64 {
        let mut buf = vec![0.0_f32; 480];
        let n = jb
            .pop_available_at(&mut buf, 40_000 + step * 10_000, &mut dec)
            .expect("read frame by frame");
        let expected = match step {
            0..=6 => 480,
            7 => 240,
            _ => 0,
        };
        assert_eq!(
            n, expected,
            "frame count produced at step {step} did not match deadline/fade semantics"
        );
        next_produced.push(n);
        stream_out.extend_from_slice(&buf);
    }
    let _ = next_produced;

    // Checks that the first playout frame never jumps instantly to 0.80, but rises linearly in
    // steps of 0.80/240 over 240 samples (5ms).
    assert!(
        stream_out[0] > 0.0 && stream_out[0] < 0.01,
        "startup sample 0 must begin linearly ramping from 0, got {}",
        stream_out[0]
    );
    assert!(
        (stream_out[239] - 0.80).abs() < 1e-4,
        "after full 240-sample (5ms) startup ramp, should reach exactly 0.80, got {}",
        stream_out[239]
    );
    assert!(
        jb.stats().underrun_events >= 1,
        "after draining on stall, should record underrun event and trigger 5ms linear fade-out"
    );
    assert_eq!(
        *stream_out.last().unwrap(),
        0.0,
        "after 5ms underrun fade-out finishes, output should converge to exact 0.0"
    );

    // Core anti-pop invariant assertion: across playout start 0.0 -> 0.80 -> PLC hold -> 5ms
    // underrun fade-out 0.0, every adjacent sample step is < 0.01.
    let max_underrun_step = stream_out
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_underrun_step < 0.01,
        "max adjacent sample step at startup and underrun boundaries must be < 0.01 (got {max_underrun_step}) to eliminate pops"
    );

    // 3. Verifies the 5ms linear crossfade of trimming past the adaptive cap (120ms): first push 4
    //    frames of +0.75 (40ms),
    // then push 9 consecutive frames of -0.75 (130ms cumulative > 120ms triggers trimming).
    let mut jb_trim = AdaptiveJitterBuffer::with_watermarks(48_000, 1, 20, 40, 35);
    let mut dec_trim = ExactFloatTestDecoder {
        channels: 1,
        last_sample: 0.0,
    };
    let pos_payload = pack_f32_payload(&vec![0.75_f32; 480]);
    let neg_payload = pack_f32_payload(&vec![-0.75_f32; 480]);
    for seq in 200..204u32 {
        jb_trim
            .push_packet_at(
                seq,
                10,
                &pos_payload,
                u64::from(seq - 200) * 10_000,
                &mut dec_trim,
            )
            .unwrap();
    }
    for seq in 204..213u32 {
        jb_trim
            .push_packet_at(
                seq,
                10,
                &neg_payload,
                u64::from(seq - 200) * 10_000,
                &mut dec_trim,
            )
            .unwrap();
    }
    assert_eq!(
        jb_trim.stats().overrun_trim_events,
        1,
        "130ms backlog exceeding adaptive 120ms upper bound must trigger smooth trimming"
    );
    assert_eq!(jb_trim.buffered_pcm_frames(), 1920);

    let mut trimmed_out = vec![0.0_f32; 480];
    let n = jb_trim
        .pop_available_at(&mut trimmed_out, 40_000, &mut dec_trim)
        .expect("read trimmed audio");
    assert_eq!(n, 480);
    let max_trim_step = trimmed_out
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_trim_step < 0.02,
        "120ms watermark trim boundary must use a 5ms (240 samples) linear crossfade with no 1.50 hard-cut step (got max step {max_trim_step})"
    );
}
