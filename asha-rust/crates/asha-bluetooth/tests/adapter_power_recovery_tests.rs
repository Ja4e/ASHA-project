// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic adapter power-off/power-on recovery tests on the
//! private mock BlueZ bus. Covers the state machine, discovery
//! restoration, reconnect suspension/resumption, single-flight Connect
//! reconciliation and the removal/BlueZ-restart/adapter-recreation races.

use asha_mock_bluez::{ov, AdapterState, MockBus};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_bluetooth::connect_failure::ConnectFailureKind;
use asha_bluetooth::manager::{AdapterPowerState, BluetoothManager, ManagerEvent, ManagerSettings};

static BUS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const MAC: &str = "AA:BB:CC:DD:EE:FF";
const MAC2: &str = "11:22:33:44:55:66";

fn wait_for(mut pred: impl FnMut() -> bool, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

fn manager_settings(address: &str) -> ManagerSettings {
    ManagerSettings {
        bus_address: Some(address.to_owned()),
        scan_reconcile_interval_s: 0.05,
        ..ManagerSettings::default()
    }
}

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

fn add_asha_and_announce(bus: &MockBus, mac: &str, name: &str) -> String {
    let path = add_asha(bus, mac, name, false, false);
    bus.emit_interfaces_added(&path, "org.bluez.Device1");
    path
}

fn connect_calls(bus: &MockBus, mac: &str) -> usize {
    let path = bus.device_path_of(mac).unwrap_or_else(|| {
        format!(
            "/org/bluez/hci0/dev_{}",
            mac.replace(':', "_").to_ascii_uppercase()
        )
    });
    bus.calls()
        .iter()
        .filter(|(p, m)| p == &path && m == "Connect")
        .count()
}

fn start_calls(bus: &MockBus) -> usize {
    bus.calls()
        .iter()
        .filter(|(p, m)| p == "/org/bluez/hci0" && m == "StartDiscovery")
        .count()
}

fn stop_calls(bus: &MockBus) -> usize {
    bus.calls()
        .iter()
        .filter(|(p, m)| p == "/org/bluez/hci0" && m == "StopDiscovery")
        .count()
}

fn record_events(manager: &BluetoothManager) -> Arc<Mutex<Vec<ManagerEvent>>> {
    let events: Arc<Mutex<Vec<ManagerEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(e.clone());
    });
    events
}

fn reconnected_count(events: &Arc<Mutex<Vec<ManagerEvent>>>, mac: &str) -> usize {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, ManagerEvent::Reconnected { mac: m } if m == mac))
        .count()
}

fn silence_adapter_state(
    bus: &MockBus,
    adapter: &Arc<Mutex<AdapterState>>,
    powered: bool,
    power_state: &str,
) {
    {
        let mut a = adapter.lock().unwrap();
        a.powered = powered;
        a.power_state = power_state.to_owned();
        if !powered {
            a.discovering = false;
        }
    }
    {
        let mut state = bus.state.lock().unwrap();
        if let Some(props) = state
            .objects
            .get_mut("/org/bluez/hci0")
            .and_then(|ifaces| ifaces.get_mut("org.bluez.Adapter1"))
        {
            props.insert("Powered".to_owned(), ov(powered));
            props.insert("PowerState".to_owned(), ov(power_state.to_owned()));
            if !powered {
                props.insert("Discovering".to_owned(), ov(false));
            }
        }
    }
}

#[test]
fn no_connect_is_dispatched_while_adapter_powered_off() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    let failure = manager
        .connect_device_classified(MAC)
        .expect_err("Connect must be refused while Powered=false");
    assert_eq!(failure.kind, ConnectFailureKind::NotReady);
    assert!(manager.connect_device(MAC).is_err());
    assert_eq!(connect_calls(&bus, MAC), 0, "no Connect while off");
    assert!(
        !bus.calls().iter().any(|(_, m)| m == "Pair"),
        "pair gate/Connect not dispatched while off"
    );

    // Direct state mutation without a PropertiesChanged signal is also
    // caught by the authoritative live probe.
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    silence_adapter_state(&bus, &adapter, false, "off");
    let failure = manager
        .connect_device_classified(MAC)
        .expect_err("live probe must catch off adapter even without signal");
    assert_eq!(failure.kind, ConnectFailureKind::NotReady);
    assert_eq!(connect_calls(&bus, MAC), 0);
    manager.shutdown();
}

#[test]
fn manager_starts_with_adapter_off_and_power_on_after_shutdown_recovers() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    // Adapter is already powered off BEFORE the manager starts (startup
    // in an OFF-shutdown state).
    silence_adapter_state(&bus, &adapter, false, "off");

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        3000
    ));
    assert!(!manager.discovery_owned());
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::NotReady);
    assert_eq!(connect_calls(&bus, MAC), 0);
    assert_eq!(start_calls(&bus), 0);

    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    assert!(manager.connect_device_classified(MAC).is_ok());
    assert_eq!(connect_calls(&bus, MAC), 1);
    manager.shutdown();
}

#[test]
fn worker_suspended_while_off_resumes_promptly_on_power_on_without_connect_while_off() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.backoff.initial_delay_s = 0.05;
    settings.backoff.max_delay_s = 0.2;
    settings.backoff.retry_attempts = 1;
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        connect_calls(&bus, MAC),
        0,
        "worker must stay suspended while off"
    );
    assert!(
        manager.reconnect_active(MAC),
        "suspended worker stays pending"
    );

    let started = Instant::now();
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(|| reconnected_count(&events, MAC) >= 1, 5000));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "resume must be event-driven and prompt: {:?}",
        started.elapsed()
    );
    assert!(wait_for(|| !manager.reconnect_active(MAC), 2000));
    assert_eq!(connect_calls(&bus, MAC), 1);
    manager.shutdown();
}

#[test]
fn suspended_backoff_timer_does_not_advance_while_off_or_reset_history() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_failure_recheck_s = 0.0;
    settings.backoff.mode = "incremental".into();
    settings.backoff.initial_delay_s = 0.1;
    settings.backoff.backoff_multiplier = 10.0;
    settings.backoff.max_delay_s = 5.0;
    settings.backoff.max_attempts = 5;
    settings.backoff.retry_attempts = 1;
    settings.backoff.immediate_first = true;
    assert!(bus.fail_next_connect(MAC, "br-connection-page-timeout", false));
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    // First attempt fails immediately -> next backoff is 1.0s (0.1 * 10).
    assert!(wait_for(|| connect_calls(&bus, MAC) == 1, 3000));
    std::thread::sleep(Duration::from_millis(150));

    // Power off during the 1.0s backoff: the timer is suspended.
    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        connect_calls(&bus, MAC),
        1,
        "suspended backoff must not fire while the adapter is off"
    );
    assert!(manager.reconnect_active(MAC));

    // Power on: the preserved backoff (not reset to initial 0.1s)
    // continues; history (attempt count) is retained.
    let resumed_at = Instant::now();
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(|| connect_calls(&bus, MAC) >= 2, 5000));
    let waited = resumed_at.elapsed();
    assert!(
        waited >= Duration::from_millis(350),
        "backoff timer must resume remaining delay, not reset to initial: waited {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(4),
        "resumed backoff should be prompt after remaining delay: {waited:?}"
    );
    assert!(wait_for(|| reconnected_count(&events, MAC) >= 1, 3000));
    manager.shutdown();
}

#[test]
fn pending_connect_completion_after_adapter_generation_change_is_rejected() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_timeout_s = 5.0;
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    let hold = bus.hold_next_connect(MAC).expect("device exists");
    let manager = Arc::new(manager);
    let mgr = Arc::clone(&manager);
    let caller = std::thread::spawn(move || mgr.connect_device_classified(MAC));

    assert!(wait_for(
        || bus.calls().iter().any(|(_, m)| m == "Connect"),
        3000
    ));
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert_eq!(bus.concurrent_connects(MAC), 1);

    // Generation changes while Connect is pending.
    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    let result = caller.join().expect("caller thread");
    assert!(
        result.is_err(),
        "pending operation must be invalidated by the generation change"
    );

    // Old completion arrives later: it must be rejected without
    // mutating state or publishing a reconnect.
    hold.complete_ok();
    assert!(wait_for(|| bus.concurrent_connects(MAC) == 0, 3000));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert_eq!(reconnected_count(&events, MAC), 0);
    assert_eq!(
        manager.device(MAC).map(|d| d.connected),
        Some(false),
        "stale success must not flip state"
    );

    // A new-generation Connect is allowed once the stale operation is
    // gone (never two outstanding operations at once for the device).
    assert!(manager.connect_device_classified(MAC).is_ok());
    assert_eq!(connect_calls(&bus, MAC), 2);
    assert_eq!(bus.max_concurrent_connects(MAC), 1);
    manager.shutdown();
}

#[test]
fn timeout_then_actual_success_reconciles_without_a_second_connect() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    let device2 = add_asha(&bus, MAC2, "RightHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_timeout_s = 0.5;
    settings.dbus.connect_failure_recheck_s = 0.0;
    let manager = BluetoothManager::start(settings).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    // Case 1: timeout, then the authoritative BlueZ state says connected.
    let hold = bus.hold_next_connect(MAC).expect("device exists");
    let started = Instant::now();
    let failure = manager
        .connect_device_classified(MAC)
        .expect_err("reply timeout");
    assert_eq!(failure.kind, ConnectFailureKind::Timeout);
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert_eq!(connect_calls(&bus, MAC), 1);
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    assert!(manager.connect_device_classified(MAC).is_ok());
    assert_eq!(
        connect_calls(&bus, MAC),
        1,
        "reconciled success must not dispatch a second Connect"
    );
    hold.complete_ok();
    assert!(wait_for(|| bus.concurrent_connects(MAC) == 0, 3000));

    // Case 2: timeout, then the abandoned Connect call actually
    // completes successfully (no second Connect is ever issued).
    let hold2 = bus.hold_next_connect(MAC2).expect("device2 exists");
    let failure = manager
        .connect_device_classified(MAC2)
        .expect_err("reply timeout");
    assert_eq!(failure.kind, ConnectFailureKind::Timeout);
    assert_eq!(connect_calls(&bus, MAC2), 1);
    let manager = Arc::new(manager);
    let mgr = Arc::clone(&manager);
    let waiter = std::thread::spawn(move || mgr.connect_device_classified(MAC2));
    std::thread::sleep(Duration::from_millis(100));
    hold2.complete_ok();
    let result = waiter.join().expect("waiter thread");
    assert!(
        result.is_ok(),
        "late actual success must reconcile: {result:?}"
    );
    assert_eq!(connect_calls(&bus, MAC2), 1);
    assert_eq!(bus.max_concurrent_connects(MAC2), 1);
    assert_eq!(bus.max_concurrent_connects(MAC), 1);
    let _ = adapter;
    let _ = device2;
    manager.shutdown();
}

#[test]
fn transient_connected_while_connect_pending_does_not_mask_failed_reply() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_timeout_s = 5.0;
    settings.dbus.connect_failure_recheck_s = 0.1;
    let manager = Arc::new(BluetoothManager::start(settings).expect("manager start"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    let hold = bus.hold_next_connect(MAC).expect("device exists");
    let mgr = Arc::clone(&manager);
    let caller = std::thread::spawn(move || mgr.connect_device_classified(MAC));
    assert!(wait_for(|| connect_calls(&bus, MAC) == 1, 3000));
    assert_eq!(bus.concurrent_connects(MAC), 1);

    // BlueZ reports Connected=true while the Connect reply is still
    // pending (a link that comes up transiently before aborting).
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    std::thread::sleep(Duration::from_millis(350));
    assert!(
        !caller.is_finished(),
        "Connected=true must not complete the caller before the Connect reply"
    );

    // The link drops and the actual Connect reply reports abort-by-local:
    // the waiter must receive the classified failure, not a stale success,
    // so the reconnect worker keeps retrying.
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(false));
    hold.complete_error("le-connection-abort-by-local");
    let result = caller.join().expect("caller thread");
    let failure = result.expect_err("failed Connect reply must not be masked");
    assert_eq!(failure.kind, ConnectFailureKind::AbortedLocally);
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert_eq!(bus.max_concurrent_connects(MAC), 1);
    manager.shutdown();
}

#[test]
fn pending_connected_success_reply_returns_ok_without_second_connect() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_timeout_s = 2.0;
    let manager = Arc::new(BluetoothManager::start(settings).expect("manager start"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    let hold = bus.hold_next_connect(MAC).expect("device exists");
    let mgr = Arc::clone(&manager);
    let caller = std::thread::spawn(move || mgr.connect_device_classified(MAC));
    assert!(wait_for(|| connect_calls(&bus, MAC) == 1, 3000));
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!caller.is_finished(), "wait for the actual Connect reply");
    hold.complete_ok();
    let result = caller.join().expect("caller thread");
    assert!(result.is_ok(), "actual Connect success: {result:?}");
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert_eq!(bus.max_concurrent_connects(MAC), 1);
    manager.shutdown();
}

#[test]
fn pending_connected_times_out_unresolved_when_link_drops() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_timeout_s = 0.5;
    let manager = Arc::new(BluetoothManager::start(settings).expect("manager start"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    let hold = bus.hold_next_connect(MAC).expect("device exists");
    let mgr = Arc::clone(&manager);
    let caller = std::thread::spawn(move || mgr.connect_device_classified(MAC));
    assert!(wait_for(|| connect_calls(&bus, MAC) == 1, 3000));
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    std::thread::sleep(Duration::from_millis(300));
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(false));
    let result = caller.join().expect("caller thread");
    let failure = result.expect_err("reply timeout with dropped link is unresolved");
    assert_eq!(failure.kind, ConnectFailureKind::Timeout);
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert_eq!(bus.concurrent_connects(MAC), 1);
    hold.complete_error("le-connection-abort-by-local");
    assert!(wait_for(|| bus.concurrent_connects(MAC) == 0, 3000));
    manager.shutdown();
}

#[test]
fn in_progress_reconciles_without_stacking_a_second_connect() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_in_progress_recheck_s = 2.0;
    settings.dbus.connect_timeout_s = 2.0;
    assert!(bus.fail_next_connect(MAC, "Operation already in progress", false));
    let manager = Arc::new(BluetoothManager::start(settings).expect("manager start"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    let (r1, r2) = std::thread::scope(|scope| {
        let m1 = Arc::clone(&manager);
        let m2 = Arc::clone(&manager);
        let h1 = scope.spawn(move || m1.connect_device_classified(MAC));
        let h2 = scope.spawn(move || m2.connect_device_classified(MAC));
        std::thread::sleep(Duration::from_millis(250));
        // Unresolved InProgress: exactly one Connect dispatched and the
        // second caller waits/reconciles instead of stacking one.
        assert_eq!(connect_calls(&bus, MAC), 1);
        assert_eq!(bus.max_concurrent_connects(MAC), 1);
        bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
        (h1.join().expect("caller1"), h2.join().expect("caller2"))
    });
    assert!(r1.is_ok(), "first caller reconciled: {r1:?}");
    assert!(r2.is_ok(), "second caller reconciled: {r2:?}");
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert_eq!(bus.max_concurrent_connects(MAC), 1);
    let _ = adapter;
    manager.shutdown();
}

#[test]
fn removal_after_power_off_notification_preserves_suspended_worker_and_recovers() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.backoff.initial_delay_s = 0.05;
    settings.backoff.max_delay_s = 0.2;
    settings.backoff.retry_attempts = 1;
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    // Powered=false notification first, then device removed.
    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));
    assert!(bus.remove_device_object(MAC));
    assert!(wait_for(|| manager.device(MAC).is_none(), 5000));
    assert!(wait_for(
        || events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ManagerEvent::DeviceRemoved { mac } if mac == MAC)),
        5000
    ));
    assert_eq!(connect_calls(&bus, MAC), 0, "no reconnect loop while off");
    assert!(
        manager.reconnect_active(MAC),
        "adapter-induced removal must not cancel the suspended worker/history"
    );

    // Device re-appears, adapter powers on: pending reconnect resumes
    // and succeeds with identity preserved.
    let _path = add_asha_and_announce(&bus, MAC, "LeftHA");
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| reconnected_count(&events, MAC) >= 1, 5000));
    assert!(connect_calls(&bus, MAC) >= 1);
    manager.shutdown();
}

#[test]
fn removal_before_power_off_notification_is_adapter_induced() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.backoff.initial_delay_s = 0.05;
    settings.backoff.max_delay_s = 0.2;
    settings.backoff.retry_attempts = 1;
    let manager = Arc::new(BluetoothManager::start(settings).expect("manager start"));
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    let hold = bus.hold_next_connect(MAC).expect("device exists");
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(wait_for(|| connect_calls(&bus, MAC) == 1, 3000));
    assert_eq!(bus.concurrent_connects(MAC), 1);

    // Adapter loses power on its object WITHOUT emitting the
    // Powered=false notification yet; the device removal signal arrives
    // first (the reverse ordering race).
    silence_adapter_state(&bus, &adapter, false, "off");
    assert!(bus.remove_device_object(MAC));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| manager.device(MAC).is_none(), 5000));
    assert!(wait_for(
        || events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ManagerEvent::DeviceRemoved { mac } if mac == MAC)),
        5000
    ));
    assert_eq!(connect_calls(&bus, MAC), 1);
    assert!(
        manager.reconnect_active(MAC),
        "removal-before-notification must preserve the suspended worker"
    );

    // Late notification arrives; old pending completion is rejected.
    bus.set_adapter_power(&adapter, false, Some("off"));
    hold.complete_ok();
    assert!(wait_for(|| bus.concurrent_connects(MAC) == 0, 3000));
    assert_eq!(connect_calls(&bus, MAC), 1);

    // Reappear + power on -> recovered.
    let _path = add_asha_and_announce(&bus, MAC, "LeftHA");
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| reconnected_count(&events, MAC) >= 1, 5000));
    manager.shutdown();
}

#[test]
fn bluez_restart_while_adapter_off_and_adapter_recreation_recover() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 3000));

    // Adapter OFF, then BlueZ restarts (owner vanish + return) while
    // still OFF.
    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| !manager.discovery_owned(), 3000));
    let starts_before = start_calls(&bus);
    bus.release_bluez_name();
    bus.reacquire_bluez_name();
    assert!(wait_for(
        || events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ManagerEvent::BluezRestarted { .. })),
        5000
    ));
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        manager.adapter_state(),
        AdapterPowerState::Off,
        "BlueZ restart must not resurrect an OFF adapter"
    );
    assert_eq!(
        start_calls(&bus),
        starts_before,
        "no discovery while still off"
    );
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::NotReady);
    assert_eq!(connect_calls(&bus, MAC), 0);

    // Power on after the restart: discovery + Connect recover.
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    assert!(manager.connect_device_classified(MAC).is_ok());

    // Adapter object removal/recreation.
    bus.remove_adapter();
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| !manager.discovery_owned(), 3000));
    bus.restore_adapter();
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    manager.shutdown();
}

#[test]
fn two_devices_recover_simultaneously_after_power_on() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    add_asha(&bus, MAC2, "RightHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.backoff.initial_delay_s = 0.05;
    settings.backoff.max_delay_s = 0.2;
    settings.backoff.retry_attempts = 1;
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    let hold1 = bus.hold_next_connect(MAC).expect("left");
    let hold2 = bus.hold_next_connect(MAC2).expect("right");
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_secondary(MAC2, "RightHA"));
    assert!(manager.reconnect_active(MAC));
    assert!(manager.reconnect_active(MAC2));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(connect_calls(&bus, MAC), 0);
    assert_eq!(connect_calls(&bus, MAC2), 0);

    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || connect_calls(&bus, MAC) == 1 && connect_calls(&bus, MAC2) == 1,
        5000
    ));
    assert_eq!(bus.concurrent_connects(MAC), 1);
    assert_eq!(bus.concurrent_connects(MAC2), 1);
    hold1.complete_ok();
    hold2.complete_ok();
    assert!(wait_for(
        || reconnected_count(&events, MAC) >= 1 && reconnected_count(&events, MAC2) >= 1,
        5000
    ));
    assert_eq!(bus.max_concurrent_connects(MAC), 1);
    assert_eq!(bus.max_concurrent_connects(MAC2), 1);
    assert!(wait_for(
        || !manager.reconnect_active(MAC) && !manager.reconnect_active(MAC2),
        3000
    ));
    manager.shutdown();
}

#[test]
fn discovery_restoration_has_no_duplicate_start_discovery() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 3000));
    assert_eq!(start_calls(&bus), 1);

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| !manager.discovery_owned(), 3000));
    assert_eq!(start_calls(&bus), 1);

    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    // Let the event/scanner reconciliation settle; restoration must be
    // exactly one StartDiscovery (after a pending StopDiscovery release).
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(start_calls(&bus), 2);
    assert!(stop_calls(&bus) >= 1);
    assert!(adapter.lock().unwrap().discovering);

    // Duplicate power/on property signals and repeated discovery
    // requests must not create a second owned session.
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(manager.request_discovery());
    assert!(manager.request_discovery());
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(start_calls(&bus), 2);
    assert!(manager.discovery_owned());
    manager.shutdown();
}

#[test]
fn repeated_off_on_cycles_preserve_generation_and_recover_each_time() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 3000));
    let mut previous_generation = manager.adapter_generation();

    for cycle in 0..3 {
        bus.set_adapter_power(&adapter, false, Some("off"));
        assert!(wait_for(
            || manager.adapter_state() == AdapterPowerState::Off,
            5000
        ));
        assert!(wait_for(|| !manager.discovery_owned(), 3000));
        let generation = manager.adapter_generation();
        assert!(
            generation > previous_generation,
            "cycle {cycle}: generation must advance on power-off"
        );
        let connects_before = connect_calls(&bus, MAC);
        let failure = manager.connect_device_classified(MAC).unwrap_err();
        assert_eq!(failure.kind, ConnectFailureKind::NotReady);
        assert_eq!(
            connect_calls(&bus, MAC),
            connects_before,
            "cycle {cycle}: no Connect while off"
        );

        bus.set_adapter_power(&adapter, true, Some("on"));
        assert!(wait_for(
            || manager.adapter_state() == AdapterPowerState::Ready,
            5000
        ));
        assert!(wait_for(|| manager.discovery_owned(), 5000));
        assert!(manager.connect_device_classified(MAC).is_ok());
        let generation_after = manager.adapter_generation();
        assert!(
            generation_after > generation,
            "cycle {cycle}: generation must advance on power-on"
        );
        previous_generation = generation_after;
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        start_calls(&bus),
        4,
        "initial start + exactly one restored StartDiscovery per cycle"
    );
    manager.shutdown();
}

#[test]
fn multiple_adapters_track_preferred_and_fall_back_on_removal() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let hci0 = bus.add_manager_interfaces();
    let hci1 = bus.add_adapter_at("/org/bluez/hci1", true, Some("on"));
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 3000));
    assert_eq!(
        manager.monitor_adapter_path_dbg().as_deref(),
        Some("/org/bluez/hci0"),
        "configured default adapter is preferred"
    );

    // Signals on a non-tracked adapter must not change the tracked
    // adapter's authoritative state.
    bus.set_adapter_power_at("/org/bluez/hci1", &hci1, false, Some("off"));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(manager.adapter_state(), AdapterPowerState::Ready);
    assert!(manager.discovery_owned());

    // Removing the tracked adapter falls back deterministically to the
    // remaining adapter object instead of losing adapter state forever.
    bus.remove_adapter();
    assert!(wait_for(
        || manager.monitor_adapter_path_dbg().as_deref() == Some("/org/bluez/hci1"),
        5000
    ));
    // The fallback adapter is powered on in the mock -> READY again.
    bus.set_adapter_power_at("/org/bluez/hci1", &hci1, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(
        || events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ManagerEvent::AdapterRemoved { .. }))
            .count()
            >= 1,
        3000
    ));
    assert!(hci0.lock().unwrap().powered);
    manager.shutdown();
}

fn add_asha_at(
    bus: &MockBus,
    adapter_path: &str,
    mac: &str,
    name: &str,
    connected: bool,
    resolved: bool,
) -> String {
    let device = bus.add_device_at(adapter_path, mac, name, false);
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
fn in_progress_unresolved_stays_blocked_until_connected_or_generation_change() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", false, false);
    add_asha(&bus, MAC2, "RightHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_in_progress_recheck_s = 0.2;
    settings.dbus.connect_failure_recheck_s = 0.0;
    settings.dbus.connect_timeout_s = 1.0;
    assert!(bus.fail_next_connect(MAC, "Operation already in progress", false));
    let manager = BluetoothManager::start(settings).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    // First call: InProgress, reconciled against Connected for 0.2s,
    // then returns InProgress while keeping the device blocked.
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::InProgress);
    assert_eq!(connect_calls(&bus, MAC), 1);

    // Subsequent calls while unresolved must NOT dispatch a second
    // Connect (even though the reconciliation window has elapsed).
    for _ in 0..3 {
        let started = Instant::now();
        let failure = manager.connect_device_classified(MAC).unwrap_err();
        assert_eq!(failure.kind, ConnectFailureKind::InProgress);
        assert_eq!(connect_calls(&bus, MAC), 1);
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "already-expired unresolved slot returns promptly without retrying Connect"
        );
    }

    // Authoritative Connected=true resolves the unresolved slot with no
    // extra Connect.
    bus.set_property(&device, "org.bluez.Device1", "Connected", ov(true));
    assert!(manager.connect_device_classified(MAC).is_ok());
    assert_eq!(connect_calls(&bus, MAC), 1);

    // Second device: unresolved InProgress blocks until an adapter
    // generation change (safe reset) unlocks a fresh generation.
    assert!(bus.fail_next_connect(MAC2, "Operation already in progress", false));
    let failure = manager.connect_device_classified(MAC2).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::InProgress);
    assert_eq!(connect_calls(&bus, MAC2), 1);
    let failure = manager.connect_device_classified(MAC2).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::InProgress);
    assert_eq!(connect_calls(&bus, MAC2), 1);

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    bus.set_adapter_power(&adapter, true, Some("on"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(manager.connect_device_classified(MAC2).is_ok());
    assert_eq!(connect_calls(&bus, MAC2), 2);
    manager.shutdown();
}

#[test]
fn shutdown_while_worker_suspended_is_prompt_and_cancel_stops_cleanly() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));

    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(connect_calls(&bus, MAC), 0);

    // Explicit cancel while suspended ends the worker promptly.
    manager.cancel_reconnect(MAC);
    assert!(wait_for(|| !manager.reconnect_active(MAC), 1000));

    // Re-suspend and shut down: shutdown joins promptly.
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    manager.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown must not wait out a suspended worker: {:?}",
        started.elapsed()
    );
    assert!(!manager.reconnect_active(MAC));
}

#[test]
fn shutdown_during_pending_reconnect_connect_is_prompt_and_silent() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.dbus.connect_timeout_s = 5.0;
    let manager = BluetoothManager::start(settings).expect("manager start");
    let events = record_events(&manager);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));

    let hold = bus.hold_next_connect(MAC).expect("device exists");
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(wait_for(|| connect_calls(&bus, MAC) == 1, 3000));
    assert_eq!(bus.concurrent_connects(MAC), 1);

    // The worker is parked in the single-flight Connect wait. Shutdown
    // must wake it promptly (not wait connect_timeout) and must not
    // publish a reconnect after stop.
    let started = Instant::now();
    manager.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "shutdown waited for the pending Connect timeout: {elapsed:?}"
    );
    hold.complete_ok();
    assert!(wait_for(|| bus.concurrent_connects(MAC) == 0, 3000));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(reconnected_count(&events, MAC), 0);
    assert_eq!(connect_calls(&bus, MAC), 1);
}

#[test]
fn preferred_adapter_switch_prunes_old_devices_and_cancels_stale_worker() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let _hci1 = bus.add_adapter_at("/org/bluez/hci1", true, Some("on"));
    let dev1 = add_asha_at(&bus, "/org/bluez/hci1", MAC, "LeftHA", false, false);
    let mut settings = manager_settings(&bus.address);
    settings.backoff.initial_delay_s = 5.0;
    settings.backoff.max_delay_s = 5.0;
    settings.backoff.immediate_first = false;
    let manager = BluetoothManager::start(settings).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));
    assert_eq!(
        manager.monitor_adapter_path_dbg().as_deref(),
        Some("/org/bluez/hci1")
    );
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));

    // Preferred hci0 appears: tracking switches to it; the old hci1
    // device is pruned and its worker is cancelled instead of looping
    // against the previous adapter path.
    let _hci0 = bus.add_adapter_at("/org/bluez/hci0", true, Some("on"));
    bus.emit_interfaces_added("/org/bluez/hci0", "org.bluez.Adapter1");
    assert!(wait_for(
        || manager.monitor_adapter_path_dbg().as_deref() == Some("/org/bluez/hci0"),
        5000
    ));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.device(MAC).is_none(), 5000));
    assert!(
        wait_for(|| !manager.reconnect_active(MAC), 3000),
        "worker for the previous adapter path must be cancelled"
    );
    assert_eq!(connect_calls(&bus, dev1.as_str()), 0);

    // A device on the new tracked adapter path works normally.
    let _dev0 = add_asha_at(&bus, "/org/bluez/hci0", MAC, "LeftHA", false, false);
    bus.emit_interfaces_added(
        &format!("/org/bluez/hci0/dev_{}", MAC.replace(':', "_")),
        "org.bluez.Device1",
    );
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));
    assert!(manager.connect_device_classified(MAC).is_ok());
    let hci0_dev = format!("/org/bluez/hci0/dev_{}", MAC.replace(':', "_"));
    assert_eq!(
        bus.calls()
            .iter()
            .filter(|(p, m)| p == &hci0_dev && m == "Connect")
            .count(),
        1
    );
    manager.shutdown();
}

#[test]
fn adapter_recreation_does_not_loop_stale_worker_on_removed_device() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.device(MAC).is_some(), 5000));

    bus.remove_adapter();
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| manager.device(MAC).is_none(), 5000));
    assert!(bus.remove_device_object(MAC));

    // Start a worker while the adapter is gone; it suspends.
    assert!(manager.reconnect_secondary(MAC, "LeftHA"));
    assert!(manager.reconnect_active(MAC));
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(connect_calls(&bus, MAC), 0);

    // Adapter returns, device object stays gone: the stale worker must
    // end cleanly with no Connect loop against the old path.
    bus.restore_adapter();
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(
        wait_for(|| !manager.reconnect_active(MAC), 3000),
        "stale worker must exit when its device is not on the recreated adapter"
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(connect_calls(&bus, MAC), 0);
    manager.shutdown();
}

#[test]
fn adapter_appearing_after_start_emits_ready_transition() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let mut settings = manager_settings(&bus.address);
    settings.agent.enabled = false;
    settings.gatt_profile = false;
    settings.advertisement_monitor.enabled = false;
    let manager = BluetoothManager::start(settings).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        3000
    ));
    assert!(!manager.discovery_owned());
    let events = record_events(&manager);
    let starts_before = start_calls(&bus);

    // Adapter appears only after startup: its first observation IS a
    // real transition and must notify consumers / restore discovery.
    let _adapter = bus.add_manager_interfaces();
    bus.emit_interfaces_added("/org/bluez/hci0", "org.bluez.Adapter1");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(
        || events.lock().unwrap().iter().any(|e| matches!(
            e,
            ManagerEvent::AdapterPowerChanged {
                state: AdapterPowerState::Ready,
                ..
            }
        )),
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    assert!(start_calls(&bus) > starts_before);
    manager.shutdown();
}

#[test]
fn late_properties_changed_after_adapter_removal_does_not_resurrect_it() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 3000));

    bus.remove_adapter();
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| !manager.discovery_owned(), 3000));
    let starts_before = start_calls(&bus);

    // Stale PropertiesChanged from the removed path claiming Powered=true.
    bus.emit_adapter_properties_changed("/org/bluez/hci0", Some(true), Some("on"), false, false);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        manager.adapter_state(),
        AdapterPowerState::Off,
        "stale adapter signal must not resurrect a removed adapter"
    );
    assert!(!manager.discovery_owned());
    assert_eq!(start_calls(&bus), starts_before);
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::NotReady);
    assert_eq!(connect_calls(&bus, MAC), 0);

    bus.restore_adapter();
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 5000));
    manager.shutdown();
}

#[test]
fn monitor_survives_bluez_teardown_signal_burst_during_enumeration() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    let device = add_asha(&bus, MAC, "LeftHA", true, true);
    let mut settings = manager_settings(&bus.address);
    settings.scan_reconcile_interval_s = 30.0;
    let manager = BluetoothManager::start(settings).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.device(MAC).is_some(), 3000));

    let hold = bus.hold_next_managed_objects();
    bus.set_property(&device, "org.bluez.Device1", "RSSI", ov(-50i16));
    assert!(
        wait_for(|| hold.waiting(), 3000),
        "monitor did not start the property-change enumeration"
    );

    // Real bluetoothd emits ~70 InterfacesRemoved signals while tearing
    // down one hearing aid's GATT object tree. With the default zbus
    // broadcast capacity (64), the socket reader blocks while the
    // monitor is awaiting GetManagedObjects, deadlocking the connection.
    for i in 0..80u8 {
        bus.emit_interfaces_removed(
            &format!("/org/bluez/hci0/dev_EE_EE_EE_EE_EE_{i:02X}"),
            &["org.bluez.Device1"],
        );
    }
    std::thread::sleep(Duration::from_millis(100));
    hold.complete();

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(
        wait_for(|| manager.adapter_state() == AdapterPowerState::Off, 4000),
        "monitor stayed deadlocked after the teardown signal burst"
    );
    manager.shutdown();
}

#[test]
fn stale_powered_signal_is_corrected_by_authoritative_refresh() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    add_asha(&bus, MAC, "LeftHA", false, false);
    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Ready,
        5000
    ));
    assert!(wait_for(|| manager.discovery_owned(), 3000));

    bus.set_adapter_power(&adapter, false, Some("off"));
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    assert!(wait_for(|| !manager.discovery_owned(), 3000));
    let starts_before = start_calls(&bus);

    // Stale queued signal reports ON while the adapter's authoritative
    // GetAll state remains OFF. The manager must re-read and stay OFF,
    // without starting discovery or dispatching Connect.
    bus.emit_adapter_properties_changed("/org/bluez/hci0", Some(true), Some("on"), false, false);
    assert!(wait_for(
        || manager.adapter_state() == AdapterPowerState::Off,
        5000
    ));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(manager.adapter_state(), AdapterPowerState::Off);
    assert!(!manager.discovery_owned());
    assert_eq!(start_calls(&bus), starts_before);
    let failure = manager.connect_device_classified(MAC).unwrap_err();
    assert_eq!(failure.kind, ConnectFailureKind::NotReady);
    assert_eq!(connect_calls(&bus, MAC), 0);
    manager.shutdown();
}
