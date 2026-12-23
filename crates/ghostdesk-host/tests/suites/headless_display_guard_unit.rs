//! @author kongweiguang

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::ports::media::DisplayInfo;

use super::{HEADLESS_DISPLAY_POLL_ATTEMPTS, poll_headless_displays_until};

#[tokio::test]
async fn headless_poll_budget_and_timeout_error_are_friendly() {
    assert_eq!(HEADLESS_DISPLAY_POLL_ATTEMPTS, 30);
    let calls = Arc::new(AtomicUsize::new(0));
    let probe_calls = Arc::clone(&calls);
    let err = poll_headless_displays_until(3, Duration::ZERO, move || {
        probe_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    })
    .await
    .expect_err("persistent failure to enumerate displays must return an error");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let message = err.to_string();
    assert!(
        message.contains("The virtual display was started")
            && message.contains("check the virtual display driver status and retry"),
        "timeout error message should be clear and actionable: {message}"
    );
    assert!(
        !message.contains("ms") && !message.contains("29300"),
        "must not expose raw millisecond wait duration to users: {message}"
    );
    let closing = ghostdesk_application::format_host_media_start_failure(&err);
    assert!(
        closing.contains("The virtual display was started")
            && closing.contains("check the virtual display driver status and retry"),
        "SessionClosing must preserve readable virtual display failure reason: {closing}"
    );
}

#[tokio::test]
async fn headless_poll_stops_immediately_when_display_becomes_visible() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe_calls = Arc::clone(&calls);
    let displays = poll_headless_displays_until(5, Duration::ZERO, move || {
        let call = probe_calls.fetch_add(1, Ordering::SeqCst);
        if call < 2 {
            Ok(Vec::new())
        } else {
            Ok(vec![DisplayInfo {
                id: 7,
                name: r"\\.\DISPLAY7".to_owned(),
                is_primary: true,
                ..DisplayInfo::default()
            }])
        }
    })
    .await
    .expect("must return after display enumeration succeeds");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0].id, 7);
}
