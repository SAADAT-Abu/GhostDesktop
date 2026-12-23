//! @author kongweiguang

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use ghostdesk_application::{
    DisplayDescriptor, DisplayModeDescriptor, IdrReason, ReliableInputEvent, RemotePowerAction,
    SystemControlKind, ports::media::VirtualDisplaySpec,
};
use ghostdesk_domain::StreamProfile;
use ghostdesk_ui::{
    BannerTone, SessionCommandBridge, SystemControlAck, SystemControlAckTracker,
    session::{
        DisplayResolutionMode, INPUT_ELEVATION_REQUEST_TIMEOUT, InputElevationRequestTracker,
        OTHER_RESOLUTIONS_FLYOUT_WIDTH_PX, UIPI_ELEVATION_ACTION_LABEL, UIPI_WARNING_BANNER_COPY,
        VIRTUAL_DISPLAY_PRESET_MODES, VirtualDisplayFooterActions, begin_resolution_transition,
        build_clean_resolution_candidates, build_display_switcher_labels,
        capabilities::SYSTEM_CONTROL_ACK_TIMEOUT, commit_resolution_transition,
        derive_effective_display_resolution_mode, format_clean_resolution_label,
        is_passive_uipi_block_probe, resolve_baseline_resolution,
        resolve_resolution_menu_selection, resolve_virtual_display_footer_actions,
        rollback_resolution_transition, rollback_resolution_transition_if_expired,
        sync_baseline_display_resolutions,
    },
};

struct MinimalSessionBridgeStub;

macro_rules! stub_ok_methods {
    ($(fn $name:ident(&self $(, $arg:ident : $ty:ty)*) -> $ret:ty = $val:expr;)*) => {
        $(fn $name(&self $(, $arg : $ty)*) -> $ret { $val })*
    };
}

impl SessionCommandBridge for MinimalSessionBridgeStub {
    stub_ok_methods! {
        fn send_reliable_input(&self, _e: ReliableInputEvent) -> Result<(), String> = Ok(());
        fn send_mouse_move(&self, _d: u16, _x: u16, _y: u16) -> Result<(), String> = Ok(());
        fn send_mouse_relative(&self, _dx: i16, _dy: i16) -> Result<(), String> = Ok(());
        fn release_all_modifiers(&self) -> Result<(), String> = Ok(());
        fn switch_display(&self, _id: u16) -> Result<(), String> = Ok(());
        fn request_virtual_display(&self, _s: VirtualDisplaySpec) -> Result<(), String> = Ok(());
        fn restore_physical_displays(&self) -> Result<(), String> = Ok(());
        fn update_profile(&self, _p: StreamProfile) -> Result<(), String> = Ok(());
        fn request_idr(&self, _r: IdrReason) -> Result<(), String> = Ok(());
        fn set_privacy_screen(&self, _e: bool) -> Result<(), String> = Ok(());
        fn set_lock_remote_input(&self, _l: bool) -> Result<(), String> = Ok(());
        fn set_host_muted(&self, _m: bool) -> Result<(), String> = Ok(());
        fn set_mic_passthrough(&self, _e: bool) -> Result<(), String> = Ok(());
        fn set_always_on_top(&self, _e: bool) -> Result<(), String> = Ok(());
        fn send_power_action(&self, _a: RemotePowerAction) -> Result<(), String> = Ok(());
        fn capture_screenshot(&self) -> Result<String, String> = Ok(String::new());
        fn export_diagnostics(&self) -> Result<String, String> = Ok(String::new());
        fn upload_dropped_files(&self, _p: Vec<String>) -> Result<(), String> = Ok(());
        fn open_file_transfer(&self) -> Result<(), String> = Ok(());
        fn open_port_forward(&self) -> Result<(), String> = Ok(());
        fn reconnect(&self) -> Result<(), String> = Ok(());
        fn disconnect(&self, _r: &str) -> Result<(), String> = Ok(());
    }
}

fn make_display(
    id: u16,
    name: &str,
    width: u32,
    height: u32,
    is_primary: bool,
    is_virtual: bool,
) -> DisplayDescriptor {
    DisplayDescriptor {
        id,
        name: name.to_owned(),
        width,
        height,
        is_primary,
        is_virtual,
        ..DisplayDescriptor::default()
    }
}

const fn mode(width: u32, height: u32, refresh_hz: u16) -> DisplayModeDescriptor {
    DisplayModeDescriptor {
        width,
        height,
        refresh_hz,
    }
}

#[test]
fn physical_display_candidates_exclude_fake_presets_and_sort_by_width_then_height_desc() {
    let reported = vec![
        mode(1856, 1392, 60),
        mode(2240, 1400, 60),
        mode(2240, 1400, 90),
        mode(2048, 1152, 60),
        mode(1920, 1080, 120),
        mode(1920, 1200, 60),
    ];
    let fallbacks = [(3840, 2160, 60), (2240, 1400, 60)];
    let clean = build_clean_resolution_candidates(&reported, false, &fallbacks);

    let dims: Vec<(u32, u32)> = clean.iter().map(|m| (m.width, m.height)).collect();
    assert_eq!(
        dims,
        vec![
            (2240, 1400),
            (2048, 1152),
            (1920, 1200),
            (1920, 1080),
            (1856, 1392),
        ],
        "physical displays must sort strictly by width desc then height desc and exclude synthetic presets like 3840x2160 or 3440x1440"
    );
    assert_eq!(clean[0].refresh_hz, 90);
    assert!(!clean.iter().any(|m| m.width == 3840 || m.width == 3440));

    let pending_clean =
        build_clean_resolution_candidates(&[], false, &[(1920, 1080, 60), (2240, 1400, 60)]);
    let pending_dims: Vec<(u32, u32)> = pending_clean.iter().map(|m| (m.width, m.height)).collect();
    assert_eq!(pending_dims, vec![(2240, 1400), (1920, 1080)]);
}

#[test]
fn virtual_display_candidates_merge_presets_without_twenty_item_truncation() {
    let mut reported = Vec::new();
    for step in 0..15u32 {
        reported.push(DisplayModeDescriptor {
            width: 1000 + step * 100,
            height: 700 + step * 50,
            refresh_hz: 144,
        });
    }
    let clean = build_clean_resolution_candidates(&reported, true, &[(2880, 1800, 120)]);

    assert!(
        clean.len() > 20,
        "virtual display resolution candidates must not be truncated by .take(20), actual count: {}",
        clean.len()
    );
    for (pw, ph, _) in VIRTUAL_DISPLAY_PRESET_MODES {
        assert!(
            clean.iter().any(|m| m.width == pw && m.height == ph),
            "virtual display should include standard preset {pw}×{ph}"
        );
    }
    assert!(clean.iter().any(|m| (m.width, m.height) == (2880, 1800)));

    for pair in clean.windows(2) {
        let ordering_ok = pair[0].width > pair[1].width
            || (pair[0].width == pair[1].width && pair[0].height > pair[1].height);
        assert!(
            ordering_ok,
            "resolution ordering violates width-first descending order: {:?} -> {:?}",
            pair[0], pair[1]
        );
    }
}

#[test]
fn clean_resolution_labels_strip_all_noise_suffixes() {
    assert!((180.0..=210.0).contains(&OTHER_RESOLUTIONS_FLYOUT_WIDTH_PX));
    for (w, h, _) in VIRTUAL_DISPLAY_PRESET_MODES {
        let label = format_clean_resolution_label(w, h);
        assert_eq!(label, format!("{w} × {h}"));
        for forbidden in ["4K", "2K", "FHD", "HD", "Ultrawide", "16:10", "@", "Hz"] {
            assert!(
                !label.contains(forbidden),
                "resolution label must not retain noisy suffix {forbidden}: {label}"
            );
        }
    }
}

#[test]
fn baseline_display_resolution_locks_original_physical_size_across_switches_and_super_screen() {
    let mut baselines = HashMap::new();
    let sync = sync_baseline_display_resolutions;
    let resolve = resolve_baseline_resolution;

    let initial = vec![make_display(0, "Display 1", 2240, 1400, true, false)];
    assert!(sync(&mut baselines, &initial, false));
    assert_eq!(resolve(&baselines, &initial, 0, (2240, 1400)), (2240, 1400));

    let switched = vec![make_display(0, "Display 1", 1920, 1080, true, false)];
    assert!(sync(&mut baselines, &switched, false));
    assert_eq!(
        resolve(&baselines, &switched, 0, (1920, 1080)),
        (2240, 1400),
        "after switching to 1920×1080, Follow Remote must still show the original physical baseline 2240×1400"
    );

    let super_screen = vec![make_display(
        3,
        "Dedicated virtual display",
        3840,
        2160,
        true,
        true,
    )];
    assert!(!sync(&mut baselines, &super_screen, false));
    assert!(!baselines.contains_key(&3));
    assert_eq!(
        resolve(&baselines, &super_screen, 3, (3840, 2160)),
        (2240, 1400)
    );

    let restored = vec![make_display(
        0,
        "Display 1 (Q27G2)",
        2560,
        1440,
        true,
        false,
    )];
    assert!(sync(&mut baselines, &restored, true));
    assert_eq!(
        resolve(&baselines, &restored, 0, (2560, 1440)),
        (2560, 1440)
    );
}

#[test]
fn four_resolution_modes_maintain_strict_mutual_exclusivity() {
    let modes = [
        DisplayResolutionMode::FollowRemote,
        DisplayResolutionMode::FollowLocal,
        DisplayResolutionMode::AdaptiveWindow,
        DisplayResolutionMode::Custom {
            width: 1920,
            height: 1080,
        },
    ];

    for mode in modes {
        let state = resolve_resolution_menu_selection(mode);
        let checked_count = usize::from(state.follow_local_checked)
            + usize::from(state.follow_remote_checked)
            + usize::from(state.adaptive_window_checked)
            + usize::from(state.custom_selected.is_some());
        assert_eq!(
            checked_count, 1,
            "exactly 1 item must be checked for mode {mode:?}, got: {state:?}"
        );
    }

    let custom = resolve_resolution_menu_selection(DisplayResolutionMode::Custom {
        width: 1920,
        height: 1080,
    });
    assert_eq!(custom.custom_selected, Some((1920, 1080)));
    assert!(!custom.follow_remote_checked);
    assert!(!custom.follow_local_checked);
    assert!(!custom.adaptive_window_checked);
}

const PROD_PASSIVE_UIPI_DETAIL: &str = "Permission limited: SendInput was blocked by UIPI (possible UAC secure desktop, screenshot overlay, or elevated administrator window)";

fn uipi_ack(accepted: bool, detail: Option<&str>) -> SystemControlAck {
    SystemControlAck {
        action: SystemControlKind::InputElevationRequired,
        accepted,
        detail: detail.map(str::to_owned),
    }
}

#[test]
fn uipi_elevation_bridge_default_and_active_vs_passive_ack_feedback_work() {
    let stub = MinimalSessionBridgeStub;
    let default_err = stub
        .request_input_elevation()
        .expect_err("default implementation must return honest error");
    assert_eq!(
        default_err,
        "This platform does not support requesting remote service elevation"
    );

    assert_eq!(
        UIPI_WARNING_BANNER_COPY,
        "The remote is showing an elevated window (such as Task Manager); enable the host system service to control it"
    );
    assert_eq!(UIPI_ELEVATION_ACTION_LABEL, "Enable elevated control");

    let mut tracker = SystemControlAckTracker::default();

    let prod_passive_ack = uipi_ack(false, Some(PROD_PASSIVE_UIPI_DETAIL));
    assert!(is_passive_uipi_block_probe(&prod_passive_ack));
    assert!(tracker.apply_ack(&prod_passive_ack).message.is_empty());
    assert!(tracker.apply_ack(&uipi_ack(true, None)).message.is_empty());

    let active_ok = tracker.apply_input_elevation_ack(
        &SystemControlAck {
            action: SystemControlKind::EnableHostService,
            accepted: true,
            detail: Some("The host is already running in elevated system service mode".to_owned()),
        },
        true,
    );
    assert_eq!(active_ok.tone, BannerTone::Success);
    assert_eq!(
        active_ok.message,
        "The host is already running in elevated system service mode"
    );

    let active_cancel = tracker.apply_input_elevation_ack(
        &SystemControlAck {
            action: SystemControlKind::EnableHostService,
            accepted: false,
            detail: None,
        },
        true,
    );
    assert_eq!(active_cancel.tone, BannerTone::Error);
    assert!(active_cancel.message.contains("Background system service"));
}

#[test]
fn super_screen_mode_derivation_and_ack_reject_or_timeout_rollback_work() {
    let derive = derive_effective_display_resolution_mode;
    assert_eq!(
        derive(None, false, true, (3840, 2160), (2240, 1400), (3840, 2160)),
        DisplayResolutionMode::FollowLocal
    );
    assert_eq!(
        derive(None, false, true, (2560, 1600), (2240, 1400), (3840, 2160)),
        DisplayResolutionMode::Custom {
            width: 2560,
            height: 1600
        }
    );
    assert_eq!(
        derive(None, false, false, (2240, 1400), (2240, 1400), (3840, 2160)),
        DisplayResolutionMode::FollowRemote
    );
    assert_eq!(
        derive(None, false, false, (1920, 1080), (2240, 1400), (3840, 2160)),
        DisplayResolutionMode::Custom {
            width: 1920,
            height: 1080
        }
    );

    let (mut modes, mut adaptive, mut last_target, mut pending) =
        (HashMap::new(), false, None, None);
    let t0 = Instant::now();
    macro_rules! begin {
        ($id:expr, $m:expr, $t:expr) => {
            begin_resolution_transition(
                &mut modes,
                &mut adaptive,
                &mut last_target,
                &mut pending,
                $id,
                $m,
                $t,
            )
        };
    }
    macro_rules! expire {
        ($t:expr) => {
            rollback_resolution_transition_if_expired(
                &mut modes,
                &mut adaptive,
                &mut last_target,
                &mut pending,
                $t,
                SYSTEM_CONTROL_ACK_TIMEOUT,
            )
        };
    }

    begin!(0, DisplayResolutionMode::FollowLocal, t0);
    begin!(
        0,
        DisplayResolutionMode::Custom {
            width: 3840,
            height: 2160
        },
        t0 + Duration::from_secs(1)
    );
    assert!(rollback_resolution_transition(
        &mut modes,
        &mut adaptive,
        &mut last_target,
        &mut pending
    ));
    assert!(modes.is_empty() && !adaptive && pending.is_none());

    begin!(0, DisplayResolutionMode::AdaptiveWindow, t0);
    assert!(adaptive && !expire!(t0 + Duration::from_secs(7)));
    assert!(expire!(t0 + Duration::from_secs(8)));
    assert!(!adaptive && modes.is_empty() && pending.is_none());

    begin!(0, DisplayResolutionMode::FollowLocal, t0);
    commit_resolution_transition(&mut modes, &mut pending, 3);
    assert_eq!(modes.get(&3), Some(&DisplayResolutionMode::FollowLocal));
    assert!(!modes.contains_key(&0));
}

#[test]
fn uipi_active_elevation_ignores_passive_mouse_probes_and_auto_resets_after_30s() {
    let mut tracker = InputElevationRequestTracker::default();
    let t0 = Instant::now();
    let g1 = tracker.begin(t0);
    assert!(tracker.is_pending());

    let passive_probe = uipi_ack(false, Some(PROD_PASSIVE_UIPI_DETAIL));
    assert!(is_passive_uipi_block_probe(&passive_probe));
    assert!(tracker.consume_ack(&passive_probe).message.is_empty());
    assert!(
        tracker.is_pending(),
        "passive UIPI probes must never clear the active elevation in-flight flag"
    );
    let passive_recovery = uipi_ack(true, None);
    assert!(tracker.consume_ack(&passive_recovery).message.is_empty());
    assert!(
        tracker.is_pending(),
        "passive UIPI recovery triggered by mouse leaving an elevated window during UAC must not falsely report elevation success"
    );

    let cancel_ack = SystemControlAck {
        action: SystemControlKind::EnableHostService,
        accepted: false,
        detail: Some("The remote user cancelled the system service elevation prompt".to_owned()),
    };
    assert!(!is_passive_uipi_block_probe(&cancel_ack));
    let cancel_out = tracker.consume_ack(&cancel_ack);
    assert_eq!(cancel_out.tone, BannerTone::Error);
    assert!(
        cancel_out.message.contains("system service"),
        "{}",
        cancel_out.message
    );
    assert!(!tracker.is_pending());

    let g2 = tracker.begin(t0 + Duration::from_secs(5));
    assert!(
        tracker
            .expire_generation(g1, t0 + Duration::from_secs(120))
            .is_none()
    );
    assert!(
        tracker
            .expire_generation(
                g2,
                t0 + Duration::from_secs(5) + INPUT_ELEVATION_REQUEST_TIMEOUT
                    - Duration::from_secs(1),
            )
            .is_none()
    );
    let expired = tracker
        .expire_generation(
            g2,
            t0 + Duration::from_secs(5) + INPUT_ELEVATION_REQUEST_TIMEOUT,
        )
        .expect("must auto-reset at aligned timeout");
    assert!(!tracker.is_pending() && expired.message.contains("Timed out"));
}

#[test]
fn multi_display_switcher_labels_and_super_screen_footer_actions_are_consistent() {
    let mut p1 = make_display(0, r"\\.\DISPLAY1", 3840, 2160, true, false);
    p1.model_name = Some("PHL 279P1".to_owned());
    let mut p2 = make_display(1, r"\\.\DISPLAY2", 3840, 2160, false, false);
    p2.model_name = Some("PHL 279P1".to_owned());
    let ext_v1 = make_display(2, r"\\.\DISPLAY3", 1920, 1080, false, true);

    let mixed = vec![p1.clone(), p2, ext_v1];
    let labels = build_display_switcher_labels(&mixed);
    assert_eq!(
        labels,
        vec![
            (0, "Display 1 (PHL 279P1) (3840 × 2160)".to_owned()),
            (1, "Display 2 (PHL 279P1) (3840 × 2160)".to_owned()),
            (2, "Virtual display 1 (1920 × 1080)".to_owned()),
        ]
    );
    let footer = |d: &[DisplayDescriptor]| {
        let VirtualDisplayFooterActions {
            in_super_screen,
            show_close_extend_virtual,
        } = resolve_virtual_display_footer_actions(d);
        (in_super_screen, show_close_extend_virtual)
    };
    assert_eq!(footer(&mixed), (false, true));
    assert_eq!(footer(&[p1]), (false, false));

    let only_super = vec![make_display(0, r"\\.\DISPLAY4", 3840, 2160, true, true)];
    assert_eq!(
        build_display_switcher_labels(&only_super),
        vec![(0, "Dedicated virtual display (3840 × 2160)".to_owned())]
    );
    assert_eq!(footer(&only_super), (true, false));

    let mut baselines = HashMap::new();
    let dual_phys = vec![
        make_display(0, r"\\.\DISPLAY1", 2560, 1440, true, false),
        make_display(1, r"\\.\DISPLAY2", 1920, 1080, false, false),
    ];
    assert!(sync_baseline_display_resolutions(
        &mut baselines,
        &dual_phys,
        false
    ));
    assert_eq!(baselines.len(), 2);

    let single_phys = vec![make_display(1, r"\\.\DISPLAY2", 1920, 1080, true, false)];
    assert!(sync_baseline_display_resolutions(
        &mut baselines,
        &single_phys,
        false
    ));
    assert_eq!(
        baselines.get(&0),
        None,
        "hot-unplugged physical display 0 must be removed from the baseline table"
    );
    assert_eq!(baselines.get(&1), Some(&(1920, 1080)));
}

#[test]
fn virtual_slot_anti_collision_unified_physical_ordinals_and_restore_fallback_work() {
    use ghostdesk_ui::session::{
        capture_policy::can_restore_physical_displays, find_next_available_virtual_slot,
        resolve_display_labels,
    };

    let phys = make_display(0, r"\\.\DISPLAY1", 2560, 1440, true, false);
    let virt_named_2 = make_display(101, "Virtual display 2", 1920, 1080, false, true);
    assert_eq!(
        find_next_available_virtual_slot(&[phys.clone(), virt_named_2], &[], 3),
        Some(0),
        "when only Virtual display 2 (slot 1) remains, new allocation must return lowest free slot 0 without colliding with slot 1"
    );

    let virt_win32 = make_display(101, r"\\.\DISPLAY4", 1920, 1080, false, true);
    assert_eq!(
        find_next_available_virtual_slot(&[phys.clone(), virt_win32], &[1], 3),
        Some(0),
        "when tracked_slots marks slot 1 occupied, new allocation must return lowest free slot 0"
    );

    let v_a = make_display(100, "Virtual display 1", 1920, 1080, false, true);
    let v_c = make_display(102, "Virtual display 3", 1920, 1080, false, true);
    assert_eq!(
        find_next_available_virtual_slot(&[phys.clone(), v_a.clone(), v_c.clone()], &[0, 2], 3),
        Some(1)
    );
    let v_b = make_display(101, "Virtual display 2", 1920, 1080, false, true);
    assert_eq!(
        find_next_available_virtual_slot(&[phys, v_a, v_b, v_c], &[0, 1, 2], 3),
        None
    );

    let leading_virt = make_display(10, "Virtual display 1", 1920, 1080, false, true);
    let trailing_phys = make_display(20, "Dell U2723QE", 3840, 2160, true, false);
    let mixed = vec![leading_virt, trailing_phys];
    let resolved = resolve_display_labels(&mixed);
    assert_eq!(resolved[0].title, "Virtual display 1");
    assert_eq!(resolved[1].title, "Display 1 (Dell U2723QE)");
    assert_eq!(resolved[1].physical_ordinal, Some(1));
    let switcher = build_display_switcher_labels(&mixed);
    assert_eq!(switcher[1].1, "Display 1 (Dell U2723QE) (3840 × 2160)");

    assert!(can_restore_physical_displays(false, true));
    assert!(can_restore_physical_displays(true, false));
    assert!(!can_restore_physical_displays(false, false));
}

#[test]
fn exclusive_virtual_display_helper_still_accepts_physical_count() {
    use ghostdesk_ui::session::topbar::is_exclusive_virtual_display;

    let display = make_display(8, r"\\.\DISPLAY8", 1920, 1080, false, true);
    assert!(is_exclusive_virtual_display(&display, 0));
    assert!(!is_exclusive_virtual_display(&display, 1));
}

#[test]
fn headless_virtual_tabs_are_distinct_and_allow_single_display_detach() {
    let displays = [
        make_display(7, r"\\.\DISPLAY1", 1920, 1080, true, true),
        make_display(8, r"\\.\DISPLAY2", 1920, 1080, false, true),
    ];
    let labels = ghostdesk_ui::session::resolve_display_labels(&displays);
    assert_eq!(labels[0].title, "Virtual display 1");
    assert_eq!(labels[1].title, "Virtual display 2");
    assert!(!labels[1].is_exclusive_virtual);
    let footer = resolve_virtual_display_footer_actions(&displays);
    assert!(!footer.in_super_screen);
    assert!(footer.show_close_extend_virtual);
}

#[test]
fn virtual_display_slot_reconciliation_prevents_optimistic_loss() {
    use ghostdesk_ui::session::{
        find_next_available_virtual_slot, reconcile_virtual_display_slots,
    };

    let phys = make_display(0, r"\\.\DISPLAY1", 2560, 1440, true, false);
    let v0 = make_display(100, r"\\.\DISPLAY4", 1920, 1080, false, true);
    let mut slots = HashMap::new();
    let mut pending = Some(0);
    reconcile_virtual_display_slots(&[phys.clone(), v0.clone()], &mut slots, &mut pending);
    assert_eq!(pending, None);
    assert_eq!(slots.get(&100), Some(&0));
    let mut tracker = SystemControlAckTracker::default();
    tracker.begin_virtual_display_at(Instant::now());
    tracker.apply_ack(&SystemControlAck {
        action: SystemControlKind::DetachVirtualDisplay,
        accepted: false,
        detail: None,
    });
    reconcile_virtual_display_slots(&[phys.clone(), v0], &mut slots, &mut pending);
    assert_eq!(slots.get(&100), Some(&0));

    reconcile_virtual_display_slots(std::slice::from_ref(&phys), &mut slots, &mut pending);
    assert!(slots.is_empty());
    assert_eq!(find_next_available_virtual_slot(&[phys], &[], 3), Some(0));
}
