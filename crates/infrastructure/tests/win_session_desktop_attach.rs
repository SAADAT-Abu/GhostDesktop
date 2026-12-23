//! @author kongweiguang
#![cfg(windows)]

use std::thread;

use ghostdesk_infrastructure::platform::win_session::sync_current_thread_to_active_input_desktop;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessHandleCount(h_process: isize, pdw_handle_count: *mut u32) -> i32;
}

fn process_handle_count() -> u32 {
    let mut count = 0u32;
    // SAFETY: Passes a valid output pointer and the `GetCurrentProcess()` pseudo handle.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert!(ok != 0, "GetProcessHandleCount call failed");
    count
}

#[test]
fn repeated_sync_across_threads_does_not_leak_desktop_handles() {
    thread::spawn(|| {
        for _ in 0..2 {
            assert!(sync_current_thread_to_active_input_desktop());
        }
    })
    .join()
    .expect("warmup thread should not panic");

    let before = process_handle_count();

    for index in 0..24 {
        thread::spawn(move || {
            for cycle in 0..2 {
                assert!(
                    sync_current_thread_to_active_input_desktop(),
                    "thread {index} failed to attach to active input desktop on cycle {cycle}"
                );
            }
        })
        .join()
        .expect("attach thread should not panic");
    }

    let after = process_handle_count();
    eprintln!("win_session_desktop_attach handle count: before={before}, after={after}");
    assert!(
        after <= before + 4,
        "handle count grew abnormally after cross-thread active input desktop attach: before={before}, after={after}"
    );
}
