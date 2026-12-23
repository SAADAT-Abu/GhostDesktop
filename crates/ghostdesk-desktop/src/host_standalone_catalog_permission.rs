//! Authorization boundary for the standalone app catalog.
//! @author kongweiguang

use ghostdesk_application::AppError;

pub(crate) fn authorized_catalog<T>(
    full_control: bool,
    enumerate: impl FnOnce() -> Result<T, AppError>,
) -> Result<T, AppError> {
    if !full_control {
        return Err(AppError::PermissionDenied(
            "View-only mode cannot query the single app directory".to_owned(),
        ));
    }
    enumerate()
}
