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

use asha_core::poison::PoisonPolicy;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use futures_util::StreamExt;
use zbus::blocking::Connection as BlockingConnection;
use zbus::zvariant::{ObjectPath, Value};

use crate::adapter_power::{AdapterPower, AdapterPowerSnapshot, AdapterPowerState};
use crate::bluez::{BluezDevice, ManagedObjects};
use crate::connect_gate::ConnectGate;
use crate::pairing::{GateVerdict, PairBeforeConnectGate};
use crate::resolver::Resolver;
use crate::settings::DbusSettings;

mod absorb;
mod run;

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

/// Exact-MAC matching for configured device identities (the first-run
/// GUI saves Bluetooth addresses in the canonical device lists).
pub fn mac_matches(filters: &[String], mac: &str) -> bool {
    let mac = mac.trim();
    filters
        .iter()
        .any(|f| !f.is_empty() && mac.eq_ignore_ascii_case(f.trim()))
}

/// Whether a device matches the configured name/MAC candidate filters.
pub fn device_filter_matches(filters: &[String], alias: &str, mac: &str) -> bool {
    name_matches(filters, alias) || mac_matches(filters, mac)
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
    /// The authoritative adapter power state machine transitioned.
    AdapterPowerChanged {
        state: AdapterPowerState,
        powered: Option<bool>,
        power_state: Option<String>,
        available: bool,
        adapter_path: Option<String>,
        generation: u64,
    },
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
    /// Live candidate filters (configured names/MACs). Seeded from
    /// `MonitorSettings.name_filters`; setup can update them without
    /// restarting the monitor.
    live_name_filters: Mutex<Vec<String>>,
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
    /// The DEVICE-state wake latch (r15 / PHASE78 §3+§10): bumped by
    /// the live signal loop on every relevant Device1
    /// `PropertiesChanged` (Connected, ServicesResolved, RSSI,
    /// Paired) and by BlueZ restart re-enumeration. The connect
    /// re-check wait (`wait_until_connected`) and the GATT client's
    /// ServicesResolved wait sleep on it — one wake-up per relevant
    /// signal instead of a property re-read every 150 ms tick.
    device_watch: Arc<crate::gatt::DeviceWatch>,
    /// Authoritative adapter power state/generation shared with the
    /// manager, reconnect workers and connection gate.
    adapter_power: Arc<AdapterPower>,
    /// Per-device single-flight Connect coordinator.
    connect_gate: Arc<ConnectGate>,
    /// Whether any Adapter1 object has ever been observed by this
    /// monitor. Used only to preserve standalone monitor behavior on a
    /// bus that exports no adapter object at all; once an adapter has
    /// been seen its authoritative power state gates readiness.
    adapter_was_seen: std::sync::atomic::AtomicBool,
    /// Whether the initial authoritative adapter power observation has
    /// already been reported to consumers (the startup observation is
    /// reflected in queryable state and logs, not as a synthetic event).
    adapter_power_reported: std::sync::atomic::AtomicBool,
    /// Previous adapter power state for transition-side cache cleanup.
    last_adapter_power_state: Mutex<AdapterPowerState>,
    /// Previously tracked adapter path (preferred-adapter switches
    /// invalidate cached device paths and readiness state).
    last_adapter_path: Mutex<Option<String>>,
}

// r17: the two re-check windows (r16: 2.0 s / 6.0 s constants) moved
// into `DbusSettings` — `BTP.CONNECT_FAILURE_RECHECK_S` and
// `BTP.CONNECT_IN_PROGRESS_RECHECK_S`, the r16 values as the
// registered defaults; 0 disables the re-check (the reply is taken
// at face value).

impl Monitor {
    pub fn new(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        resolver: Arc<Resolver>,
        settings: DbusSettings,
        monitor_settings: MonitorSettings,
        pair_gate: Arc<PairBeforeConnectGate>,
    ) -> Arc<Self> {
        Self::with_device_watch(
            conn,
            async_conn,
            resolver,
            settings,
            monitor_settings,
            pair_gate,
            Arc::new(crate::gatt::DeviceWatch::new()),
        )
    }

    /// [`Self::new`] with an EXISTING device-state latch: the manager
    /// wires the monitor and the GATT client onto ONE watch so the
    /// GATT ServicesResolved wait and the monitor's connect re-check
    /// both wake from the SAME signal loop (r15 / PHASE78 §13:
    /// explicit lifecycle ownership — the monitor's loop is the only
    /// producer, every waiter is a consumer).
    pub fn with_device_watch(
        conn: BlockingConnection,
        async_conn: zbus::Connection,
        resolver: Arc<Resolver>,
        settings: DbusSettings,
        monitor_settings: MonitorSettings,
        pair_gate: Arc<PairBeforeConnectGate>,
        device_watch: Arc<crate::gatt::DeviceWatch>,
    ) -> Arc<Self> {
        let live_name_filters = Mutex::new(monitor_settings.name_filters.clone());
        let adapter_power = Arc::new(AdapterPower::new());
        let connect_gate = ConnectGate::new(
            conn.clone(),
            Arc::clone(&resolver),
            settings.clone(),
            Arc::clone(&adapter_power),
        );
        let monitor = Arc::new(Self {
            conn,
            adapter: Mutex::new(None),
            ready_tx: Mutex::new(None),
            async_conn,
            stop: Arc::new(tokio::sync::Notify::new()),
            resolver,
            settings,
            monitor_settings,
            live_name_filters,
            pair_gate,
            events: Mutex::new(None),
            devices: Mutex::new(HashMap::new()),
            reported_ready: Mutex::new(HashMap::new()),
            thread: Mutex::new(None),
            last_enumeration_error: Mutex::new(None),
            adapter_watch: Arc::new((std::sync::Mutex::new(0u64), std::sync::Condvar::new())),
            device_watch,
            adapter_power,
            connect_gate,
            adapter_was_seen: std::sync::atomic::AtomicBool::new(false),
            adapter_power_reported: std::sync::atomic::AtomicBool::new(false),
            last_adapter_power_state: Mutex::new(AdapterPowerState::Off),
            last_adapter_path: Mutex::new(None),
        });
        let weak = Arc::downgrade(&monitor);
        monitor.adapter_power.subscribe(move |snapshot| {
            if let Some(monitor) = weak.upgrade() {
                monitor.on_adapter_power_snapshot(snapshot);
            }
        });
        monitor
    }

    fn on_adapter_power_snapshot(&self, snapshot: &AdapterPowerSnapshot) {
        let path_changed = {
            let mut last = self.last_adapter_path.lock_recover();
            let changed = *last != snapshot.adapter_path;
            if changed {
                *last = snapshot.adapter_path.clone();
            }
            changed
        };
        let power_off_transition = {
            let mut last = self.last_adapter_power_state.lock_recover();
            let changed = last.is_ready() && !snapshot.state.is_ready();
            *last = snapshot.state;
            changed
        };
        if power_off_transition || path_changed {
            // Adapter power-off or preferred-adapter switch: drop cached
            // device/characteristic handles so a new generation
            // re-resolves fresh paths; devices from the old adapter path
            // are also pruned during the following object refresh.
            if path_changed {
                self.resolver
                    .set_preferred_adapter(snapshot.adapter_path.clone());
            }
            self.resolver.invalidate_all();
            self.reported_ready.lock_recover().clear();
            if path_changed {
                tracing::debug!(
                    "[BT-ADAPTER] tracked adapter path changed to {:?} state={} generation={}",
                    snapshot.adapter_path,
                    snapshot.state,
                    snapshot.generation
                );
            }
        }
        if !snapshot.state.is_ready() {
            // Reset readiness reporting so a device still present in
            // BlueZ's tree after power-on re-emits DeviceReady and the
            // normal readiness/sink recovery path runs.
            self.reported_ready.lock_recover().clear();
        }
        let first = !self
            .adapter_power_reported
            .swap(true, std::sync::atomic::Ordering::SeqCst);
        if first {
            // The initial observation is the baseline state, not a
            // transition; consumers query it directly at startup.
            return;
        }
        self.emit(MonitorEvent::AdapterPowerChanged {
            state: snapshot.state,
            powered: snapshot.powered,
            power_state: snapshot.power_state.clone(),
            available: snapshot.available,
            adapter_path: snapshot.adapter_path.clone(),
            generation: snapshot.generation,
        });
    }

    /// The shared authoritative adapter power coordinator.
    pub fn adapter_power(&self) -> Arc<AdapterPower> {
        Arc::clone(&self.adapter_power)
    }

    pub fn adapter_power_snapshot(&self) -> AdapterPowerSnapshot {
        self.adapter_power.snapshot()
    }

    pub fn adapter_state(&self) -> AdapterPowerState {
        self.adapter_power.state()
    }

    pub fn adapter_generation(&self) -> u64 {
        self.adapter_power.generation()
    }

    /// Re-read the managed device objects now without touching the
    /// adapter power state (used after power-on to re-run the normal
    /// readiness/sink recovery for devices still present in BlueZ).
    pub(crate) fn refresh_devices(&self) {
        match self.resolver.managed_objects() {
            Ok(objects) => self.absorb_devices_only(&objects),
            Err(e) => tracing::warn!("[BT-ADAPTER] device-tree refresh after power-on failed: {e}"),
        }
    }

    /// Read the authoritative adapter properties now (bounded by
    /// DBUS.ADAPTER_PROPERTY_TIMEOUT), update the shared state machine
    /// and return the resulting snapshot.
    pub fn refresh_adapter_power(&self, source: &'static str) -> AdapterPowerSnapshot {
        let tracked = self.adapter_path();
        if tracked.is_none()
            && self
                .adapter_was_seen
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            // The adapter object was removed; do not fall back to a
            // stale default-path probe. It returns only when an
            // Adapter1 InterfacesAdded event re-establishes it.
            return self
                .adapter_power
                .observe_properties(None, None, "adapter-absent")
                .new;
        }
        self.connect_gate.probe_adapter_power_now(source)
    }

    /// The shared device-state latch (the GATT client waits on the
    /// very same instance).
    pub fn device_watch(&self) -> &Arc<crate::gatt::DeviceWatch> {
        &self.device_watch
    }

    /// The live candidate filters (configured names/MACs).
    pub fn name_filters(&self) -> Vec<String> {
        self.live_name_filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replace the live candidate filters (first-run setup commit).
    pub fn set_name_filters(&self, filters: Vec<String>) {
        *self
            .live_name_filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filters;
    }

    /// Bump the device-state latch: called from the live signal loop
    /// on every event that can move a DEVICE (Connected,
    /// ServicesResolved, Paired, RSSI, a BlueZ restart
    /// re-enumeration).
    fn bump_device_watch(&self) {
        self.device_watch.bump();
    }

    pub fn set_event_callback(&self, f: impl Fn(MonitorEvent) + Send + Sync + 'static) {
        *self.events.lock_recover() = Some(Arc::new(f));
    }

    fn emit(&self, event: MonitorEvent) {
        let cb = self.events.lock_recover().clone();
        if let Some(cb) = cb {
            cb(event);
        }
    }

    /// Start the watch thread: initial enumeration + signal loop.
    pub fn start(self: &Arc<Self>) -> zbus::Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), zbus::Error>>();
        *self.ready_tx.lock_recover() = Some(tx);
        let this = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("asha-bluetooth-monitor".into())
            .spawn(move || {
                if let Err(e) = this.run() {
                    tracing::warn!("bluetooth monitor loop ended: {e}");
                    // Surface a startup failure to a start still
                    // Waiting on readiness (a late failure after
                    // Readiness is logged only, as before).
                    if let Some(tx) = this.ready_tx.lock_recover().take() {
                        let _ = tx.send(Err(e));
                    }
                }
            })?;
        *self.thread.lock_recover() = Some(handle);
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
        self.connect_gate.invalidate_all("monitor-stop");
        self.stop.notify_waiters();
        self.stop.notify_one();
        if let Some(t) = self.thread.lock_recover().take() {
            // DBUS.WORKER_JOIN_TIMEOUT (5.0): the D-Bus worker join
            // Budget — a wedged worker never blocks teardown forever;
            // The timeout is logged and the worker is leaked (owned
            // By its thread).
            let (tx, rx) = std::sync::mpsc::channel();
            // Named + failure-logged (Task 6): a join-race helper
            // failing to spawn would wedge teardown at the budget.
            let _join_race = asha_core::worker::spawn_worker_or_log(
                "asha-monitor-join-race",
                "report the monitor worker's exit within the join budget",
                move || {
                    let _ = t.join();
                    let _ = tx.send(());
                },
            );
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

    /// The last enumeration failure, if any (the manager's startup
    /// Diagnostics read this after `start`).
    pub fn last_enumeration_error(&self) -> Option<String> {
        self.last_enumeration_error.lock_recover().clone()
    }

    /// `Connect` on the Device1 object (used by auto-connect and by
    /// Explicit connection paths).
    /// A tracked device by MAC, if present.
    pub fn device(&self, mac: &str) -> Option<BluezDevice> {
        self.devices.lock_recover().get(mac).cloned()
    }

    /// The adapter object path most recently observed, if any.
    pub fn adapter_path(&self) -> Option<String> {
        self.adapter.lock_recover().clone()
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
        let _ = self.refresh_adapter_power("set-adapter-powered");
        Ok(())
    }

    ///: bump (and notify) the adapter-state wake latch. Called
    /// From the signal loop on every event that can move the adapter
    /// Toward powered/ready.
    fn bump_adapter_watch(&self) {
        let (m, c) = &*self.adapter_watch;
        let mut guard = m.lock_recover();
        *guard += 1;
        drop(guard);
        c.notify_all();
    }

    /// Bounded wait on the adapter-state latch: returns when the
    /// Signal loop bumped it or `bound` elapsed.
    fn wait_adapter_watch(&self, bound: std::time::Duration) {
        let (m, c) = &*self.adapter_watch;
        let mut guard = m.lock_recover();
        if *guard == 0 {
            let (g, _timed_out) = c
                .wait_timeout(guard, bound)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
                tracing::debug!("[BT-STARTUP] Adapter power preflight for {path}");
            }
            match crate::discovery::adapter_properties_with_settings(
                &self.conn,
                &path,
                &self.settings,
            ) {
                Ok(props) => {
                    let _ = self.adapter_power.observe_properties(
                        Some(path.clone()),
                        Some(&props),
                        "startup-preflight",
                    );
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
                        tracing::debug!(
                            "[BT-STARTUP] Adapter power state: Powered={} PowerState={}",
                            powered,
                            power_state
                        );
                        last_state = Some(state.clone());
                    }
                    if crate::discovery::adapter_ready(&props) {
                        tracing::debug!(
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
                        tracing::debug!(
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
                    let _ = self.adapter_power.observe_properties(
                        Some(path.clone()),
                        None,
                        "startup-preflight-unreadable",
                    );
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

    /// The original, flattened form (a `zbus` error). A vanished object
    /// keeps its `UnknownObject` class (the manager's terminal
    /// not-available classification matches it).
    pub fn connect_device(&self, mac: &str) -> zbus::Result<()> {
        self.connect_device_classified(mac).map_err(|f| {
            zbus::Error::FDO(Box::new(
                if f.kind == crate::connect_failure::ConnectFailureKind::Vanished {
                    zbus::fdo::Error::UnknownObject(f.detail)
                } else {
                    zbus::fdo::Error::Failed(f.detail)
                },
            ))
        })
    }

    /// Whether the adapter is `Powered` (read-only: never switches it on —
    /// an adapter the user turned off must stay off). `None` = unreadable.
    /// The read also updates the shared authoritative power state.
    pub fn adapter_powered(&self) -> Option<bool> {
        self.refresh_adapter_power("adapter-powered-read").powered
    }

    /// Wait until the adapter is READY, up to `timeout_s`, WITHOUT
    /// forcing it on. Event-driven: the shared adapter power condvar wakes
    /// on every transition, with `DBUS.WAIT_SAFETY_SLICE_S` as the
    /// missed-signal safety slice that re-reads authoritative state.
    /// `stop` is polled each wake (shutdown / cancel). True when READY.
    pub fn wait_adapter_powered(&self, timeout_s: f64, stop: &dyn Fn() -> bool) -> bool {
        let unbounded = timeout_s <= 0.0;
        let deadline = if unbounded {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout_s.max(0.0)))
        };
        let slice_s = self.settings.wait_safety_slice_s.max(0.0);
        loop {
            if stop() {
                return false;
            }
            let snapshot = self.refresh_adapter_power("wait-adapter");
            if snapshot.state == AdapterPowerState::Ready {
                return true;
            }
            let now = std::time::Instant::now();
            let mut remaining_s = 0.0;
            if let Some(d) = deadline {
                if now >= d {
                    return false;
                }
                remaining_s = d.saturating_duration_since(now).as_secs_f64();
            }
            let bound = if slice_s > 0.0 {
                if deadline.is_some() {
                    slice_s.min(remaining_s)
                } else {
                    slice_s
                }
            } else if deadline.is_some() {
                remaining_s
            } else {
                // Unbounded, pure event-driven: condvar wait wakes on the
                // next transition or explicit cancellation notify.
                0.0
            };
            if self.adapter_power.wait_until_ready(bound, 0.0, stop) {
                return true;
            }
            if deadline.is_none() && slice_s == 0.0 && stop() {
                return false;
            }
        }
    }

    /// `connect_device` with the failure's TYPED reason (the retry
    /// policies of the initial connect and the reconnect worker act on
    /// it). Delegates to the single-flight, generation-guarded Connect
    /// coordinator: no `Connect` while the adapter is not READY, at most
    /// one outstanding operation per device, timeout/InProgress outcomes
    /// reconciled against BlueZ state.
    pub fn connect_device_classified(
        &self,
        mac: &str,
    ) -> Result<(), crate::connect_failure::ConnectFailure> {
        self.connect_gate.connect(mac)
    }

    /// Cancellable form for reconnect workers: cancellation wakes the
    /// local waiter without discarding the slot's single-flight guard
    /// (no second Connect is dispatched while the outstanding operation
    /// may still be executing).
    pub fn connect_device_classified_cancellable(
        &self,
        mac: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), crate::connect_failure::ConnectFailure> {
        self.connect_gate.connect_cancellable(mac, cancelled)
    }

    /// Release every waiter parked on a pending/unresolved Connect at
    /// shutdown; late background completions are rejected as stale.
    pub fn cancel_pending_connects(&self, reason: &'static str) {
        self.connect_gate.invalidate_all(reason);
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
            let devices = self.devices.lock_recover();
            devices
                .iter()
                .find(|(_, d)| d.path == path)
                .map(|(mac, _)| mac.clone())
        };
        if let Some(mac) = mac {
            self.devices.lock_recover().remove(&mac);
            self.reported_ready.lock_recover().remove(&mac);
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
        // r15 / PHASE78 §3: a relevant device property moved — wake
        // every ServicesResolved / Connected waiter at once (the
        // authoritative re-read happens on the waiter's thread; this
        // only latches the wake-up).
        self.bump_device_watch();
        self.connect_gate.notify_device_event();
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
        self.devices.lock_recover().values().cloned().collect()
    }

    /// Does the monitor currently track the device `device` names?
    ///
    /// The agent's pairing policy calls this with the BlueZ device
    /// Object path an authorization request carries (e.g.
    /// `/org/bluez/hci0/dev_4A_BB_CC_DD_EE_03`); a bare MAC is
    /// Accepted too. Matching is by the path's `dev_XX_..` suffix
    /// (the current address, RPA included) or by the tracked
    /// Snapshot's object path, case-insensitively — the map is keyed
    /// By MAC, and BlueZ reports addresses in uppercase while a
    /// Request path may carry any casing.
    pub fn knows_device(&self, device: &str) -> bool {
        let devices = self.devices.lock_recover();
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
