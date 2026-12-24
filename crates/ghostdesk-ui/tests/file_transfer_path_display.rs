//! Regression tests: how the file queue shows receive and send paths, and detection of internal markers.
//!
//! @author kongweiguang

use ghostdesk_ui::file_transfer::queue::{
    format_display_transfer_path, is_internal_transfer_marker,
};

#[test]
fn formats_internal_drop_and_incoming_markers() {
    assert!(is_internal_transfer_marker("/@drop/0/32604/15659"));
    assert!(is_internal_transfer_marker("/incoming/"));
    assert!(!is_internal_transfer_marker(
        "C:\\Users\\demo\\Desktop\\a.zip"
    ));

    assert_eq!(
        format_display_transfer_path("/@drop/0/32604/15659"),
        "Remote drop folder (the other device did not report the path)"
    );
    assert_eq!(
        format_display_transfer_path("/@drop/0/32604/15659/@rel/a/b"),
        "Remote drop folder/a/b (the other device did not report the path)"
    );
    assert_eq!(
        format_display_transfer_path("/incoming/"),
        "Remote default download folder"
    );
    assert_eq!(
        format_display_transfer_path("/incoming"),
        "Remote default download folder"
    );
    assert_eq!(
        format_display_transfer_path("/incoming/@rel/sub/dir"),
        "Remote default download folder/sub/dir"
    );
    assert_eq!(
        format_display_transfer_path("/incoming/file.zip"),
        "Remote default download folder/file.zip"
    );
    assert_eq!(
        format_display_transfer_path("C:\\Users\\demo\\Desktop"),
        "C:\\Users\\demo\\Desktop"
    );
    assert_eq!(
        format_display_transfer_path(r"\\?\C:\Users\demo\Desktop\a.exe"),
        r"C:\Users\demo\Desktop\a.exe"
    );
    assert_eq!(
        format_display_transfer_path(r"\\?\UNC\server\share\a.exe"),
        r"\\server\share\a.exe"
    );
}
