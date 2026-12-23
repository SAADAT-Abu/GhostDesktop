//! Shared app catalog capability negotiation and response cache across control channels.
//! @author kongweiguang

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use ghostdesk_application::{
    AppError, ControlMessage, FEAT_APPS_CATALOG_V2,
    ports::{system::RemoteAppCatalogEntry, transport::PeerTransport},
};
use ghostdesk_domain::DeviceId;
use ghostdesk_protocol::{
    AppCatalogEntryV2, AppIconPayload, FEAT_APP_ICONS, FEAT_STANDALONE_APP,
    FEAT_STANDALONE_APP_CATALOG, MAX_APP_ICONS, MAX_APP_PATH_BYTES,
};
use tokio::{
    sync::{Mutex, watch},
    time::timeout,
};

#[cfg(test)]
#[path = "../tests/suites/app_catalog.rs"]
mod tests;

pub(crate) type Icons = HashMap<String, Vec<u8>>;
type StandaloneResponse = Option<(u64, Result<Vec<RemoteAppCatalogEntry>, String>)>;

#[derive(Default)]
pub(crate) struct AppResources {
    caches: Mutex<HashMap<DeviceId, Arc<Mutex<Icons>>>>,
    connections: Mutex<HashMap<DeviceId, Arc<Mutex<()>>>>,
    leases: Arc<StdMutex<HashMap<DeviceId, usize>>>,
}

pub(crate) struct AppResourceLease {
    leases: Arc<StdMutex<HashMap<DeviceId, usize>>>,
    device: DeviceId,
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for AppResourceLease {
    fn drop(&mut self) {
        {
            let mut leases = self
                .leases
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(count) = leases.get_mut(&self.device) {
                *count -= 1;
                if *count == 0 {
                    leases.remove(&self.device);
                }
            }
        }
        if let Some(on_drop) = self.on_drop.take() {
            on_drop();
        }
    }
}

impl AppResources {
    pub async fn for_device(&self, device_id: DeviceId) -> tokio::sync::OwnedMutexGuard<Icons> {
        let cache = self
            .caches
            .lock()
            .await
            .entry(device_id)
            .or_default()
            .clone();
        cache.lock_owned().await
    }

    pub async fn connect_device(&self, device_id: DeviceId) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .connections
            .lock()
            .await
            .entry(device_id)
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    pub fn lease(
        &self,
        device: DeviceId,
        on_drop: impl FnOnce() + Send + 'static,
    ) -> AppResourceLease {
        let mut leases = self
            .leases
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *leases.entry(device).or_default() += 1;
        AppResourceLease {
            leases: Arc::clone(&self.leases),
            device,
            on_drop: Some(Box::new(on_drop)),
        }
    }

    pub fn with_idle_device(&self, device: DeviceId, reclaim: impl FnOnce() -> bool) -> bool {
        let leases = self
            .leases
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if leases.contains_key(&device) {
            false
        } else {
            reclaim()
        }
    }
}

pub(crate) async fn cached_icons<Fut: Future<Output = Result<Icons, String>>>(
    cache: &mut Icons,
    paths: Vec<String>,
    fetch: impl FnOnce(Vec<String>) -> Fut,
) -> Result<Icons, String> {
    let mut seen = HashSet::new();
    let mut found = Icons::new();
    let mut missing = Vec::new();
    for path in paths {
        if path.trim().is_empty() || path.len() > MAX_APP_PATH_BYTES || !seen.insert(path.clone()) {
            continue;
        }
        if let Some(icon) = cache.get(&path) {
            found.insert(path, icon.clone());
        } else {
            missing.push(path);
        }
    }
    if !missing.is_empty() {
        for (path, png) in fetch(missing).await? {
            if cache.len() >= 512
                && let Some(old) = cache.keys().next().cloned()
            {
                cache.remove(&old);
            }
            cache.insert(path.clone(), png.clone());
            found.insert(path, png);
        }
    }
    Ok(found)
}

pub(crate) struct AppCatalog {
    pub capabilities: watch::Sender<Option<u64>>,
    entries: watch::Sender<Vec<RemoteAppCatalogEntry>>,
    icons: watch::Sender<Vec<AppIconPayload>>,
    icon_request: Mutex<()>,
    standalone: watch::Sender<StandaloneResponse>,
    standalone_sequence: AtomicU64,
    standalone_current: StdMutex<u64>,
}

impl AppCatalog {
    pub fn new(bits: Option<u64>) -> Self {
        Self {
            capabilities: watch::Sender::new(bits),
            entries: watch::Sender::new(Vec::new()),
            icons: watch::Sender::new(Vec::new()),
            icon_request: Mutex::new(()),
            standalone: watch::Sender::new(None),
            standalone_sequence: AtomicU64::new(1),
            standalone_current: StdMutex::new(0),
        }
    }

    pub fn publish(&self, apps: Vec<impl Into<RemoteAppCatalogEntry>>) {
        self.entries
            .send_replace(apps.into_iter().map(Into::into).collect());
    }

    pub fn publish_standalone(
        &self,
        request_id: u64,
        apps: Vec<AppCatalogEntryV2>,
        error: Option<String>,
    ) {
        let current = self
            .standalone_current
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *current != request_id {
            return;
        }
        let result = match error {
            Some(error) => Err(error),
            None => Ok(apps.into_iter().map(Into::into).collect()),
        };
        self.standalone.send_replace(Some((request_id, result)));
    }

    pub async fn query_standalone(
        &self,
        transport: &dyn PeerTransport,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String> {
        self.request_standalone(|request| async move { transport.send_control(&request).await })
            .await
    }

    async fn request_standalone<Fut>(
        &self,
        mut send: impl FnMut(ControlMessage) -> Fut,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String>
    where
        Fut: Future<Output = Result<(), AppError>>,
    {
        if !self.supports(FEAT_STANDALONE_APP_CATALOG).await
            || !self.supports(FEAT_STANDALONE_APP).await
        {
            return Err(
                "The remote version does not support the single app directory. Please upgrade"
                    .to_owned(),
            );
        }
        let request_id = self.standalone_sequence.fetch_add(1, Ordering::Relaxed);
        let mut responses = self.standalone.subscribe();
        *self
            .standalone_current
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = request_id;
        timeout(Duration::from_secs(7), async {
            send(ControlMessage::ListStandaloneApps { request_id })
                .await
                .map_err(|error| error.to_string())?;
            loop {
                responses
                    .changed()
                    .await
                    .map_err(|_| "Single app directory channel closed".to_owned())?;
                if let Some((id, result)) = responses.borrow_and_update().as_ref()
                    && *id == request_id
                {
                    return result.clone();
                }
            }
        })
        .await
        .map_err(|_| "Timed out waiting for the remote single app directory".to_owned())?
    }

    pub fn cached(&self) -> Vec<RemoteAppCatalogEntry> {
        self.entries.borrow().clone()
    }

    pub fn publish_icons(&self, icons: Vec<AppIconPayload>) {
        if self.icons.send(icons).is_err() {
            tracing::debug!("Ignoring an icon response with no waiter");
        }
    }

    async fn supports(&self, feature: u64) -> bool {
        let mut features = self.capabilities.subscribe();
        if features.borrow().is_none() {
            let _advertisement = timeout(Duration::from_millis(750), features.changed()).await;
        }
        features.borrow().is_some_and(|bits| bits & feature != 0)
    }

    pub async fn request_icons<Fut>(
        &self,
        paths: Vec<String>,
        mut send: impl FnMut(ControlMessage) -> Fut,
    ) -> Result<Icons, String>
    where
        Fut: Future<Output = Result<(), AppError>>,
    {
        let mut result = Icons::new();
        if !self.supports(FEAT_APP_ICONS).await {
            return Ok(result);
        }
        let _guard = self.icon_request.lock().await;
        for batch in paths.chunks(MAX_APP_ICONS) {
            let mut response = self.icons.subscribe();
            timeout(Duration::from_secs(5), async {
                send(ControlMessage::GetAppIcons {
                    paths: batch.to_vec(),
                })
                .await
                .map_err(|err| err.to_string())?;
                loop {
                    response
                        .changed()
                        .await
                        .map_err(|_| "Icon channel closed".to_owned())?;
                    let icons = response.borrow_and_update();
                    if !icons.is_empty() && !icons.iter().any(|icon| batch.contains(&icon.path)) {
                        continue;
                    }
                    for icon in icons
                        .iter()
                        .filter(|icon| batch.contains(&icon.path) && !icon.png_bytes.is_empty())
                    {
                        result.insert(icon.path.clone(), icon.png_bytes.clone());
                    }
                    return Ok::<_, String>(());
                }
            })
            .await
            .map_err(|_| "Timed out waiting for the remote app icon".to_owned())??;
        }
        Ok(result)
    }

    pub async fn query(
        &self,
        transport: &dyn PeerTransport,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String> {
        self.request(|request| async move { transport.send_control(&request).await })
            .await
    }

    async fn request<Fut>(
        &self,
        mut send: impl FnMut(ControlMessage) -> Fut,
    ) -> Result<Vec<RemoteAppCatalogEntry>, String>
    where
        Fut: Future<Output = Result<(), AppError>>,
    {
        let supports_v2 = self.supports(FEAT_APPS_CATALOG_V2).await;
        let mut responses = self.entries.subscribe();
        for v2 in [true, false] {
            if v2 && !supports_v2 {
                continue;
            }
            let request = if v2 {
                ControlMessage::ListAppsCatalogV2
            } else {
                ControlMessage::ListInstalledApps
            };
            let result = timeout(Duration::from_secs(7), async {
                send(request).await?;
                responses
                    .changed()
                    .await
                    .map_err(|_| AppError::Cancelled("App directory connection closed".into()))
            })
            .await;
            match result {
                Ok(Ok(())) => return Ok(self.cached()),
                Err(_) | Ok(Err(AppError::Timeout(_))) => continue,
                Ok(Err(AppError::InvalidState(err) | AppError::Transport(err)))
                    if v2 && {
                        let lower = err.to_lowercase();
                        lower.contains("unsupported") || lower.contains("not supported")
                    } =>
                {
                    continue;
                }
                Ok(Err(err)) => {
                    return Err(format!("Failed to request the remote app directory: {err}"));
                }
            }
        }
        Err("Timed out waiting for the remote app directory. Please retry or enter the app path manually".into())
    }
}
