// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Manager verification: the authoritative Bluetooth manager
//! Lifecycle on a real private `dbus-daemon` with the zbus mock BlueZ
//! Service. Every operation goes through the production code paths
//! (`BluetoothManager::start`/`shutdown`, discovery orchestration,
//! Pair-gated connects, reconnect supersession, adapter and BlueZ
//! Restart recovery, registrations + re-registration).

// The Phase-8 mock BlueZ crate (the old tests/common harness, now
// Shared with the standalone mock_bluez server).
use asha_mock_bluez as common;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_bluetooth::manager::{BluetoothManager, ManagerSettings};
use common::{ov, AdapterState, MockBus};

static BUS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const MAC: &str = "AA:BB:CC:DD:EE:FF";
const MAC2: &str = "11:22:33:44:55:66";

fn wait_for(mut pred: impl FnMut() -> bool, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

/// Manager settings pointed at the given mock bus, with a fast poll
/// So recovery paths are exercised quickly.
fn manager_settings(address: &str) -> ManagerSettings {
    ManagerSettings {
        bus_address: Some(address.to_owned()),
        scan_reconcile_interval_s: 0.1,
        ..ManagerSettings::default()
    }
}

fn event_kinds(events: &Mutex<Vec<String>>) -> Vec<String> {
    events.lock().unwrap().clone()
}

/// Add a full ASHA device to the mock bus (the same shape the Phase-5
/// Bus tests use).
fn add_asha(bus: &MockBus, mac: &str, name: &str, connected: bool, resolved: bool) -> String {
    let device = bus.add_device(mac, name, false);
    let _chars = bus.add_asha_characteristics(&device);
    if connected {
        bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    }
    if resolved {
        bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));
    }
    device
}

#[test]
fn manager_start_registers_everything_and_shutdown_cleans_up() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", true, true);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // The device is discovered by the monitor and reported ready.
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceReady")),
        10000
    ));

    // Every registration happened: agent, advertisement manager
    // Interfaces, GattProfile (with the fdf0 UUID verified by the
    // Mock's own object inspection), advertisement monitor (with
    // Type="or_patterns" read back from our served object).
    assert_eq!(bus.agent_registrations().len(), 1);
    assert_eq!(bus.gatt_registrations().len(), 1);
    assert_eq!(
        bus.gatt_registrations()[0].1,
        vec!["0000fdf0-0000-1000-8000-00805f9b34fb".to_owned()]
    );
    assert_eq!(bus.adv_monitor_registrations().len(), 1);
    assert_eq!(bus.adv_monitor_registrations()[0].1, "or_patterns");

    // Discovery is owned (one session; the eager acquisition).
    assert!(manager.discovery_owned());
    assert!(adapter.lock().unwrap().discovering);

    // Shutdown: everything unregisters, discovery releases, the
    // Manager reports no reconnect workers and is idempotent.
    manager.shutdown();
    manager.shutdown(); // idempotent
    assert!(bus.agent_registrations().is_empty());
    assert!(bus.gatt_registrations().is_empty());
    assert!(bus.adv_monitor_registrations().is_empty());
    assert!(!adapter.lock().unwrap().discovering);
    assert!(!manager.discovery_owned());
    assert!(!manager.reconnect_active(MAC));
    // The monitor is stopped: no further device events arrive.
    let before = event_kinds(&events).len();
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(false));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        event_kinds(&events).len(),
        before,
        "no events after shutdown"
    );
}

/// Stock bluetoothd (no `--experimental`) serves no
/// `AdvertisementMonitorManager1`: the manager must still start
/// Cleanly, register everything else, and reach device readiness —
/// The monitor is an optimization, not a dependency.
#[test]
fn manager_starts_cleanly_without_adv_monitor_manager() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let _adapter = bus.add_manager_interfaces_without_adv_monitor();
    let _device = add_asha(&bus, MAC, "LeftHA", true, true);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // Everything except the monitor registered.
    assert_eq!(bus.agent_registrations().len(), 1);
    assert_eq!(bus.gatt_registrations().len(), 1);
    // No monitor object was ever accepted (the interface is absent).
    assert!(bus.adv_monitor_registrations().is_empty());

    // The full discovery → readiness flow still works.
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceReady")),
        10000
    ));
    assert!(manager.discovery_owned());

    manager.shutdown();
    assert!(!manager.reconnect_active(MAC));
}

#[test]
fn manager_adapter_removal_and_recovery() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    assert!(manager.discovery_owned());

    // The adapter disappears: ownership drops, the event fires.
    let tracked = wait_for(|| manager.monitor_adapter_path_dbg().is_some(), 5000);
    eprintln!(
        "DBG adapter tracked={tracked} path={:?}",
        manager.monitor_adapter_path_dbg()
    );
    bus.remove_adapter();
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("AdapterRemoved")),
        10000
    ));
    assert!(wait_for(|| !manager.discovery_owned(), 2000));

    // The adapter returns: the poller re-owns discovery without any
    // Application restart.
    bus.restore_adapter();
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("AdapterAdded")),
        10000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    assert!(adapter.lock().unwrap().discovering);

    manager.shutdown();
}

#[test]
fn manager_bluez_restart_reregisters_everything() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", true, true);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    assert!(manager.discovery_owned());

    // BlueZ restarts (the name owner changes on the bus).
    bus.release_bluez_name();
    bus.reacquire_bluez_name();
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("BluezRestarted")),
        10000
    ));

    // Everything re-registered under the new daemon and discovery is
    // Owned again — no application restart. The re-registration calls
    // Completed BEFORE the BluezRestarted event was published, so
    // Counting them in the append-only call log is race-free (each
    // Registration method appears exactly twice: initial + restart).
    assert!(wait_for(
        || {
            let calls = bus.calls();
            let count = |needle: &str| {
                calls
                    .iter()
                    .filter(|(p, m)| p.contains("Manager1") && m.starts_with(needle))
                    .count()
            };
            count("RegisterAgent:") == 2
                && count("RegisterApplication:") == 2
                && count("RegisterMonitor:") == 2
        },
        10000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    assert!(adapter.lock().unwrap().discovering);

    manager.shutdown();
}

#[test]
fn manager_duplicate_discovery_is_one_session() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(manager.discovery_owned());

    // Re-requesting discovery never creates a second session.
    assert!(manager.request_discovery());
    assert!(manager.request_discovery());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == "/org/bluez/hci0" && m == "StartDiscovery")
            .count(),
        1,
        "exactly one StartDiscovery for the whole manager"
    );

    // Stop + request again: release then re-acquire (still one owner).
    manager.stop_discovery();
    assert!(!adapter.lock().unwrap().discovering);
    assert!(manager.request_discovery());
    assert!(wait_for(|| adapter.lock().unwrap().discovering, 2000));

    manager.shutdown();
}

#[test]
fn manager_reconnect_supersession_and_dedup() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", true, true);

    let mut settings = manager_settings(&bus.address);
    settings.backoff.initial_delay_s = 0.05;
    settings.backoff.max_delay_s = 0.2;
    settings.backoff.retry_attempts = 1;
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // The device is present and Connect succeeds (it is paired in the
    // Mock), so the worker completes and publishes once.
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));
    // A second dispatch while running supersedes (stops the old
    // Worker, bumps the generation): still one live worker and one
    // Published completion.
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("Reconnected")),
        10000
    ));
    assert!(wait_for(|| !manager.reconnect_active(MAC), 5000));
    std::thread::sleep(Duration::from_millis(200));
    let reconnect_events = event_kinds(&events)
        .iter()
        .filter(|k| k.contains("Reconnected"))
        .count();
    assert_eq!(reconnect_events, 1, "superseded success suppressed");
    // The connect really happened through the transport.
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == &device && m == "Connect"));
    manager.shutdown();
}

#[test]
fn manager_multi_device_lifecycle() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", true, true);
    let device2 = add_asha(&bus, MAC2, "RightHA", true, true);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // Both devices are tracked and reported ready.
    assert!(wait_for(
        || {
            let k = event_kinds(&events);
            k.iter().filter(|x| x.contains("DeviceReady")).count() >= 2
        },
        10000
    ));
    assert_eq!(manager.devices().len(), 2);
    assert!(manager.device(MAC).is_some());
    assert!(manager.device(MAC2).is_some());

    // Remove one: the event fires, the cache forgets it, its
    // Reconnect worker (if any) is cancelled.
    manager.reconnect_secondary(MAC2, "RightHA");
    bus.emit_interfaces_removed(&device2, &["org.bluez.Device1"]);
    bus.state.lock().unwrap().objects.remove(&device2);
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceRemoved")),
        10000
    ));
    assert!(wait_for(|| manager.device(MAC2).is_none(), 2000));
    assert!(wait_for(|| !manager.reconnect_active(MAC2), 2000));
    assert!(manager.device(MAC).is_some(), "the other device stays");
    let _ = device;
    manager.shutdown();
}

#[test]
fn manager_connect_is_pair_gated_fail_closed() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    // A device that does NOT exist on the bus: the pairing state is
    // UNKNOWN, and the fail-closed default (`DBUS.
    // PAIR_UNKNOWN_STATE_POLICY=fail_closed`) refuses the connect —
    // No Connect and no Pair is dispatched.
    let missing = "99:88:77:66:55:44";
    let mut settings = manager_settings(&bus.address);
    // The registry default for BT.PAIR_BEFORE_CONNECT is False
    // (connect-first is the shipped behavior); deployments opting into
    // The security policy enable the gate — as this test does.
    settings.pair_gate.enabled = true;
    let manager = BluetoothManager::start(settings).expect("manager start");
    eprintln!("DBG d0: {:?}", manager.pair_gate_detail_dbg(missing));
    assert!(manager.connect_device(missing).is_err());
    eprintln!("DBG d1: {:?}", manager.pair_gate_detail_dbg(missing));
    assert!(
        !bus.calls()
            .iter()
            .any(|(_, m)| m == "Connect" || m == "Pair"),
        "fail-closed: neither Connect nor Pair is dispatched for unknown state"
    );
    eprintln!("DBG d2: {:?}", manager.pair_gate_detail_dbg(missing));
    assert!(!manager.pair_gate_allows(missing));

    // A paired device present on the bus: the gate allows the connect
    // (and a NotPaired device would be auto-paired by the gate first —
    // That is the pair-before-connect design, verified in the bus
    // Tests).
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    bus.set_property(&device, "org.bluez.Device1", "Paired", ov(true));
    eprintln!(
        "DBG detail after pair: {:?}",
        manager.pair_gate_detail_dbg(MAC)
    );
    eprintln!(
        "DBG monitor sees: {:?}",
        manager.device(MAC).map(|d| (d.paired, d.connected))
    );
    assert!(wait_for(|| manager.pair_gate_allows(MAC), 5000));
    assert!(manager.connect_device(MAC).is_ok());
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == &device && m == "Connect"));
    manager.shutdown();
}

#[test]
fn manager_shutdown_cancels_reconnect_workers() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", true, true);

    let mut settings = manager_settings(&bus.address);
    // A long backoff: without cancellation the worker would outlive
    // The shutdown for many seconds.
    settings.backoff.initial_delay_s = 30.0;
    settings.backoff.max_delay_s = 60.0;
    settings.backoff.max_attempts = 10;
    let manager = BluetoothManager::start(settings).expect("manager start");

    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));

    // Shutdown must join the worker promptly (bounded by the stop
    // Flag, not the 30 s backoff).
    let start = std::time::Instant::now();
    manager.shutdown();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "shutdown canceled the reconnect worker in {elapsed:?}"
    );
    assert!(!manager.reconnect_active(MAC));
}

#[test]
fn manager_adapter_unready_suspends_and_resumes_discovery() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter: Arc<Mutex<AdapterState>> = bus.add_manager_interfaces();

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(manager.discovery_owned());

    // The adapter powers off (object stays, properties change): the
    // Session keeps a pending release and dispatches nothing.
    adapter.lock().unwrap().powered = false;
    adapter.lock().unwrap().power_state = "off".to_owned();
    adapter.lock().unwrap().discovering = false;
    let starts_before = bus
        .calls()
        .iter()
        .filter(|(p, m)| p == "/org/bluez/hci0" && m == "StartDiscovery")
        .count();
    assert!(wait_for(|| !manager.discovery_owned(), 3000));

    // Powered on again: the poller reacquires (with the pending
    // Release's StopDiscovery first).
    adapter.lock().unwrap().powered = true;
    adapter.lock().unwrap().power_state = "on".to_owned();
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    let starts_after = bus
        .calls()
        .iter()
        .filter(|(p, m)| p == "/org/bluez/hci0" && m == "StartDiscovery")
        .count();
    assert!(starts_after > starts_before);
    assert!(bus
        .calls()
        .iter()
        .any(|(p, m)| p == "/org/bluez/hci0" && m == "StopDiscovery"));
    manager.shutdown();
}

#[test]
fn manager_track_start_shutdown_cycles() {
    // Repeated initialization and shutdown (no leaked bus
    // Registrations between cycles).
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    static CYCLES: AtomicU32 = AtomicU32::new(3);
    for _ in 0..CYCLES.load(Ordering::Relaxed) {
        let manager =
            BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
        assert!(manager.discovery_owned());
        manager.shutdown();
        assert!(bus.agent_registrations().is_empty());
        assert!(bus.gatt_registrations().is_empty());
        assert!(bus.adv_monitor_registrations().is_empty());
    }
}

/// Regression: BlueZ calls back into the freshly registered agent
/// While `RegisterAgent` is still in flight. The manager's
/// Object-server task must already be subscribed to incoming method
/// Calls by then; when it started lazily on the first `at(..)`, the
/// Callback was sometimes broadcast before the subscription existed,
/// Was lost, and the registering call never returned (the mock now
/// Bounds the callback and fails the registration instead of
/// Hanging). A manager whose agent registered cleanly issues
/// `UnregisterAgent` on shutdown, so a lost callback is observable.
#[test]
fn manager_agent_callback_is_never_lost_during_registration() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for round in 0..40 {
        let bus = MockBus::start();
        bus.add_manager_interfaces();
        let manager =
            BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
        manager.shutdown();
        assert!(
            bus.calls()
                .iter()
                .any(|(i, m)| i == "AgentManager1" && m.starts_with("UnregisterAgent:")),
            "round {round}: the agent registration must have completed (callback delivered)"
        );
    }
}

#[test]
fn terminal_not_available_classification_lifecycle() {
    // Connector.py:1552-1560 / 1678-1689 / 418-420: the terminal
    // Device-not-available classification (BlueZ no longer exports the
    // Object) is set on the failing attempt, consumed ONCE at the
    // Failure decision point, and cleared at the start of every new
    // Attempt; the removal is idempotent on an already-gone device.
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, true);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");

    // A successful connect: no classification.
    assert!(manager.connect_device(MAC).is_ok());
    assert!(!manager.take_terminal_not_available(MAC));

    // The object goes away: the attempt ends terminally. The
    // monitor must process the removal event (cache invalidation)
    // before the connect can fail with the missing-object error —
    // wait for that documented precondition explicitly instead of
    // racing the first poll against the monitor's event loop.
    assert!(bus.remove_device_object(MAC));
    assert!(
        wait_for(|| manager.device(MAC).is_none(), 10_000),
        "the monitor must drop the removed device from its cache"
    );
    assert!(wait_for(|| manager.connect_device(MAC).is_err(), 10_000));
    assert!(
        manager.take_terminal_not_available(MAC),
        "the failed attempt is classified terminal"
    );
    assert!(
        !manager.take_terminal_not_available(MAC),
        "the classification is consumed once"
    );

    // Idempotent removal: an already-absent device is a completed
    // Removal goal (removal_policy.py's contract), never an error.
    assert!(manager.remove_device(MAC).is_ok());

    // The device returns: a fresh attempt starts with a clean slate.
    add_asha(&bus, MAC, "LeftHA", false, true);
    assert!(manager.connect_device(MAC).is_ok());
    assert!(
        !manager.take_terminal_not_available(MAC),
        "no stale classification after a success in between"
    );
    manager.shutdown();
}

// ---------------------------------------------------------------------------
//: the Python scanner's dispatch semantics on the real bus —
// A configured-name device is reported at DISCOVERY time (before GATT
// Resolution), ASHA validation still gates readiness, and neither
// Unmatched devices nor unresolved services leak through.
// ---------------------------------------------------------------------------

/// Manager settings with the configured name filters (the Python
/// Scanner's `primary_devices + secondary_devices`).
fn manager_settings_with_filters(address: &str, filters: &[&str]) -> ManagerSettings {
    ManagerSettings {
        bus_address: Some(address.to_owned()),
        scan_reconcile_interval_s: 0.1,
        monitor: asha_bluetooth::monitor::MonitorSettings {
            name_filters: filters.iter().map(|f| f.to_string()).collect(),
            ..Default::default()
        },
        ..ManagerSettings::default()
    }
}

#[test]
fn name_matched_device_is_reported_before_gatt_resolution() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    // A plain Device1 with NO GATT characteristics and NO connection:
    // Exactly what a real hearing aid looks like during discovery.
    let _device = bus.add_device(MAC, "Test Hearing Device", false);

    let manager = BluetoothManager::start(manager_settings_with_filters(
        &bus.address,
        &["Test Hearing Device", "R-Phonak hearing aid"],
    ))
    .expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // The pre-fix monitor dropped this device (is_asha false at
    // Discovery time); the fix reports it as a candidate.
    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceAdded")),
            10_000
        ),
        "a configured-name device must be reported at discovery time: {:?}",
        event_kinds(&events)
    );
    //... but NEVER ready: services unresolved, no characteristics.
    assert!(!event_kinds(&events)
        .iter()
        .any(|k| k.contains("DeviceReady")));
    manager.shutdown();
}

#[test]
fn unmatched_unresolved_device_is_not_reported() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let _device = bus.add_device(MAC2, "Some Random Phone", false);

    let manager = BluetoothManager::start(manager_settings_with_filters(
        &bus.address,
        &["Test Hearing Device"],
    ))
    .expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        event_kinds(&events).is_empty(),
        "an unmatched, non-ASHA device must not be reported: {:?}",
        event_kinds(&events)
    );
    manager.shutdown();
}

#[test]
fn connected_resolved_without_asha_characteristics_is_never_ready() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    // A name-matched device that connects and resolves services but
    // Exposes NO ASHA characteristics (a name collision with a
    // Non-ASHA device): reported as a candidate, NEVER ready.
    let device = bus.add_device(MAC, "Test Hearing Device", false);
    let manager = BluetoothManager::start(manager_settings_with_filters(
        &bus.address,
        &["Test Hearing Device"],
    ))
    .expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceAdded")),
        10_000
    ));
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        !event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceReady")),
        "connected+resolved WITHOUT the five ASHA characteristics must never be ready: {:?}",
        event_kinds(&events)
    );

    // Delayed characteristic resolution (the real aid's services
    // Appear after the GATT profile registers): NOW it becomes ready —
    // The validation is a gate, not a permanent rejection.
    let _chars = bus.add_asha_characteristics(&device);
    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceReady")),
            10_000
        ),
        "delayed ASHA characteristic resolution must produce readiness: {:?}",
        event_kinds(&events)
    );
    manager.shutdown();
}

#[test]
fn asha_verified_device_is_reported_even_without_a_name_filter() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    // Full ASHA shape (five characteristics) but a name that matches
    // NOTHING: the pre-fix behavior (ASHA-verified devices are always
    // Candidates) must be preserved.
    let _device = add_asha(&bus, MAC, "Unconfigured Aid", true, true);

    let manager = BluetoothManager::start(manager_settings_with_filters(
        &bus.address,
        &["Completely Different Name"],
    ))
    .expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceReady")),
        10_000
    ));
    manager.shutdown();
}

// ---------------------------------------------------------------------
// ObjectManager path layouts (the hardware fix)
// ---------------------------------------------------------------------
// Stock bluetoothd serves org.freedesktop.DBus.ObjectManager at the
// Bus ROOT ("/"), not at /org/bluez — the layout the Python manager's
// `busctl... org.bluez /... GetManagedObjects` always queried. A
// Manager that hardcodes /org/bluez gets UnknownMethod on real
// Hardware, sees NO devices at all (discovery signals arrive but the
// Re-enumeration after every signal fails), and the failure was
// Silent. These tests pin both layouts.

#[test]
fn root_object_manager_startup_enumeration_sees_preexisting_device() {
    // THE hardware scenario: a bonded hearing aid is ALREADY in the
    // BlueZ tree when the manager starts (paired devices persist), not
    // Yet connected. The startup enumeration must see it, match it by
    // Its configured NAME (services not resolved — no GATT yet) and
    // Report it as a candidate.
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start_root_om();
    let _adapter = bus.add_manager_interfaces();
    // Paired, disconnected, unresolved: exactly the user's tree state.
    let _device = bus.add_device(MAC, "Example Hearing Aid", true);

    let manager = BluetoothManager::start(manager_settings_with_filters(
        &bus.address,
        &["Example Hearing Aid"],
    ))
    .expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceAdded")),
            10_000
        ),
        "the pre-existing paired device must be reported by the STARTUP \
         enumeration against a root-path ObjectManager; events: {:?}",
        event_kinds(&events)
    );
    manager.shutdown();
}

#[test]
fn root_object_manager_properties_changed_reaches_readiness() {
    // The 13:25:55 sequence from the hardware log: the hearing aid
    // Connects and resolves AFTER startup. Every PropertiesChanged
    // Re-enumeration goes through the root-path ObjectManager — the
    // Exact call that failed with UnknownMethod before the fix.
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start_root_om();
    let _adapter = bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // Connected first, services resolve next — both re-enumerate via
    // The root ObjectManager.
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));
    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceReady")),
            10_000
        ),
        "the connected+resolved ASHA device must reach readiness through \
         root-path re-enumeration; events: {:?}",
        event_kinds(&events)
    );
    manager.shutdown();
}

#[test]
fn interfaces_added_signal_from_root_object_manager_is_absorbed() {
    // New-object discovery on the stock-bluetoothd layout: the
    // InterfacesAdded signal is emitted from the bus ROOT — the
    // Monitor's subscription must be path-unconstrained to see it.
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start_root_om();
    let _adapter = bus.add_manager_interfaces();

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    let device = bus.add_device(MAC, "LeftHA", false);
    let _chars = bus.add_asha_characteristics(&device);
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));
    // Announce the new object the way bluetoothd does: an
    // InterfacesAdded signal FROM THE ROOT ObjectManager.
    bus.emit_interfaces_added(&device, "org.bluez.Device1");
    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceReady")),
            10_000
        ),
        "InterfacesAdded emitted from the root-path ObjectManager must be \
         received and absorbed; events: {:?}",
        event_kinds(&events)
    );
    manager.shutdown();
}

#[test]
fn interfaces_added_signal_from_org_bluez_path_is_absorbed() {
    // The same path-unconstrained subscription must keep working
    // Against the /org/bluez ObjectManager layout (the classic mock
    // And any daemon that serves it there).
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let _adapter = bus.add_manager_interfaces();

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    let device = bus.add_device(MAC, "LeftHA", false);
    let _chars = bus.add_asha_characteristics(&device);
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));
    bus.emit_interfaces_added(&device, "org.bluez.Device1");
    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceReady")),
            10_000
        ),
        "InterfacesAdded emitted from the /org/bluez ObjectManager must \
         still be received; events: {:?}",
        event_kinds(&events)
    );
    manager.shutdown();
}

// Repro probe: a full manager on the mock bus, the device
// Ready, then a Volume-characteristic write exactly as the app's
// Post-connect tail issues it.
#[test]
fn manager_writes_the_volume_characteristic_after_ready() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", true, true);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceReady")),
        10000
    ));

    let uuid = asha_sink::side::uuids::ASHA_VOLUME;
    match manager.write_characteristic(MAC, uuid, &[0xd8], false, None) {
        asha_bluetooth::gatt::WriteResult::Confirmed => {}
        other => panic!("volume write not confirmed: {other:?}; device={device}"),
    }
    // The mock recorded the write.
    assert!(bus
        .writes()
        .iter()
        .any(|(p, v)| p.contains("dev_") && *v == vec![0xd8]));
    manager.shutdown();
}

// The regression: the notify subscription's callback runs on
// The subscription thread — and the production chain (the aid's
// AudioStatus Start ack -> on_side_start_status -> the post-Start
// Volume re-assert) makes BLOCKING zbus calls from exactly there.
// Zbus's blocking layer block_on's on its own global multi-thread
// Runtime; under the old notify loop (the callback invoked INSIDE the
// Thread's ambient rt.block_on context) that panicked "Cannot start a
// Runtime from within a runtime" on real hardware, killing the
// Notification routing the moment streaming began. The callback must
// Now run OUTSIDE any runtime context.
#[test]
fn notify_callback_may_make_blocking_zbus_calls() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = bus.add_device(MAC, "LeftHA", true);
    let chars = bus.add_asha_characteristics(&device);
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    bus.set_property(&device, "org.bluez.Device1", "ServicesResolved", ov(true));

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });
    assert!(wait_for(
        || event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceReady")),
        10000
    ));

    // Subscribe with a callback that creates a whole blocking
    // Connection (zbus::utils::block_on internally — the exact call
    // Class that panicked), then reports the received bytes.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let bus_address = bus.address.clone();
    let sub = manager
        .gatt()
        .start_notify(
            MAC,
            asha_sink::side::uuids::ASHA_AUDIO_STATUS,
            std::sync::Arc::new(move |bytes: Vec<u8>| {
                let conn = zbus::blocking::connection::Builder::address(bus_address.as_str())
                    .expect("builder")
                    .build()
                    .expect("blocking connection from the notify callback");
                drop(conn);
                tx.send(bytes).expect("callback channel alive");
            }),
        )
        .expect("subscribe");

    // Let the subscription's match rule land before the first
    // Emission (the signal is one-shot; a race would drop it — the
    // Existing notify test's documented hazard).
    std::thread::sleep(std::time::Duration::from_millis(300));

    // Emit one Value change on the subscribed characteristic.
    bus.set_property(
        &chars[asha_sink::side::uuids::ASHA_AUDIO_STATUS],
        "org.bluez.GattCharacteristic1",
        "Value",
        ov(vec![0x00u8]),
    );
    // The callback ran (with the blocking call inside it): the bytes
    // Arrived. Under the old structure the notify thread panicked
    // Before invoking the callback and this receive times out.
    let received = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the notification reached the callback (no runtime panic)");
    assert_eq!(received, vec![0x00u8]);

    sub.stop();
    manager.shutdown();
}

/// Start a manager against a fresh mock bus with one known, disconnected
/// ASHA device (the pair gate is off, the shipped default).
fn connect_rig() -> (MockBus, std::sync::Arc<BluetoothManager>, String) {
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));
    (bus, manager, device)
}

/// BlueZ answers a timeout / abort on `Connect` while the link came up
/// anyway: that is a SUCCESS, not a failure to escalate (cooldown,
/// removal, controller off/on recovery).
#[test]
fn a_connect_error_with_the_link_up_is_a_success() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, manager, device) = connect_rig();
    assert!(bus.fail_next_connect(MAC, "br-connection-canceled", true));
    let started = std::time::Instant::now();
    assert!(
        manager.connect_device(MAC).is_ok(),
        "the link is up: the reported failure must not stand"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "confirmed on the first re-check, not after the whole window"
    );
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &device && m == "Connect")
            .count(),
        1,
        "no second Connect is issued on top of the one that raced"
    );
    manager.shutdown();
}

/// `InProgress` means an earlier attempt is still resolving: wait for it
/// instead of failing (and instead of stacking another Connect). The link
/// is raised at 3 s — PAST the 2 s window an ordinary failure gets — so
/// this only passes if the longer in-progress window really applies (the
/// kind is taken from the typed error, not from rendered text).
#[test]
fn a_connect_in_progress_waits_for_the_earlier_attempt() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, manager, device) = connect_rig();
    assert!(bus.fail_next_connect(MAC, "Operation already in progress", false));
    let started = std::time::Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(3000));
            bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
        });
        manager.connect_device(MAC)
    });
    assert!(result.is_ok(), "the earlier attempt completed: {result:?}");
    assert!(started.elapsed() >= Duration::from_millis(2500));
    manager.shutdown();
}

/// The same link-up at 3 s does NOT rescue an ORDINARY failure: its window
/// is the short one (proves the two windows are really different).
#[test]
fn an_ordinary_failure_does_not_get_the_long_window() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, manager, device) = connect_rig();
    assert!(bus.fail_next_connect(MAC, "br-connection-page-timeout", false));
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(3000));
            bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
        });
        manager.connect_device(MAC)
    });
    assert!(
        result.is_err(),
        "outside the 2 s re-check an ordinary failure stands"
    );
    manager.shutdown();
}

/// The classified API carries the TYPED reason the retry policies act on.
#[test]
fn the_classified_connect_reports_the_failure_kind() {
    use asha_bluetooth::connect_failure::ConnectFailureKind as K;
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, manager, _device) = connect_rig();

    // An adapter that is not ready: reported at once (nothing to
    // re-check — no link can exist), kind NotReady.
    assert!(bus.fail_next_connect(MAC, "Resource Not Ready", false));
    let started = std::time::Instant::now();
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, K::NotReady, "{failure}");
    assert!(
        started.elapsed() < Duration::from_millis(1200),
        "no re-check window for NotReady: {:?}",
        started.elapsed()
    );

    // The host's own aborted attempt.
    assert!(bus.fail_next_connect(MAC, "le-connection-abort-by-local", false));
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, K::AbortedLocally, "{failure}");

    // Anything else is a refusal.
    assert!(bus.fail_next_connect(MAC, "br-connection-page-timeout", false));
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, K::Refused, "{failure}");

    // And the legacy API still answers a plain error for the same cases.
    assert!(bus.fail_next_connect(MAC, "Resource Not Ready", false));
    assert!(manager.connect_device(MAC).is_err());
    manager.shutdown();
}

/// A real failure still fails — after the bounded re-check, never hanging.
#[test]
fn a_genuine_connect_failure_still_fails_within_the_bound() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (bus, manager, _device) = connect_rig();
    assert!(bus.fail_next_connect(MAC, "le-connection-abort-by-local", false));
    let started = std::time::Instant::now();
    assert!(manager.connect_device(MAC).is_err());
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(1800) && took < Duration::from_secs(6),
        "re-checked for ~2 s then failed: {took:?}"
    );
    manager.shutdown();
}

/// Explicit manual pairing through the single manager/pair gate:
/// one Pair for an unpaired device, actual-connected probe success,
/// no repeat traffic once bonded+connected, fail-closed refusal for a
/// missing device, and unknown errors returned as Err.
#[test]
fn manager_manual_pair_device_uses_the_shared_gate_and_verifies_connection() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = bus.add_device(MAC, "LeftHA", false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));
    // First submission: unpaired -> exactly one Pair, then connected.
    assert_eq!(manager.manual_pair_device(MAC, true), Ok(true));
    assert!(
        bus.calls().iter().any(|(p, m)| p == &device && m == "Pair"),
        "unpaired manual pairing issues Pair"
    );
    assert_eq!(manager.is_device_connected_probe(MAC), Some(true));
    let pair_calls = bus
        .calls()
        .iter()
        .filter(|(p, m)| p == &device && m == "Pair")
        .count();
    // Second call: bonded + already connected -> no additional traffic.
    assert_eq!(manager.manual_pair_device(MAC, true), Ok(true));
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &device && m == "Pair")
            .count(),
        pair_calls,
        "no duplicate Pair"
    );
    assert!(
        !bus.calls()
            .iter()
            .any(|(p, m)| p == &device && m == "Connect"),
        "a bonded already-connected device needs no Connect"
    );
    // Missing device / unknown state: fail closed without traffic.
    let before = bus.calls().len();
    assert_eq!(
        manager.manual_pair_device("99:88:77:66:55:44", true),
        Ok(false)
    );
    assert_eq!(bus.calls().len(), before, "fail-closed: no traffic");

    // Unresolved backend error is an Err (the workflow's sticky
    // fail-closed input) rather than a definitive refusal.
    let device2 = bus.add_device(MAC2, "RightHA", false);
    assert!(wait_for(|| manager.device(MAC2).is_some(), 5000));
    bus.state.lock().unwrap().pair_behavior.insert(
        device2.clone(),
        common::MethodBehavior::Error("unclassified backend failure".to_owned()),
    );
    let result = manager.manual_pair_device(MAC2, true);
    assert!(
        result.is_err(),
        "unresolved outcome must be Err: {result:?}"
    );
    manager.shutdown();
}
