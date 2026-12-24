//! @author kongweiguang

use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use chrono::Utc;
use ghostdesk_application::ports::storage::{AppSettings, ThemePreference};
use ghostdesk_domain::{AccessMode, DeviceOs, EndpointIdentity, SessionId};
use ghostdesk_ui::controlled_banner::{
    BANNER_COMPACT_HEIGHT_DIP, BANNER_COMPACT_WIDTH_DIP, BANNER_HEIGHT_DIP, BANNER_WIDTH_DIP,
    HostBannerLocalActionGuard, banner_logical_size_dip, format_duration_hms,
};
use ghostdesk_ui::{
    ActiveThemePreferences, HostControlledBannerOptions, HostControlledBannerView,
    InMemoryUiBridge, IncomingControllerSession, UiAppBridge,
};
use gpui_kit::{AppContext as _, MouseButton};

struct TestActionGuard {
    active_generation: AtomicU64,
    authorization_generation: AtomicU64,
    take_calls: AtomicUsize,
}

impl TestActionGuard {
    fn new(active_generation: u64, authorization_generation: u64) -> Self {
        Self {
            active_generation: AtomicU64::new(active_generation),
            authorization_generation: AtomicU64::new(authorization_generation),
            take_calls: AtomicUsize::new(0),
        }
    }

    fn set_active_generation(&self, generation: u64) {
        self.active_generation.store(generation, Ordering::SeqCst);
    }

    fn set_authorization_generation(&self, generation: u64) {
        self.authorization_generation
            .store(generation, Ordering::SeqCst);
    }
}

impl HostBannerLocalActionGuard for TestActionGuard {
    fn active_local_press_generation(&self) -> Option<u64> {
        match self.active_generation.load(Ordering::SeqCst) {
            0 => None,
            generation => Some(generation),
        }
    }

    fn take_action_authorization(&self, expected_generation: u64) -> bool {
        self.take_calls.fetch_add(1, Ordering::SeqCst);
        self.authorization_generation.swap(0, Ordering::SeqCst) == expected_generation
    }
}

struct BannerTestHarness {
    handle: gpui_kit::WindowHandle<HostControlledBannerView>,
    bridge: Arc<InMemoryUiBridge>,
    expand_calls: Arc<AtomicUsize>,
    toggle_events: Arc<std::sync::Mutex<Vec<bool>>>,
}

fn install_banner_view_with_opts(
    cx: &mut gpui_kit::TestAppContext,
    guard: Option<Arc<dyn HostBannerLocalActionGuard>>,
    initial_collapsed: bool,
    connected_secs: u64,
) -> BannerTestHarness {
    cx.update(gpui_kit::init);
    let local = EndpointIdentity::parse("gd1localw4001").expect("valid local endpoint");
    let peer = EndpointIdentity::parse("gd1peerw40001").expect("valid peer endpoint");
    let device = ghostdesk_domain::Device::new(
        "Office Workstation",
        peer.clone(),
        DeviceOs::Windows,
        Utc::now(),
    )
    .expect("valid device");
    let bridge = InMemoryUiBridge::new(local, vec![device], Vec::new(), AppSettings::default());
    bridge.set_incoming_controllers(vec![IncomingControllerSession {
        session_id: SessionId::new(),
        peer_endpoint: peer,
        client_name: "Controller-PC".to_owned(),
        client_os: DeviceOs::Windows,
        access_mode: AccessMode::FullControl,
        same_account: true,
        connected_secs,
    }]);
    let bridge = Arc::new(bridge);
    let expand_calls = Arc::new(AtomicUsize::new(0));
    let expand_counter = Arc::clone(&expand_calls);
    let on_expand: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        expand_counter.fetch_add(1, Ordering::SeqCst);
    });
    let toggle_events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let toggle_sink = Arc::clone(&toggle_events);
    let on_toggle: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |collapsed| {
        toggle_sink.lock().unwrap().push(collapsed);
    });
    let bridge_trait: Arc<dyn UiAppBridge> = bridge.clone();
    let theme_prefs = ActiveThemePreferences {
        preference: ThemePreference::System,
        reduce_motion: true,
    };
    let handle = cx.add_window(move |window, cx| {
        HostControlledBannerView::new(
            bridge_trait,
            HostControlledBannerOptions {
                on_expand_console: on_expand,
                on_toggle_collapse: on_toggle,
                initial_collapsed,
                theme_prefs,
                local_action_guard: guard,
            },
            window,
            cx,
        )
    });
    BannerTestHarness {
        handle,
        bridge,
        expand_calls,
        toggle_events,
    }
}

fn install_banner_view(
    cx: &mut gpui_kit::TestAppContext,
    guard: Option<Arc<dyn HostBannerLocalActionGuard>>,
) -> (
    gpui_kit::WindowHandle<HostControlledBannerView>,
    Arc<InMemoryUiBridge>,
    Arc<AtomicUsize>,
) {
    let harness = install_banner_view_with_opts(cx, guard, false, 12);
    (harness.handle, harness.bridge, harness.expand_calls)
}

#[gpui_kit::test]
fn authorized_mouse_click_triggers_details_once_and_consumes_token(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt;

    let guard = Arc::new(TestActionGuard::new(1, 1));
    let (handle, bridge, expand_calls) = install_banner_view(cx, Some(guard.clone()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("host-banner-expand", cx);
        assert_eq!(expand_calls.load(Ordering::SeqCst), 1);
        window.click("host-banner-expand", cx);
        window.click("host-banner-disconnect", cx);
    })
    .unwrap();

    assert_eq!(expand_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        bridge.incoming_controllers().len(),
        1,
        "authorization was already consumed by the first details click; subsequent clicks must not trigger disconnect"
    );
    assert_eq!(guard.take_calls.load(Ordering::SeqCst), 3);
}

#[gpui_kit::test]
fn authorized_mouse_click_triggers_disconnect(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt;

    let guard = Arc::new(TestActionGuard::new(4, 4));
    let (handle, bridge, expand_calls) = install_banner_view(cx, Some(guard.clone()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("host-banner-disconnect", cx);
    })
    .unwrap();

    assert_eq!(expand_calls.load(Ordering::SeqCst), 0);
    assert!(
        bridge.incoming_controllers().is_empty(),
        "an authorized local disconnect gesture must actually disconnect all inbound remote control sessions"
    );
    assert_eq!(guard.take_calls.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn unauthorized_click_and_keyboard_activation_never_trigger_actions(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestEventExt, TestWindowExt};

    let guard = Arc::new(TestActionGuard::new(1, 2));
    let (handle, bridge, expand_calls) = install_banner_view(cx, Some(guard.clone()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("host-banner-expand", cx);
        window.click("host-banner-disconnect", cx);
        assert_eq!(expand_calls.load(Ordering::SeqCst), 0);
        assert_eq!(bridge.incoming_controllers().len(), 1);
        assert_eq!(guard.take_calls.load(Ordering::SeqCst), 2);

        guard.set_active_generation(3);
        guard.set_authorization_generation(3);
        for _ in 0..3 {
            window.focus_next(cx);
            window.key_down("enter", false, cx);
            window.key_up("enter", cx);
            window.key_down("space", false, cx);
            window.key_up("space", cx);
        }
        assert_eq!(
            guard.authorization_generation.load(Ordering::SeqCst),
            3,
            "Enter/Space must not consume an existing mouse authorization"
        );
    })
    .unwrap();

    assert_eq!(expand_calls.load(Ordering::SeqCst), 0);
    assert_eq!(bridge.incoming_controllers().len(), 1);
    assert_eq!(guard.take_calls.load(Ordering::SeqCst), 2);
    assert_eq!(guard.authorization_generation.load(Ordering::SeqCst), 3);

    guard.set_active_generation(3);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("host-banner-expand", cx);
    })
    .unwrap();
    assert_eq!(expand_calls.load(Ordering::SeqCst), 1);
    assert_eq!(guard.take_calls.load(Ordering::SeqCst), 3);
}

#[gpui_kit::test]
fn missing_guard_preserves_mouse_and_keyboard_activation(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::{TestEventExt, TestWindowExt};

    let (handle, _bridge, expand_calls) = install_banner_view(cx, None);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("host-banner-expand", cx);
        assert_eq!(expand_calls.load(Ordering::SeqCst), 1);

        window.focus_next(cx);
        window.key_down("enter", false, cx);
        window.key_up("enter", cx);
        window.key_down("space", false, cx);
        window.key_up("space", cx);
    })
    .unwrap();

    assert!(
        expand_calls.load(Ordering::SeqCst) >= 2,
        "keyboard activation should preserve existing behavior when no guard is set"
    );
}

#[gpui_kit::test]
fn canceled_disconnect_press_cannot_reuse_details_generation_for_disconnect(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestEventExt, TestWindowExt};

    let guard = Arc::new(TestActionGuard::new(1, 0));
    let (handle, bridge, expand_calls) = install_banner_view(cx, Some(guard.clone()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let disconnect = window.find("host-banner-disconnect").bounds().center();
        let details = window.find("host-banner-expand").bounds().center();

        window.pointer_down(disconnect, MouseButton::Left, cx);
        guard.set_active_generation(2);
        guard.set_authorization_generation(2);
        window.pointer_down(details, MouseButton::Left, cx);
        window.pointer_up(disconnect, MouseButton::Left, cx);
    })
    .unwrap();

    assert_eq!(expand_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        bridge.incoming_controllers().len(),
        1,
        "when gen=2 authorization is bound to Details Down, Disconnect Up must not cross-trigger disconnect"
    );
    assert_eq!(guard.authorization_generation.load(Ordering::SeqCst), 2);

    guard.set_active_generation(2);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("host-banner-expand", cx);
    })
    .unwrap();
    assert_eq!(expand_calls.load(Ordering::SeqCst), 1);
    assert_eq!(guard.authorization_generation.load(Ordering::SeqCst), 0);
}

#[gpui_kit::test]
fn toggle_collapse_button_requires_single_matching_local_mouse_authorization(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestEventExt, TestWindowExt};

    let guard = Arc::new(TestActionGuard::new(7, 7));
    let BannerTestHarness {
        handle,
        bridge,
        expand_calls,
        toggle_events,
    } = install_banner_view_with_opts(cx, Some(guard.clone()), false, 12);
    cx.update_window(handle.into(), |view, window, cx| {
        let entity = view.downcast::<HostControlledBannerView>().unwrap();
        window.render_frame(cx);
        assert!(!entity.read(cx).is_collapsed());
        window.click("host-banner-toggle-collapse", cx);
        assert!(entity.read(cx).is_collapsed());
        window.render_frame(cx);
        window.click("host-banner-toggle-collapse", cx);
        assert!(entity.read(cx).is_collapsed());
        window.click("host-banner-disconnect", cx);
    })
    .unwrap();
    assert_eq!(*toggle_events.lock().unwrap(), vec![true]);
    assert_eq!(expand_calls.load(Ordering::SeqCst), 0);
    assert_eq!(bridge.incoming_controllers().len(), 1);

    guard.set_active_generation(8);
    guard.set_authorization_generation(8);
    cx.update_window(handle.into(), |view, window, cx| {
        let entity = view.downcast::<HostControlledBannerView>().unwrap();
        for _ in 0..2 {
            window.focus_next(cx);
            window.key_down("enter", false, cx);
            window.key_up("enter", cx);
            window.key_down("space", false, cx);
            window.key_up("space", cx);
        }
        assert!(entity.read(cx).is_collapsed());
    })
    .unwrap();
    assert_eq!(guard.authorization_generation.load(Ordering::SeqCst), 8);

    cx.update_window(handle.into(), |view, window, cx| {
        let entity = view.downcast::<HostControlledBannerView>().unwrap();
        window.render_frame(cx);
        let toggle = window.find("host-banner-toggle-collapse").bounds().center();
        let disconnect = window.find("host-banner-disconnect").bounds().center();
        window.pointer_down(toggle, MouseButton::Left, cx);
        window.pointer_up(disconnect, MouseButton::Left, cx);
        assert!(entity.read(cx).is_collapsed());
    })
    .unwrap();
    assert_eq!(bridge.incoming_controllers().len(), 1);
    assert_eq!(guard.authorization_generation.load(Ordering::SeqCst), 8);

    guard.set_active_generation(9);
    guard.set_authorization_generation(9);
    cx.update_window(handle.into(), |view, window, cx| {
        let entity = view.downcast::<HostControlledBannerView>().unwrap();
        window.render_frame(cx);
        window.click("host-banner-toggle-collapse", cx);
        assert!(!entity.read(cx).is_collapsed());
    })
    .unwrap();
    assert_eq!(*toggle_events.lock().unwrap(), vec![true, false]);
}

#[gpui_kit::test]
fn layout_toggle_clears_armed_action_and_compact_fits_100_hour_timer(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestEventExt, TestWindowExt};

    assert_eq!(
        banner_logical_size_dip(false),
        (BANNER_WIDTH_DIP, BANNER_HEIGHT_DIP)
    );
    assert_eq!(
        banner_logical_size_dip(true),
        (BANNER_COMPACT_WIDTH_DIP, BANNER_COMPACT_HEIGHT_DIP)
    );
    assert_eq!(format_duration_hms(360_000), "100:00:00");
    assert!(
        (192..=212).contains(&BANNER_COMPACT_WIDTH_DIP),
        "the compact width must stay within the design budget"
    );

    let guard = Arc::new(TestActionGuard::new(5, 5));
    let BannerTestHarness { handle, bridge, .. } =
        install_banner_view_with_opts(cx, Some(guard.clone()), true, 360_000);
    cx.update_window(handle.into(), |view, window, cx| {
        let entity = view.downcast::<HostControlledBannerView>().unwrap();
        window.render_frame(cx);
        let disconnect = window.find("host-banner-disconnect").bounds().center();
        window.pointer_down(disconnect, MouseButton::Left, cx);
        entity.update(cx, |v, cx| v.set_collapsed(false, cx));
        window.render_frame(cx);
        window.pointer_up(disconnect, MouseButton::Left, cx);
        assert_eq!(bridge.incoming_controllers().len(), 1);
    })
    .unwrap();
    assert_eq!(guard.authorization_generation.load(Ordering::SeqCst), 5);
}
