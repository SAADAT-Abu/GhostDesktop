//! When real network monitoring runs concurrently with short-lived COM threads, the Iroh bind must
//! stay reclaimable.
//! @author kongweiguang

#![cfg(windows)]

use ghostdesk_application::ports::transport::TransportEndpoint;
use ghostdesk_transport::{EndpointConfig, IrohTransportEndpoint};
use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Isolates the potentially deadlocking real network bind in a killable child process, so a
/// regression failure cannot hang the whole test suite.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_bind_survives_short_lived_com_apartments() {
    const CHILD: &str = "GHOSTDESK_MTA_BIND_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("concurrent_bind_survives_short_lived_com_apartments")
            .env(CHILD, "1")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
            Ok(status) => assert!(
                status.unwrap().success(),
                "concurrent bind child process failed"
            ),
            Err(_) => {
                child.kill().await.expect("reap timed-out child process");
                panic!("concurrent bind child process timed out");
            }
        }
        return;
    }

    let running = Arc::new(AtomicBool::new(true));
    let barrier = Arc::new(Barrier::new(2));
    let worker_running = running.clone();
    let worker_barrier = barrier.clone();
    let worker = std::thread::spawn(move || {
        worker_barrier.wait();
        while worker_running.load(Ordering::Acquire) {
            // SAFETY: the current thread initializes COM independently, and on success releases it
            // in matching pairs on the same thread.
            let result = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
            assert!(
                result >= 0,
                "failed to initialize test COM MTA: {result:#x}"
            );
            unsafe { CoUninitialize() };
            std::thread::yield_now();
        }
    });
    barrier.wait();
    for _ in 0..8 {
        let mut endpoints = tokio::task::JoinSet::new();
        for _ in 0..4 {
            endpoints
                .spawn(async { IrohTransportEndpoint::bind(EndpointConfig::loopback()).await });
        }
        while let Some(endpoint) = endpoints.join_next().await {
            endpoint
                .unwrap()
                .unwrap()
                .shutdown(Instant::now() + Duration::from_secs(3))
                .await
                .unwrap();
        }
    }
    running.store(false, Ordering::Release);
    worker.join().unwrap();
}
