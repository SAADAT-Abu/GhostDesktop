//! Regression test: looking up sound devices from short-lived threads must not crash on Windows.
//!
//! cpal shares one COM object between all threads. Before the fix, Windows unloaded the DLL behind
//! it when the first thread ended, and the lookup on the next thread was an access violation.
//!
//! @author kongweiguang
#![cfg(all(feature = "desktop", windows))]

use std::thread;

use ghostdesk_media::audio::{has_audio_capture_endpoint, has_audio_playback_endpoint};

#[test]
fn sound_lookups_survive_the_end_of_the_thread_that_made_the_first_one() {
    for _ in 0..3 {
        let first = thread::spawn(has_audio_capture_endpoint).join();
        assert!(first.is_ok(), "capture lookup thread must not panic");
        let second = thread::spawn(has_audio_playback_endpoint).join();
        assert!(second.is_ok(), "playback lookup thread must not panic");
    }
}
