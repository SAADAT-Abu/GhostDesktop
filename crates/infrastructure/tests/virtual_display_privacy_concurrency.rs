//! @author kongweiguang

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread,
    time::Duration,
};

use ghostdesk_application::{
    AppError,
    ports::media::{VirtualDisplayHandle, VirtualDisplayPort, VirtualDisplaySpec},
};
use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayTopologyEntry, DisplayTopologySnapshot, InfraError,
    SystemVirtualDisplayPort, VirtualDisplayDriverBackend, VirtualDisplayDriverKind,
};

const LIMIT: Duration = Duration::from_secs(5);
type Gate = Mutex<Option<(Sender<()>, Receiver<()>)>>;

#[derive(Default)]
struct PrivacyBackend {
    creating: Gate,
    blanking: Gate,
    blanks: AtomicUsize,
    fail_create: AtomicBool,
    fail_blank: AtomicBool,
    fail_restore: AtomicBool,
    fail_destroy: AtomicBool,
    created: Mutex<Vec<String>>,
}

fn pause(gate: &Gate) {
    let pair = gate.lock().unwrap().take();
    if let Some((entered, proceed)) = pair {
        entered.send(()).unwrap();
        proceed.recv_timeout(LIMIT).unwrap();
    }
}

fn arm(gate: &Gate) -> (Receiver<()>, Sender<()>) {
    let (entered, ready) = channel();
    let (resume, proceed) = channel();
    *gate.lock().unwrap() = Some((entered, proceed));
    (ready, resume)
}

fn check_failure(flag: &AtomicBool, reason: &str) -> Result<(), InfraError> {
    if flag.swap(false, Ordering::SeqCst) {
        return Err(InfraError::VirtualDisplay {
            reason: reason.to_owned(),
        });
    }
    Ok(())
}

impl VirtualDisplayDriverBackend for PrivacyBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(Vec::new())
    }

    fn capture_topology_snapshot(&self) -> Result<DisplayTopologySnapshot, InfraError> {
        let created = self.created.lock().unwrap().clone();
        Ok(DisplayTopologySnapshot {
            entries: created
                .into_iter()
                .map(|device_name| DisplayTopologyEntry {
                    device_name,
                    device_string: "Mock Virtual Display".to_owned(),
                    device_id: "ROOT\\MOCKVDD".to_owned(),
                    active: true,
                    primary: false,
                    position_x: 0,
                    position_y: 0,
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    bits_per_pel: 32,
                    detected_virtual_driver: Some(VirtualDisplayDriverKind::IddSampleOrMttVdd),
                })
                .collect(),
        })
    }

    fn topology_reports_virtual_displays(&self) -> bool {
        true
    }

    fn create_virtual_display(
        &self,
        spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        pause(&self.creating);
        check_failure(&self.fail_create, "mount failed")?;
        let device = format!("mock{}", spec.slot);
        let mut created = self.created.lock().unwrap();
        if !created
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&device))
        {
            created.push(device.clone());
        }
        drop(created);
        Ok(VirtualDisplayHandle::with_slot_mode(
            u16::from(spec.slot) + 1,
            spec.slot,
            spec.mode,
            format!("device={device}"),
        ))
    }

    fn blank_physical_displays_for_privacy(
        &self,
        _: &str,
        _: u32,
        _: &[String],
    ) -> Result<(), InfraError> {
        self.blanks.fetch_add(1, Ordering::SeqCst);
        pause(&self.blanking);
        check_failure(&self.fail_blank, "blank failed")
    }

    fn restore_topology_snapshot(&self, _: &DisplayTopologySnapshot) -> Result<(), InfraError> {
        check_failure(&self.fail_restore, "restore failed")
    }

    fn destroy_virtual_display(&self, handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        check_failure(&self.fail_destroy, "unplug failed")?;
        if let Some(device) = handle.device_name() {
            self.created
                .lock()
                .unwrap()
                .retain(|name| !name.eq_ignore_ascii_case(device));
        }
        Ok(())
    }
}

fn run<ResultType: Send + 'static>(
    work: impl FnOnce() -> ResultType + Send + 'static,
) -> Receiver<ResultType> {
    let (start, started) = channel();
    let (finish, finished) = channel();
    thread::spawn(move || {
        start.send(()).unwrap();
        finish.send(work()).unwrap();
    });
    started.recv_timeout(LIMIT).unwrap();
    finished
}

#[test]
fn privacy_selects_after_manual_registration() -> Result<(), AppError> {
    let backend = Arc::new(PrivacyBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    let (ready, resume) = arm(&backend.creating);
    let manual = port.clone();
    let created =
        run(move || manual.create_or_activate(VirtualDisplaySpec::extend(2, 1920, 1080, 60)));
    ready.recv_timeout(LIMIT).unwrap();
    let private = port.clone();
    let acquired = run(move || private.acquire_privacy_takeover(1920, 1080, 60));
    let early = acquired.recv_timeout(Duration::from_millis(150));
    resume.send(()).unwrap();
    assert!(matches!(early, Err(RecvTimeoutError::Timeout)));
    let original = created.recv_timeout(LIMIT).unwrap()?;
    assert_eq!(acquired.recv_timeout(LIMIT).unwrap()?.slot, 1);
    port.release_privacy_takeover()?;
    assert_eq!(port.active_handles()?, [original]);
    Ok(())
}

#[test]
fn privacy_waits_for_blank_before_sharing_or_releasing() -> Result<(), AppError> {
    for release in [false, true] {
        let backend = Arc::new(PrivacyBackend::default());
        let port = SystemVirtualDisplayPort::with_backend(backend.clone());
        let (ready, resume) = arm(&backend.blanking);
        let first = port.clone();
        let acquired = run(move || first.acquire_privacy_takeover(1920, 1080, 60));
        ready.recv_timeout(LIMIT).unwrap();
        let second = port.clone();
        let next = run(move || {
            if release {
                second.release_privacy_takeover().map(|()| None)
            } else {
                second.acquire_privacy_takeover(1920, 1080, 60).map(Some)
            }
        });
        let early = next.recv_timeout(Duration::from_millis(150));
        resume.send(()).unwrap();
        let handle = acquired.recv_timeout(LIMIT).unwrap()?;
        assert!(matches!(early, Err(RecvTimeoutError::Timeout)));
        let result = next.recv_timeout(LIMIT).unwrap()?;
        if !release {
            assert_eq!(result, Some(handle));
            assert_eq!(port.privacy_takeover_ref_count()?, 2);
            port.release_privacy_takeover()?;
            assert_eq!(port.active_handles()?.len(), 1);
            port.release_privacy_takeover()?;
        }
        assert_eq!(port.privacy_takeover_ref_count()?, 0);
        assert!(port.active_handles()?.is_empty());
        assert_eq!(backend.blanks.load(Ordering::SeqCst), 1);
    }
    Ok(())
}

#[test]
fn rejected_takeover_does_not_pin_a_stale_baseline() -> Result<(), AppError> {
    let backend = Arc::new(PrivacyBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    for width in [0, 1920] {
        backend.fail_create.store(width != 0, Ordering::SeqCst);
        assert!(port.acquire_privacy_takeover(width, 1080, 60).is_err());
        assert!(port.saved_baseline_snapshot()?.is_none());
        assert_eq!(port.privacy_takeover_ref_count()?, 0);
        assert_eq!(backend.blanks.load(Ordering::SeqCst), 0);
    }
    port.acquire_privacy_takeover(1920, 1080, 60)?;
    assert!(port.saved_baseline_snapshot()?.is_some());
    port.release_privacy_takeover()?;
    assert!(port.saved_baseline_snapshot()?.is_none());
    Ok(())
}

#[test]
fn failed_privacy_rollback_never_grants_a_reference() -> Result<(), AppError> {
    let backend = Arc::new(PrivacyBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    backend.fail_blank.store(true, Ordering::SeqCst);
    backend.fail_destroy.store(true, Ordering::SeqCst);
    let error = port
        .acquire_privacy_takeover(1920, 1080, 60)
        .unwrap_err()
        .to_string();
    assert!(error.contains("blank failed") && error.contains("unplug failed"));
    assert_eq!(port.privacy_takeover_ref_count()?, 0);
    assert!(port.acquire_privacy_takeover(1920, 1080, 60).is_err());
    port.release_privacy_takeover()?;
    assert!(port.active_handles()?.is_empty());
    port.acquire_privacy_takeover(1920, 1080, 60)?;
    port.release_privacy_takeover()?;
    Ok(())
}

#[test]
fn failed_release_retains_borrowed_screen() -> Result<(), AppError> {
    let backend = Arc::new(PrivacyBackend::default());
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());
    for _ in 0..3 {
        port.create_or_activate(VirtualDisplaySpec::default())?;
    }
    let borrowed = port.acquire_privacy_takeover(1920, 1080, 60)?;
    backend.fail_restore.store(true, Ordering::SeqCst);
    assert!(port.release_privacy_takeover().is_err());
    assert!(port.restore_physical_topology(&borrowed).is_err());
    port.release_privacy_takeover()?;
    port.restore_physical_topology(&borrowed)?;
    Ok(())
}
