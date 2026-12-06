// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Bluetooth manager (`manager.rs`): the authoritative owner of
//! The Bluetooth runtime lifecycle, ported from the Python manager's
//! `bluetooth/` package orchestration (controller/discovery/reconnect/
//! Lifecycle) and the native sink's startup wiring (`GattProfile` +
//! `BluetoothMonitor` + agent + advertisement).
//!
//! One manager owns, on ONE bus connection:
//! * the device monitor (enumeration, device lifecycle, restart
//!   detection, adapter lifecycle);
//! * the discovery session (BlueZ's one-session-per-client rule
//!   enforced by the session machine — no duplicate discovery);
//! * the pair-before-connect gate (fail-closed on unknown state —
//!   never weakened, every Connect dispatch passes through it);
//! * the reconnect workers (one live worker per MAC; a new start
//!   supersedes, stale successes are suppressed);
//! * the BlueZ registrations (agent, advertisement, GattProfile,
//!   advertisement monitor) with re-registration after a BlueZ
//!   restart — the application does NOT need to restart;
//! * the scanner poll (`SCAN.POLL_INTERVAL`, default 2.0 s): drives
//!   the discovery session toward ownership when the adapter is
//!   ready and re-acquires after in-progress failures.
//!
//! Shutdown cancels every worker: discovery released, reconnect
//! Workers joined, registrations unregistered, monitor stopped, poll
//! And event threads joined. All D-Bus work from the manager's own
//! Threads happens on blocking connections OUTSIDE the async signal
//! Loop — the async runtime is never blocked.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::adv_monitor::{
    AdvertisementMonitor, AdvertisementMonitorRegistration, MonitorNotification,
    ADVERTISEMENT_MONITOR_PATH,
};
use crate::advertise::{AdvertisementProfile, AdvertisementRegistration};
use crate::agent::{Agent, AgentRegistration};
use crate::bluez::BluezDevice;
use crate::discovery::{AdapterDiscovery, DiscoverySession};
use crate::gatt::GattClient;
use crate::gatt_profile::GattProfileRegistration;
use crate::monitor::{Monitor, MonitorEvent, MonitorSettings};
use crate::pairing::PairBeforeConnectGate;
use crate::reconnect::{ReconnectBackoff, ReconnectTransport, SecondaryReconnectionManager};
use crate::resolver::Resolver;
use crate::settings::{DbusSettings, PairGateSettings};

/// Events the manager publishes to its consumer (the sink wiring or
/// The FFI layer). Delivered on the manager's event thread — never on
/// The D-Bus runtime — and only while the manager is running.
#[derive(Debug, Clone)]
pub enum ManagerEvent {
    /// A connection-candidate device appeared (alias, MAC and the
    /// Connection state at sighting time — the Python scanner's
    /// Dispatch used exactly this to skip already-connected devices).
    /// `rssi` is the last RSSI BlueZ reported (0 = not observed); the
    /// event re-fires on every device property change, so RSSI and
    /// battery refresh with it. `battery` is the Battery1 percentage
    /// when the device exposes it.
    DeviceAdded {
        mac: String,
        alias: String,
        connected: bool,
        rssi: i16,
        battery: Option<u8>,
        /// The parsed ASHA advertisement when the device broadcast
        /// one (R2): HiSyncId prefix + side + binaural. Stage C's
        /// known-aid recognition keys on it. None = no ASHA service
        /// data in the advertisement.
        advert: Option<crate::asha_advert::AshaAdvert>,
    },
    /// The device is connected, resolved and ASHA-ready.
    DeviceReady {
        mac: String,
        path: String,
    },
    /// The device disconnected.
    DeviceDisconnected {
        mac: String,
    },
    /// The device object went away (forget everything cached).
    DeviceRemoved {
        mac: String,
    },
    /// A secondary reconnection worker completed (generation-current).
    Reconnected {
        mac: String,
    },
    /// BlueZ restarted: caches were invalidated and everything
    /// Re-registered.
    BluezRestarted {
        epoch: u64,
    },
    /// The adapter appeared (initial or after removal).
    AdapterAdded {
        path: String,
    },
    /// The adapter went away.
    AdapterRemoved {
        path: String,
    },
    /// An advertisement-monitor notification (RSSI-gated discovery).
    AdvertisementDeviceFound {
        path: String,
    },
    AdvertisementDeviceLost {
        path: String,
    },
}

type EventCallback = Arc<dyn Fn(&ManagerEvent) + Send + Sync>;

/// The agent options (`DBUS.AGENT_*`).
#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub path: &'static str,
    pub capability: &'static str,
    pub request_default: bool,
    pub enabled: bool,
    /// `DBUS.AGENT_AUTO_AUTHORIZE` (default true, the fix):
    /// Install the tracked-device pairing policy so BlueZ's Just
    /// Works confirmation for a device this manager tracks is
    /// APPROVED instead of canceled. False restores the original
    /// Fail-closed posture (every decision cancels).
    pub auto_authorize: bool,
}

impl Default for AgentOptions {
    fn default() -> Self {
        Self {
            path: crate::agent::AGENT_PATH,
            capability: crate::agent::AGENT_CAPABILITY,
            request_default: false,
            enabled: true,
            auto_authorize: true,
        }
    }
}

/// The advertisement-monitor options (`Config::RssiPaired` /
/// `Config::RssiUnpaired` in the sink).
#[derive(Debug, Clone)]
pub struct AdvertisementMonitorOptions {
    pub rssi_low: i16,
    pub rssi_high: i16,
    pub enabled: bool,
}

impl Default for AdvertisementMonitorOptions {
    fn default() -> Self {
        Self {
            rssi_low: -80,
            rssi_high: -60,
            enabled: true,
        }
    }
}

/// Everything the manager needs, with the registry defaults.
#[derive(Debug, Clone)]
pub struct ManagerSettings {
    pub dbus: DbusSettings,
    pub pair_gate: PairGateSettings,
    pub monitor: MonitorSettings,
    pub backoff: ReconnectBackoff,
    /// `DBUS.DISCOVERY_IN_PROGRESS_ERRORS`.
    pub in_progress_markers: Vec<String>,
    /// `SCAN.RECONCILE_INTERVAL` (seconds): the scanner's slow
    /// Periodic reconciliation cadence — the missed-signal safety
    /// Net, NOT the driver . The loop itself sleeps on a
    /// Condvar; adapter property changes, adapter add/remove, BlueZ
    /// Restarts and discovery requests wake it immediately, and a
    /// Bounded backoff paces failed discovery retries. The legacy
    /// `SCAN.POLL_INTERVAL` spelling stays a file-compat alias.
    pub scan_reconcile_interval_s: f64,
    /// Own the discovery session when the manager starts.
    pub autostart_discovery: bool,
    /// The D-Bus address to connect to. When `None`, `system_bus`
    /// Selects the target: the system bus (the application's BlueZ
    /// Runtime, honoring `DBUS_SYSTEM_BUS_ADDRESS`) or the session
    /// Bus. Tests inject a private bus address directly.
    pub bus_address: Option<String>,
    /// With no explicit address: use the system bus (the app's
    /// `dbus.SystemBus`) rather than the session bus.
    pub system_bus: bool,
    pub agent: AgentOptions,
    pub advertisement: Option<AdvertisementProfile>,
    pub advertisement_monitor: AdvertisementMonitorOptions,
    pub gatt_profile: bool,
    /// `BTP.DEVICE_NOT_AVAILABLE_MARKER` (default "not available"):
    /// The text the original connector matched in the connect output
    /// To classify a terminally missing device.
    pub device_not_available_marker: String,
    /// `APP.ENABLE_BLUETOOTH`: the Python startup preflight's power
    /// Half — before discovery starts, drive the adapter to
    /// `Powered=true`/`PowerState=on` with a bounded wait and at most
    /// One Set (`startup.py::wait_until_ready`). Disabled by default,
    /// Exactly like the registry default.
    pub adapter_power: AdapterPowerSettings,
}

/// `APP.ENABLE_BLUETOOTH` + the `DBUS.STARTUP_*` budget the Python
/// Preflight consumed.
#[derive(Debug, Clone)]
pub struct AdapterPowerSettings {
    /// Whether the preflight runs at all (`APP.ENABLE_BLUETOOTH`).
    pub enabled: bool,
    /// `DBUS.STARTUP_TIMEOUT` (the bounded preflight budget — the
    /// Event-wait deadline; retired the poll interval).
    pub timeout_s: f64,
}

impl Default for AdapterPowerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_s: 20.0,
        }
    }
}

impl Default for ManagerSettings {
    fn default() -> Self {
        Self {
            dbus: DbusSettings::default(),
            pair_gate: PairGateSettings::default(),
            monitor: MonitorSettings::default(),
            backoff: ReconnectBackoff::default(),
            in_progress_markers: vec!["org.bluez.Error.InProgress".to_owned()],
            scan_reconcile_interval_s: 30.0,
            autostart_discovery: true,
            bus_address: None,
            system_bus: false,
            agent: AgentOptions::default(),
            advertisement: None,
            device_not_available_marker: "not available".to_owned(),
            advertisement_monitor: AdvertisementMonitorOptions::default(),
            gatt_profile: true,
            adapter_power: AdapterPowerSettings::default(),
        }
    }
}

/// The reconnect transport over the manager's own monitor: a connect
/// Is a real Device1.Connect; presence is the monitor's device map.
struct ManagerReconnectTransport {
    monitor: Arc<Monitor>,
}

impl ReconnectTransport for ManagerReconnectTransport {
    fn try_connect(&self, mac: &str) -> bool {
        self.monitor.connect_device(mac).is_ok()
    }

    fn device_present(&self, mac: &str) -> bool {
        self.monitor.device(mac).is_some()
    }
}

enum ManagerMsg {
    Monitor(MonitorEvent),
    AdvMonitor(MonitorNotification),
    Wake,
}

pub struct BluetoothManager {
    settings: ManagerSettings,
    #[allow(dead_code)]
    runtime: tokio::runtime::Runtime,
    resolver: Arc<Resolver>,
    gatt: Arc<GattClient>,
    monitor: Arc<Monitor>,
    pair_gate: Arc<PairBeforeConnectGate>,
    discovery: Arc<DiscoverySession>,
    reconnect: Arc<SecondaryReconnectionManager>,
    agent: Option<Arc<AgentRegistration>>,
    advertisement: Option<Arc<AdvertisementRegistration>>,
    gatt_profile: Option<Arc<GattProfileRegistration>>,
    adv_monitor: Option<Arc<AdvertisementMonitorRegistration>>,
    running: AtomicBool,
    shutdown_done: AtomicBool,
    wanted_discovery: AtomicBool,
    /// Connector.py:196's `_terminal_not_available`: MACs whose last
    /// Connect attempt ended terminally (BlueZ reports the device
    /// Object missing — it no longer exports the Device1 object).
    /// One classification per attempt; consumed at the failure
    /// Decision point (`take_terminal_not_available`).
    terminal_not_available: Mutex<std::collections::HashSet<String>>,
    tx: Sender<ManagerMsg>,
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    events: Mutex<Option<EventCallback>>,
    ///: the scanner reconcile loop's wake latch — a generation
    /// Counter bumped (and notified) wherever a state change makes
    /// `discovery.ensure` meaningful again: adapter property
    /// Changes, adapter add/remove, BlueZ restart, a discovery
    /// Request, shutdown. The loop sleeps on the condvar; nobody
    /// Wakes it at the reconcile cadence.
    scan_wake: Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
}

/// Where the always-served anchor interface lives (see `start`).
const OBJECT_SERVER_ANCHOR_PATH: &str = "/org/asha_manager";

impl BluetoothManager {
    /// Build and start the authoritative Bluetooth runtime on one
    /// Connection. Registrations that fail are logged and skipped
    /// (the manager stays up, matching the Python manager's
    /// Resilience); a total connection failure is an error.
    pub fn start(settings: ManagerSettings) -> zbus::Result<Arc<Self>> {
        tracing::info!("[BT-STARTUP] Initializing Bluetooth manager");
        let (tx, rx) = std::sync::mpsc::channel::<ManagerMsg>();

        // One connection, owned by one runtime kept alive by the
        // Manager for its whole life. No other component builds its
        // Own connection.
        // A multi-thread runtime (one worker): the connection's
        // Executor tasks must keep running between blocking calls —
        // A current-thread runtime would park after block_on returns
        // And starve the socket reader.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| zbus::Error::Failure(format!("manager runtime: {e}")))?;
        let async_conn = {
            tracing::info!(
                "[BT-STARTUP] Connecting to {} D-Bus",
                if settings.bus_address.is_some() {
                    "the configured"
                } else if settings.system_bus {
                    "the system"
                } else {
                    "the session"
                }
            );
            let builder = match settings.bus_address.as_deref() {
                Some(addr) => zbus::connection::Builder::address(addr)?,
                None if settings.system_bus => zbus::connection::Builder::system()?,
                None => zbus::connection::Builder::session()?,
            };
            // Serving at least one interface at build time makes zbus
            // Start the object-server dispatch task AND wait until it
            // Has subscribed to incoming method calls, before the
            // Socket reader runs. Without it the task starts lazily on
            // The first `object_server.at(..)`, and a call BlueZ
            // Makes straight after a registration (Agent1 probes,
            // GetManagedObjects on the GATT application) can be
            // Broadcast before the task subscribes and is then lost —
            // The registering call never returns. A standard
            // ObjectManager at our own root is the harmless anchor.
            let builder = builder.serve_at(OBJECT_SERVER_ANCHOR_PATH, zbus::fdo::ObjectManager)?;
            let built = runtime.block_on(builder.build())?;
            tracing::info!("[BT-STARTUP] D-Bus connection established");
            built
        };
        let blocking = zbus::blocking::Connection::from(async_conn.clone());

        let resolver = Resolver::new(blocking.clone(), async_conn.clone(), settings.dbus.clone());
        let gatt = GattClient::new(
            blocking.clone(),
            async_conn.clone(),
            Arc::clone(&resolver),
            settings.dbus.clone(),
        );
        let pair_gate = PairBeforeConnectGate::new(
            settings.pair_gate.clone(),
            &settings.dbus,
            blocking.clone(),
            Arc::clone(&resolver),
        );
        let discovery = DiscoverySession::new(
            Arc::new(AdapterDiscovery::with_settings(
                blocking.clone(),
                settings.dbus.clone(),
            )),
            settings.in_progress_markers.clone(),
        );
        let monitor = Monitor::new(
            blocking.clone(),
            async_conn.clone(),
            Arc::clone(&resolver),
            settings.dbus.clone(),
            settings.monitor.clone(),
            Arc::clone(&pair_gate),
        );
        let reconnect = SecondaryReconnectionManager::new(
            Arc::new(ManagerReconnectTransport {
                monitor: Arc::clone(&monitor),
            }),
            Arc::clone(&pair_gate),
            settings.backoff.clone(),
        );

        // The monitor's events feed the manager's event thread.
        {
            let tx = tx.clone();
            monitor.set_event_callback(move |e| {
                let _ = tx.send(ManagerMsg::Monitor(e));
            });
        }

        // The registrations (built BEFORE the manager struct so the
        // Struct is created fully initialized; each failure is logged
        // And skipped).
        let mut agent = None;
        if settings.agent.enabled {
            tracing::info!(
                "[DBUS-AGENT] Agent registration started (path={}, capability={})",
                settings.agent.path,
                settings.agent.capability
            );
            // The pairing policy : with auto-authorize on
            // (the default) the agent APPROVES the Just Works
            // Confirmation for devices the monitor tracks — a
            // Headless manager canceling its own aid's pairing is
            // What wedged the 0x48-era links — and refuses everyone
            // Else. With it off, no policy is installed: the
            // Original's every-request-cancels posture.
            let policy: Option<Arc<dyn crate::agent::AgentPolicy>> =
                if settings.agent.auto_authorize {
                    let monitor = Arc::clone(&monitor);
                    Some(Arc::new(
                        crate::agent::TrackedDeviceAuthorizationPolicy::new(Arc::new(
                            move |device: &str| monitor.knows_device(device),
                        )),
                    ))
                } else {
                    None
                };
            let (agent_obj, _released) = Agent::new(policy);
            match AgentRegistration::register_with_timeout(crate::agent::AgentSetup {
                conn: blocking.clone(),
                async_conn: async_conn.clone(),
                agent: agent_obj,
                path: settings.agent.path,
                capability: settings.agent.capability,
                request_default: settings.agent.request_default,
                wire_timeout_s: settings.dbus.agent_wire_timeout_s,
                settings: settings.dbus.clone(),
            }) {
                Ok(reg) => {
                    tracing::info!("[DBUS-AGENT] Agent registration successful");
                    agent = Some(reg)
                }
                Err(e) => tracing::warn!(
                    "[DBUS-AGENT] Agent registration failed (operation=RegisterAgent, error={e}); \
                     pairing will fall back to the BlueZ default agent"
                ),
            }
        }
        let mut advertisement = None;
        if let Some(profile) = settings.advertisement.clone() {
            match AdvertisementRegistration::register_with_settings(
                blocking.clone(),
                async_conn.clone(),
                profile,
                0,
                settings.dbus.clone(),
            ) {
                Ok(reg) => advertisement = Some(reg),
                Err(e) => tracing::warn!("[MANAGER] advertisement registration failed: {e}"),
            }
        }
        let mut gatt_profile = None;
        if settings.gatt_profile {
            match GattProfileRegistration::register_with_settings(
                blocking.clone(),
                async_conn.clone(),
                settings.dbus.clone(),
            ) {
                Ok(reg) => gatt_profile = Some(reg),
                Err(e) => tracing::warn!("[MANAGER] GattProfile registration failed: {e}"),
            }
        }
        let mut adv_monitor = None;
        if settings.advertisement_monitor.enabled {
            let monitor_obj = AdvertisementMonitor::new(
                settings.advertisement_monitor.rssi_low,
                settings.advertisement_monitor.rssi_high,
                Vec::new(),
            );
            {
                let tx = tx.clone();
                monitor_obj.set_notification_callback(move |n| {
                    // The advertisement monitor's found/lost
                    // Notifications are forwarded; Release/Activate are
                    // Internal lifecycle markers.
                    match n {
                        MonitorNotification::DeviceFound { path } => {
                            let _ =
                                tx.send(ManagerMsg::AdvMonitor(MonitorNotification::DeviceFound {
                                    path,
                                }));
                        }
                        MonitorNotification::DeviceLost { path } => {
                            let _ =
                                tx.send(ManagerMsg::AdvMonitor(MonitorNotification::DeviceLost {
                                    path,
                                }));
                        }
                        _ => {}
                    }
                });
            }
            match AdvertisementMonitorRegistration::register(
                blocking.clone(),
                async_conn.clone(),
                monitor_obj,
                ADVERTISEMENT_MONITOR_PATH,
                settings.advertisement_monitor.rssi_low,
                settings.advertisement_monitor.rssi_high,
                settings.dbus.clone(),
            ) {
                Ok(reg) => adv_monitor = Some(reg),
                Err(e) => {
                    // Stock bluetoothd ships AdvertisementMonitorManager1
                    // Only with --experimental; without it the call
                    // Answers UnknownMethod — a benign environment
                    // Condition (the monitor is an optimization the
                    // Sink can live without), not a manager fault.
                    match crate::adv_monitor::classify_registration_failure(&e) {
                        crate::adv_monitor::RegistrationFailure::InterfaceUnavailable => {
                            tracing::info!(
                                "[MANAGER] advertisement monitor not available on this BlueZ \
                                 (the AdvertisementMonitorManager1 API needs bluetoothd \
                                 --experimental); continuing without it — RSSI found/lost \
                                 gating is off, discovery and connections are unaffected"
                            )
                        }
                        crate::adv_monitor::RegistrationFailure::Other => {
                            tracing::warn!(
                                "[MANAGER] advertisement monitor registration failed: {e}"
                            )
                        }
                    }
                }
            }
        }

        let manager = Arc::new(Self {
            settings: settings.clone(),
            runtime,
            resolver,
            gatt,
            monitor,
            pair_gate,
            discovery,
            reconnect,
            agent,
            advertisement,
            gatt_profile,
            adv_monitor,
            running: AtomicBool::new(true),
            terminal_not_available: Mutex::new(std::collections::HashSet::new()),
            shutdown_done: AtomicBool::new(false),
            wanted_discovery: AtomicBool::new(settings.autostart_discovery),
            tx: tx.clone(),
            workers: Mutex::new(Vec::new()),
            events: Mutex::new(None),
            scan_wake: Arc::new((std::sync::Mutex::new(0u64), std::sync::Condvar::new())),
        });

        // Reconnect completions -> the consumer. The worker-side
        // Generation guard already ran, so a completion published here
        // Is the current generation's. A WEAK reference: a strong one
        // Would form a cycle (manager -> reconnect -> closure ->
        // Manager) and leak the whole manager graph on free.
        {
            let emitter = Arc::downgrade(&manager);
            manager.reconnect.set_reconnected_callback(move |mac| {
                if let Some(m) = emitter.upgrade() {
                    m.emit(&ManagerEvent::Reconnected {
                        mac: mac.to_owned(),
                    });
                }
            });
        }

        // The event thread: reacts to monitor events with D-Bus work
        // (re-registration) and forwards everything to the consumer.
        // Runs OUTSIDE the async runtime.
        {
            let manager2 = Arc::clone(&manager);
            let handle = std::thread::Builder::new()
                .name("asha-manager-events".into())
                .spawn(move || manager2.event_loop(rx))
                .expect("manager event thread");
            manager.workers.lock().unwrap().push(handle);
        }

        // The scanner poll thread (`SCAN.POLL_INTERVAL`).
        {
            let manager2 = Arc::clone(&manager);
            let handle = std::thread::Builder::new()
                .name("asha-manager-poll".into())
                .spawn(move || manager2.poll_loop())
                .expect("manager poll thread");
            manager.workers.lock().unwrap().push(handle);
        }

        // Start the monitor LAST: its events flow into the running
        // Manager, and its initial enumeration publishes the current
        // Device set.
        manager.monitor.start()?;
        if let Some(err) = manager.monitor.last_enumeration_error() {
            // A BLIND monitor looks exactly like "no devices nearby"
            // Otherwise — this is the loud startup diagnostic for the
            // Daemon-layout mismatch class of failures.
            tracing::warn!(
                "[BT-STARTUP] BlueZ service present but ObjectManager enumeration FAILED \
                 (tried \"/\" and \"/org/bluez\"): {err}; the manager currently sees NO \
                 devices — it will retry on the next InterfacesAdded/PropertiesChanged \
                 signal, but if nothing appears, check where bluetoothd serves its \
                 ObjectManager"
            );
        } else {
            tracing::info!("[BT-STARTUP] BlueZ service available (ObjectManager enumerated)");
        }

        // The Python `enable_bluetooth` preflight: BEFORE discovery
        // Starts, drive the adapter to Powered=true/PowerState=on.
        //: the wait is EVENT-driven — Adapter1
        // PropertiesChanged signals (plus name-owner and adapter
        // Add/remove events) wake the bounded wait; a slow safety
        // Re-read guards against a missed signal. The deadline is
        // `DBUS.STARTUP_TIMEOUT`; at most one Set is still issued. A
        // Failure is fatal exactly like the Python startup error —
        // Discovery and connection dispatch have NOT been started in
        // That case.
        if manager.settings.adapter_power.enabled {
            manager
                .monitor
                .ensure_adapter_powered(manager.settings.adapter_power.timeout_s)
                .map_err(|e| {
                    tracing::error!("[BT-STARTUP] Adapter power preflight failed: {e}");
                    e
                })?;
        }

        // Initial discovery acquisition (if wanted). request (not
        // Plain ensure) — it also sets the session's `wanted`, which
        // The poller's ensure ticks then honor; a ready adapter is
        // Owned before start returns.
        if manager.wanted_discovery.load(Ordering::Relaxed) {
            tracing::info!("[BT-DISCOVERY] Discovery initialization (autostart)");
            let _ = manager.discovery.request();
        }
        tracing::info!(
            "[MANAGER] started (discovery wanted: {})",
            manager.wanted_discovery.load(Ordering::Relaxed)
        );
        Ok(manager)
    }

    /// The consumer callback for manager events. A FIRST-TIME
    /// Subscriber additionally receives the CURRENT device state
    /// (DeviceAdded/DeviceReady for every tracked ASHA device): the
    /// Monitor's initial enumeration happens during `start`, before
    /// Any consumer can subscribe, and those events must not be lost
    /// (a BlueZ restart is detected live by then, but devices already
    /// Present at startup are part of the state a new subscriber
    /// Needs). Re-registrations are NOT replayed.
    pub fn set_event_callback(&self, f: impl Fn(&ManagerEvent) + Send + Sync + 'static) {
        let was_first;
        {
            let mut slot = self.events.lock().unwrap();
            was_first = slot.is_none();
            *slot = Some(Arc::new(f));
        }
        if was_first {
            for device in self.monitor.devices() {
                // The same candidate filter as the monitor's live
                // path: ASHA-verified OR a configured-name match OR an
                // ASHA advertisement (R2 — the advert route must hold
                // here too, or a first subscriber would never learn of
                // an advert-only device discovered during start).
                if !device.is_asha()
                    && !device.asha_advert.is_some()
                    && !crate::monitor::name_matches(
                        &self.settings.monitor.name_filters,
                        &device.alias,
                    )
                {
                    continue;
                }
                let mac = device.mac.clone();
                self.emit(&ManagerEvent::DeviceAdded {
                    alias: device.alias.clone(),
                    mac: mac.clone(),
                    connected: device.connected,
                    rssi: device.rssi,
                    battery: device.battery,
                    advert: device.asha_advert,
                });
                if device.connected && device.services_resolved && device.is_asha() {
                    self.emit(&ManagerEvent::DeviceReady {
                        path: device.path.clone(),
                        mac,
                    });
                }
            }
        }
    }

    fn emit(&self, event: &ManagerEvent) {
        let cb = self.events.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(event);
        }
    }

    /// The event loop: the only place that reacts to monitor events
    /// With D-Bus work (re-registration). All calls are blocking
    /// Calls from this thread, never from the async signal loop.
    fn event_loop(&self, rx: Receiver<ManagerMsg>) {
        while let Ok(msg) = rx.recv() {
            if !self.running.load(Ordering::Relaxed) {
                break;
            }
            match msg {
                ManagerMsg::Monitor(MonitorEvent::BluezRestarted { epoch, back }) => {
                    // The daemon-side registrations died with the old
                    // Daemon. Only the "owner appeared" half carries a
                    // Live daemon to re-register into; the vanish half
                    // Just invalidates. Both reacquire discovery if
                    // Still wanted (the session machine re-checks the
                    // Adapter itself).
                    if back {
                        if let Some(reg) = &self.agent {
                            if let Err(e) = reg.re_register() {
                                tracing::warn!("[MANAGER] agent re-registration failed: {e}");
                            }
                        }
                        if let Some(reg) = &self.advertisement {
                            if let Err(e) = reg.re_register() {
                                tracing::warn!(
                                    "[MANAGER] advertisement re-registration failed: {e}"
                                );
                            }
                        }
                        if let Some(reg) = &self.gatt_profile {
                            if let Err(e) = reg.re_register() {
                                tracing::warn!("[MANAGER] GattProfile re-registration failed: {e}");
                            }
                        }
                        if let Some(reg) = &self.adv_monitor {
                            if let Err(e) = reg.re_register() {
                                tracing::warn!(
                                    "[MANAGER] advertisement monitor re-registration failed: {e}"
                                );
                            }
                        }
                    }
                    self.discovery.invalidate(false);
                    if self.wanted_discovery.load(Ordering::Relaxed) {
                        let _ = self.discovery.ensure();
                    }
                    self.wake_scanner();
                    self.emit(&ManagerEvent::BluezRestarted { epoch });
                }
                ManagerMsg::Monitor(MonitorEvent::AdapterRemoved { path }) => {
                    // The adapter is gone: drop discovery ownership
                    // (keep the pending release) and let the poller
                    // Reacquire when it returns.
                    self.discovery.invalidate(true);
                    self.wake_scanner();
                    self.emit(&ManagerEvent::AdapterRemoved { path });
                }
                ManagerMsg::Monitor(MonitorEvent::AdapterAdded { path }) => {
                    if self.wanted_discovery.load(Ordering::Relaxed) {
                        let _ = self.discovery.ensure();
                    }
                    self.wake_scanner();
                    self.emit(&ManagerEvent::AdapterAdded { path });
                }
                ManagerMsg::Monitor(MonitorEvent::AdapterPropertiesChanged { .. }) => {
                    //: an Adapter1 property moved (Powered,
                    // PowerState, Discovering). The discovery session
                    // Re-evaluates at once on the scanner thread — the
                    // Event wakes the reconcile loop; no forwarding to
                    // Consumers (a purely internal transition).
                    self.wake_scanner();
                }
                ManagerMsg::Monitor(MonitorEvent::DeviceAdded(d)) => {
                    self.emit(&ManagerEvent::DeviceAdded {
                        mac: d.mac.clone(),
                        alias: d.alias.clone(),
                        connected: d.connected,
                        rssi: d.rssi,
                        battery: d.battery,
                        advert: d.asha_advert,
                    });
                }
                ManagerMsg::Monitor(MonitorEvent::DeviceReady(d)) => {
                    self.emit(&ManagerEvent::DeviceReady {
                        mac: d.mac.clone(),
                        path: d.path.clone(),
                    });
                }
                ManagerMsg::Monitor(MonitorEvent::DeviceDisconnected { mac, .. }) => {
                    self.emit(&ManagerEvent::DeviceDisconnected { mac });
                }
                ManagerMsg::Monitor(MonitorEvent::DeviceRemoved { mac, .. }) => {
                    // A removed device never gets reconnected by a
                    // Stale worker.
                    self.reconnect.cancel(&mac);
                    self.emit(&ManagerEvent::DeviceRemoved { mac });
                }
                ManagerMsg::AdvMonitor(MonitorNotification::DeviceFound { path }) => {
                    self.emit(&ManagerEvent::AdvertisementDeviceFound { path });
                }
                ManagerMsg::AdvMonitor(MonitorNotification::DeviceLost { path }) => {
                    self.emit(&ManagerEvent::AdvertisementDeviceLost { path });
                }
                ManagerMsg::AdvMonitor(_) => {}
                ManagerMsg::Wake => {}
            }
        }
    }

    /// The scanner reconcile loop : the discovery session is
    /// EVENT-driven — adapter property changes, adapter add/remove,
    /// BlueZ restarts and discovery requests wake this loop at once
    /// Through [`Self::wake_scanner`]; the loop's own wait is only the
    /// Slow missed-signal safety net (`SCAN.RECONCILE_INTERVAL`), and
    /// A bounded exponential backoff paces retries of failed
    /// Discovery operations (reset on success). The session machine
    /// Itself handles adapter readiness, in-progress recovery and
    /// Abandoned successes exactly as before.
    fn poll_loop(&self) {
        let reconcile = Duration::from_secs_f64(
            self.settings
                .scan_reconcile_interval_s
                .clamp(0.1, 300.0)
                .max(0.001),
        );
        // Backoff: 0.5 s doubling, capped at 8 s (and never
        // Slower than the reconcile cadence).
        const BACKOFF_BASE: Duration = Duration::from_millis(500);
        const BACKOFF_CAP: Duration = Duration::from_secs(8);
        let mut backoff = BACKOFF_BASE;
        // Owned steady-state: the next re-verification waits out the
        // Full reconcile window (the slow safety net); only FAILED
        // Discovery operations pace their retries at the backoff.
        let mut owned = false;
        loop {
            if !self.running.load(Ordering::Relaxed) {
                break;
            }
            let wanted = self.wanted_discovery.load(Ordering::Relaxed);
            let bound = if !wanted || owned {
                reconcile
            } else {
                backoff.min(reconcile)
            };
            let woken_by_event = self.wait_scan_wake(bound);
            if !self.running.load(Ordering::Relaxed) {
                break;
            }
            //: an EVENT wake means the event thread already ran
            // The state-appropriate recovery itself (re-registration,
            // Discovery re-ensure on adapter add / BlueZ restart) —
            // This loop reconciles only on ITS OWN cadence so the
            // Ownership transitions stay exactly the pre-migration
            // Ones (an event-thread invalidate is the last word until
            // The next timer expiry).
            if !woken_by_event && self.wanted_discovery.load(Ordering::Relaxed) {
                if self.discovery.ensure() {
                    owned = true;
                    backoff = BACKOFF_BASE;
                } else {
                    owned = false;
                    backoff = backoff.saturating_mul(2).min(BACKOFF_CAP);
                }
            }
        }
    }

    /// Bounded wait on the scanner wake latch: returns whether a wake
    /// (not the timeout) ended it. No intermediate wake-ups — the
    /// Legacy shape sliced this wait at 20 ms, a 50 Hz timer in
    /// Effect.
    fn wait_scan_wake(&self, bound: Duration) -> bool {
        let (m, c) = &*self.scan_wake;
        let mut guard = m.lock().unwrap();
        if *guard == 0 {
            let (g, res) = c.wait_timeout(guard, bound).unwrap();
            guard = g;
            *guard = 0;
            !res.timed_out()
        } else {
            *guard = 0;
            true
        }
    }

    /// Wake the scanner reconcile loop at once .
    fn wake_scanner(&self) {
        let (m, c) = &*self.scan_wake;
        let mut guard = m.lock().unwrap();
        *guard += 1;
        drop(guard);
        c.notify_all();
    }

    /// Request discovery ownership (idempotent: the session machine
    /// Keeps exactly one session per client — no duplicate discovery).
    pub fn request_discovery(&self) -> bool {
        if !self.running.load(Ordering::Relaxed) {
            return false;
        }
        self.wanted_discovery.store(true, Ordering::Relaxed);
        self.wake_scanner();
        self.discovery.request()
    }

    /// Stop discovery (releases BlueZ's session for this client).
    pub fn stop_discovery(&self) {
        self.wanted_discovery.store(false, Ordering::Relaxed);
        self.discovery.stop();
    }

    /// Whether this manager currently owns the discovery session.
    pub fn discovery_owned(&self) -> bool {
        self.discovery.owned()
    }

    /// Connect a device through the pair gate: unknown pairing state
    /// Is FAIL-CLOSED (never connected), unpaired devices are paired
    /// First by the gate, and only then is Device1.Connect issued.
    pub fn connect_device(&self, mac: &str) -> zbus::Result<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Err(shutdown_error());
        }
        // Connector.py:1552-1560: one terminal classification per
        // Attempt — a success in between must not let an older
        // Not-available verdict misclassify a later failure. The
        // Classification is cleared at the START of every attempt.
        let terminal_key = mac.trim().to_ascii_lowercase();
        self.terminal_not_available
            .lock()
            .unwrap()
            .remove(&terminal_key);
        if !self.pair_gate.gate(mac) {
            return Err(zbus::Error::FDO(Box::new(zbus::fdo::Error::AccessDenied(
                format!(
                    "connect to {mac} withheld: pair-before-connect did not establish \
                     a paired state (fail-closed)"
                ),
            ))));
        }
        match self.monitor.connect_device(mac) {
            Ok(()) => Ok(()),
            Err(e) if is_device_not_available(&e, &self.settings.device_not_available_marker) => {
                // Connector.py:1678-1689 (async) and 1795-1806 (sync):
                // BlueZ no longer exports this device object — every
                // Further retry inside this attempt is a guaranteed
                // Failure, so the attempt ends here and the MAC is
                // Classified terminal; REMOVAL.ON_CONNECT_FAILURE
                // Consumes the classification at the guarded decision
                // Point (connector.py:418-420).
                self.terminal_not_available
                    .lock()
                    .unwrap()
                    .insert(terminal_key);
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// Connector.py:418-420: consume the terminal device-not-available
    /// Classification at the failure decision point (one-shot).
    pub fn take_terminal_not_available(&self, mac: &str) -> bool {
        self.terminal_not_available
            .lock()
            .unwrap()
            .remove(&mac.trim().to_ascii_lowercase())
    }

    /// The non-consuming peek (connector.py:1794-1810: the attempt
    /// Loop checks the verdict to BREAK, while the guarded decision
    /// Point still consumes it later).
    pub fn is_terminal_not_available(&self, mac: &str) -> bool {
        self.terminal_not_available
            .lock()
            .unwrap()
            .contains(&mac.trim().to_ascii_lowercase())
    }

    /// Disconnect a device.
    pub fn disconnect_device(&self, mac: &str) -> zbus::Result<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Err(shutdown_error());
        }
        self.monitor.disconnect_device(mac)
    }

    /// Dispatch a secondary reconnection worker (dedup + supersession
    /// Handled by the worker manager: one live worker per MAC, a new
    /// Start supersedes the old, stale successes are suppressed).
    pub fn reconnect_secondary(&self, mac: &str, name: &str) -> bool {
        if !self.running.load(Ordering::Relaxed) {
            return false;
        }
        self.reconnect.start(mac, name)
    }

    /// Cancel a device's reconnect worker.
    pub fn cancel_reconnect(&self, mac: &str) {
        self.reconnect.cancel(mac);
    }

    /// Whether a reconnect worker is live for the MAC.
    pub fn reconnect_active(&self, mac: &str) -> bool {
        self.reconnect.worker_active(mac)
    }

    /// Whether the pair gate currently allows the device (fail-closed
    /// On unknown state).
    pub fn pair_gate_allows(&self, mac: &str) -> bool {
        self.pair_gate.gate(mac)
    }

    #[doc(hidden)]
    pub fn pair_gate_detail_dbg(&self, mac: &str) -> String {
        format!("{:?}", self.pair_gate.gate_detail(mac))
    }

    #[doc(hidden)]
    pub fn monitor_adapter_path_dbg(&self) -> Option<String> {
        self.monitor.adapter_path()
    }

    /// The manager's pair-before-connect gate (shared with the
    /// Secondary reconnection engine,).
    pub fn pair_gate(&self) -> &Arc<PairBeforeConnectGate> {
        &self.pair_gate
    }

    /// The tracked ASHA devices (the single device cache).
    pub fn devices(&self) -> Vec<BluezDevice> {
        self.monitor.devices()
    }

    /// The tracked device by MAC.
    pub fn device(&self, mac: &str) -> Option<BluezDevice> {
        self.monitor.device(mac)
    }

    /// The resolver (GATT path caches) — for consumers that need
    /// Direct characteristic resolution on the same connection.
    pub fn resolver(&self) -> &Arc<Resolver> {
        &self.resolver
    }

    /// The GATT client (reads/writes/notifications on the manager's
    /// Single connection) — the FFI side handle binds to it.
    pub fn gatt_handle(&self) -> Arc<GattClient> {
        Arc::clone(&self.gatt)
    }

    /// The D-Bus object resolver (the sink-side session layer binds
    /// BluezSide sessions to it, exactly like the manager's own GATT
    /// Work does).
    pub fn resolver_handle(&self) -> Arc<crate::resolver::Resolver> {
        Arc::clone(&self.resolver)
    }

    /// Trust a device (Device1.Trusted).
    pub fn set_device_trusted(&self, mac: &str, trusted: bool) -> zbus::Result<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Err(shutdown_error());
        }
        self.monitor.set_device_trusted(mac, trusted)
    }

    /// Remove a device (Disconnect + Device1.Remove).
    pub fn remove_device(&self, mac: &str) -> zbus::Result<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Err(shutdown_error());
        }
        self.monitor.remove_device(mac)
    }

    /// An explicit Pair (AlreadyPaired is success; NotPaired issues
    /// Pair; Unknown fails — fail-closed).
    pub fn pair_device(&self, mac: &str) -> bool {
        if !self.running.load(Ordering::Relaxed) {
            return false;
        }
        self.pair_gate.pair(mac)
    }

    /// Set Adapter1.Powered on the tracked adapter.
    pub fn set_adapter_powered(&self, powered: bool) -> zbus::Result<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Err(shutdown_error());
        }
        self.monitor.set_adapter_powered(powered)
    }

    /// Whether an adapter object is currently tracked.
    pub fn adapter_present(&self) -> bool {
        self.monitor.adapter_path().is_some()
    }

    /// A GATT read on the manager's connection (the backend's
    /// `read_characteristic`): the raw characteristic value.
    pub fn read_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        timeout_s: Option<f64>,
    ) -> Result<Vec<u8>, crate::gatt::CallFailure> {
        self.gatt.read_characteristic(mac, uuid, timeout_s)
    }

    /// A GATT write on the manager's connection (the backend's
    /// `write_characteristic`): write-with-response (`command == 0`)
    /// Or the command flavor (`command == 1`).
    pub fn write_characteristic(
        &self,
        mac: &str,
        uuid: &str,
        value: &[u8],
        command: bool,
        timeout_s: Option<f64>,
    ) -> crate::gatt::WriteResult {
        let op = if command {
            crate::gatt::OpType::Command
        } else {
            crate::gatt::OpType::Write
        };
        self.gatt
            .write_characteristic(mac, uuid, value, op, timeout_s)
    }

    /// Whether the Bluetooth radio is rfkill-blocked (sysfs).
    pub fn rfkill_blocked(&self) -> bool {
        crate::rfkill::radio_blocked(std::path::Path::new(
            crate::rfkill::DEFAULT_RFKILL_SYSFS_DIR,
        ))
    }

    /// The GATT client (notification subscriptions; the sink's
    /// AudioStatus listener drives the stream state machine).
    pub fn gatt(&self) -> &std::sync::Arc<GattClient> {
        &self.gatt
    }

    /// Shutdown: cancels every worker in dependency order and
    /// Unregisters everything from the bus. Idempotent; bounded (no
    /// Indefinite waits — every worker wait is stop-flagged).
    pub fn shutdown(&self) {
        if self.shutdown_done.swap(true, Ordering::Relaxed) {
            return;
        }
        self.running.store(false, Ordering::Relaxed);
        // 1. Stop accepting new discovery and release the session.
        self.wanted_discovery.store(false, Ordering::Relaxed);
        //: wake the scanner reconcile loop so shutdown's join
        // Never waits out a reconcile window.
        self.wake_scanner();
        self.discovery.stop();
        // 2. Cancel and JOIN the reconnect workers (bounded: every
        // In-worker wait is stop-flagged).
        self.reconnect.stop_all();
        // 3. Wake the event thread (it exits on the running flag).
        let _ = self.tx.send(ManagerMsg::Wake);
        // 4. Unregister every BlueZ registration (agent,
        // Advertisement, GattProfile, advertisement monitor).
        if let Some(reg) = &self.agent {
            reg.unregister();
        }
        if let Some(reg) = &self.advertisement {
            reg.unregister();
        }
        if let Some(reg) = &self.gatt_profile {
            reg.unregister();
        }
        if let Some(reg) = &self.adv_monitor {
            reg.unregister();
        }
        // 5. Stop the monitor (ends its signal loop).
        self.monitor.stop();
        // 6. Join the manager's own threads (bounded).
        let handles: Vec<_> = self.workers.lock().unwrap().drain(..).collect();
        for h in handles {
            let _ = h.join();
        }
        tracing::info!("[MANAGER] shutdown complete");
    }
}

fn shutdown_error() -> zbus::Error {
    zbus::Error::FDO(Box::new(zbus::fdo::Error::Disconnected(
        "manager is shutting down".into(),
    )))
}

/// Whether the connect error is the terminally-missing-device signal
/// — the Python connector's `OUTCOME_NOT_AVAILABLE` classification
/// (connector.py:1671-1689: "BlueZ no longer exports this device
/// Object"). The original matched the `BTP.DEVICE_NOT_AVAILABLE_MARKER`
/// TEXT in the connect output; the D-Bus runtime carries the same
/// Signal in three forms, all matched here:
/// 1. the fdo `UnknownObject` error (the real-bus dispatch form when
///    the object is gone),
/// 2. a raw `MethodError` named org.freedesktop.DBus.Error.UnknownObject,
/// 3. an error reply whose message contains the configured marker
///    (BlueZ reports "br-connection-device-not-available" as a Failed
///    error carrying the marker text — the Python's exact semantics).
fn is_device_not_available(e: &zbus::Error, marker: &str) -> bool {
    match e {
        zbus::Error::FDO(boxed) => match &**boxed {
            zbus::fdo::Error::UnknownObject(_) => true,
            zbus::fdo::Error::Failed(msg) => !marker.is_empty() && msg.contains(marker),
            _ => false,
        },
        zbus::Error::MethodError(name, msg, _) => {
            name.as_str() == "org.freedesktop.DBus.Error.UnknownObject"
                || msg
                    .as_deref()
                    .is_some_and(|m| !marker.is_empty() && m.contains(marker))
        }
        _ => false,
    }
}

impl Drop for BluetoothManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
