//! Standalone app catalog permission gating regressions shared by both hosts. @author kongweiguang

#[path = "../src/host_standalone_catalog_permission.rs"]
mod permission;

use ghostdesk_application::AppError;

#[test]
fn view_only_never_enumerates_standalone_apps() {
    let rejected = permission::authorized_catalog::<()>(false, || panic!("should not enumerate"));
    assert!(
        matches!(rejected, Err(AppError::PermissionDenied(message)) if message == "View-only mode cannot query the single app directory")
    );
    assert_eq!(permission::authorized_catalog(true, || Ok(42)).unwrap(), 42);
}
