//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use chrono::Utc;
use ghostdesk_application::{AppError, ports::storage::DeviceRepository};
use ghostdesk_domain::{Device, DeviceId, EndpointIdentity, QuickAppLaunchMode, QuickLaunchApp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::task;
use uuid::Uuid;

use crate::{
    error::InfraError,
    paths::DataDirLayout,
    storage::sqlite_codec::{
        encode_access_mode, encode_device_os, encode_device_status, encode_discovery_source,
        hydrate_devices, load_device_rows_with_filter, map_sqlite_write_error,
        normalize_group_name, validate_device_for_persistence,
    },
};

pub const CURRENT_DEVICE_DB_SCHEMA_VERSION: u32 = 3;

#[path = "sqlite_apps.rs"]
mod apps;
#[path = "sqlite_schema.rs"]
mod schema;
use schema::{migrate_schema, read_schema_version};

#[derive(PartialEq)]
enum SaveScope {
    Full,
    Details,
    Ensure,
}

#[derive(Clone)]
pub struct SqliteDeviceRepository {
    db_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl SqliteDeviceRepository {
    pub fn open_default() -> Result<Self, InfraError> {
        let layout = DataDirLayout::resolve_default()?;
        Self::open(layout.devices_db_path())
    }

    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, InfraError> {
        let db_path = db_path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                InfraError::storage_io("Creating the device database parent directory", err)
            })?;
        }
        let mut conn = Connection::open(&db_path).map_err(|err| {
            InfraError::database("Opening the SQLite connection", err.to_string())
        })?;
        migrate_schema(&mut conn, &db_path)?;
        Ok(Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub async fn schema_version(&self) -> Result<u32, AppError> {
        let repo = self.clone();
        run_blocking("Reading the device database schema version", move || {
            let conn = repo.lock_conn()?;
            read_schema_version(&conn)
        })
        .await
    }

    pub async fn set_device_group(
        &self,
        id: DeviceId,
        group_name: Option<String>,
    ) -> Result<bool, AppError> {
        let repo = self.clone();
        run_blocking("Updating the device group", move || {
            let normalized = normalize_group_name(group_name)?;
            let mut conn = repo.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| {
                    InfraError::database("Starting the device group transaction", err.to_string())
                })?;
            let affected = tx
                .execute(
                    "UPDATE devices SET group_name = ?1, updated_at = ?2 WHERE id = ?3",
                    params![normalized, Utc::now().to_rfc3339(), id.to_string()],
                )
                .map_err(|err| {
                    InfraError::database("Updating the device group column", err.to_string())
                })?;
            tx.commit().map_err(|err| {
                InfraError::database("Committing the device group transaction", err.to_string())
            })?;
            Ok(affected > 0)
        })
        .await
    }

    pub async fn get_device_group(&self, id: DeviceId) -> Result<Option<String>, AppError> {
        let repo = self.clone();
        run_blocking("Querying the device group", move || {
            let conn = repo.lock_conn()?;
            let group: Option<Option<String>> = conn
                .query_row(
                    "SELECT group_name FROM devices WHERE id = ?1",
                    params![id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| {
                    InfraError::database("Reading the device group column", err.to_string())
                })?;
            Ok(group.flatten())
        })
        .await
    }

    pub async fn list_devices_by_group(
        &self,
        group_name: Option<String>,
    ) -> Result<Vec<Device>, AppError> {
        let repo = self.clone();
        run_blocking("Querying the device list by group", move || {
            let normalized = normalize_group_name(group_name)?;
            let conn = repo.lock_conn()?;
            let rows = match normalized {
                Some(name) => load_device_rows_with_filter(
                    &conn,
                    "WHERE group_name = ?1",
                    Some(name.as_str()),
                )?,
                None => load_device_rows_with_filter(&conn, "WHERE group_name IS NULL", None)?,
            };
            hydrate_devices(&conn, rows)
        })
        .await
    }

    pub async fn list_groups(&self) -> Result<Vec<String>, AppError> {
        let repo = self.clone();
        run_blocking("Listing device groups", move || {
            let conn = repo.lock_conn()?;
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT group_name FROM devices
                     WHERE group_name IS NOT NULL
                     ORDER BY group_name COLLATE NOCASE ASC",
                )
                .map_err(|err| {
                    InfraError::database("Preparing the group query", err.to_string())
                })?;
            let groups = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|err| InfraError::database("Running the group query", err.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| {
                    InfraError::database("Parsing the group results", err.to_string())
                })?;
            Ok(groups)
        })
        .await
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, InfraError> {
        self.conn.lock().map_err(|_| {
            InfraError::database(
                "Locking the SQLite connection",
                "The connection mutex is poisoned",
            )
        })
    }
}

#[async_trait::async_trait]
impl DeviceRepository for SqliteDeviceRepository {
    async fn list_devices(&self) -> Result<Vec<Device>, AppError> {
        let repo = self.clone();
        run_blocking("Listing all devices", move || {
            let conn = repo.lock_conn()?;
            let rows = load_device_rows_with_filter(&conn, "", None)?;
            hydrate_devices(&conn, rows)
        })
        .await
    }

    async fn get_device(&self, id: DeviceId) -> Result<Option<Device>, AppError> {
        let repo = self.clone();
        run_blocking("Reading the device by primary key", move || {
            let conn = repo.lock_conn()?;
            let id_str = id.to_string();
            let rows = load_device_rows_with_filter(&conn, "WHERE id = ?1", Some(&id_str))?;
            Ok(hydrate_devices(&conn, rows)?.into_iter().next())
        })
        .await
    }

    async fn find_by_endpoint(
        &self,
        endpoint_id: &EndpointIdentity,
    ) -> Result<Option<Device>, AppError> {
        let repo = self.clone();
        let endpoint = endpoint_id.as_str().to_owned();
        run_blocking("Querying the device by node identifier", move || {
            let conn = repo.lock_conn()?;
            let rows =
                load_device_rows_with_filter(&conn, "WHERE endpoint_id = ?1", Some(&endpoint))?;
            Ok(hydrate_devices(&conn, rows)?.into_iter().next())
        })
        .await
    }

    async fn save_device(&self, device: &Device) -> Result<(), AppError> {
        self.save_scoped(device, SaveScope::Full).await.map(|_| ())
    }

    async fn save_device_details(&self, device: &Device) -> Result<(), AppError> {
        self.save_scoped(device, SaveScope::Details)
            .await
            .map(|_| ())
    }

    async fn ensure_device_persisted(&self, device: &Device) -> Result<DeviceId, AppError> {
        self.save_scoped(device, SaveScope::Ensure).await
    }

    async fn batch_add_quick_apps_atomic(
        &self,
        id: DeviceId,
        items: Vec<QuickLaunchApp>,
    ) -> Result<Device, AppError> {
        self.edit_apps(id, apps::Edit::Upsert(items)).await
    }

    async fn remove_quick_app_atomic(
        &self,
        id: DeviceId,
        app_id: Uuid,
    ) -> Result<Device, AppError> {
        self.edit_apps(id, apps::Edit::Remove(app_id)).await
    }

    async fn reorder_quick_apps_atomic(
        &self,
        id: DeviceId,
        mode: QuickAppLaunchMode,
        ids: &[Uuid],
    ) -> Result<Device, AppError> {
        self.edit_apps(id, apps::Edit::Reorder(mode, ids.to_vec()))
            .await
    }

    async fn set_device_last_app_tab_atomic(
        &self,
        id: DeviceId,
        tab: QuickAppLaunchMode,
    ) -> Result<Device, AppError> {
        self.edit_apps(id, apps::Edit::Tab(tab)).await
    }

    async fn delete_device(&self, id: DeviceId) -> Result<bool, AppError> {
        let repo = self.clone();
        run_blocking("Deleting the device", move || {
            let conn = repo.lock_conn()?;
            let affected = conn
                .execute("DELETE FROM devices WHERE id = ?1", params![id.to_string()])
                .map_err(|err| {
                    InfraError::database("Deleting the device record", err.to_string())
                })?;
            Ok(affected > 0)
        })
        .await
    }
}

impl SqliteDeviceRepository {
    async fn save_scoped(&self, device: &Device, scope: SaveScope) -> Result<DeviceId, AppError> {
        validate_device_for_persistence(device)?;
        let repo = self.clone();
        let device = device.clone();
        run_blocking("Saving the device aggregate", move || {
            let lan_addresses_json = serde_json::to_string(&device.lan_addresses)
                .map_err(|err| InfraError::database("Serializing the LAN address list", err.to_string()))?;
            let default_profile_json = serde_json::to_string(&device.default_profile)
                .map_err(|err| InfraError::database("Serializing the default quality config", err.to_string()))?;
            let (wol_mac, wol_broadcast, wol_port) = match &device.wol {
                Some(wol) => (
                    Some(wol.mac_address.to_string()),
                    Some(wol.broadcast_addr.clone()),
                    Some(i64::from(wol.port)),
                ),
                None => (None, None, None),
            };

            let mut conn = repo.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| InfraError::database("Starting the save device transaction", err.to_string()))?;

            if scope == SaveScope::Ensure {
                let saved: Option<String> = tx.query_row("SELECT id FROM devices WHERE endpoint_id=?1", [device.endpoint_id.as_str()], |row| row.get(0)).optional().map_err(|err| InfraError::database("Looking up the existing node", err.to_string()))?;
                if let Some(saved) = saved {
                    return Uuid::parse_str(&saved).map(DeviceId).map_err(|err| InfraError::database("Parsing the node primary key", err.to_string()));
                }
            }
            let upsert_result = tx.execute(
                "INSERT INTO devices (
                    id, name, endpoint_id, os, status, discovery_source, favorite,
                    lan_addresses_json, last_seen_at, created_at, updated_at,
                    wol_mac, wol_broadcast_addr, wol_port, default_profile_json, notes, last_app_tab
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11,
                    ?12, ?13, ?14, ?15, ?16, ?17
                 )
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    endpoint_id = excluded.endpoint_id,
                    os = excluded.os,
                    status = excluded.status,
                    discovery_source = excluded.discovery_source,
                    favorite = excluded.favorite,
                    lan_addresses_json = excluded.lan_addresses_json,
                    last_seen_at = excluded.last_seen_at,
                    created_at = excluded.created_at,
                    updated_at = excluded.updated_at,
                    wol_mac = excluded.wol_mac,
                    wol_broadcast_addr = excluded.wol_broadcast_addr,
                    wol_port = excluded.wol_port,
                    default_profile_json = excluded.default_profile_json,
                    notes = excluded.notes,
                    last_app_tab = CASE WHEN ?18 THEN excluded.last_app_tab ELSE devices.last_app_tab END",
                params![
                    device.id.to_string(),
                    device.name,
                    device.endpoint_id.as_str(),
                    encode_device_os(device.os),
                    encode_device_status(device.status),
                    encode_discovery_source(device.discovery_source),
                    i64::from(device.favorite),
                    lan_addresses_json,
                    device.last_seen_at.map(|ts| ts.to_rfc3339()),
                    device.created_at.to_rfc3339(),
                    device.updated_at.to_rfc3339(),
                    wol_mac,
                    wol_broadcast,
                    wol_port,
                    default_profile_json,
                    device.notes,
                    device.last_app_tab.as_str(),
                    scope == SaveScope::Full,
                ],
            );
            if let Err(err) = upsert_result {
                return Err(map_sqlite_write_error("Writing the device record", err));
            }

            let device_id_str = device.id.to_string();
            tx.execute(
                "DELETE FROM quick_launch_presets WHERE device_id = ?1",
                params![device_id_str],
            )
            .map_err(|err| InfraError::database("Cleaning up old quick launch presets", err.to_string()))?;

            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO quick_launch_presets (
                            id, device_id, sort_order, name, description,
                            profile_json, preferred_display_id, access_mode
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )
                    .map_err(|err| InfraError::database("Preparing the preset insert statement", err.to_string()))?;
                for (index, preset) in device.presets.iter().enumerate() {
                    let profile_json = serde_json::to_string(&preset.profile).map_err(|err| {
                        InfraError::database("Serializing the preset quality config", err.to_string())
                    })?;
                    let sort_order = i64::try_from(index)
                        .map_err(|_| InfraError::invalid_input("presets", "The preset sequence number overflowed"))?;
                    stmt.execute(params![
                        preset.id.to_string(),
                        device_id_str,
                        sort_order,
                        preset.name,
                        preset.description,
                        profile_json,
                        preset.preferred_display_id.map(i64::from),
                        encode_access_mode(preset.access_mode),
                    ])
                    .map_err(|err| map_sqlite_write_error("Writing the quick launch preset", err))?;
                }
            }

            if scope != SaveScope::Details {
                tx.execute("DELETE FROM device_quick_apps WHERE device_id = ?1", [&device_id_str])
                    .map_err(|err| InfraError::database("Cleaning up old quick launch apps", err.to_string()))?;
                for app in &device.quick_apps {
                    apps::write_app(&tx, &device_id_str, app)?;
                }
            }

            tx.commit()
                .map_err(|err| InfraError::database("Committing the save device transaction", err.to_string()))?;
            Ok(device.id)
        })
        .await
    }
}

async fn run_blocking<T, F>(task_name: &'static str, work: F) -> Result<T, AppError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, InfraError> + Send + 'static,
{
    task::spawn_blocking(work)
        .await
        .map_err(|err| InfraError::TaskJoin {
            reason: format!("{task_name}: {err}"),
        })?
        .map_err(AppError::from)
}
