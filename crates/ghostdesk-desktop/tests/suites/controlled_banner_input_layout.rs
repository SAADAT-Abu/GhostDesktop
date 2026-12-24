//! @author kongweiguang

use ghostdesk_ui::{BANNER_EDGE_MARGIN_DIP, BANNER_HEIGHT_DIP, BANNER_WIDTH_DIP};

use crate::controlled_banner_prefs::{
    BANNER_ANCHOR_SCALE, ControlledBannerAnchor, ControlledBannerPrefs, ControlledBannerPrefsStore,
    parse_controlled_banner_prefs_bytes,
};

use super::controlled_banner_geometry::{
    BannerScreenRect, WorkAreaRect, compute_anchor_from_rect, compute_avoidance_rect,
    compute_banner_rect_for_anchor, compute_banner_rect_for_observed_dpi,
    compute_banner_rect_in_work_area,
};
use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerMouseButton, InputOrigin,
};
use super::layout::{BannerLifecycleTable, ConfigurePlan};

const HWND: isize = 0x100;

fn context() -> BannerInputContext {
    BannerInputContext::default()
}

#[test]
fn work_area_bottom_center_position_scales_all_dpis_taskbars_and_tiny_screens() {
    let bottom_taskbar = WorkAreaRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let expected = [
        (
            96,
            BannerScreenRect {
                x: 740,
                y: 980,
                width: 440,
                height: 44,
            },
        ),
        (
            120,
            BannerScreenRect {
                x: 685,
                y: 965,
                width: 550,
                height: 55,
            },
        ),
        (
            144,
            BannerScreenRect {
                x: 630,
                y: 950,
                width: 660,
                height: 66,
            },
        ),
        (
            192,
            BannerScreenRect {
                x: 520,
                y: 920,
                width: 880,
                height: 88,
            },
        ),
    ];
    for (dpi, rect) in expected {
        assert_eq!(
            compute_banner_rect_in_work_area(
                bottom_taskbar,
                dpi,
                BANNER_WIDTH_DIP,
                BANNER_HEIGHT_DIP,
                BANNER_EDGE_MARGIN_DIP,
            ),
            rect,
            "incorrect bottom-center placement for DPI={dpi}"
        );
    }

    let top_taskbar = WorkAreaRect {
        left: 0,
        top: 40,
        right: 1920,
        bottom: 1080,
    };
    assert_eq!(
        compute_banner_rect_in_work_area(top_taskbar, 96, 388, 44, 16),
        BannerScreenRect {
            x: 766,
            y: 1020,
            width: 388,
            height: 44
        }
    );
    let left_taskbar = WorkAreaRect {
        left: 60,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    assert_eq!(
        compute_banner_rect_in_work_area(left_taskbar, 96, 388, 44, 16),
        BannerScreenRect {
            x: 796,
            y: 1020,
            width: 388,
            height: 44
        }
    );
    let right_taskbar = WorkAreaRect {
        left: 0,
        top: 0,
        right: 1860,
        bottom: 1080,
    };
    assert_eq!(
        compute_banner_rect_in_work_area(right_taskbar, 96, 388, 44, 16),
        BannerScreenRect {
            x: 736,
            y: 1020,
            width: 388,
            height: 44
        }
    );
    let negative_work = WorkAreaRect {
        left: -2560,
        top: -200,
        right: -1280,
        bottom: 880,
    };
    assert_eq!(
        compute_banner_rect_in_work_area(negative_work, 144, 388, 44, 16),
        BannerScreenRect {
            x: -2211,
            y: 790,
            width: 582,
            height: 66
        }
    );

    let tiny = WorkAreaRect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 100,
    };
    assert_eq!(
        compute_banner_rect_in_work_area(tiny, 96, 388, 44, 16),
        BannerScreenRect {
            x: 0,
            y: 40,
            width: 300,
            height: 44
        }
    );
    let tiny_height = WorkAreaRect {
        left: 0,
        top: 0,
        right: 200,
        bottom: 30,
    };
    assert_eq!(
        compute_banner_rect_in_work_area(tiny_height, 96, 388, 44, 16),
        BannerScreenRect {
            x: 0,
            y: 0,
            width: 200,
            height: 30
        }
    );
    let zero_dpi = compute_banner_rect_in_work_area(bottom_taskbar, 0, 388, 44, 16);
    assert_eq!(
        zero_dpi,
        BannerScreenRect {
            x: 766,
            y: 980,
            width: 388,
            height: 44
        }
    );
}

#[test]
fn mixed_dpi_convergence_recomputes_rect_after_monitor_change() {
    let work = WorkAreaRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let first = compute_banner_rect_in_work_area(work, 96, BANNER_WIDTH_DIP, 44, 16);
    let converged = compute_banner_rect_for_observed_dpi(work, 96, 144, false, None);
    assert_eq!(first.width, BANNER_WIDTH_DIP);
    assert_eq!(first.height, 44);
    assert_eq!(converged.width, 660);
    assert_eq!(converged.height, 66);
    assert_eq!(
        converged,
        compute_banner_rect_in_work_area(work, 144, BANNER_WIDTH_DIP, 44, 16),
        "second convergence pass must use the new DPI observed after move"
    );
    assert_ne!(converged, first);

    let same_dpi = compute_banner_rect_for_observed_dpi(work, 120, 120, false, None);
    assert_eq!(
        same_dpi,
        compute_banner_rect_in_work_area(work, 120, BANNER_WIDTH_DIP, 44, 16),
        "both passes must produce identical results when DPI has not changed"
    );
    let fallback = compute_banner_rect_for_observed_dpi(work, 96, 0, false, None);
    assert_eq!(
        fallback, first,
        "an observed DPI of 0 must fall back to the first DPI"
    );
}

#[test]
fn lifecycle_table_is_idempotent_and_isolates_hwnd_reuse_generations() {
    let mut table = BannerLifecycleTable::default();
    let plan = table.configure(HWND);
    assert!(plan.install_subclass);
    assert_eq!(plan.generation, 1);
    assert!(table.mark_subclass_installed(HWND, plan.generation));
    assert!(table.is_subclass_installed(HWND));
    assert!(table.should_position_initial(HWND));
    table.mark_positioned(HWND);
    assert!(!table.should_position_initial(HWND));

    let down = table
        .process_message(
            HWND,
            plan.generation,
            InputOrigin::Untagged,
            BannerInputEvent::ClientDown {
                button: BannerMouseButton::Left,
            },
            context(),
        )
        .expect("configured window must accept message");
    assert!(!down.consume);
    let repeated = table.configure(HWND);
    assert_eq!(
        repeated,
        ConfigurePlan {
            generation: 1,
            install_subclass: false
        }
    );
    assert!(!table.should_position_initial(HWND));
    assert!(!table.configure(HWND).install_subclass);
    table
        .process_message(
            HWND,
            plan.generation,
            InputOrigin::Untagged,
            BannerInputEvent::ClientUp {
                button: BannerMouseButton::Left,
            },
            context(),
        )
        .expect("configured window must accept release after repeated configure");
    assert!(
        table.take_action_authorization(HWND),
        "repeated configure must not reset an in-progress local gesture"
    );
    table.finish_forwarded_mouse_up(HWND, plan.generation);
    assert!(!table.take_action_authorization(HWND));

    assert!(!table.remove_window(HWND, 99));
    assert!(
        table
            .process_message(
                HWND,
                99,
                InputOrigin::Untagged,
                BannerInputEvent::ClientDown {
                    button: BannerMouseButton::Left
                },
                context(),
            )
            .is_none()
    );
    assert!(table.remove_window(HWND, plan.generation));
    assert!(!table.is_subclass_installed(HWND));
    assert!(!table.take_action_authorization(HWND));

    let reused = table.configure(HWND);
    assert!(reused.install_subclass);
    assert_eq!(reused.generation, 2);
    assert!(table.should_position_initial(HWND));
    assert!(!table.remove_window(HWND, plan.generation));
    assert!(!table.take_action_authorization(HWND));
    assert!(table.mark_subclass_installed(HWND, reused.generation));
    assert!(table.is_subclass_installed(HWND));
}

#[test]
fn fixed_point_anchor_round_trip_and_zero_drift_across_toggles_and_dpis() {
    let works = [
        WorkAreaRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        },
        WorkAreaRect {
            left: 60,
            top: 40,
            right: 1860,
            bottom: 1080,
        },
        WorkAreaRect {
            left: -2560,
            top: -120,
            right: -1280,
            bottom: 920,
        },
    ];
    for work in works {
        for dpi in [96u32, 120, 144, 192] {
            let anchor = ControlledBannerAnchor {
                x_ratio: 2_500,
                y_ratio: 7_500,
            };
            let initial_std = compute_banner_rect_for_anchor(work, dpi, false, Some(anchor));
            let mut latest_std = initial_std;
            for _ in 0..10 {
                let compact = compute_banner_rect_for_anchor(work, dpi, true, Some(anchor));
                assert!(
                    compact.x >= work.left
                        && compact.y >= work.top
                        && compact.x + compact.width <= work.right
                        && compact.y + compact.height <= work.bottom
                );
                latest_std = compute_banner_rect_for_anchor(work, dpi, false, Some(anchor));
            }
            assert_eq!(
                latest_std, initial_std,
                "DPI={dpi}: repeated collapse and expand must not drift"
            );
            let round_tripped = compute_anchor_from_rect(work, initial_std);
            let restored = compute_banner_rect_for_anchor(work, dpi, false, Some(round_tripped));
            assert!((restored.x - initial_std.x).abs() <= 1);
            assert!((restored.y - initial_std.y).abs() <= 1);
        }
    }

    let tight_work = WorkAreaRect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 44,
    };
    let full_rect = BannerScreenRect {
        x: 0,
        y: 0,
        width: 300,
        height: 44,
    };
    assert_eq!(
        compute_anchor_from_rect(tight_work, full_rect),
        ControlledBannerAnchor {
            x_ratio: 0,
            y_ratio: 0
        }
    );
    let clamped_out = compute_anchor_from_rect(
        WorkAreaRect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        },
        BannerScreenRect {
            x: 9999,
            y: -50,
            width: 388,
            height: 44,
        },
    );
    assert_eq!(
        clamped_out,
        ControlledBannerAnchor {
            x_ratio: BANNER_ANCHOR_SCALE,
            y_ratio: 0
        }
    );
}

#[test]
fn avoidance_rect_uses_predefined_opposite_dock_only_and_guards_tiny_work_areas() {
    let work = WorkAreaRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let bottom = BannerScreenRect {
        x: 1500,
        y: 980,
        width: 388,
        height: 44,
    };
    let top_target =
        compute_avoidance_rect(work, bottom, (1600, 1000), 96).expect("lower half must dock top");
    assert_eq!(
        top_target,
        BannerScreenRect {
            x: 766,
            y: 16,
            width: 388,
            height: 44,
        }
    );
    let back_bottom = compute_avoidance_rect(work, top_target, (900, 30), 96)
        .expect("upper half must dock bottom");
    assert_eq!(
        back_bottom,
        BannerScreenRect {
            x: 766,
            y: 980,
            width: 388,
            height: 44,
        }
    );

    let tiny = WorkAreaRect {
        left: 0,
        top: 0,
        right: 400,
        bottom: 60,
    };
    let current = BannerScreenRect {
        x: 6,
        y: 16,
        width: 388,
        height: 44,
    };
    assert_eq!(compute_avoidance_rect(tiny, current, (100, 20), 96), None);
}

#[test]
fn banner_prefs_store_is_fault_tolerant_and_updates_fields_independently() {
    assert_eq!(
        parse_controlled_banner_prefs_bytes(
            br#"{"collapsed":true,"anchor":{"x_ratio":99999,"y_ratio":500}}"#
        ),
        ControlledBannerPrefs {
            collapsed: true,
            anchor: None
        }
    );
    assert_eq!(
        parse_controlled_banner_prefs_bytes(br#"{"collapsed":true,"anchor":"bad"}"#),
        ControlledBannerPrefs {
            collapsed: true,
            anchor: None
        }
    );
    assert_eq!(
        parse_controlled_banner_prefs_bytes(br#"{"collapsed":true,"anchor":123}"#),
        ControlledBannerPrefs {
            collapsed: true,
            anchor: None
        }
    );
    assert_eq!(
        parse_controlled_banner_prefs_bytes(br#"{"collapsed":true}"#),
        ControlledBannerPrefs {
            collapsed: true,
            anchor: None
        }
    );
    assert_eq!(
        parse_controlled_banner_prefs_bytes(
            br#"{"collapsed":"oops","anchor":{"x_ratio":123,"y_ratio":456}}"#
        ),
        ControlledBannerPrefs {
            collapsed: false,
            anchor: Some(ControlledBannerAnchor {
                x_ratio: 123,
                y_ratio: 456
            })
        }
    );
    assert_eq!(
        parse_controlled_banner_prefs_bytes(br#"{broken json"#),
        ControlledBannerPrefs::default()
    );

    let dir = std::env::temp_dir().join(format!("ghostdesk-banner-prefs-{}", uuid::Uuid::new_v4()));
    let store = ControlledBannerPrefsStore::load(&dir);
    let anchor = ControlledBannerAnchor {
        x_ratio: 2_000,
        y_ratio: 8_000,
    };
    store.save_collapsed(true).unwrap();
    store.save_anchor(anchor).unwrap();
    store.save_collapsed(false).unwrap();
    assert!(
        store
            .save_anchor(ControlledBannerAnchor {
                x_ratio: 10_001,
                y_ratio: 0
            })
            .is_err()
    );
    let reloaded = ControlledBannerPrefsStore::load(&dir);
    assert_eq!(
        reloaded.snapshot(),
        ControlledBannerPrefs {
            collapsed: false,
            anchor: Some(anchor),
        }
    );

    let newer_seq = reloaded.alloc_collapsed_seq();
    let stale_seq = newer_seq.saturating_sub(1);
    reloaded.save_collapsed_with_seq(true, newer_seq).unwrap();
    reloaded.save_collapsed_with_seq(false, stale_seq).unwrap();
    assert!(reloaded.snapshot().collapsed);
    let _ = std::fs::remove_dir_all(&dir);
}
