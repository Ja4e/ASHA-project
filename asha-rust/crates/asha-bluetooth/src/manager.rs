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

use asha_core::poison::PoisonPolicy;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use crate::adapter_power::{AdapterPower, AdapterPowerSnapshot, AdapterPowerState};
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

mod start;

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
    /// The authoritative adapter power state machine transitioned
    /// (READY/DISABLING/OFF/RESTORING) and/or its generation moved.
    AdapterPowerChanged {
        state: AdapterPowerState,
        powered: Option<bool>,
        power_state: Option<String>,
        available: bool,
        adapter_path: Option<String>,
        generation: u64,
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
/// A connect failure in both forms: the exact legacy `zbus` error and the
/// typed kind.
struct ConnectError {
    error: zbus::Error,
    kind: crate::connect_failure::ConnectFailureKind,
}

struct ManagerReconnectTransport {
    monitor: Arc<Monitor>,
}

impl ReconnectTransport for ManagerReconnectTransport {
    fn try_connect(&self, mac: &str) -> bool {
        self.monitor.connect_device(mac).is_ok()
    }

    fn try_connect_outcome(&self, mac: &str) -> crate::reconnect::ConnectAttempt {
        match self.monitor.connect_device_classified(mac) {
            Ok(()) => crate::reconnect::ConnectAttempt::Connected,
            Err(failure) => crate::reconnect::ConnectAttempt::Failed(failure.kind),
        }
    }

    fn try_connect_outcome_cancellable(
        &self,
        mac: &str,
        stop: &dyn Fn() -> bool,
    ) -> crate::reconnect::ConnectAttempt {
        match self
            .monitor
            .connect_device_classified_cancellable(mac, stop)
        {
            Ok(()) => crate::reconnect::ConnectAttempt::Connected,
            Err(failure) => crate::reconnect::ConnectAttempt::Failed(failure.kind),
        }
    }

    fn wait_adapter_powered(&self, timeout_s: f64, stop: &dyn Fn() -> bool) -> bool {
        self.monitor.wait_adapter_powered(timeout_s, stop)
    }

    fn device_present(&self, mac: &str) -> bool {
        // While the adapter is not READY, a missing device object may
        // be adapter-induced (BlueZ tears devices down on power-off):
        // keep the suspended worker/retry history instead of ending it.
        if !self.monitor.adapter_power().is_ready() {
            return true;
        }
        self.monitor.device(mac).is_some()
    }

    fn adapter_power(&self) -> Option<Arc<crate::adapter_power::AdapterPower>> {
        Some(self.monitor.adapter_power())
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
    /// Last adapter power snapshot forwarded to consumers (dedupes the
    /// synchronous transition handling from the queued monitor event).
    last_adapter_event: Mutex<Option<(AdapterPowerState, u64)>>,
}

/// Where the always-served anchor interface lives (see `start`).
const OBJECT_SERVER_ANCHOR_PATH: &str = "/org/asha_manager";

impl BluetoothManager {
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
            let mut slot = self.events.lock_recover();
            was_first = slot.is_none();
            *slot = Some(Arc::new(f));
        }
        if was_first {
            self.replay_devices();
        }
    }

    /// Re-emit the current tracked device state through the registered
    /// event callback. Used for the first subscriber AND after a
    /// first-run setup commit changes the configured filters (the
    /// single event-driven path lets the coordinator adopt the newly
    /// configured devices without a second discovery system).
    pub fn replay_devices(&self) {
        let filters = self.monitor.name_filters();
        for device in self.monitor.devices() {
            // The same candidate filter as the monitor's live path:
            // ASHA-verified OR a configured-name/MAC match OR an ASHA
            // advertisement (R2 — the advert route must hold here too,
            // or a first subscriber would never learn of an advert-only
            // device discovered during start).
            if !device.is_asha()
                && device.asha_advert.is_none()
                && !crate::monitor::device_filter_matches(&filters, &device.alias, &device.mac)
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

    /// Replace the live configured name/MAC candidate filters.
    pub fn set_device_name_filters(&self, filters: Vec<String>) {
        self.monitor.set_name_filters(filters);
    }

    fn emit(&self, event: &ManagerEvent) {
        let cb = self.events.lock_recover().clone();
        if let Some(cb) = cb {
            cb(event);
        }
    }

    /// Apply one authoritative adapter power transition: suspend / restore
    /// discovery and forward the transition to consumers (deduped by
    /// state+generation so a synchronous refresh racing the queued monitor
    /// event cannot double-notify).
    fn process_adapter_power_snapshot(&self, snapshot: AdapterPowerSnapshot) {
        if snapshot.state.is_ready() {
            // Re-read the device tree so devices BlueZ kept/re-exported
            // run the normal readiness/sink recovery path.
            self.monitor.refresh_devices();
            if self.wanted_discovery.load(Ordering::Relaxed) {
                let restored = self.discovery.ensure();
                tracing::info!(
                    "[BT-DISCOVERY] discovery restoration after adapter READY: owned={}                      wanted={} generation={}",
                    restored,
                    self.wanted_discovery.load(Ordering::Relaxed),
                    snapshot.generation
                );
            }
            tracing::info!(
                "[BT-MANAGER] adapter READY generation={}: availability verified;                  discovery restored under existing policy; pending reconnect workers resume",
                snapshot.generation
            );
            self.wake_scanner();
        } else {
            self.discovery.invalidate(true);
            tracing::info!(
                "[BT-MANAGER] adapter state={} generation={}: discovery suspended;                  reconnect workers suspended; Connect dispatch gated",
                snapshot.state,
                snapshot.generation
            );
            self.wake_scanner();
        }
        let should_emit = {
            let mut last = self.last_adapter_event.lock_recover();
            let changed = last.as_ref() != Some(&(snapshot.state, snapshot.generation));
            if changed {
                *last = Some((snapshot.state, snapshot.generation));
            }
            changed
        };
        if should_emit {
            self.emit(&ManagerEvent::AdapterPowerChanged {
                state: snapshot.state,
                powered: snapshot.powered,
                power_state: snapshot.power_state,
                available: snapshot.available,
                adapter_path: snapshot.adapter_path,
                generation: snapshot.generation,
            });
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
                    // Discovery restoration order: the monitor's new-owner
                    // enumeration observes the adapter's authoritative
                    // state first, so a READY adapter has already
                    // re-acquired its new-daemon discovery session before
                    // this event. Do not invalidate that fresh session and
                    // issue a duplicate StartDiscovery. When the adapter
                    // is still OFF/unavailable, drop ownership (no Start).
                    if self.monitor.adapter_state().is_ready() {
                        if self.discovery.owned() {
                            tracing::debug!(
                                "[BT-DISCOVERY] discovery already restored after BlueZ                                  restart; skipping duplicate StartDiscovery"
                            );
                        } else {
                            self.discovery.invalidate(false);
                            if self.wanted_discovery.load(Ordering::Relaxed) {
                                let _ = self.discovery.ensure();
                            }
                        }
                    } else {
                        self.discovery.invalidate(false);
                        tracing::info!(
                            "[BT-DISCOVERY] BlueZ restarted while adapter state={};                              discovery remains suspended until READY",
                            self.monitor.adapter_state()
                        );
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
                    // An Adapter1 property moved (Powered,
                    // PowerState, Discovering). Perform the authoritative
                    // re-read here (outside the async signal loop) to
                    // reconcile a queued/stale/invalidated signal against
                    // BlueZ's current state before waking the scanner.
                    let snapshot = self
                        .monitor
                        .refresh_adapter_power("adapter-properties-refresh");
                    self.process_adapter_power_snapshot(snapshot);
                    self.wake_scanner();
                }
                ManagerMsg::Monitor(MonitorEvent::AdapterPowerChanged {
                    state,
                    powered,
                    power_state,
                    available,
                    adapter_path,
                    generation,
                }) => {
                    let snapshot = AdapterPowerSnapshot {
                        state,
                        powered,
                        power_state,
                        available,
                        adapter_path,
                        generation,
                    };
                    self.process_adapter_power_snapshot(snapshot);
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
                    let snapshot = self.monitor.refresh_adapter_power("device-disconnected");
                    self.process_adapter_power_snapshot(snapshot.clone());
                    if !snapshot.state.is_ready() {
                        tracing::info!(
                            "[BT-ADAPTER] adapter-induced disconnect of {mac} while adapter                              state={} generation={}: recovery suppressed until READY",
                            snapshot.state,
                            snapshot.generation
                        );
                    }
                    self.emit(&ManagerEvent::DeviceDisconnected { mac });
                }
                ManagerMsg::Monitor(MonitorEvent::DeviceRemoved { mac, .. }) => {
                    // Refresh the authoritative power state first: a
                    // device removal can race ahead of the Powered=false
                    // notification when BlueZ tears devices down on
                    // adapter power-off. If the adapter is not READY the
                    // removal is adapter-induced: keep the suspended
                    // reconnect worker/history (the consumer suppresses
                    // recovery for it too).
                    let snapshot = self.monitor.refresh_adapter_power("device-removed");
                    self.process_adapter_power_snapshot(snapshot.clone());
                    if snapshot.state.is_ready() {
                        // A genuinely removed device never gets
                        // reconnected by a stale worker.
                        self.reconnect.cancel(&mac);
                    } else {
                        tracing::info!(
                            "[BT-ADAPTER] adapter-induced removal of {mac} while adapter                              state={} generation={}: ordinary reconnect loop suppressed,                              pending reconnect history preserved",
                            snapshot.state,
                            snapshot.generation
                        );
                    }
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
            let _woken_by_event = self.wait_scan_wake(bound);
            if !self.running.load(Ordering::Relaxed) {
                break;
            }
            // Safety-net authoritative read: catches direct BlueZ state
            // changes whose signal was missed. A transition emits the
            // AdapterPowerChanged event/notification above.
            let _ = self.monitor.refresh_adapter_power("scanner-reconcile");
            if self.wanted_discovery.load(Ordering::Relaxed)
                && self.monitor.adapter_state().is_ready()
            {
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
        let mut guard = m.lock_recover();
        if *guard == 0 {
            let (g, res) = c
                .wait_timeout(guard, bound)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let mut guard = m.lock_recover();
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
        if !self.monitor.adapter_state().is_ready() {
            // Never dispatch StartDiscovery while the adapter is OFF /
            // transitional; record the intent and let the READY
            // restoration path acquire it under existing policy.
            self.discovery.set_wanted(true);
            if self.discovery.owned() {
                self.discovery.invalidate(true);
            }
            tracing::info!(
                "[BT-DISCOVERY] discovery request deferred: adapter state={} \
                 (StartDiscovery suppressed until READY)",
                self.monitor.adapter_state()
            );
            return false;
        }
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
        self.connect_device_inner(mac, None).map_err(|e| e.error)
    }

    /// `connect_device` with the failure's TYPED reason (see
    /// [`crate::connect_failure`]): the initial connect and the reconnect
    /// worker choose their next wait from it. Gating, the one-shot
    /// terminal classification and every other effect are exactly those
    /// of `connect_device` (one shared implementation).
    pub fn connect_device_classified(
        &self,
        mac: &str,
    ) -> Result<(), crate::connect_failure::ConnectFailure> {
        self.connect_device_inner(mac, None)
            .map_err(|e| crate::connect_failure::ConnectFailure {
                kind: e.kind,
                detail: e.error.to_string(),
            })
    }

    /// Cancellable form used by reconnect workers on shutdown/cancel.
    pub fn connect_device_classified_cancellable(
        &self,
        mac: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), crate::connect_failure::ConnectFailure> {
        self.connect_device_inner(mac, Some(cancelled))
            .map_err(|e| crate::connect_failure::ConnectFailure {
                kind: e.kind,
                detail: e.error.to_string(),
            })
    }

    /// Wait until the adapter is powered (read-only, never forces it on).
    pub fn wait_adapter_powered(&self, timeout_s: f64, stop: &dyn Fn() -> bool) -> bool {
        self.monitor.wait_adapter_powered(timeout_s, stop)
    }

    /// The shared authoritative adapter power coordinator.
    pub fn adapter_power(&self) -> Arc<AdapterPower> {
        self.monitor.adapter_power()
    }

    pub fn adapter_power_snapshot(&self) -> AdapterPowerSnapshot {
        self.monitor.adapter_power_snapshot()
    }

    /// Alias used by diagnostics/tests.
    pub fn adapter_state_snapshot(&self) -> AdapterPowerSnapshot {
        self.monitor.adapter_power_snapshot()
    }

    pub fn adapter_power_state(&self) -> AdapterPowerState {
        self.monitor.adapter_state()
    }

    pub fn adapter_state(&self) -> AdapterPowerState {
        self.monitor.adapter_state()
    }

    pub fn adapter_ready(&self) -> bool {
        self.monitor.adapter_state().is_ready()
    }

    pub fn adapter_generation(&self) -> u64 {
        self.monitor.adapter_generation()
    }

    pub fn adapter_power_generation(&self) -> u64 {
        self.monitor.adapter_generation()
    }

    fn connect_device_inner(
        &self,
        mac: &str,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<(), ConnectError> {
        use crate::connect_failure::ConnectFailureKind;
        if cancelled.is_some_and(|f| f()) {
            return Err(ConnectError {
                error: zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(
                    "connect cancelled (worker stop/shutdown)".into(),
                ))),
                kind: ConnectFailureKind::Refused,
            });
        }
        if !self.running.load(Ordering::Relaxed) {
            return Err(ConnectError {
                error: shutdown_error(),
                kind: ConnectFailureKind::Refused,
            });
        }
        // Connector.py:1552-1560: one terminal classification per
        // Attempt — a success in between must not let an older
        // Not-available verdict misclassify a later failure. The
        // Classification is cleared at the START of every attempt.
        let terminal_key = mac.trim().to_ascii_lowercase();
        self.terminal_not_available
            .lock_recover()
            .remove(&terminal_key);
        // Authoritative adapter readiness gate BEFORE the pair gate and
        // before any Connect dispatch: Powered=false / transitional /
        // unreadable never issues Pair or Connect.
        let snapshot = self.monitor.refresh_adapter_power("manager-connect-gate");
        if snapshot.state != AdapterPowerState::Ready {
            return Err(ConnectError {
                error: zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(format!(
                    "adapter not ready (state={}, Powered={:?}, PowerState={:?}, generation={})",
                    snapshot.state, snapshot.powered, snapshot.power_state, snapshot.generation
                )))),
                kind: ConnectFailureKind::NotReady,
            });
        }
        if !self.pair_gate.gate(mac) {
            return Err(ConnectError {
                error: zbus::Error::FDO(Box::new(zbus::fdo::Error::AccessDenied(format!(
                    "connect to {mac} withheld: pair-before-connect did not establish \
                     a paired state (fail-closed)"
                )))),
                kind: ConnectFailureKind::Refused,
            });
        }
        let result = match cancelled {
            Some(stop) => self
                .monitor
                .connect_device_classified_cancellable(mac, stop),
            None => self.monitor.connect_device_classified(mac),
        };
        match result {
            Ok(()) => Ok(()),
            Err(failure) => {
                let error =
                    zbus::Error::FDO(Box::new(if failure.kind == ConnectFailureKind::Vanished {
                        zbus::fdo::Error::UnknownObject(failure.detail.clone())
                    } else {
                        zbus::fdo::Error::Failed(failure.detail.clone())
                    }));
                let mut kind = failure.kind;
                if is_device_not_available(&error, &self.settings.device_not_available_marker) {
                    // Connector.py:1678-1689 (async) and 1795-1806 (sync):
                    // BlueZ no longer exports this device object — every
                    // Further retry inside this attempt is a guaranteed
                    // Failure, so the attempt ends here and the MAC is
                    // Classified terminal; REMOVAL.ON_CONNECT_FAILURE
                    // Consumes the classification at the guarded decision
                    // Point (connector.py:418-420).
                    self.terminal_not_available
                        .lock_recover()
                        .insert(terminal_key);
                    kind = ConnectFailureKind::Vanished;
                }
                Err(ConnectError { error, kind })
            }
        }
    }

    /// Connector.py:418-420: consume the terminal device-not-available
    /// Classification at the failure decision point (one-shot).
    pub fn take_terminal_not_available(&self, mac: &str) -> bool {
        self.terminal_not_available
            .lock_recover()
            .remove(&mac.trim().to_ascii_lowercase())
    }

    /// The non-consuming peek (connector.py:1794-1810: the attempt
    /// Loop checks the verdict to BREAK, while the guarded decision
    /// Point still consumes it later).
    pub fn is_terminal_not_available(&self, mac: &str) -> bool {
        self.terminal_not_available
            .lock_recover()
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

    /// One explicit manual-pairing submission through the shared pair
    /// gate (the single pairing mechanism; no second path). Returns
    /// Ok(true) = paired/connected (or already connected+paired),
    /// Ok(false) = definitive refusal / fail-closed pre-check, Err =
    /// unresolved outcome (the workflow marks its sticky fail-closed
    /// state). The manager must be running with a present, powered
    /// adapter.
    pub fn manual_pair_device(&self, mac: &str, pair_trust_allowed: bool) -> Result<bool, String> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let adapter_snapshot = self.monitor.refresh_adapter_power("manual-pair");
        if !self.adapter_present() || adapter_snapshot.state != AdapterPowerState::Ready {
            tracing::info!(
                "[MANUAL-PAIR] {mac} skipped: adapter not ready (state={})",
                adapter_snapshot.state
            );
            return Ok(false);
        }
        let already_connected = self.gatt.device_connected_probe(mac) == Some(true);
        self.pair_gate
            .manual_pair_device(mac, pair_trust_allowed, already_connected)
    }

    /// Cancellation-aware manual pairing through the same pair gate
    /// (shutdown can interrupt a hung Pair/Connect reply wait without
    /// waiting out the full wire timeout).
    pub fn manual_pair_device_cancellable(
        &self,
        mac: &str,
        pair_trust_allowed: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if cancelled() {
            return Err("pairing cancelled by shutdown".to_owned());
        }
        let adapter_snapshot = self.monitor.refresh_adapter_power("manual-pair");
        if !self.adapter_present() || adapter_snapshot.state != AdapterPowerState::Ready {
            tracing::info!(
                "[MANUAL-PAIR] {mac} skipped: adapter not ready (state={})",
                adapter_snapshot.state
            );
            return Ok(false);
        }
        let already_connected = self.gatt.device_connected_probe(mac) == Some(true);
        self.pair_gate.manual_pair_device_cancellable(
            mac,
            pair_trust_allowed,
            already_connected,
            cancelled,
        )
    }

    /// Authoritative Device1.Connected probe (read-only, bounded).
    pub fn is_device_connected_probe(&self, mac: &str) -> Option<bool> {
        self.gatt.device_connected_probe(mac)
    }

    /// The last monitor enumeration failure, if any.
    pub fn last_enumeration_error(&self) -> Option<String> {
        self.monitor.last_enumeration_error()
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
        // 2. Invalidate pending/unresolved Connect waiters, then cancel
        // and JOIN the reconnect workers (bounded: every in-worker wait
        // is stop-flagged and cancellable).
        self.monitor.cancel_pending_connects("manager-shutdown");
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
        // 5. Wake every adapter-power waiter, then stop the monitor
        // (ends its signal loop).
        self.monitor.adapter_power().notify_all();
        self.monitor.stop();
        // 6. Join the manager's own threads (bounded).
        let handles: Vec<_> = self.workers.lock_recover().drain(..).collect();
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
