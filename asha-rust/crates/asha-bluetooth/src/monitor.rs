// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The discovery and lifecycle monitor (`Bluetooth.cxx` +
//! `BluetoothMonitor.cxx` + the Python monitor's restart detection):
//! One thread watching `org.bluez` managed objects.
//!
//! * initial `GetManagedObjects` enumeration, then
//!   `InterfacesAdded` / `InterfacesRemoved` / `PropertiesChanged`
//!   signals;
//! * a device is reported as ASHA when all five required
//!   characteristics exist (`Side::CreateIfValid`'s filter);
//! * `device_ready` fires when an ASHA device is connected AND
//!   services are resolved — the point the sink attaches the side;
//! * a `ServicesResolved` toggle or a disconnect invalidates that
//!   device's cached handles;
//! * a BlueZ restart (the `org.bluez` name owner changing on the bus)
//!   invalidates EVERY cached handle (epoch bump) and re-enumerates;
//! * RSSI thresholds drive the auto pair/connect decisions exactly as
//!   the sink's monitor did (rssi_paired / rssi_unpaired, 0 disables).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use futures_util::StreamExt;
use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::{ObjectPath, Value};

use crate::bluez::{BluezDevice, ManagedObjects};
use crate::pairing::{GateVerdict, PairBeforeConnectGate};
use crate::resolver::Resolver;
use crate::settings::DbusSettings;

/// Monitor configuration: the sink's `Config` items the original
/// Monitor consumed.
#[derive(Debug, Clone, Default)]
pub struct MonitorSettings {
    /// Minimum RSSI (-127..=-1; 0 disables) that triggers reconnection
    /// For a previously paired device.
    pub rssi_paired: i16,
    /// Minimum RSSI that triggers pairing and connection for a
    /// Previously unseen device.
    pub rssi_unpaired: i16,
    /// Auto-connect discovered devices (the sink's `--reconnect`
    /// Mechanism; the GattProfile registration it needs is a later
    /// Phase, so this only gates the monitor's own connect attempts).
    pub auto_connect: bool,
    /// Configured device-name filters (`APP.PRIMARY_DEVICES` +
    /// `APP.SECONDARY_DEVICES`, the Python scanner's
    /// `primary_devices + secondary_devices`): a discovered device
    /// Whose alias CONTAINS one of these strings is reported as a
    /// Connection candidate BEFORE its GATT services resolve — the
    /// Python scanner dispatched on the name filter alone, with ASHA
    /// Characteristic validation happening during the connection.
    /// Empty (the default) preserves the pre-fix behavior: only
    /// Devices that already expose all five ASHA characteristics are
    /// Reported.
    pub name_filters: Vec<String>,
}

/// The Python scanner's `_matches_filters`: any non-empty filter
/// String contained in the device name matches (substring, not
/// Equality — `PRIMARY_DEVICES` entries are name fragments).
pub fn name_matches(filters: &[String], alias: &str) -> bool {
    filters
        .iter()
        .any(|f| !f.is_empty() && alias.contains(f.as_str()))
}

/// Events the monitor publishes to the sink wiring.
#[derive(Debug, Clone)]
pub enum MonitorEvent {
    /// An ASHA device appeared or its properties changed (the sink's
    /// `OnAddDevice`).
    DeviceAdded(Box<BluezDevice>),
    /// The device object went away (`OnRemoveDevice`).
    DeviceRemoved { mac: String, path: String },
    /// The device is connected, services resolved and ASHA
    /// Characteristics present (`SideReady`): the sink may attach.
    DeviceReady(Box<BluezDevice>),
    /// The device disconnected: cached handles for it are invalid.
    DeviceDisconnected { mac: String, path: String },
    /// BlueZ restarted: every cache epoch was bumped and the object
    /// Set was re-enumerated. `back` is true when a new name owner
    /// APPEARED (the daemon is up again — daemon-side registrations
    /// Must be re-established); false when the name vanished (there is
    /// Nothing to re-register into yet).
    BluezRestarted { epoch: u64, back: bool },
    /// The adapter object appeared (after removal or a BlueZ restart).
    AdapterAdded { path: String },
    /// The adapter object went away (adapter unplug or BlueZ teardown).
    AdapterRemoved { path: String },
    /// An Adapter1 property changed (Powered/PowerState/Discovering;
    ///). Internal: the manager's event loop wakes the scanner
    /// Reconcile loop with it; NOT forwarded to consumers.
    AdapterPropertiesChanged { path: String },
}

type EventCallback = Arc<dyn Fn(MonitorEvent) + Send + Sync>;

pub struct Monitor {
    conn: BlockingConnection,
    /// The adapter object path most recently seen (hci0).
    adapter: Mutex<Option<String>>,
    /// The same bus connection, for the async signal loop.
    async_conn: zbus::Connection,
    /// Wakes the monitor loop for shutdown.
    stop: Arc<tokio::sync::Notify>,
    resolver: Arc<Resolver>,
    settings: DbusSettings,
    monitor_settings: MonitorSettings,
    pair_gate: Arc<PairBeforeConnectGate>,
    events: Mutex<Option<EventCallback>>,
    /// Mac → last observed device snapshot.
    devices: Mutex<HashMap<String, BluezDevice>>,
    /// Devices we already reported ready (dedup until disconnect).
    reported_ready: Mutex<HashMap<String, bool>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The last enumeration's failure, if any — surfaced by the
    /// Manager's startup logging so a blind monitor (the daemon serves
    /// Its ObjectManager somewhere neither probe path reaches) is
    /// LOUD instead of silently discovering nothing.
    last_enumeration_error: Mutex<Option<String>>,
    /// Readiness: the loop's sender fires once every signal
    /// Subscription is installed AND the initial enumeration ran —
    /// `start` blocks on it, so a BlueZ restart in the startup
    /// Window can never be missed (the signal loop is LIVE before
    /// Any consumer proceeds).
    ready_tx: Mutex<Option<std::sync::mpsc::Sender<Result<(), zbus::Error>>>>,
    ///: the adapter-state wake latch. The signal loop bumps
    /// (and notifies) it on every event that can move the adapter
    /// Toward powered/ready: Adapter1 `PropertiesChanged`, a BlueZ
    /// Name-owner change, adapter InterfacesAdded/Removed. The
    /// Startup power preflight sleeps on this condvar instead of
    /// Re-polling `GetAll` at a fixed cadence.
    adapter_watch: Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
}

impl Monitor {
    pub fn new(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        resolver: Arc<Resolver>,
        settings: DbusSettings,
        monitor_settings: MonitorSettings,
        pair_gate: Arc<PairBeforeConnectGate>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            adapter: Mutex::new(None),
            ready_tx: Mutex::new(None),
            async_conn,
            stop: Arc::new(tokio::sync::Notify::new()),
            resolver,
            settings,
            monitor_settings,
            pair_gate,
            events: Mutex::new(None),
            devices: Mutex::new(HashMap::new()),
            reported_ready: Mutex::new(HashMap::new()),
            thread: Mutex::new(None),
            last_enumeration_error: Mutex::new(None),
            adapter_watch: Arc::new((std::sync::Mutex::new(0u64), std::sync::Condvar::new())),
        })
    }

    pub fn set_event_callback(&self, f: impl Fn(MonitorEvent) + Send + Sync + 'static) {
        *self.events.lock().unwrap() = Some(Arc::new(f));
    }

    fn emit(&self, event: MonitorEvent) {
        let cb = self.events.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(event);
        }
    }

    /// Start the watch thread: initial enumeration + signal loop.
    pub fn start(self: &Arc<Self>) -> zbus::Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), zbus::Error>>();
        *self.ready_tx.lock().unwrap() = Some(tx);
        let this = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("asha-bluetooth-monitor".into())
            .spawn(move || {
                if let Err(e) = this.run() {
                    tracing::warn!("bluetooth monitor loop ended: {e}");
                    // Surface a startup failure to a start still
                    // Waiting on readiness (a late failure after
                    // Readiness is logged only, as before).
                    if let Some(tx) = this.ready_tx.lock().unwrap().take() {
                        let _ = tx.send(Err(e));
                    }
                }
            })?;
        *self.thread.lock().unwrap() = Some(handle);
        // Bounded readiness wait: the subscriptions and the initial
        // Enumeration must be live before any consumer runs.
        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(zbus::Error::Failure(
                "bluetooth monitor did not become ready within 10s".into(),
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(zbus::Error::Failure(
                "bluetooth monitor loop ended before becoming ready".into(),
            )),
        }
    }

    pub fn stop(&self) {
        self.stop.notify_waiters();
        self.stop.notify_one();
        if let Some(t) = self.thread.lock().unwrap().take() {
            // DBUS.WORKER_JOIN_TIMEOUT (5.0): the D-Bus worker join
            // Budget — a wedged worker never blocks teardown forever;
            // The timeout is logged and the worker is leaked (owned
            // By its thread).
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = t.join();
                let _ = tx.send(());
            });
            if rx
                .recv_timeout(std::time::Duration::from_secs_f64(
                    self.settings.worker_join_timeout_s.max(0.0),
                ))
                .is_err()
            {
                tracing::warn!(
                    "D-Bus monitor worker did not join within \
                     DBUS.WORKER_JOIN_TIMEOUT ({}s); continuing shutdown",
                    self.settings.worker_join_timeout_s
                );
            }
        }
    }

    fn run(&self) -> zbus::Result<()> {
        // The signal loop runs on a current-thread tokio runtime so the
        // Four streams can be selected and shutdown can wake it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("monitor runtime");
        // (self is borrowed for the thread's lifetime; the join in
        // Stop happens before the Arc can drop.)
        rt.block_on(self.signal_loop())
    }

    async fn signal_loop(&self) -> zbus::Result<()> {
        // BlueZ restart detection: watch the org.bluez name owner.
        let dbus_proxy = zbus::Proxy::new(
            &self.async_conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await?;
        let mut name_changes = dbus_proxy.receive_signal("NameOwnerChanged").await?;

        // InterfacesAdded/InterfacesRemoved: delivered by the daemon's
        // ObjectManager, which stock bluetoothd serves at the bus ROOT
        // ("/") while the mock and some setups serve it at
        // /org/bluez — a path-bound proxy subscription would miss one
        // Of the two layouts, so these match rules are deliberately
        // PATH-UNCONSTRAINED (sender + interface + member only).
        let mut added = zbus::MessageStream::for_match_rule(
            zbus::match_rule::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(self.settings.service_name.as_str())?
                .interface(self.settings.object_manager_iface.as_str())?
                .member("InterfacesAdded")?
                .build(),
            &self.async_conn,
            None,
        )
        .await?;
        let mut removed = zbus::MessageStream::for_match_rule(
            zbus::match_rule::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(self.settings.service_name.as_str())?
                .interface(self.settings.object_manager_iface.as_str())?
                .member("InterfacesRemoved")?
                .build(),
            &self.async_conn,
            None,
        )
        .await?;
        // Wildcard PropertiesChanged: a proxy-scoped receive_signal
        // Would only match the proxy's own path, not every device's.
        let rule = zbus::match_rule::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(self.settings.properties_iface.as_str())?
            .member("PropertiesChanged")?
            .sender(self.settings.service_name.as_str())?
            .path_namespace("/org/bluez")?
            .build();
        let mut props_changed =
            zbus::MessageStream::for_match_rule(rule, &self.async_conn, None).await?;

        // Initial enumeration.
        self.enumerate().await?;

        // Readiness: every subscription is installed and the initial
        // Object set was published; unblock start.
        if let Some(tx) = self.ready_tx.lock().unwrap().take() {
            let _ = tx.send(Ok(()));
        }

        let stop = Arc::clone(&self.stop);
        loop {
            tokio::select! {
                _ = stop.notified() => break,
                Some(msg) = name_changes.next() => {
                    let body = msg.body();
                    if let Ok((name, old, new)) =
                        body.deserialize::<(String, String, String)>()
                    {
                        // ANY owner change of the org.bluez name (gone,
                        // Back, or swapped) invalidates every cache —
                        // The Python `_bluez_owner_changed` contract.
                        if name == self.settings.service_name.as_str() && old != new {
                            let epoch = self.resolver.invalidate_all();
                            self.reported_ready.lock().unwrap().clear();
                            //: the adapter state may reset with
                            // The daemon — wake any power-preflight
                            // Waiter at once.
                            self.bump_adapter_watch();
                            // With a new owner, re-enumerate BEFORE the
                            // Event so consumers observing the restart
                            // Already see the fresh object set; with no
                            // Owner (BlueZ gone) there is nothing to
                            // Enumerate.
                            if !new.is_empty() {
                                self.enumerate().await?;
                            }
                            self.emit(MonitorEvent::BluezRestarted {
                                epoch,
                                back: !new.is_empty(),
                            });
                        }
                    }
                }
                Some(Ok(msg)) = added.next() => {
                    let body = msg.body();
                    // InterfacesAdded carries (oa{sa{sv}}): interface
                    // Name -> property -> variant. (A flat
                    // HashMap<String, Value> would never deserialize
                    // The real BlueZ signature.)
                    if let Ok((path, ifaces)) = body
                        .deserialize::<(ObjectPath<'_>, HashMap<String, HashMap<String, Value>>)>()
                    {
                        if ifaces.contains_key(self.settings.adapter_iface.as_str()) {
                            let path = path.to_string();
                            *self.adapter.lock().unwrap() = Some(path.clone());
                            //: a (re)appearing adapter can power
                            // On at once — wake the preflight waiter.
                            self.bump_adapter_watch();
                            self.emit(MonitorEvent::AdapterAdded { path });
                        }
                        self.handle_object_change(&path.to_string()).await;
                    }
                }
                Some(Ok(msg)) = removed.next() => {
                    let body = msg.body();
                    if let Ok((path, ifaces)) =
                        body.deserialize::<(ObjectPath<'_>, Vec<String>)>()
                    {
                        if ifaces.contains(&self.settings.adapter_iface) {
                            let path = path.to_string();
                            if self.adapter.lock().unwrap().take().is_some() {
                                //: the tracked adapter vanished —
                                // The preflight must re-resolve the path
                                // On its next wake.
                                self.bump_adapter_watch();
                                self.emit(MonitorEvent::AdapterRemoved { path: path.clone() });
                            }
                        }
                        self.handle_removed(&path.to_string());
                    }
                }
                Some(Ok(msg)) = props_changed.next() => {
                    let body = msg.body();
                    if let Ok((iface, changed, _invalidated)) = body
                        .deserialize::<(String, HashMap<String, Value>, Vec<String>)>()
                    {
                        if iface == self.settings.device_iface
                            // The standard battery service reports its
                            // percentage on the SAME device object: the
                            // same convergence re-read applies it.
                            || iface == "org.bluez.Battery1"
                        {
                            let path = msg
                                .header()
                                .path()
                                .map(|p| p.to_string())
                                .unwrap_or_default();
                            self.handle_device_property(&path, &changed).await;
                        } else if iface == self.settings.adapter_iface {
                            //: the adapter's Powered/PowerState/
                            // Discovering moved — the authoritative
                            // Re-read happens on the waiter's thread;
                            // This only wakes it. Forwarded as an
                            // Internal event so the manager's scanner
                            // Wakes too (a Discovering flip can make
                            // The session re-evaluate immediately).
                            self.bump_adapter_watch();
                            let path = msg
                                .header()
                                .path()
                                .map(|p| p.to_string())
                                .unwrap_or_default();
                            self.emit(MonitorEvent::AdapterPropertiesChanged { path });
                        }
                    }
                }
                else => break,
            }
        }
        Ok(())
    }

    /// Full `GetManagedObjects` pass (initial + post-restart).
    async fn enumerate(&self) -> zbus::Result<()> {
        let objects = match self.resolver.managed_objects_async().await {
            Ok(o) => o,
            Err(e) => {
                // Stock bluetoothd serves the ObjectManager at "/" —
                // If NEITHER probe path answered, the monitor is blind:
                // No device can ever be seen. This was a silent warn
                // Before; the manager's startup log now surfaces the
                // Last failure too (see last_enumeration_error).
                tracing::warn!(
                    "GetManagedObjects failed on every ObjectManager path (\"/\" and \
                     \"/org/bluez\"): {e} — the monitor sees no devices; discovery \
                     signals alone cannot classify candidates"
                );
                *self.last_enumeration_error.lock().unwrap() = Some(e.to_string());
                return Ok(());
            }
        };
        *self.last_enumeration_error.lock().unwrap() = None;
        self.absorb(&objects);
        Ok(())
    }

    /// The last enumeration failure, if any (the manager's startup
    /// Diagnostics read this after `start`).
    pub fn last_enumeration_error(&self) -> Option<String> {
        self.last_enumeration_error.lock().unwrap().clone()
    }

    /// Absorb an object set: track devices, detect ASHA, fire events.
    fn absorb(&self, objects: &ManagedObjects) {
        // Track the adapter object (hci0) for adapter lifecycle events.
        if let Some((path, _)) = objects
            .objects_with(self.settings.adapter_iface.as_str())
            .first()
        {
            let mut adapter = self.adapter.lock().unwrap();
            if adapter.as_deref() != Some(path.as_str()) && adapter.is_some() {
                // A different adapter object replaced the old one.
                *adapter = Some(path.clone());
            } else if adapter.is_none() {
                *adapter = Some(path.clone());
            }
        }
        for (path, props) in objects.objects_with(self.settings.device_iface.as_str()) {
            let mut device = BluezDevice::from_managed(&path, props);
            device.characteristics =
                objects.characteristics_of(&path, &self.settings.gatt_char_iface);
            device.battery = objects.battery_of(&path);
            self.absorb_device(device);
        }
    }

    fn absorb_device(&self, device: BluezDevice) {
        let mac = device.mac.clone();
        let is_asha = device.is_asha();
        let name_match = name_matches(&self.monitor_settings.name_filters, &device.alias);
        // R2: an ASHA Service Data advertisement is a third candidate
        // route — the device advertised the ASHA service's data, so it
        // is a hearing aid even before its GATT services resolve. It
        // widens ONLY the candidate classification; the DeviceReady
        // gate below still demands the five resolved characteristics.
        let advert_match = device.asha_advert.is_some();
        let connected = device.connected;
        let resolved = device.services_resolved;
        let rssi = device.rssi;
        let paired = device.paired;
        let path = device.path.clone();

        let known = self
            .devices
            .lock()
            .unwrap()
            .insert(mac.clone(), device.clone())
            .is_some();

        // The Python scanner's dispatch filter: a device is a
        // Connection candidate when it is ASHA-verified (all five
        // Characteristics present — the mock bus and post-connect
        // Enumeration) OR its name matches the configured device
        // Filters (discovery time, before GATT resolution — the
        // Scanner's `_matches_filters`). ASHA characteristic
        // Validation still happens at readiness (below): a
        // Name-matched device never reaches DeviceReady until its
        // Services actually resolve and expose the five ASHA
        // Characteristics, so a misconfigured name can connect but is
        // Never adopted or reported to the sink.
        if !is_asha && !name_match && !advert_match {
            // Neither ASHA-verified nor a configured name nor an ASHA
            // advertiser: not a candidate, never reported.
            if known {
                self.reported_ready.lock().unwrap().remove(&mac);
            }
            return;
        }
        if !known {
            tracing::info!(
                "[BT-DEVICE] Device discovered: {} ({}) path={} paired={} connected={} \
                 rssi={} services_resolved={} characteristics={} candidate={}",
                device.alias,
                mac,
                path,
                paired,
                connected,
                rssi,
                resolved,
                device.characteristics.len(),
                if is_asha {
                    "asha"
                } else if advert_match {
                    "asha-advert"
                } else {
                    "name-match"
                }
            );
            tracing::debug!(
                "[BT-DEVICE] Device properties resolved: path={} alias={:?} mac={} paired={} \
                 connected={} rssi={} services_resolved={}",
                path,
                device.alias,
                mac,
                paired,
                connected,
                rssi,
                resolved
            );
            if name_match && !is_asha {
                tracing::info!(
                    "[BT-DEVICE] ASHA candidate identified by configured name (services not \
                     yet resolved; ASHA validation happens at readiness): {} ({})",
                    device.alias,
                    mac
                );
            }
            if let Some(advert) = device.asha_advert {
                // Recognition BEFORE any connection (R2): the side and
                // the 4-byte HiSyncId prefix off the air. Explicitly a
                // PROBABLE identity — the complete HiSyncId arrives
                // only with the GATT ReadOnlyProperties read.
                tracing::info!(
                    "[BT-DEVICE] ASHA advertisement: {} ({}) is the {} side of pair {:08x}{} \
                     (advertisement identity; GATT verification at readiness)",
                    device.alias,
                    mac,
                    if advert.right { "right" } else { "left" },
                    advert.prefix_le(),
                    if advert.binaural { " (binaural)" } else { "" }
                );
            }
            self.emit(MonitorEvent::DeviceAdded(Box::new(device.clone())));
            // The RSSI-driven auto pair/connect of the original
            // Monitor: only for devices within the thresholds.
            if !connected && self.monitor_settings.auto_connect {
                self.maybe_auto_connect(&mac, rssi, paired);
            }
        } else {
            self.emit(MonitorEvent::DeviceAdded(Box::new(device.clone())));
        }

        // Readiness: connected + services resolved AND the five ASHA
        // Characteristics present (the validation gate — a
        // Name-matched device that resolves without them never becomes
        // Ready). Reported once per connection (re-armed on
        // Disconnect).
        if connected && resolved && is_asha {
            let mut ready = self.reported_ready.lock().unwrap();
            if !ready.get(&mac).copied().unwrap_or(false) {
                ready.insert(mac.clone(), true);
                tracing::info!(
                    "[BT-DEVICE] Device classified ASHA (5/5 characteristics) and ready: {} ({})",
                    device.alias,
                    mac
                );
                tracing::info!("ASHA device ready: {mac}");
                self.emit(MonitorEvent::DeviceReady(Box::new(device)));
            }
        } else if !connected {
            let was_ready = self
                .reported_ready
                .lock()
                .unwrap()
                .remove(&mac)
                .unwrap_or(false);
            if was_ready {
                // Disconnect: drop the cached handles for this device.
                self.resolver.invalidate_device(&mac);
                tracing::info!("ASHA device disconnected: {mac}");
                self.emit(MonitorEvent::DeviceDisconnected {
                    mac: mac.clone(),
                    path,
                });
            }
        }
    }

    fn maybe_auto_connect(&self, mac: &str, rssi: i16, paired: bool) {
        // 0 disables the threshold entirely.
        let threshold = if paired {
            self.monitor_settings.rssi_paired
        } else {
            self.monitor_settings.rssi_unpaired
        };
        if threshold == 0 || rssi == 0 || rssi > threshold {
            tracing::debug!(
                "[BT-DEVICE] RSSI auto-connect declined for {mac}: rssi={rssi} threshold={threshold} \
                 paired={paired} (0 threshold or rssi disables)"
            );
            return;
        }
        // The pair-before-connect gate first (fail-closed semantics).
        if self.pair_gate.gate_detail(mac) == GateVerdict::FailClosed {
            tracing::debug!(
                "[BT-DEVICE] RSSI auto-connect withheld for {mac}: pair gate fail-closed"
            );
            return;
        }
        tracing::info!(
            "[BT-DEVICE] Connection dispatched: {mac} (RSSI auto-connect: rssi={rssi} \
             threshold={threshold} paired={paired})"
        );
        if let Err(e) = self.connect_device(mac) {
            tracing::info!("[BT-DEVICE] Connection result: auto-connect for {mac} failed: {e}");
        }
    }

    /// `Connect` on the Device1 object (used by auto-connect and by
    /// Explicit connection paths).
    /// A tracked device by MAC, if present.
    pub fn device(&self, mac: &str) -> Option<BluezDevice> {
        self.devices.lock().unwrap().get(mac).cloned()
    }

    /// The adapter object path most recently observed, if any.
    pub fn adapter_path(&self) -> Option<String> {
        self.adapter.lock().unwrap().clone()
    }

    /// Set a device property (Device1) through org.freedesktop.DBus
    /// Properties.Set on the device's resolved object path.
    fn set_device_property(
        &self,
        mac: &str,
        name: &str,
        value: zbus::zvariant::Value<'static>,
    ) -> zbus::Result<()> {
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            return Err(zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownObject(
                format!("no Device1 object for {mac}"),
            ))));
        };
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(path)?,
            self.settings.properties_iface.clone(),
        )?;
        // DBUS.CALL_TIMEOUT (15.0 default,): the
        // Per-call property deadline.
        let timeout = self.settings.call_timeout_s;
        let name_owned = name.to_string();
        let device_iface = self.settings.device_iface.clone();
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(timeout, move || {
                proxy.call_method("Set", &(device_iface.as_str(), name_owned, value))?;
                Ok(())
            });
        result.map_err(|e| zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!("{e}")))))?;
        Ok(())
    }

    /// Trust a device (Device1.Trusted = true/false).
    pub fn set_device_trusted(&self, mac: &str, trusted: bool) -> zbus::Result<()> {
        self.set_device_property(mac, "Trusted", zbus::zvariant::Value::Bool(trusted))
    }

    /// Remove a device: Disconnect (best effort — an already
    /// Disconnected device answers NotConnected, which is fine) then
    /// Device1.Remove, exactly the Python backend's remove_device.
    /// Idempotent like the Python backends (removal_policy.py's
    /// Contract): an already-absent device is a COMPLETED removal
    /// Goal ("already gone"), never an error.
    pub fn remove_device(&self, mac: &str) -> zbus::Result<()> {
        let _ = self.disconnect_device(mac);
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            // Already gone: the object no longer exists.
            return Ok(());
        };
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(path)?,
            self.settings.device_iface.clone(),
        )?;
        match proxy.call_method("Remove", &()) {
            Ok(_) => Ok(()),
            // The object vanished between the resolve and the call:
            // The same completed-goal outcome.
            // The object vanished between the resolve and the call (the
            // UnknownObject dispatch form).
            Err(e)
                if matches!(
                    &e,
                    zbus::Error::FDO(boxed)
                        if matches!(&**boxed, zbus::fdo::Error::UnknownObject(_))
                ) || matches!(
                    &e,
                    zbus::Error::MethodError(name, _, _)
                        if name.as_str() == "org.freedesktop.DBus.Error.UnknownObject"
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Set Adapter1.Powered on the tracked adapter (the lifecycle
    /// Power-on/power-off path). `DBUS.POWER_OFF_TIMEOUT` bounds the
    /// Set reply.
    pub fn set_adapter_powered(&self, powered: bool) -> zbus::Result<()> {
        let path = self
            .adapter_path()
            .unwrap_or_else(|| crate::discovery::DEFAULT_ADAPTER_PATH.to_owned());
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(path)?,
            self.settings.properties_iface.clone(),
        )?;
        // DBUS.POWER_OFF_TIMEOUT (5.0 default): the same thread +
        // Channel bound the property sets use.
        let timeout = self.settings.power_off_timeout_s;
        let adapter_iface = self.settings.adapter_iface.clone();
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(timeout, move || {
                proxy.call_method(
                    "Set",
                    &(
                        adapter_iface.as_str(),
                        "Powered",
                        zbus::zvariant::Value::Bool(powered),
                    ),
                )?;
                Ok(())
            });
        result.map_err(|e| zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!("{e}")))))?;
        Ok(())
    }

    ///: bump (and notify) the adapter-state wake latch. Called
    /// From the signal loop on every event that can move the adapter
    /// Toward powered/ready.
    fn bump_adapter_watch(&self) {
        let (m, c) = &*self.adapter_watch;
        let mut guard = m.lock().unwrap();
        *guard += 1;
        drop(guard);
        c.notify_all();
    }

    /// Bounded wait on the adapter-state latch: returns when the
    /// Signal loop bumped it or `bound` elapsed.
    fn wait_adapter_watch(&self, bound: std::time::Duration) {
        let (m, c) = &*self.adapter_watch;
        let mut guard = m.lock().unwrap();
        if *guard == 0 {
            let (g, _timed_out) = c.wait_timeout(guard, bound).unwrap();
            guard = g;
        }
        *guard = 0;
    }

    /// The Python `enable_bluetooth` preflight (`startup.py::
    /// Wait_until_ready`): drive the adapter to `Powered=true` +
    /// `PowerState=on` with a bounded wait, AT MOST ONE Set, never
    /// Fighting an explicit concurrent OFF (`off-disabling`), and
    /// State-change-only reporting. On timeout, the error carries the
    /// Last observed state and the last error — and per the Python
    /// Contract, discovery and connection dispatch have NOT been
    /// Started by then.
    ///
    ///: the wait is EVENT-driven. The signal loop is already
    /// Live before this runs (the monitor's readiness barrier), its
    /// Subscriptions cover Adapter1 `PropertiesChanged` plus
    /// Name-owner/adapter add/remove, and every such event bumps the
    /// Adapter watch this loop sleeps on — one wake-up per relevant
    /// Event instead of a `GetAll` every poll tick. The authoritative
    /// Re-read happens after every wake; a slow safety re-read
    /// (2 s) guards against a missed signal; the adapter path is
    /// RE-RESOLVED per iteration so a replaced adapter (hci0 out,
    /// Hci1 in) is followed instead of blindly retried.
    pub fn ensure_adapter_powered(&self, timeout_s: f64) -> zbus::Result<()> {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout_s.max(0.0));
        let safety = std::time::Duration::from_secs(2);
        let mut requested = false;
        let mut last_state: Option<(bool, String)> = None;
        let mut last_error: Option<String> = None;
        loop {
            // Re-resolved every iteration: the monitor's event-maintained
            // Path is the authority; the fixed default only covers the
            // No-adapter-yet window.
            let path = self
                .adapter_path()
                .unwrap_or_else(|| crate::discovery::DEFAULT_ADAPTER_PATH.to_owned());
            if last_state.is_none() && last_error.is_none() {
                tracing::info!("[BT-STARTUP] Adapter power preflight for {path}");
            }
            match crate::discovery::adapter_properties(&self.conn, &path) {
                Ok(props) => {
                    let powered = props
                        .get("Powered")
                        .and_then(|v| v.downcast_ref::<bool>().ok())
                        .unwrap_or(false);
                    let power_state = props
                        .get("PowerState")
                        .and_then(|v| v.downcast_ref::<String>().ok())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    let state = (powered, power_state.clone());
                    if last_state.as_ref() != Some(&state) {
                        tracing::info!(
                            "[BT-STARTUP] Adapter power state: Powered={} PowerState={}",
                            powered,
                            power_state
                        );
                        last_state = Some(state.clone());
                    }
                    if crate::discovery::adapter_ready(&props) {
                        tracing::info!(
                            "[BT-STARTUP] Adapter power enabled: READY (Powered=true, \
                             PowerState=on); proceeding"
                        );
                        return Ok(());
                    }
                    // `off-enabling` (already turning on by itself) is
                    // Observed, not fought; `off-disabling` (an explicit
                    // Concurrent OFF) likewise. Only a plain off/unknown
                    // State gets our one-shot Set.
                    if !requested && !powered && matches!(power_state.as_str(), "off" | "unknown") {
                        requested = true;
                        tracing::info!(
                            "[BT-STARTUP] Adapter power enabled: requesting Powered=true once"
                        );
                        if let Err(e) = self.set_adapter_powered(true) {
                            last_error = Some(e.to_string());
                            tracing::warn!(
                                "[BT-STARTUP] Adapter power request failed (operation=Set \
                                 Powered, path={path}, error={e}); will keep waiting until the \
                                 deadline"
                            );
                        }
                    }
                }
                Err(e) => {
                    last_error = Some(e.to_string());
                    tracing::warn!(
                        "[BT-STARTUP] Adapter properties unreadable (operation=GetAll, \
                         path={path}, error={e}); retrying until the deadline"
                    );
                }
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                let (powered, power_state) = last_state
                    .map(|(p, s)| (p.to_string(), s))
                    .unwrap_or_else(|| ("unknown".into(), "unknown".into()));
                return Err(zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(
                    format!(
                        "Adapter not ready after {timeout_s:.3}s; last state: Powered={powered} \
                     PowerState={power_state}; last error={last_error:?}. Check rfkill and \
                     the bluetooth service logs. Discovery/Connect have NOT been started."
                    ),
                ))));
            }
            // The event wait: relevant signals wake this at once; the
            // 2 s safety slice re-reads the authoritative state in
            // Case a signal was missed (bounded by the deadline).
            self.wait_adapter_watch(safety.min(deadline - now));
        }
    }

    pub fn connect_device(&self, mac: &str) -> zbus::Result<()> {
        // DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS (2; dbus.py:1360-1390):
        // When BlueZ reports the resolved object missing, the stale
        // Cached path is dropped, re-resolved and Connect repeated,
        // Up to N attempts in total. Success, any other error, a
        // Timeout or an unresolvable device ends the operation; each
        // Attempt keeps the same Connect reply deadline.
        let attempts = self.settings.connect_path_resolve_attempts.max(1);
        for attempt in 1..=attempts {
            let (path, result) = self.connect_once(mac);
            match result {
                Ok(()) => return Ok(()),
                Err(failure) => {
                    let rendered = format!("{failure}");
                    let (name, message) = call_failure_error_parts(&failure);
                    let missing = self
                        .resolver
                        .drop_resolved_path_if_missing(mac, &path, &name, &message);
                    if missing && attempt < attempts {
                        tracing::warn!(
                            "[BT-DEVICE] {mac}: the resolved object went missing \
                             ({rendered}); dropping the stale path and re-resolving \
                             (attempt {attempt}/{attempts}, DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS)"
                        );
                        continue;
                    }
                    // The failure carries the D-Bus error name and
                    // Description (the CallFailure renders both); the
                    // Caller's retry policy governs any retry. A
                    // missing-object failure keeps its error CLASS
                    // (UnknownObject, with the full rendering as the
                    // message): the manager's terminal
                    // device-not-available classification matches the
                    // class, and flattening it into a plain Failed
                    // message would lose it.
                    tracing::warn!(
                        "[BT-DEVICE] Connection result: {mac} Connect failed: {rendered} \
                         (retry governed by the dispatch policy)"
                    );
                    let missing_object = self.settings.is_missing_object(&name, &message);
                    return Err(zbus::Error::FDO(Box::new(if missing_object {
                        zbus::fdo::Error::UnknownObject(rendered)
                    } else {
                        zbus::fdo::Error::Failed(rendered)
                    })));
                }
            }
        }
        unreachable!("the loop returns on its last attempt")
    }

    /// One Connect attempt: (the resolved object path used, the
    /// Bounded call's outcome). An unresolvable device surfaces as an
    /// Error against an empty path — the caller treats it as terminal
    /// (the Python's "no Device1 object" early return).
    fn connect_once(&self, mac: &str) -> (String, Result<(), crate::gatt::CallFailure>) {
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            return (
                String::new(),
                Err(crate::gatt::CallFailure::Zbus(zbus::Error::FDO(Box::new(
                    zbus::fdo::Error::UnknownObject(format!("no Device1 object for {mac}")),
                )))),
            );
        };
        tracing::info!("[BT-DEVICE] Connection dispatched: {mac} ({path})");
        let obj_path = match ObjectPath::try_from(path.clone()) {
            Ok(p) => p,
            Err(e) => {
                return (
                    path,
                    Err(crate::gatt::CallFailure::Zbus(zbus::Error::FDO(Box::new(
                        zbus::fdo::Error::Failed(format!("{e}")),
                    )))),
                )
            }
        };
        let proxy = match zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            obj_path,
            self.settings.device_iface.clone(),
        ) {
            Ok(p) => p,
            Err(e) => return (path, Err(crate::gatt::CallFailure::Zbus(e))),
        };
        // DBUS.CONNECT_TIMEOUT (30.0 default,): the
        // Native Connect reply deadline.
        let timeout = self.settings.connect_timeout_s;
        let result: Result<(), crate::gatt::CallFailure> =
            crate::gatt::GattClient::with_timeout(timeout, move || {
                proxy.call_method("Connect", &())?;
                Ok(())
            });
        if let Ok(()) = result {
            tracing::info!("[BT-DEVICE] Connection result: {mac} Connect succeeded");
        }
        (path, result)
    }

    /// `Disconnect` on the Device1 object.
    pub fn disconnect_device(&self, mac: &str) -> zbus::Result<()> {
        let Some(path) = self.resolver.resolve_device_path(mac) else {
            return Err(zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownObject(
                format!("no Device1 object for {mac}"),
            ))));
        };
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            self.settings.service_name.clone(),
            ObjectPath::try_from(path)?,
            self.settings.device_iface.clone(),
        )?;
        proxy.call_method("Disconnect", &())?;
        Ok(())
    }

    async fn handle_object_change(&self, path: &str) {
        // Re-enumerate on any object change under /org/bluez: the
        // Cheapest faithful mapping of InterfacesAdded.
        match self.resolver.managed_objects_async().await {
            Ok(objects) => self.absorb(&objects),
            Err(e) => tracing::warn!(
                "InterfacesAdded handling could not re-enumerate (path signal origin {path}): \
                 {e} — the new object is NOT classified"
            ),
        }
    }

    fn handle_removed(&self, path: &str) {
        // Find which tracked device lived at this path.
        let mac = {
            let devices = self.devices.lock().unwrap();
            devices
                .iter()
                .find(|(_, d)| d.path == path)
                .map(|(mac, _)| mac.clone())
        };
        if let Some(mac) = mac {
            self.devices.lock().unwrap().remove(&mac);
            self.reported_ready.lock().unwrap().remove(&mac);
            self.resolver.forget_device_path(&mac);
            tracing::info!("ASHA device removed: {mac}");
            self.emit(MonitorEvent::DeviceRemoved {
                mac,
                path: path.to_owned(),
            });
        }
    }

    async fn handle_device_property(&self, path: &str, changed: &HashMap<String, Value<'_>>) {
        // Only the properties the original monitor reacted to.
        let relevant = ["Connected", "ServicesResolved", "RSSI", "Paired"];
        if !changed.keys().any(|k| relevant.contains(&k.as_str())) {
            return;
        }
        match self.resolver.managed_objects_async().await {
            Ok(objects) => {
                // The property change is applied by re-reading the object
                // Set — the same convergence the Python monitor uses, and
                // Immune to partial-signal ambiguity.
                if let Some(props) = objects
                    .0
                    .get(path)
                    .and_then(|o| o.interfaces.get(self.settings.device_iface.as_str()))
                {
                    let mut device = BluezDevice::from_managed(path, props);
                    device.characteristics =
                        objects.characteristics_of(path, &self.settings.gatt_char_iface);
                    device.battery = objects.battery_of(path);
                    self.absorb_device(device);
                }
            }
            Err(e) => tracing::warn!(
                "PropertiesChanged handling could not re-enumerate {path}: {e} — the \
                 change is NOT applied"
            ),
        }
    }

    /// The currently tracked device snapshots (test/inspection).
    pub fn devices(&self) -> Vec<BluezDevice> {
        self.devices.lock().unwrap().values().cloned().collect()
    }

    /// Does the monitor currently track the device `device` names?
    ///
    /// The agent's pairing policy calls this with the BlueZ device
    /// Object path an authorization request carries (e.g.
    /// `/org/bluez/hci0/dev_5E_89_D9_55_E0_99`); a bare MAC is
    /// Accepted too. Matching is by the path's `dev_XX_..` suffix
    /// (the current address, RPA included) or by the tracked
    /// Snapshot's object path, case-insensitively — the map is keyed
    /// By MAC, and BlueZ reports addresses in uppercase while a
    /// Request path may carry any casing.
    pub fn knows_device(&self, device: &str) -> bool {
        let devices = self.devices.lock().unwrap();
        let mac = device
            .rsplit("dev_")
            .next()
            .map(|suffix| suffix.replace('_', ":"))
            .unwrap_or_else(|| device.to_string());
        devices.keys().any(|tracked| {
            tracked.eq_ignore_ascii_case(&mac) || tracked.eq_ignore_ascii_case(device)
        }) || devices.values().any(|tracked| tracked.path == device)
    }

    pub fn dbus_settings(&self) -> &DbusSettings {
        &self.settings
    }
}

/// The (error name, message) pair of a failed call for the
/// Missing/stale-object marker classification: the rendered failure
/// Embeds the D-Bus error name (zbus's Display), so the marker
/// Substring search over "name message" sees the full text.
fn call_failure_error_parts(failure: &crate::gatt::CallFailure) -> (String, String) {
    (failure.to_string(), String::new())
}
