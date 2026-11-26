// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server-side GATT profile registration (`GattProfile.cxx/hh`): the
//! sink's mechanism that tells BlueZ "this application supports the
//! ASHA profile", so BlueZ automatically reconnects a hearing aid when
//! it reappears with the ASHA service UUID.
//!
//! Ported faithfully:
//! * an application object tree rooted at `/org/bluez/asha` with an
//!   `org.freedesktop.DBus.ObjectManager` at the root;
//! * the profile object at `/org/bluez/asha/profile` exporting
//!   `org.bluez.GattProfile1` with the single readable property
//!   `UUIDs = ["0000fdf0-0000-1000-8000-00805f9b34fb"]` and the
//!   `Release` method;
//! * `GattManager1.RegisterApplication("/org/bluez/asha", {})` on the
//!   adapter (asynchronous in the original so BlueZ can examine the
//!   served object before returning — the object server handles that
//!   naturally);
//! * `UnregisterApplication` + object teardown on destruction, with
//!   registration-failure rollback and re-registration after a BlueZ
//!   restart; a duplicate registration is refused by state, never
//!   issued twice.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::bluez::IFACE_GATT_MANAGER;
use crate::settings::DbusSettings;

/// The ASHA service UUID BlueZ watches for.
pub const ASHA_SERVICE_UUID: &str = "0000fdf0-0000-1000-8000-00805f9b34fb";
/// The application root.
pub const APPLICATION_PATH: &str = "/org/bluez/asha";
/// The profile object.
pub const GATT_PROFILE_PATH: &str = "/org/bluez/asha/profile";
/// The interface the profile exports.
pub const GATT_PROFILE_IFACE: &str = "org.bluez.GattProfile1";

/// The served profile object (`org.bluez.GattProfile1`). The UUIDs
/// property is served through the companion [`ProfileProperties`] so
/// the D-Bus name is exactly "UUIDs" (zbus's snake_case derivation
/// would produce "Uuids"), mirroring the C++ `GetProperty`/
/// `GetPropertyList` vtable.
pub struct GattProfile1 {
    released: AtomicBool,
    uuids: Vec<String>,
}

#[zbus::interface(name = "org.bluez.GattProfile1")]
impl GattProfile1 {
    /// BlueZ releasing the application.
    fn release(&mut self) {
        self.released.store(true, Ordering::Relaxed);
        tracing::info!("[GATT-PROFILE] Release received");
    }

    /// The exact wire name "UUIDs" (a plain `uuids` method would derive
    /// "Uuids", which BlueZ never asks for).
    #[zbus(property)]
    fn u_u_i_ds(&self) -> Vec<String> {
        self.uuids.clone()
    }
}

/// The application's ObjectManager at the root: BlueZ enumerates the
/// tree through it during RegisterApplication.
pub struct ApplicationObjectManager {
    profile_path: &'static str,
    uuids: Vec<String>,
}

#[zbus::interface(name = "org.freedesktop.DBus.ObjectManager")]
impl ApplicationObjectManager {
    fn get_managed_objects(
        &self,
    ) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> {
        let mut props = HashMap::new();
        let uuids: Vec<String> = self.uuids.clone();
        let uuid_value = OwnedValue::try_from(Value::new(uuids))
            .unwrap_or_else(|_| Value::from(0u8).try_into().expect("owned u8"));
        props.insert("UUIDs".to_owned(), uuid_value);
        let mut interfaces = HashMap::new();
        interfaces.insert(GATT_PROFILE_IFACE.to_owned(), props);
        let mut objects = HashMap::new();
        if let Ok(path) = OwnedObjectPath::try_from(self.profile_path) {
            objects.insert(path, interfaces);
        }
        objects
    }
}

/// A registered application handle: unregisters on drop.
pub struct GattProfileRegistration {
    conn: BlockingConnection,
    async_conn: zbus::Connection,
    /// The resolved identities the GattManager1 proxies are built
    /// from: `DBUS.SERVICE_NAME` (the destination) and
    /// `DBUS.DEFAULT_ADAPTER` (the fallback adapter path). The
    /// manager interface itself has no registry key — it stays the
    /// `IFACE_GATT_MANAGER` constant.
    settings: DbusSettings,
    registered: AtomicBool,
}

impl GattProfileRegistration {
    /// Serve the application tree and register it with the adapter's
    /// GattManager1, on the registry-default identities (the resolved
    /// form is `register_with_settings`). On registration failure the
    /// served objects are rolled back.
    pub fn register(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
    ) -> zbus::Result<Arc<Self>> {
        Self::register_with_settings(conn, async_conn, DbusSettings::default())
    }

    /// The resolved-identities entry (`DBUS.SERVICE_NAME` /
    /// `DBUS.DEFAULT_ADAPTER`; the manager interface stays the
    /// `IFACE_GATT_MANAGER` constant — it has no registry key): serve
    /// the application tree and register it with the adapter's
    /// GattManager1. On registration failure the served objects are
    /// rolled back.
    pub fn register_with_settings(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        settings: DbusSettings,
    ) -> zbus::Result<Arc<Self>> {
        let app_path = ObjectPath::try_from(APPLICATION_PATH)?;
        let profile_path = ObjectPath::try_from(GATT_PROFILE_PATH)?;
        // Serve the ObjectManager at the root and the profile at the
        // profile path (object_server() spawns lazily: stay inside the
        // async context).
        {
            zbus::block_on(async {
                async_conn
                    .object_server()
                    .at(
                        app_path.clone(),
                        ApplicationObjectManager {
                            profile_path: GATT_PROFILE_PATH,
                            uuids: vec![ASHA_SERVICE_UUID.to_owned()],
                        },
                    )
                    .await
            })?;
            zbus::block_on(async {
                async_conn
                    .object_server()
                    .at(
                        profile_path.clone(),
                        GattProfile1 {
                            released: AtomicBool::new(false),
                            uuids: vec![ASHA_SERVICE_UUID.to_owned()],
                        },
                    )
                    .await
            })?;
        }
        // RegisterApplication is called with the object already
        // served, so BlueZ can inspect it before replying (the async
        // call in the C++ exists for exactly this reason). The
        // fallback adapter path comes from the configured adapter
        // name (`DBUS.DEFAULT_ADAPTER`; the manager resolves the
        // first adapter).
        let adapter_path = format!("/org/bluez/{}", settings.default_adapter);
        let gm = zbus::blocking::Proxy::new(
            &conn,
            settings.service_name.clone(),
            ObjectPath::try_from(adapter_path.as_str())?,
            IFACE_GATT_MANAGER,
        )?;
        let empty: HashMap<String, Value> = HashMap::new();
        let call_path = app_path.clone();
        if let Err(e) = gm.call_method("RegisterApplication", &(call_path, empty)) {
            let _ = zbus::block_on(async {
                async_conn
                    .object_server()
                    .remove::<GattProfile1, _>(profile_path)
                    .await
            });
            let _ = zbus::block_on(async {
                async_conn
                    .object_server()
                    .remove::<ApplicationObjectManager, _>(app_path)
                    .await
            });
            return Err(e);
        }
        tracing::info!("[GATT-PROFILE] registered with bluez ({APPLICATION_PATH})");
        Ok(Arc::new(Self {
            conn,
            async_conn,
            settings,
            registered: AtomicBool::new(true),
        }))
    }

    /// Re-register after a BlueZ restart (the served objects survive;
    /// the daemon-side registration died with the previous daemon).
    pub fn re_register(&self) -> zbus::Result<()> {
        if !self.registered.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The fallback adapter path from the configured adapter name
        // (`DBUS.DEFAULT_ADAPTER`).
        let adapter_path = format!("/org/bluez/{}", self.settings.default_adapter);
        let gm = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(adapter_path.as_str())?,
            IFACE_GATT_MANAGER,
        )?;
        let empty: HashMap<String, Value> = HashMap::new();
        gm.call_method(
            "RegisterApplication",
            &(ObjectPath::try_from(APPLICATION_PATH)?, empty),
        )?;
        tracing::info!("[GATT-PROFILE] re-registered after a bluez restart");
        Ok(())
    }

    pub fn unregister(&self) {
        if !self.registered.swap(false, Ordering::Relaxed) {
            return;
        }
        // The fallback adapter path from the configured adapter name
        // (`DBUS.DEFAULT_ADAPTER`).
        let adapter_path = format!("/org/bluez/{}", self.settings.default_adapter);
        let gm = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            adapter_path.as_str(),
            IFACE_GATT_MANAGER,
        );
        if let Ok(gm) = gm {
            let _ = gm.call_method(
                "UnregisterApplication",
                &(ObjectPath::try_from(APPLICATION_PATH).unwrap(),),
            );
        }
        let server = self.async_conn.object_server();
        if let Ok(p) = ObjectPath::try_from(GATT_PROFILE_PATH) {
            let _ = zbus::block_on(async { server.remove::<GattProfile1, _>(p).await });
        }
        if let Ok(p) = ObjectPath::try_from(APPLICATION_PATH) {
            let _ = zbus::block_on(async { server.remove::<ApplicationObjectManager, _>(p).await });
        }
        tracing::info!("[GATT-PROFILE] unregistered from bluez");
    }
}

impl Drop for GattProfileRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}
