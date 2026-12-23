//! @author kongweiguang

use std::sync::{Arc, Mutex};

use ghostdesk_infrastructure::{
    DisplayAdapterInfo, InfraError, MacVirtualDisplayBackend, SystemVirtualDisplayPort,
    VirtualDisplayDriverBackend, VirtualDisplayHandle, VirtualDisplaySpec,
};

struct ExactPreferenceBackend {
    preferred: Mutex<Option<String>>,
}

impl ExactPreferenceBackend {
    fn with_preferred(preferred: Option<&str>) -> Self {
        Self {
            preferred: Mutex::new(preferred.map(str::to_owned)),
        }
    }
}

impl VirtualDisplayDriverBackend for ExactPreferenceBackend {
    fn enumerate_adapters(&self) -> Result<Vec<DisplayAdapterInfo>, InfraError> {
        Ok(Vec::new())
    }

    fn create_virtual_display(
        &self,
        _spec: VirtualDisplaySpec,
    ) -> Result<VirtualDisplayHandle, InfraError> {
        Err(InfraError::Unsupported {
            feature: "exact_preference_backend",
            reason: "test backend does not create devices".to_owned(),
        })
    }

    fn destroy_virtual_display(&self, _handle: &VirtualDisplayHandle) -> Result<(), InfraError> {
        Ok(())
    }

    fn set_preferred_driver(&self, preferred: Option<String>) {
        *self.preferred.lock().expect("preference lock") = preferred;
    }

    fn preferred_driver(&self) -> Option<String> {
        self.preferred.lock().expect("preference lock").clone()
    }
}

#[test]
fn preferred_driver_survives_backend_without_native_preference_storage() {
    let port = SystemVirtualDisplayPort::with_backend(Arc::new(MacVirtualDisplayBackend::new()));

    port.set_preferred_driver(Some("  parsec-vdd  ".to_owned()));
    assert_eq!(port.preferred_driver().as_deref(), Some("parsec-vdd"));
    assert_eq!(
        port.clone().preferred_driver().as_deref(),
        Some("parsec-vdd"),
        "cloned port must share the same preference state"
    );

    for automatic in [
        None,
        Some(String::new()),
        Some("   ".to_owned()),
        Some("auto".to_owned()),
        Some(" AUTO ".to_owned()),
    ] {
        port.set_preferred_driver(automatic);
        assert_eq!(port.preferred_driver(), None);
    }

    port.set_preferred_driver(Some("mtt_vdd".to_owned()));
    assert_eq!(port.preferred_driver().as_deref(), Some("mtt_vdd"));
    port.set_preferred_driver(None);
    assert_eq!(port.preferred_driver(), None);
}

#[test]
fn preferred_driver_new_normalizes_and_shares_with_clones() {
    let port = SystemVirtualDisplayPort::new();
    assert_eq!(port.preferred_driver(), None);

    port.set_preferred_driver(Some("  mtt_vdd  ".to_owned()));
    assert_eq!(port.preferred_driver().as_deref(), Some("mtt_vdd"));
    let clone = port.clone();
    assert_eq!(clone.preferred_driver().as_deref(), Some("mtt_vdd"));

    port.set_preferred_driver(Some("AUTO".to_owned()));
    assert_eq!(port.preferred_driver(), None);
    assert_eq!(clone.preferred_driver(), None);
    port.set_preferred_driver(Some(String::new()));
    assert_eq!(clone.preferred_driver(), None);
    port.set_preferred_driver(None);
    assert_eq!(clone.preferred_driver(), None);

    clone.set_preferred_driver(Some("  mtt_vdd  ".to_owned()));
    assert_eq!(port.preferred_driver().as_deref(), Some("mtt_vdd"));
    port.set_preferred_driver(None);
    assert_eq!(clone.preferred_driver(), None);
}

#[test]
fn with_backend_normalizes_preexisting_preference_on_both_sides() {
    let backend = Arc::new(ExactPreferenceBackend::with_preferred(Some("  mtt_vdd  ")));
    let port = SystemVirtualDisplayPort::with_backend(backend.clone());

    assert_eq!(port.preferred_driver().as_deref(), Some("mtt_vdd"));
    assert_eq!(
        backend.preferred_driver().as_deref(),
        Some("mtt_vdd"),
        "wrapping must normalize preexisting backend preference on both sides"
    );

    port.set_preferred_driver(Some("AUTO".to_owned()));
    assert_eq!(port.preferred_driver(), None);
    assert_eq!(backend.preferred_driver(), None);

    let automatic_backend = Arc::new(ExactPreferenceBackend::with_preferred(Some(" AUTO ")));
    let automatic_port = SystemVirtualDisplayPort::with_backend(automatic_backend.clone());
    assert_eq!(automatic_port.preferred_driver(), None);
    assert_eq!(automatic_backend.preferred_driver(), None);
}
