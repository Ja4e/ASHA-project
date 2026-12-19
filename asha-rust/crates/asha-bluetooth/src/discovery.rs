// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Discovery ownership (`discovery.py`): the worker-driven session
//! state machine around `Adapter1.StartDiscovery`/`StopDiscovery`, plus
//! adapter readiness (`startup.py: adapter_ready`).
//!
//! Contract preserved exactly:
//! * `wanted` (the manager's intent) is separate from `owned` (this
//!   client actually holds BlueZ's one discovery session);
//! * `ensure()` re-checks the generation under the lock before acting:
//!   an invalidate (owner change, adapter power-off) that lands
//!   mid-flight turns a successful StartDiscovery into an ABANDONED
//!   request, which is released immediately — an orphaned success can
//!   never cause a permanent InProgress loop;
//! * a StartDiscovery failure classified as in-progress
//!   (`DBUS.DISCOVERY_IN_PROGRESS_ERRORS`) means our session is still
//!   registered although we no longer track it: next poll sends
//!   StopDiscovery then StartDiscovery;
//! * a global `Discovering=true` never establishes OUR ownership, and
//!   a transient `Discovering=false` is not proof our client record
//!   vanished — only our own previously-confirmed ownership is reset;
//! * the adapter must be `Powered=true` AND `PowerState=on`
//!   (PowerState is optional on older BlueZ; unknown/unreadable is NOT
//!   ready) before any discovery or Connect dispatch;
//! * BlueZ keeps this client's session across adapter power-off, so an
//!   unready adapter keeps a pending release (`needs_release`).

use asha_core::poison::PoisonPolicy;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::settings::DbusSettings;

/// The adapter's hci index used for discovery (the original sink
/// hardcodes hci0; the manager resolves the first adapter). Kept for
/// the still-importing monitor.rs fallbacks; the discovery-side
/// fallbacks build `/org/bluez/{DBUS.DEFAULT_ADAPTER}` from the
/// settings instead.
pub const DEFAULT_ADAPTER_PATH: &str = "/org/bluez/hci0";

/// `adapter_ready(properties)`: Powered AND settled PowerState.
/// `Powered` is authoritative; `PowerState` is optional on older BlueZ
/// (missing means settled-on). Unknown/unreadable is not ready — never
/// a bare Powered check for a transitional state.
pub fn adapter_ready(properties: &std::collections::HashMap<String, OwnedValue>) -> bool {
    crate::adapter_power::adapter_ready_from_props(properties)
}

/// Reads an adapter's properties through `Properties.GetAll` (the
/// same map `adapter_ready` consumes), on the registry-default
/// identities (monitor.rs's already-wired call site; the resolved
/// form is `adapter_properties_with_settings`).
pub fn adapter_properties(
    conn: &BlockingConnection,
    adapter_path: &str,
) -> zbus::Result<std::collections::HashMap<String, OwnedValue>> {
    adapter_properties_with_settings(conn, adapter_path, &DbusSettings::default())
}

/// The resolved-identities form of [`adapter_properties`]:
/// `DBUS.SERVICE_NAME` (the proxy destination),
/// `DBUS.PROPERTIES_IFACE` (the proxy interface) and
/// `DBUS.ADAPTER_IFACE` (whose properties `GetAll` reports).
pub fn adapter_properties_with_settings(
    conn: &BlockingConnection,
    adapter_path: &str,
    settings: &DbusSettings,
) -> zbus::Result<std::collections::HashMap<String, OwnedValue>> {
    let proxy = zbus::blocking::Proxy::new(
        conn,
        settings.service_name.as_str(),
        ObjectPath::try_from(adapter_path)?,
        settings.properties_iface.as_str(),
    )?;
    let reply = proxy.call_method("GetAll", &(settings.adapter_iface.as_str(),))?;
    let map = reply.body().deserialize()?;
    Ok(map)
}

/// A StartDiscovery error classifier
/// (`DBUS.DISCOVERY_IN_PROGRESS_ERRORS`): true when the error means
/// "BlueZ still holds a discovery session for this client".
pub fn is_in_progress_error(markers: &[String], error_name: &str, message: &str) -> bool {
    let hay = format!("{error_name} {message}");
    markers
        .iter()
        .any(|m| !m.is_empty() && hay.contains(m.as_str()))
}

/// The callbacks the session drives (injected so the session itself
/// stays pure and testable without a bus).
pub trait DiscoveryTransport: Send + Sync {
    /// Read the adapter's properties (Powered/PowerState/Discovering).
    fn read_properties(&self) -> zbus::Result<std::collections::HashMap<String, OwnedValue>>;
    /// `StartDiscovery`.
    fn start(&self) -> zbus::Result<()>;
    /// `StopDiscovery`.
    fn stop(&self) -> zbus::Result<()>;
}

/// The live transport over Adapter1.
pub struct AdapterDiscovery {
    conn: BlockingConnection,
    adapter_path: String,
    /// `DBUS.DISCOVERY_TIMEOUT` (5.0): the StartDiscovery /
    /// StopDiscovery reply deadline.
    discovery_timeout_s: f64,
    /// `DBUS.ADAPTER_PROPERTY_TIMEOUT` (2.0): the adapter
    /// Powered/PowerState property read deadline.
    adapter_property_timeout_s: f64,
    /// The resolved identities the transport's proxies are built
    /// from: `DBUS.SERVICE_NAME` (the destination),
    /// `DBUS.ADAPTER_IFACE` and `DBUS.PROPERTIES_IFACE` (the
    /// interfaces), plus `DBUS.DEFAULT_ADAPTER` (the fallback adapter
    /// path when no adapter object was resolved).
    settings: DbusSettings,
}

impl AdapterDiscovery {
    /// The registry-default entry (the resolved form is
    /// `with_settings`): the BlueZ-constant identities and the
    /// original timeout literals.
    pub fn new(conn: BlockingConnection) -> Self {
        Self::with_settings(conn, DbusSettings::default())
    }

    /// Override the reply deadlines from the resolved configuration
    /// (`DBUS.DISCOVERY_TIMEOUT` / `DBUS.ADAPTER_PROPERTY_TIMEOUT`);
    /// the identities stay the registry defaults (the fully-resolved
    /// form is `with_settings`).
    pub fn with_timeouts(
        conn: BlockingConnection,
        discovery_timeout_s: f64,
        adapter_property_timeout_s: f64,
    ) -> Self {
        Self::with_settings(
            conn,
            DbusSettings {
                discovery_timeout_s,
                adapter_property_timeout_s,
                ..DbusSettings::default()
            },
        )
    }

    /// The resolved-identities entry: the proxies and the fallback
    /// adapter path (`/org/bluez/{DBUS.DEFAULT_ADAPTER}`) come from
    /// the settings, and the reply deadlines are the settings' own
    /// `DBUS.DISCOVERY_TIMEOUT` / `DBUS.ADAPTER_PROPERTY_TIMEOUT`.
    pub fn with_settings(conn: BlockingConnection, settings: DbusSettings) -> Self {
        Self {
            conn,
            adapter_path: format!("/org/bluez/{}", settings.default_adapter),
            discovery_timeout_s: settings.discovery_timeout_s.max(0.001),
            adapter_property_timeout_s: settings.adapter_property_timeout_s.max(0.001),
            settings,
        }
    }

    fn adapter_proxy(&self) -> zbus::Result<zbus::blocking::Proxy<'_>> {
        zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.as_str(),
            ObjectPath::try_from(self.adapter_path.as_str())?,
            self.settings.adapter_iface.as_str(),
        )
    }

    /// `SetDiscoveryFilter` for the ASHA service UUID (the fdf0
    /// filter the sink's discovery uses).
    pub fn set_filter_asha(&self) -> zbus::Result<()> {
        self.set_discovery_filter(&[crate::gatt_profile::ASHA_SERVICE_UUID])
    }

    /// `SetDiscoveryFilter` (the ASHA filter: the fdf0 service UUID).
    pub fn set_discovery_filter(&self, uuids: &[&str]) -> zbus::Result<()> {
        let proxy = self.adapter_proxy()?;
        let filter: std::collections::HashMap<&str, Value> =
            std::collections::HashMap::from([("UUIDs", Value::new(uuids.to_vec()))]);
        proxy.call_method("SetDiscoveryFilter", &(filter,))?;
        Ok(())
    }
}

impl DiscoveryTransport for AdapterDiscovery {
    fn read_properties(&self) -> zbus::Result<std::collections::HashMap<String, OwnedValue>> {
        // DBUS.ADAPTER_PROPERTY_TIMEOUT (2.0 default): the same
        // thread + channel bound the property sets use. The settings
        // snapshot is cloned in because the closure must be 'static.
        let timeout = self.adapter_property_timeout_s;
        let conn = self.conn.clone();
        let path = self.adapter_path.clone();
        let settings = self.settings.clone();
        let result: Result<
            std::collections::HashMap<String, OwnedValue>,
            crate::gatt::CallFailure,
        > = crate::gatt::GattClient::with_timeout(timeout, move || {
            adapter_properties_with_settings(&conn, &path, &settings)
        });
        result.map_err(|e| zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!("{e}")))))
    }

    fn start(&self) -> zbus::Result<()> {
        // DBUS.DISCOVERY_TIMEOUT (5.0 default). The identities are
        // cloned in as owned strings because the closure must be
        // 'static.
        let timeout = self.discovery_timeout_s;
        let conn = self.conn.clone();
        let path = self.adapter_path.clone();
        let service_name = self.settings.service_name.clone();
        let adapter_iface = self.settings.adapter_iface.clone();
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(timeout, move || {
                let proxy = zbus::blocking::Proxy::new(
                    &conn,
                    service_name,
                    ObjectPath::try_from(path.as_str())?,
                    adapter_iface,
                )?;
                proxy.call_method("StartDiscovery", &())?;
                Ok(())
            });
        result.map_err(|e| zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!("{e}")))))
    }

    fn stop(&self) -> zbus::Result<()> {
        // DBUS.DISCOVERY_TIMEOUT (5.0 default). The identities are
        // cloned in as owned strings because the closure must be
        // 'static.
        let timeout = self.discovery_timeout_s;
        let conn = self.conn.clone();
        let path = self.adapter_path.clone();
        let service_name = self.settings.service_name.clone();
        let adapter_iface = self.settings.adapter_iface.clone();
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(timeout, move || {
                let proxy = zbus::blocking::Proxy::new(
                    &conn,
                    service_name,
                    ObjectPath::try_from(path.as_str())?,
                    adapter_iface,
                )?;
                proxy.call_method("StopDiscovery", &())?;
                Ok(())
            });
        result.map_err(|e| zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!("{e}")))))
    }
}

#[derive(Debug, Default)]
struct SessionState {
    wanted: bool,
    owned: bool,
    needs_release: bool,
}

/// The discovery session (`DiscoverySession`).
pub struct DiscoverySession {
    transport: Arc<dyn DiscoveryTransport>,
    /// `DBUS.DISCOVERY_IN_PROGRESS_ERRORS`.
    in_progress_markers: Vec<String>,
    state: Mutex<SessionState>,
    generation: AtomicU64,
    last_note: Mutex<String>,
    /// Serializes the driving operations (`ensure`/`stop`): the
    /// Python ran every session operation on the single D-Bus worker
    /// thread; without this lock, two concurrent `ensure()` calls can
    /// both observe not-owned and both issue StartDiscovery (a
    /// duplicate session attempt BlueZ would reject as InProgress).
    op_lock: Mutex<()>,
}

impl DiscoverySession {
    pub fn new(
        transport: Arc<dyn DiscoveryTransport>,
        in_progress_markers: Vec<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport,
            in_progress_markers,
            state: Mutex::new(SessionState::default()),
            generation: AtomicU64::new(0),
            last_note: Mutex::new(String::new()),
            op_lock: Mutex::new(()),
        })
    }

    fn note(&self, text: &str) {
        let mut last = self.last_note.lock_recover();
        if *last != text {
            tracing::info!("[BT-DISCOVERY] {text}");
            *last = text.to_owned();
        }
    }

    /// Called on owner change / adapter events (never performs a
    /// blocking call). With `release`, keeps a pending release because
    /// BlueZ keeps this client's session alive across invalidation.
    pub fn invalidate(&self, release: bool) {
        let mut s = self.state.lock_recover();
        s.needs_release = (s.needs_release || s.owned) && release;
        s.owned = false;
        drop(s);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// `Adapter1.Discovering=false` observed
    /// (`discovering_stopped` with the plain-release default: the state
    /// drops ownership and keeps a pending release; the
    /// verify-stopped-signal variant would defer to the next poll, and
    /// is a registry option not enabled by default).
    pub fn discovering_stopped(&self) {
        self.invalidate(true);
    }

    /// The scanner wants discovery (`request`): wanted + one ensure.
    pub fn request(&self) -> bool {
        self.state.lock_recover().wanted = true;
        self.ensure()
    }

    /// Record discovery intent WITHOUT dispatching any D-Bus call.
    /// Used while the adapter is not READY: the scanner's restoration
    /// path will `ensure()` (and release any pending session first)
    /// once the authoritative state returns to READY.
    pub fn set_wanted(&self, wanted: bool) {
        self.state.lock_recover().wanted = wanted;
    }

    /// The scanner poll entry (`ensure`): drive the session toward
    /// ownership if still wanted and the adapter is ready. Serialized
    /// against `stop` (one session driver at a time).
    pub fn ensure(&self) -> bool {
        let _op = self.op_lock.lock_recover();
        {
            let s = self.state.lock_recover();
            if !s.wanted {
                return false;
            }
        }
        let generation = self.generation.load(Ordering::Relaxed);
        let props = match self.transport.read_properties() {
            Ok(p) => p,
            Err(e) => {
                // The adapter (or BlueZ) is unreadable: ownership is
                // invalid, but keep the pending release — BlueZ keeps
                // this client's session across adapter power-off, and
                // the next READY poll must release it before restarting
                // discovery.
                self.invalidate(true);
                self.note(&format!(
                    "discovery unavailable; will retry on next scanner poll: {e}"
                ));
                return false;
            }
        };
        if !adapter_ready(&props) {
            // Keep a pending release: BlueZ keeps this client's session
            // while the adapter is off.
            self.invalidate(true);
            self.note(&format!(
                "waiting for adapter: Powered={:?} PowerState={:?}; no discovery/Connect dispatch",
                props
                    .get("Powered")
                    .and_then(|v| v.downcast_ref::<bool>().ok()),
                props
                    .get("PowerState")
                    .and_then(|v| v.downcast_ref::<String>().ok()),
            ));
            return false;
        }
        let discovering = props
            .get("Discovering")
            .and_then(|v| v.downcast_ref::<bool>().ok())
            .unwrap_or(false);
        let release = {
            let mut s = self.state.lock_recover();
            if !s.wanted || generation != self.generation.load(Ordering::Relaxed) {
                return false;
            }
            if s.owned && discovering {
                return true;
            }
            let release = s.owned || s.needs_release;
            s.owned = false;
            s.needs_release = false;
            release
        };
        if release {
            // Reset only our previously acquired session before
            // reacquiring; a transient global Discovering=false is not
            // proof its client record vanished.
            let _ = self.transport.stop();
        }
        // Global Discovering=true never establishes OUR ownership.
        tracing::debug!("[BT-DISCOVERY] StartDiscovery requested on the adapter");
        if let Err(e) = self.transport.start() {
            // The error name (when the reply carried one) plus the
            // message, for the in-progress classification.
            let message = e.to_string();
            let name = match &e {
                zbus::Error::MethodError(n, _, _) => n.to_string(),
                _ => String::new(),
            };
            if is_in_progress_error(&self.in_progress_markers, &name, &message) {
                // Our session is still registered in BlueZ although we
                // no longer track it: release and start again next
                // poll.
                let mut s = self.state.lock_recover();
                s.owned = false;
                s.needs_release = true;
                drop(s);
                self.generation.fetch_add(1, Ordering::Relaxed);
                self.note(&format!(
                    "discovery session still registered in BlueZ; next scanner \
                     poll sends StopDiscovery then StartDiscovery: {message}"
                ));
                return false;
            }
            self.invalidate(false);
            self.note(&format!(
                "discovery unavailable (operation=StartDiscovery, error_name={name:?}, \
                 error={message}); will retry on next scanner poll (interval governed by \
                 SCAN.POLL_INTERVAL)"
            ));
            return false;
        }
        let abandoned = {
            let mut s = self.state.lock_recover();
            let abandoned = !s.wanted || generation != self.generation.load(Ordering::Relaxed);
            if !abandoned {
                s.owned = true;
            }
            abandoned
        };
        if abandoned {
            // Success arrived but the generation moved: release the
            // possible session before retrying; an orphaned success can
            // never cause a permanent InProgress loop.
            let _ = self.transport.stop();
            return false;
        }
        self.note("OWNED: StartDiscovery succeeded on manager connection");
        true
    }

    /// The scanner stop (`stop`): clears the intent, releases a
    /// session we own or still need to release. Serialized against
    /// `ensure`.
    pub fn stop(&self) {
        let _op = self.op_lock.lock_recover();
        let owned = {
            let mut s = self.state.lock_recover();
            let owned = s.owned || s.needs_release;
            s.wanted = false;
            s.owned = false;
            s.needs_release = false;
            owned
        };
        self.generation.fetch_add(1, Ordering::Relaxed);
        if owned {
            if let Err(e) = self.transport.stop() {
                tracing::debug!("Discovery release failed: {e}");
            }
        }
        self.note("STOPPED: manager discovery intent cleared");
    }

    /// Whether this client currently owns the session.
    pub fn owned(&self) -> bool {
        self.state.lock_recover().owned
    }

    pub fn wanted(&self) -> bool {
        self.state.lock_recover().wanted
    }
}
