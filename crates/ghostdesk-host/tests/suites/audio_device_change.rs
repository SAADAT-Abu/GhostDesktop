//! @author kongweiguang

use super::{Mutex, Notify, observe_output_device};

#[tokio::test]
async fn device_change_during_send_survives_until_next_poll() {
    let selected = Mutex::new(Some(String::from("first")));
    let changes = Notify::new();
    let (device, changed) = observe_output_device(&selected, &changes);
    assert_eq!(device.as_deref(), Some("first"));
    *selected.lock().unwrap() = None;
    changes.notify_waiters();

    tokio::select! {
        biased;
        _ = changed => {}
        _ = std::future::ready(()) => panic!("device change must already be observable"),
    }
    assert!(observe_output_device(&selected, &changes).0.is_none());
}
