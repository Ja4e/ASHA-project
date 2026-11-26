// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The BlueZ advertisement monitor (`BluetoothMonitor.cxx`): an
//! `org.bluez.AdvertisementMonitor1` object served at
//! `/org/bluez/asha/monitor` and registered with the adapter's
//! `AdvertisementMonitorManager1`, so BlueZ itself filters discovered
//! devices by the RSSI/pattern thresholds and reports DeviceFound/
//! DeviceLost — the mechanism the native sink uses to gate pairing
//! without its own polling.
//!
//! Ported faithfully from the C++:
//! * `Type = "or_patterns"` (the C++ property value);
//! * `RSSILowThreshold`/`RSSIHighThreshold` (int16) from the
//!   paired/unpaired thresholds (`Config::RssiPaired()` /
//!   `Config::RssiUnpaired()`);
//! * `Patterns` (start position, AD type, content) — empty by default
//!   exactly as the C++ ships it;
//! * `Release` (BlueZ dropping the monitor), `Activate` (monitoring
//!   started), `DeviceFound`/`DeviceLost` (object paths of devices
//!   crossing the thresholds);
//! * `RegisterMonitor`/`UnregisterMonitor` on `hci0`, rollback on a
//!   failed registration, re-registration after a BlueZ restart.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::ObjectPath;

use crate::bluez::IFACE_ADV_MONITOR_MANAGER;
use crate::settings::DbusSettings;

/// The monitor object path (the C++ `BASE_MONITOR_PATH`).
pub const ADVERTISEMENT_MONITOR_PATH: &str = "/org/bluez/asha/monitor";
/// `org.bluez.AdvertisementMonitor1`.
pub const ADVERTISEMENT_MONITOR_IFACE: &str = "org.bluez.AdvertisementMonitor1";

/// One advertisement pattern (start position, AD data type, content).
#[derive(Debug, Clone)]
pub struct Pattern {
    pub start_position: u8,
    pub ad_data_type: u8,
    pub content: Vec<u8>,
}

/// A found/lost notification (the device object path as BlueZ
/// reported it).
#[derive(Debug, Clone)]
pub enum MonitorNotification {
    DeviceFound { path: String },
    DeviceLost { path: String },
    Activated,
    Released,
}

type NotificationCallback = Arc<dyn Fn(MonitorNotification) + Send + Sync>;

/// The served monitor object. Property method names are chosen so
/// zbus's snake_case derivation produces EXACTLY BlueZ's wire names
/// (`r_s_s_i_low_threshold` -> "RSSILowThreshold"; a plain
/// `rssi_low_threshold` would derive "RssiLowThreshold").
pub struct AdvertisementMonitor {
    rssi_low: i16,
    rssi_high: i16,
    patterns: Vec<Pattern>,
    callback: Mutex<Option<NotificationCallback>>,
    activated: AtomicBool,
    released: AtomicBool,
}

impl AdvertisementMonitor {
    pub fn new(rssi_low: i16, rssi_high: i16, patterns: Vec<Pattern>) -> Self {
        Self {
            rssi_low,
            rssi_high,
            patterns,
            callback: Mutex::new(None),
            activated: AtomicBool::new(false),
            released: AtomicBool::new(false),
        }
    }

    pub fn set_notification_callback(
        &self,
        f: impl Fn(MonitorNotification) + Send + Sync + 'static,
    ) {
        *self.callback.lock().unwrap() = Some(Arc::new(f));
    }

    pub fn activated(&self) -> bool {
        self.activated.load(Ordering::Relaxed)
    }

    pub fn released(&self) -> bool {
        self.released.load(Ordering::Relaxed)
    }

    fn notify(&self, n: MonitorNotification) {
        let cb = self.callback.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(n);
        }
    }
}

#[zbus::interface(name = "org.bluez.AdvertisementMonitor1")]
impl AdvertisementMonitor {
    fn release(&mut self) {
        self.released.store(true, Ordering::Relaxed);
        self.notify(MonitorNotification::Released);
        tracing::info!("[ADV-MONITOR] Release received");
    }

    fn activate(&mut self) {
        self.activated.store(true, Ordering::Relaxed);
        self.notify(MonitorNotification::Activated);
        tracing::info!("[ADV-MONITOR] Activate received (monitoring started)");
    }

    fn device_found(&mut self, device: ObjectPath<'_>) {
        tracing::info!("[ADV-MONITOR] DeviceFound: {device}");
        self.notify(MonitorNotification::DeviceFound {
            path: device.to_string(),
        });
    }

    fn device_lost(&mut self, device: ObjectPath<'_>) {
        tracing::info!("[ADV-MONITOR] DeviceLost: {device}");
        self.notify(MonitorNotification::DeviceLost {
            path: device.to_string(),
        });
    }

    #[zbus(property)]
    fn r#type(&self) -> String {
        // The C++ reports "or_patterns" for the Type property.
        "or_patterns".to_owned()
    }

    #[zbus(property)]
    fn r_s_s_i_low_threshold(&self) -> i16 {
        self.rssi_low
    }

    #[zbus(property)]
    fn r_s_s_i_high_threshold(&self) -> i16 {
        self.rssi_high
    }

    #[zbus(property)]
    fn patterns(&self) -> Vec<(u8, u8, Vec<u8>)> {
        self.patterns
            .iter()
            .map(|p| (p.start_position, p.ad_data_type, p.content.clone()))
            .collect()
    }
}

/// A registered monitor handle: unregisters on drop.
pub struct AdvertisementMonitorRegistration {
    conn: BlockingConnection,
    async_conn: zbus::Connection,
    path: String,
    /// The resolved identities the AdvertisementMonitorManager1
    /// proxies are built from: `DBUS.SERVICE_NAME` (the destination)
    /// and `DBUS.DEFAULT_ADAPTER` (the fallback adapter path). The
    /// manager interface itself has no registry key — it stays the
    /// `IFACE_ADV_MONITOR_MANAGER` constant.
    settings: DbusSettings,
    registered: AtomicBool,
}

impl AdvertisementMonitorRegistration {
    /// Serve the monitor and register it with the adapter's
    /// AdvertisementMonitorManager1, on the resolved identities
    /// (`DBUS.SERVICE_NAME` / `DBUS.DEFAULT_ADAPTER`; the manager
    /// interface stays the `IFACE_ADV_MONITOR_MANAGER` constant — it
    /// has no registry key). On registration failure the local export
    /// is rolled back.
    #[allow(clippy::too_many_arguments)]
    pub fn register(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        monitor: AdvertisementMonitor,
        path: &str,
        rssi_low: i16,
        rssi_high: i16,
        settings: DbusSettings,
    ) -> zbus::Result<Arc<Self>> {
        // Serve the object first: BlueZ inspects it during
        // RegisterMonitor (the object server handles the re-entrancy).
        let object_path = ObjectPath::try_from(path)?;
        {
            zbus::block_on(async {
                async_conn
                    .object_server()
                    .at(object_path.clone(), monitor)
                    .await
            })?;
        }
        // The fallback adapter path from the configured adapter name
        // (`DBUS.DEFAULT_ADAPTER`; the manager resolves the first
        // adapter).
        let adapter_path = format!("/org/bluez/{}", settings.default_adapter);
        let mm = zbus::blocking::Proxy::new(
            &conn,
            settings.service_name.clone(),
            ObjectPath::try_from(adapter_path.as_str())?,
            IFACE_ADV_MONITOR_MANAGER,
        )?;
        let empty: std::collections::HashMap<String, zbus::zvariant::Value> =
            std::collections::HashMap::new();
        let call_path = object_path.clone();
        if let Err(e) = mm.call_method("RegisterMonitor", &(call_path, empty)) {
            let _ = zbus::block_on(async {
                async_conn
                    .object_server()
                    .remove::<AdvertisementMonitor, _>(object_path)
                    .await
            });
            return Err(e);
        }
        tracing::info!("[ADV-MONITOR] registered ({path}, rssi {rssi_low}..{rssi_high})");
        Ok(Arc::new(Self {
            conn,
            async_conn,
            path: path.to_owned(),
            settings,
            registered: AtomicBool::new(true),
        }))
    }

    /// The served monitor's callback (notifications start flowing once
    /// BlueZ activates the monitor).
    pub fn set_notification_callback(
        &self,
        f: impl Fn(MonitorNotification) + Send + Sync + 'static,
    ) {
        let server = self.async_conn.object_server();
        let path = ObjectPath::try_from(self.path.as_str()).ok();
        if let Some(path) = path {
            let _ = zbus::block_on(async {
                let iface = server
                    .interface::<_, AdvertisementMonitor>(path)
                    .await
                    .ok()?;
                let guard = iface.get().await;
                guard.set_notification_callback(f);
                drop(guard); // release the read lock
                Some(())
            });
        }
    }

    /// Re-register after a BlueZ restart.
    pub fn re_register(&self) -> zbus::Result<()> {
        if !self.registered.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The fallback adapter path from the configured adapter name
        // (`DBUS.DEFAULT_ADAPTER`).
        let adapter_path = format!("/org/bluez/{}", self.settings.default_adapter);
        let mm = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(adapter_path.as_str())?,
            IFACE_ADV_MONITOR_MANAGER,
        )?;
        let empty: std::collections::HashMap<String, zbus::zvariant::Value> =
            std::collections::HashMap::new();
        mm.call_method(
            "RegisterMonitor",
            &(ObjectPath::try_from(self.path.as_str())?, empty),
        )?;
        tracing::info!("[ADV-MONITOR] re-registered after a bluez restart");
        Ok(())
    }

    pub fn unregister(&self) {
        if !self.registered.swap(false, Ordering::Relaxed) {
            return;
        }
        // The fallback adapter path from the configured adapter name
        // (`DBUS.DEFAULT_ADAPTER`).
        let adapter_path = format!("/org/bluez/{}", self.settings.default_adapter);
        let mm = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            adapter_path.as_str(),
            IFACE_ADV_MONITOR_MANAGER,
        );
        if let Ok(mm) = mm {
            let _ = mm.call_method(
                "UnregisterMonitor",
                &(ObjectPath::try_from(self.path.as_str()).unwrap(),),
            );
        }
        let server = self.async_conn.object_server();
        if let Ok(path) = ObjectPath::try_from(self.path.as_str()) {
            let _ = zbus::block_on(async { server.remove::<AdvertisementMonitor, _>(path).await });
        }
        tracing::info!("[ADV-MONITOR] unregistered from bluez");
    }
}

impl Drop for AdvertisementMonitorRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Why a `RegisterMonitor` call failed (the manager's log-level choice).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationFailure {
    /// The peer does not implement `AdvertisementMonitorManager1`:
    /// stock bluetoothd ships the API only with `--experimental` and
    /// answers `UnknownMethod`/`UnknownInterface`. The monitor is
    /// simply unavailable on this host — a benign environment
    /// condition, not a manager fault (the 2026-11-22 field run WARNed
    /// on every start against a stock Debian bluetoothd).
    InterfaceUnavailable,
    /// Any other failure (transport, BlueZ rejecting the served
    /// object, ...).
    Other,
}

/// Classify a failed `RegisterMonitor` call.
pub fn classify_registration_failure(e: &zbus::Error) -> RegistrationFailure {
    use zbus::Error as E;
    // zbus::Error::FDO carries a Box<fdo::Error>: peel it, then match
    // the "this BlueZ does not implement the interface" replies
    // (stock bluetoothd without --experimental answers UnknownMethod).
    if let E::FDO(fdo) = e {
        if matches!(
            **fdo,
            zbus::fdo::Error::UnknownMethod(_)
                | zbus::fdo::Error::UnknownInterface(_)
                | zbus::fdo::Error::UnknownObject(_)
        ) {
            return RegistrationFailure::InterfaceUnavailable;
        }
    }
    RegistrationFailure::Other
}
