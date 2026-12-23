//! @author kongweiguang

use ghostdesk_desktop::host_net_diag::{build_host_peer_capabilities_ext, interactive_app_desktop};
use ghostdesk_protocol::{
    FEAT_APP_ICONS, FEAT_STANDALONE_APP, FEAT_STANDALONE_INPUT_EPOCH, FEAT_STANDALONE_LIVE_PREVIEW,
    PeerCapabilitiesExtInfo,
};

#[test]
fn supported_protocol_does_not_authorize_locked_desktop() {
    use ghostdesk_desktop::host_net_diag::standalone_app_authorized_with;
    assert!(!standalone_app_authorized_with(true, || false));
    assert!(standalone_app_authorized_with(true, || true));
    assert!(!standalone_app_authorized_with(false, || panic!(
        "must not inspect desktop without protocol capability"
    )));
}

#[test]
fn desktop_capabilities_follow_desktop_availability() {
    let message = build_host_peer_capabilities_ext(false, "WGC");
    let info = PeerCapabilitiesExtInfo::from_message(&message).unwrap();
    assert!(info.supports(FEAT_APP_ICONS));
    assert_eq!(
        info.supports(FEAT_STANDALONE_APP),
        interactive_app_desktop()
    );
    assert_eq!(
        info.supports(FEAT_STANDALONE_LIVE_PREVIEW),
        interactive_app_desktop()
    );
    assert_eq!(
        info.supports(FEAT_STANDALONE_INPUT_EPOCH),
        interactive_app_desktop()
    );
}
