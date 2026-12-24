//! @author kongweiguang

use std::cell::RefCell;

use super::{
    BannerClearOutcome, ControlledBannerSlot, ExistingBannerOutcome, clear_banner_if_matching,
    sync_existing_banner_slot,
};
use crate::win_window_ops::{MAC_BANNER_BOTTOM_MARGIN_PT, compute_mac_banner_bottom_center_origin};

#[derive(Default)]
struct FakeRegistry {
    controlled_banner: Option<(u32, u32)>,
}

impl ControlledBannerSlot for FakeRegistry {
    type Handle = u32;
    type Banner = u32;

    fn banner_slot(&self) -> &Option<(Self::Handle, Self::Banner)> {
        &self.controlled_banner
    }

    fn banner_slot_mut(&mut self) -> &mut Option<(Self::Handle, Self::Banner)> {
        &mut self.controlled_banner
    }
}

fn registry_with(handle: u32) -> RefCell<FakeRegistry> {
    RefCell::new(FakeRegistry {
        controlled_banner: Some((handle, handle + 100)),
    })
}

#[test]
fn configuration_failure_clears_matching_slot_and_rebuilds() {
    let registry = registry_with(7);
    let outcome = sync_existing_banner_slot(&registry, |handle, banner| {
        assert_eq!((*handle, *banner), (7, 107));
        false
    });
    assert_eq!(outcome, ExistingBannerOutcome::Rebuild);
    assert_eq!(registry.borrow().controlled_banner, None);
}

#[test]
fn invalid_handle_reentrant_cleanup_does_not_panic_and_rebuilds() {
    let registry = registry_with(11);
    let outcome = sync_existing_banner_slot(&registry, |handle, _| {
        assert_eq!(*handle, 11);
        registry.borrow_mut().controlled_banner = None;
        false
    });
    assert_eq!(outcome, ExistingBannerOutcome::Rebuild);
    assert_eq!(registry.borrow().controlled_banner, None);
}

#[test]
fn mismatched_reentrant_handle_is_preserved_and_not_rebuilt() {
    let registry = registry_with(21);
    let outcome = sync_existing_banner_slot(&registry, |handle, _| {
        assert_eq!(*handle, 21);
        registry.borrow_mut().controlled_banner = Some((22, 122));
        false
    });
    assert_eq!(outcome, ExistingBannerOutcome::Keep);
    assert_eq!(registry.borrow().controlled_banner, Some((22, 122)));
    assert_eq!(
        clear_banner_if_matching(&registry, &21),
        BannerClearOutcome::Replaced
    );
    assert_eq!(registry.borrow().controlled_banner, Some((22, 122)));
}

#[test]
fn successful_refresh_keeps_slot_and_empty_slot_rebuilds() {
    let registry = registry_with(31);
    let outcome = sync_existing_banner_slot(&registry, |_, _| true);
    assert_eq!(outcome, ExistingBannerOutcome::Keep);
    assert_eq!(registry.borrow().controlled_banner, Some((31, 131)));

    let empty = RefCell::new(FakeRegistry::default());
    let outcome = sync_existing_banner_slot(&empty, |_, _| {
        panic!("empty slot must not invoke refresh closure")
    });
    assert_eq!(outcome, ExistingBannerOutcome::Rebuild);
}

#[test]
fn mac_banner_bottom_center_standard_visible_frame() {
    let (x, y) = compute_mac_banner_bottom_center_origin(
        0.0,
        68.0,
        1680.0,
        957.0,
        388.0,
        44.0,
        MAC_BANNER_BOTTOM_MARGIN_PT,
    );
    assert_eq!((x, y), (646.0, 84.0));
}

#[test]
fn mac_banner_bottom_center_clamps_narrow_screen() {
    let (x, y) = compute_mac_banner_bottom_center_origin(
        10.0,
        40.0,
        300.0,
        600.0,
        388.0,
        44.0,
        MAC_BANNER_BOTTOM_MARGIN_PT,
    );
    assert_eq!((x, y), (10.0, 56.0));
}

#[test]
fn mac_banner_bottom_center_clamps_short_screen() {
    let (x, y) = compute_mac_banner_bottom_center_origin(
        0.0,
        68.0,
        1280.0,
        50.0,
        388.0,
        44.0,
        MAC_BANNER_BOTTOM_MARGIN_PT,
    );
    assert_eq!((x, y), (446.0, 74.0));

    let (x_ultra, y_ultra) = compute_mac_banner_bottom_center_origin(
        0.0,
        68.0,
        1280.0,
        30.0,
        388.0,
        44.0,
        MAC_BANNER_BOTTOM_MARGIN_PT,
    );
    assert_eq!((x_ultra, y_ultra), (446.0, 68.0));
}

#[test]
fn mac_banner_bottom_center_supports_negative_secondary_origin() {
    let (x, y) = compute_mac_banner_bottom_center_origin(
        -1920.0,
        40.0,
        1920.0,
        1000.0,
        388.0,
        44.0,
        MAC_BANNER_BOTTOM_MARGIN_PT,
    );
    assert_eq!((x, y), (-1154.0, 56.0));
}
