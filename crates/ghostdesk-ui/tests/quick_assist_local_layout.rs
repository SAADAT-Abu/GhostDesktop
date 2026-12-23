//! @author kongweiguang

use std::sync::Arc;

use ghostdesk_application::ports::storage::AppSettings;
use ghostdesk_domain::EndpointIdentity;
use ghostdesk_ui::{InMemoryUiBridge, MainConsoleView, UiAppBridge};
use gpui_kit::AppContext as _;

#[gpui_kit::test]
fn paused_assist_card_separates_ticket_from_disabled_access_actions(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt;

    cx.update(gpui_kit::init);
    let mut settings = AppSettings::default();
    settings.access_policy.allow_incoming = false;
    let local = EndpointIdentity::parse("local-paused-layout-issue41").expect("valid endpoint");
    let bridge = Arc::new(InMemoryUiBridge::new(
        local,
        Vec::new(),
        Vec::new(),
        settings,
    ));
    let expected_ticket = bridge.local_share_ticket();
    let handle = cx.add_window(|window, cx| MainConsoleView::new(bridge.clone(), window, cx));

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let divider = window.find("assist-paused-access-divider").bounds();
        let ticket = window.find("assist-copy-ticket");
        let pin = window.find("assist-copy-pin");
        let primary = window.find("assist-copy-and-share");
        assert_ne!(ticket.disabled(), Some(true));
        assert_eq!(pin.disabled(), Some(true));
        assert_eq!(primary.disabled(), Some(true));
        assert!(
            ticket.bounds().origin.y + ticket.bounds().size.height <= divider.origin.y,
            "ticket must sit completely above the paused section divider"
        );
        assert!(
            divider.origin.y + divider.size.height <= pin.bounds().origin.y,
            "PIN must sit below the paused section divider"
        );
        assert!(
            divider.origin.y + divider.size.height <= primary.bounds().origin.y,
            "primary share action must sit below the paused section divider, separated from ticket"
        );

        window.click("assist-copy-pin", cx);
        window.click("assist-copy-and-share", cx);
        assert_eq!(
            bridge.last_copied(),
            None,
            "disabled actions must not write to the clipboard"
        );
        window.click("assist-copy-ticket", cx);
        assert_eq!(
            bridge.last_copied().as_deref(),
            Some(expected_ticket.as_str()),
            "when service is ready, paused state still allows copying the latest addressing-only ticket"
        );
    })
    .unwrap();
}
