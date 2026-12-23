//! V2 capability gating and fallback strategy regressions. @author kongweiguang

use super::{AppCatalog, AppError, ControlMessage, FEAT_APPS_CATALOG_V2};
use ghostdesk_application::{AppCatalogEntryV2, InstalledAppDescriptor};

#[tokio::test]
async fn standalone_catalog_legacy_does_not_send() {
    for bits in [
        FEAT_APPS_CATALOG_V2,
        super::FEAT_STANDALONE_APP_CATALOG,
        super::FEAT_STANDALONE_APP,
    ] {
        let catalog = AppCatalog::new(Some(bits));
        let result = catalog
            .request_standalone(|_| {
                std::future::ready(Err(AppError::InvalidState("should not send".into())))
            })
            .await;
        assert!(result.unwrap_err().contains("upgrade"));
    }
}

#[tokio::test]
async fn standalone_catalog_correlates_and_propagates_errors() {
    let catalog = AppCatalog::new(Some(
        super::FEAT_STANDALONE_APP_CATALOG | super::FEAT_STANDALONE_APP,
    ));
    let first = catalog
        .request_standalone(|message| {
            let ControlMessage::ListStandaloneApps { request_id } = message else {
                panic!("unexpected request type")
            };
            catalog.publish_standalone(request_id, Vec::new(), None);
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    assert!(first.is_empty());
    let second = catalog
        .request_standalone(|message| {
            let ControlMessage::ListStandaloneApps { request_id } = message else {
                panic!("unexpected request type")
            };
            catalog.publish_standalone(request_id - 1, Vec::new(), None);
            catalog.publish_standalone(request_id, Vec::new(), Some("remote failure".into()));
            catalog.publish_standalone(request_id - 1, Vec::new(), None);
            std::future::ready(Ok(()))
        })
        .await;
    assert_eq!(second.unwrap_err(), "remote failure");
}

#[tokio::test]
async fn app_resource_leases_survive_overlap_and_release_on_cancellation() {
    use super::AppResources;
    use ghostdesk_domain::DeviceId;
    use std::sync::Arc;
    let resources = Arc::new(AppResources::default());
    let device = DeviceId::new();
    let other = DeviceId::new();
    let first = resources.lease(device, || {});
    let second = resources.lease(device, || {});
    assert!(!resources.with_idle_device(device, || true));
    assert!(resources.with_idle_device(other, || true));
    drop(first);
    assert!(!resources.with_idle_device(device, || true));
    let task = tokio::spawn(async move {
        let _lease = second;
        std::future::pending::<()>().await;
    });
    tokio::task::yield_now().await;
    task.abort();
    let _ = task.await;
    assert!(resources.with_idle_device(device, || true));
}

#[tokio::test]
async fn connection_attempts_are_serialized_per_device() {
    use super::AppResources;
    use ghostdesk_domain::DeviceId;
    use std::sync::Arc;
    let resources = Arc::new(AppResources::default());
    let device = DeviceId::new();
    let first = resources.connect_device(device).await;
    let other = resources.connect_device(DeviceId::new()).await;
    let waiting_resources = resources.clone();
    let waiter = tokio::spawn(async move { waiting_resources.connect_device(device).await });
    tokio::task::yield_now().await;
    assert!(!waiter.is_finished());
    waiter.abort();
    let _ = waiter.await;
    drop(first);
    let _next = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        resources.connect_device(device),
    )
    .await
    .expect("cancelled waiter must not block subsequent connection attempts");
    drop(other);
}

#[tokio::test]
async fn legacy_icons_do_not_send() {
    let catalog = AppCatalog::new(Some(FEAT_APPS_CATALOG_V2));
    let result = catalog
        .request_icons(vec!["a.exe".into()], |_| {
            std::future::ready(Err(AppError::InvalidState(
                "legacy peer should not receive request".into(),
            )))
        })
        .await
        .unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn bounded_icon_requests_are_correlated_and_cached_per_device() {
    use super::{AppIconPayload, AppResources, FEAT_APP_ICONS, MAX_APP_ICONS, cached_icons};
    use ghostdesk_domain::DeviceId;
    let resources = AppResources::default();
    let device = DeviceId::new();
    let catalog = AppCatalog::new(Some(FEAT_APP_ICONS));
    let mut paths: Vec<_> = (0..=MAX_APP_ICONS)
        .map(|number| format!("app{number}"))
        .collect();
    paths.push("app0".into());
    let mut batches = vec![];
    let mut cache = resources.for_device(device).await;
    let icons = cached_icons(&mut cache, paths.clone(), |missing| {
        catalog.request_icons(missing, |request| {
            let ControlMessage::GetAppIcons { paths } = request else {
                panic!("expected icon request")
            };
            batches.push(paths.len());
            let mut response: Vec<_> = paths
                .into_iter()
                .map(|path| AppIconPayload {
                    path,
                    png_bytes: vec![1, 2, 3],
                })
                .collect();
            if response.len() == 1 {
                response.push(AppIconPayload {
                    path: "other".into(),
                    png_bytes: vec![4],
                });
            }
            catalog.publish_icons(response);
            std::future::ready(Ok(()))
        })
    })
    .await
    .unwrap();
    assert_eq!(batches, [MAX_APP_ICONS, 1]);
    assert_eq!(icons.len(), MAX_APP_ICONS + 1);
    assert!(!icons.contains_key("other"));
    drop(cache);
    let mut cache = resources.for_device(device).await;
    let reused = cached_icons(&mut cache, paths, |_| {
        std::future::ready(Err("should not connect".into()))
    })
    .await
    .unwrap();
    assert_eq!(reused, icons);
    assert!(resources.for_device(DeviceId::new()).await.is_empty());
}

#[tokio::test]
async fn advertised_v2_accepts_empty_response() {
    let cache = AppCatalog::new(Some(FEAT_APPS_CATALOG_V2));
    let apps = cache
        .request(|message| {
            assert!(matches!(message, ControlMessage::ListAppsCatalogV2));
            cache.publish(Vec::<AppCatalogEntryV2>::new());
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    assert!(apps.is_empty());
}

#[tokio::test]
async fn fallback_is_bounded_and_capability_gated() {
    for failure in [
        None,
        Some(AppError::Timeout("Timeout".into())),
        Some(AppError::InvalidState("Not supported".into())),
    ] {
        let advertised = failure.is_some();
        let cache = AppCatalog::new(Some(if advertised { FEAT_APPS_CATALOG_V2 } else { 0 }));
        let mut failure = failure;
        let mut requests = Vec::new();
        let apps = cache
            .request(|message| {
                requests.push(message.clone());
                if matches!(message, ControlMessage::ListAppsCatalogV2) {
                    return std::future::ready(Err(failure.take().unwrap()));
                }
                assert!(matches!(message, ControlMessage::ListInstalledApps));
                cache.publish(vec![InstalledAppDescriptor {
                    name: "Editor".into(),
                    executable_path: "editor.exe".into(),
                    icon_key: None,
                }]);
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(requests.len(), if advertised { 2 } else { 1 });
        assert!(!apps[0].app_id.is_empty());
    }
}

#[tokio::test]
async fn permission_denial_does_not_retry() {
    let cache = AppCatalog::new(Some(FEAT_APPS_CATALOG_V2));
    let err = cache
        .request(|message| {
            assert!(matches!(message, ControlMessage::ListAppsCatalogV2));
            std::future::ready(Err(AppError::PermissionDenied(
                "permission not supported".into(),
            )))
        })
        .await
        .unwrap_err();
    assert!(err.contains("permission not supported"));
}
