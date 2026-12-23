//! Windows DXGI output identity selection regression tests: stable device names first, then
//! explicit numbers, never silently falling back from a stale number to the primary/first display.
//!
//! @author kongweiguang
#![cfg(feature = "desktop")]
#![cfg(all(feature = "desktop", windows))]

use ghostdesk_application::ports::media::DisplayInfo;
use ghostdesk_media::select_dxgi_output_index;

fn display(id: u16, name: &str, is_primary: bool) -> DisplayInfo {
    DisplayInfo {
        id,
        name: name.to_owned(),
        is_primary,
        ..DisplayInfo::default()
    }
}

/// Verifies a recorded output device name takes priority over number offsets: after a PnP reorder,
/// even if display_id changed it stays locked to the same physical output.
#[test]
fn stored_output_name_wins_over_explicit_and_primary_ids() {
    let outputs = vec![
        display(0, r"\\.\DISPLAY1", true),
        display(1, r"\\.\DISPLAY2", false),
        display(2, r"\\.\DISPLAY3", false),
    ];
    assert_eq!(
        select_dxgi_output_index(&outputs, Some(r"\\.\DISPLAY3"), Some(1)),
        Some(2),
        "must ignore shifted explicit index when stable device name is present to avoid capturing DISPLAY2"
    );
    assert_eq!(
        select_dxgi_output_index(&outputs, Some(r"\\.\display1"), Some(2)),
        Some(0),
        "device name matching must be case-insensitive"
    );
}

/// Verifies selection by explicit number when there is no device name; when a stale number does not
/// exist it returns None, without wrongly falling back to the primary or first display.
#[test]
fn explicit_display_id_never_falls_back_to_primary_or_first_when_stale() {
    let outputs = vec![
        display(0, r"\\.\DISPLAY1", true),
        display(2, r"\\.\DISPLAY3", false),
    ];
    assert_eq!(
        select_dxgi_output_index(&outputs, None, Some(2)),
        Some(1),
        "must match explicit display_id exactly when no device name is set"
    );
    assert_eq!(
        select_dxgi_output_index(&outputs, None, Some(9)),
        None,
        "stale explicit display_id must fail without falling back to primary/first display"
    );
    assert_eq!(
        select_dxgi_output_index(&outputs, Some(r"\\.\DISPLAY9"), Some(2)),
        None,
        "must fail when recorded device name is stale instead of falling back to a potentially reused explicit index"
    );
}

/// Verifies the primary display is chosen only when there is neither a device name nor an explicit
/// number (initialization default primary), then the first output.
#[test]
fn default_selection_prefers_primary_then_first_output() {
    let outputs = vec![
        display(3, r"\\.\DISPLAY4", false),
        display(1, r"\\.\DISPLAY2", true),
    ];
    assert_eq!(select_dxgi_output_index(&outputs, None, None), Some(1));
    let outputs_without_primary = vec![
        display(3, r"\\.\DISPLAY4", false),
        display(1, r"\\.\DISPLAY2", false),
    ];
    assert_eq!(
        select_dxgi_output_index(&outputs_without_primary, None, None),
        Some(0)
    );
    assert_eq!(select_dxgi_output_index(&[], None, None), None);
}
