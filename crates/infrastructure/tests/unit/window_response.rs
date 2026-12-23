//! @author kongweiguang

use super::*;
use std::{cell::Cell, sync::mpsc, time::Instant};
use windows::{
    Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPED,
    },
    core::w,
};

#[test]
fn rejected_probe_never_executes_window_operation() {
    for action in [
        "win_set_rect",
        "win_restore_normal",
        "win_set_maximized",
        "win_set_minimized",
    ] {
        let called = Cell::new(false);
        let result = guarded_window_operation(
            action,
            1,
            || (2, 3),
            || false,
            || {
                called.set(true);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!called.get());
    }
    let reads = Cell::new(0);
    let called = Cell::new(false);
    let result = guarded_window_operation(
        "test",
        1,
        || {
            let count = reads.get();
            reads.set(count + 1);
            if count == 0 { (2, 3) } else { (4, 3) }
        },
        || true,
        || {
            called.set(true);
            Ok(())
        },
    );
    assert!(result.is_err());
    assert!(!called.get());
}

#[test]
fn same_thread_is_rejected_before_probe() {
    let probed = Cell::new(false);
    let result = guarded_window_operation(
        "test",
        2,
        || (2, 3),
        || {
            probed.set(true);
            true
        },
        || Ok(()),
    );
    assert!(result.is_err());
    assert!(!probed.get());
}

#[test]
fn responsive_window_executes_and_propagates_failure() {
    let called = Cell::new(false);
    let result = guarded_window_operation(
        "test",
        1,
        || (2, 3),
        || true,
        || {
            called.set(true);
            Err(InfraError::SystemControl {
                action: "test",
                reason: "window operation failed".into(),
            })
        },
    );
    assert!(called.get());
    assert!(result.is_err());
}

#[test]
fn unresponsive_window_is_bounded_and_does_not_mutate() {
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPED,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create hidden window");
        ready_tx.send(hwnd.0 as usize as u64).unwrap();
        release_rx.recv().unwrap();
        unsafe { DestroyWindow(hwnd) }.expect("destroy window");
    });
    let window_id = ready_rx.recv().unwrap();
    let called = Cell::new(false);
    let start = Instant::now();
    let result = WindowsWindowFitBackend::with_responsive_hwnd(window_id, "test", |_| {
        called.set(true);
        Ok(())
    });
    let elapsed = start.elapsed();
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert!(result.is_err());
    assert!(!called.get());
    assert!(elapsed < std::time::Duration::from_secs(3));
}
