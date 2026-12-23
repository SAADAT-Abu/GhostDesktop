//! @author kongweiguang

use std::time::{Duration, Instant};

use ghostdesk_application::ports::transport::PeerConnectionStats;
use ghostdesk_domain::{StreamProfile, TransportPathKind};
use ghostdesk_transport::{AbrAdjustmentReason, AbrConfig, AbrController, AbrSample};

use super::reconfigure_hot_profile_abr;

fn abr_sample(path: TransportPathKind, rtt_ms: u32, sampled_at: Instant) -> AbrSample {
    AbrSample {
        stats: PeerConnectionStats {
            path_kind: path,
            rtt_ms,
            packet_loss_pct: 0.0,
            tx_bitrate_kbps: 0,
            rx_bitrate_kbps: 0,
            remote_addr: None,
            p2p_upgrade_phase: Default::default(),
            p2p_diagnostics: String::new(),
        },
        dropped_video_frames: 0,
        sampled_at,
    }
}

#[test]
fn relay_hot_profile_reconfigure_aligns_abr_and_encoder_config() {
    let balanced = StreamProfile::balanced();
    let mut abr = AbrController::new_for_path(
        AbrConfig::from_profile(&balanced),
        TransportPathKind::DirectLan,
        5,
    );
    let t0 = Instant::now();
    let _ = abr.observe(&abr_sample(TransportPathKind::DirectLan, 5, t0));
    let _ = abr.observe(&abr_sample(
        TransportPathKind::DirectLan,
        45,
        t0 + Duration::from_millis(300),
    ));
    assert!(abr.smoothed_jitter_ms() > 0.0);

    let game = StreamProfile::high_refresh_game();
    let (encoder_kbps, encoder_fps) =
        reconfigure_hot_profile_abr(&mut abr, &game, TransportPathKind::Relay, 600);
    let (floor, cap) =
        AbrConfig::from_profile(&game).effective_path_bitrate_bounds(TransportPathKind::Relay, 600);
    assert_eq!((floor, cap), (350, 1_000));
    assert_eq!(encoder_kbps, abr.current_bitrate_kbps());
    assert_eq!(encoder_fps, abr.current_fps());
    assert_eq!(encoder_kbps, cap);
    assert_eq!(encoder_fps, 20);
    assert_eq!(abr.window_min_rtt_ms(), None);
    assert_eq!(abr.baseline_rtt_ms(), None);
    assert_eq!(abr.smoothed_jitter_ms(), 0.0);

    let next = abr.observe(&abr_sample(
        TransportPathKind::Relay,
        600,
        t0 + Duration::from_millis(310),
    ));
    assert_ne!(next.reason, AbrAdjustmentReason::Throttled);
    assert!(next.recommended_fps <= 20);
}

#[test]
fn direct_media_path_hot_profile_keeps_direct_bounds() {
    let balanced = StreamProfile::balanced();
    let mut abr = AbrController::new_for_path(
        AbrConfig::from_profile(&balanced),
        TransportPathKind::Relay,
        1_200,
    );
    assert_eq!(abr.current_bitrate_kbps(), 500);

    let game = StreamProfile::high_refresh_game();
    let (encoder_kbps, encoder_fps) =
        reconfigure_hot_profile_abr(&mut abr, &game, TransportPathKind::DirectLan, 2);
    let (floor, cap) = AbrConfig::from_profile(&game)
        .effective_path_bitrate_bounds(TransportPathKind::DirectLan, 2);
    assert_eq!((floor, cap), (8_000, 120_000));
    assert_eq!(encoder_kbps, abr.current_bitrate_kbps());
    assert_eq!(encoder_fps, abr.current_fps());
    assert_eq!(encoder_kbps, 64_000);
    assert_eq!(encoder_fps, 144);
    assert!(encoder_kbps >= floor && encoder_kbps <= cap);
}
