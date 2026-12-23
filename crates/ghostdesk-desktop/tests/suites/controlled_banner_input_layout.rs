//! @author kongweiguang

use super::controlled_banner_input::{
    BannerInputContext, BannerInputEvent, BannerMouseButton, InputOrigin,
};
use super::layout::{
    BANNER_BOTTOM_MARGIN_DIP, BANNER_HEIGHT_DIP, BANNER_WIDTH_DIP, BannerLifecycleTable,
    BannerScreenRect, ConfigurePlan, WorkAreaRect, compute_banner_rect_for_observed_dpi,
    compute_banner_rect_in_work_area,
};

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
                x: 766,
                y: 980,
                width: 388,
                height: 44,
            },
        ),
        (
            120,
            BannerScreenRect {
                x: 717,
                y: 965,
                width: 485,
                height: 55,
            },
        ),
        (
            144,
            BannerScreenRect {
                x: 669,
                y: 950,
                width: 582,
                height: 66,
            },
        ),
        (
            192,
            BannerScreenRect {
                x: 572,
                y: 920,
                width: 776,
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
                BANNER_BOTTOM_MARGIN_DIP,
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
    let first = compute_banner_rect_in_work_area(work, 96, 388, 44, 16);
    let converged = compute_banner_rect_for_observed_dpi(work, 96, 144);
    assert_eq!(first.width, 388);
    assert_eq!(first.height, 44);
    assert_eq!(converged.width, 582);
    assert_eq!(converged.height, 66);
    assert_eq!(
        converged,
        compute_banner_rect_in_work_area(work, 144, 388, 44, 16),
        "second convergence pass must use the new DPI observed after move"
    );
    assert_ne!(converged, first);

    let same_dpi = compute_banner_rect_for_observed_dpi(work, 120, 120);
    assert_eq!(
        same_dpi,
        compute_banner_rect_in_work_area(work, 120, 388, 44, 16),
        "both passes must produce identical results when DPI has not changed"
    );
    let fallback = compute_banner_rect_for_observed_dpi(work, 96, 0);
    assert_eq!(
        fallback, first,
        "must fall back to initial DPI when observed DPI is 0"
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
