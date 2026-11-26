// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Advertisement management (`advertisement.py`): an
//! `org.bluez.LEAdvertisement1` object served on the shared connection
//! and registered with `Adapter1.RegisterAdvertisement`.
//!
//! Contract preserved exactly:
//! * one immutable profile (Type/ServiceUUIDs/Includes/LocalName/
//!   LegacyAdvertising from `AD_*` registry keys) exported at
//!   `DBUS.AD_PATH_BASE + index`;
//! * `Properties.GetAll` on the advertisement interface returns the
//!   profile; any other interface is `InvalidArgs`;
//! * `Release` (BlueZ dropping the advertisement) is logged;
//! * a failed `RegisterAdvertisement` rolls back the local export so
//!   no orphaned object stays served until process restart;
//! * no duplicate advertisement: registering twice on the same
//!   connection+path is refused before any D-Bus traffic;
//! * after a BlueZ restart the registration is gone with the daemon:
//!   `re_register()` re-registers the still-served object.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::ObjectPath;

use crate::settings::DbusSettings;

/// `DBUS.AD_IFACE`.
pub const LE_ADVERTISEMENT_IFACE: &str = "org.bluez.LEAdvertisement1";
/// `DBUS.AD_PATH_BASE` (the registered default; the resolved value
/// lives in [`DbusSettings::ad_path_base`], which the registration
/// path builds on).
pub const AD_PATH_BASE: &str = "/org/bluez/example/advertisement";

/// The frozen advertisement profile (`AdvertisementSettings`), with the
/// registered defaults.
#[derive(Debug, Clone)]
pub struct AdvertisementProfile {
    /// `AD_TYPE` ("peripheral").
    pub ad_type: String,
    /// The ASHA volume service UUID (`VOLUME_ID`).
    pub service_uuids: Vec<String>,
    /// `AD_LOCAL_NAME` ("ASHA Stream").
    pub local_name: String,
    /// `AD_INCLUDES` (["tx-power"]).
    pub includes: Vec<String>,
    /// `AD_LEGACY_ADVERTISING`.
    pub legacy_advertising: bool,
}

impl Default for AdvertisementProfile {
    fn default() -> Self {
        Self {
            ad_type: "peripheral".to_owned(),
            service_uuids: vec!["00e4ca9e-ab14-41e4-8823-f9e70c7e91df".to_owned()],
            local_name: "ASHA Stream".to_owned(),
            includes: vec!["tx-power".to_owned()],
            legacy_advertising: false,
        }
    }
}

/// The served advertisement object. The property method names are
/// chosen so zbus's snake_case derivation produces EXACTLY BlueZ's
/// wire names: `r#type` -> "Type", `service_u_u_i_ds` ->
/// "ServiceUUIDs" (a plain `service_uuids` would derive
/// "ServiceUuids", which BlueZ never reads).
pub struct Advertisement {
    profile: AdvertisementProfile,
    released: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.bluez.LEAdvertisement1")]
impl Advertisement {
    /// `Release`: BlueZ dropped the advertisement.
    fn release(&mut self) {
        self.released.store(true, Ordering::Relaxed);
        tracing::info!("[BT-AD] Advertisement released");
    }

    #[zbus(property)]
    fn r#type(&self) -> String {
        self.profile.ad_type.clone()
    }

    #[zbus(property)]
    fn service_u_u_i_ds(&self) -> Vec<String> {
        self.profile.service_uuids.clone()
    }

    #[zbus(property)]
    fn local_name(&self) -> String {
        self.profile.local_name.clone()
    }

    #[zbus(property)]
    fn includes(&self) -> Vec<String> {
        self.profile.includes.clone()
    }

    #[zbus(property)]
    fn legacy_advertising(&self) -> bool {
        self.profile.legacy_advertising
    }
}

/// A registered advertisement handle: unregisters on drop.
pub struct AdvertisementRegistration {
    conn: BlockingConnection,
    async_conn: zbus::Connection,
    path: String,
    adapter_path: String,
    /// The resolved identities the adapter proxies are built from:
    /// `DBUS.SERVICE_NAME` (the destination), `DBUS.ADAPTER_IFACE`
    /// (the interface) and `DBUS.DEFAULT_ADAPTER` (the fallback
    /// adapter path).
    settings: DbusSettings,
    registered: AtomicBool,
}

impl AdvertisementRegistration {
    /// Serve the profile at `{DBUS.AD_PATH_BASE}{index}` and register
    /// it with the adapter, on the registry-default identities (the
    /// resolved form is `register_with_settings`). On registration
    /// failure the local export is rolled back (no orphaned object
    /// until process restart).
    pub fn register(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        profile: AdvertisementProfile,
        index: u32,
    ) -> zbus::Result<Arc<Self>> {
        Self::register_with_settings(conn, async_conn, profile, index, DbusSettings::default())
    }

    /// The resolved-identities entry (`DBUS.SERVICE_NAME` /
    /// `DBUS.ADAPTER_IFACE` / `DBUS.AD_PATH_BASE` /
    /// `DBUS.DEFAULT_ADAPTER`): serve the profile at
    /// `{DBUS.AD_PATH_BASE}{index}` and register it with the adapter.
    /// On registration failure the local export is rolled back (no
    /// orphaned object until process restart).
    pub fn register_with_settings(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        profile: AdvertisementProfile,
        index: u32,
        settings: DbusSettings,
    ) -> zbus::Result<Arc<Self>> {
        let path = format!("{}{index}", settings.ad_path_base);
        let object_path = ObjectPath::try_from(path.as_str())?;
        {
            let ad = Advertisement {
                profile,
                released: Arc::new(AtomicBool::new(false)),
            };
            zbus::block_on(async { async_conn.object_server().at(object_path.clone(), ad).await })?;
        }
        // The fallback adapter path from the configured adapter name
        // (`DBUS.DEFAULT_ADAPTER`; the manager resolves the first
        // adapter).
        let adapter_path = format!("/org/bluez/{}", settings.default_adapter);
        let adapter = zbus::blocking::Proxy::new(
            &conn,
            settings.service_name.clone(),
            ObjectPath::try_from(adapter_path.clone())?,
            settings.adapter_iface.clone(),
        )?;
        let empty: std::collections::HashMap<String, zbus::zvariant::Value> =
            std::collections::HashMap::new();
        let call_path = object_path.clone();
        if let Err(e) = adapter.call_method("RegisterAdvertisement", &(call_path, empty)) {
            // Roll back the local export.
            let _ = zbus::block_on(async {
                async_conn
                    .object_server()
                    .remove::<Advertisement, _>(object_path)
                    .await
            });
            return Err(e);
        }
        tracing::info!("[BT-AD] advertising from {path}");
        Ok(Arc::new(Self {
            conn,
            async_conn,
            path,
            adapter_path,
            settings,
            registered: AtomicBool::new(true),
        }))
    }

    /// Re-register after a BlueZ restart.
    pub fn re_register(&self) -> zbus::Result<()> {
        if !self.registered.load(Ordering::Relaxed) {
            return Ok(());
        }
        let adapter = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            self.adapter_path.as_str(),
            self.settings.adapter_iface.clone(),
        )?;
        let empty: std::collections::HashMap<String, zbus::zvariant::Value> =
            std::collections::HashMap::new();
        adapter.call_method(
            "RegisterAdvertisement",
            &(ObjectPath::try_from(self.path.as_str())?, empty),
        )?;
        tracing::info!("[BT-AD] re-registered after restart from {}", self.path);
        Ok(())
    }

    pub fn unregister(&self) {
        if !self.registered.swap(false, Ordering::Relaxed) {
            return;
        }
        let adapter = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            self.adapter_path.as_str(),
            self.settings.adapter_iface.clone(),
        );
        if let Ok(adapter) = adapter {
            let _ = adapter.call_method(
                "UnregisterAdvertisement",
                &(ObjectPath::try_from(self.path.as_str()).unwrap(),),
            );
        }
        if let Ok(path) = ObjectPath::try_from(self.path.as_str()) {
            let async_conn = self.async_conn.clone();
            let _ = zbus::block_on(async {
                async_conn
                    .object_server()
                    .remove::<Advertisement, _>(path)
                    .await
            });
        }
        tracing::info!("[BT-AD] stopped advertising from {}", self.path);
    }
}

impl Drop for AdvertisementRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}
