// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! r15 / PHASE78 §3+§10+§11 regression tests: the event-driven wait
//! primitives. Three layers:
//!
//! 1. `DeviceWatch` unit tests — the counter latch: a bump BEFORE the
//!    wait (the "condition already satisfied" case of §3.3), a bump
//!    DURING the wait (signal wake), a missed-signal safety slice
//!    (timeout), and the reset semantics between waits.
//! 2. Mock-bus tests — a parked device waiter wakes from the
//!    monitor's LIVE signal loop the moment a real Device1
//!    PropertiesChanged arrives (measured wake latency far below the
//!    former poll cadence's worst case), and the wait still holds for
//!    its full slice when no signal ever arrives (the safety net).
//! 3. GATT ServicesResolved classification on the mock bus: the
//!    Fresh verdict is preserved under the event-driven wait (the r15
//!    change must not alter the verdicts).
//!
//! Mock-bus verification only: no radio, no real bluetoothd.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use asha_bluetooth::gatt::{DeviceWatch, GattClient, ServicesResolution};
use asha_bluetooth::monitor::{Monitor, MonitorSettings};
use asha_bluetooth::pairing::PairBeforeConnectGate;
use asha_bluetooth::resolver::Resolver;
use asha_bluetooth::settings::{DbusSettings, PairGateSettings};

// The shared mock bus of the workspace's integration suites.
use asha_mock_bluez::{self as common, MockBus};

static BUS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

// ---------------------------------------------------------------------
// 1. DeviceWatch unit tests (pure, no bus)
// ---------------------------------------------------------------------

#[test]
fn device_waiter_wakes_on_bump_during_wait() {
    let watch = Arc::new(DeviceWatch::new());
    let w2 = Arc::clone(&watch);
    let woken_ms = Arc::new(AtomicU32::new(u32::MAX));
    let shared = Arc::clone(&woken_ms);
    let handle = std::thread::spawn(move || {
        let started = Instant::now();
        // A 5 s safety slice: would return after 5 s without a bump.
        w2.wait(Duration::from_secs(5));
        shared.store(started.elapsed().as_millis() as u32, Ordering::SeqCst);
    });
    // Give the waiter a moment to reach the condvar, then bump.
    std::thread::sleep(Duration::from_millis(150));
    watch.bump();
    handle.join().expect("waiter thread");
    let elapsed = woken_ms.load(Ordering::SeqCst);
    assert!(
        elapsed < 2_000,
        "waiter must wake on the signal bump (woke after {elapsed} ms)"
    );
}

#[test]
fn device_waiter_consumes_a_pre_wait_bump_immediately() {
    // PHASE78 §3.3: the condition was already satisfied before the
    // wait started — the bump must NOT be lost (edge-accurate
    // counter, not a boolean latch).
    let watch = DeviceWatch::new();
    watch.bump();
    let started = Instant::now();
    // A 5 s bound that would clearly time out without the pending
    // bump being consumed.
    watch.wait(Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "a pre-wait bump must return the waiter at once, not after the slice"
    );
}

#[test]
fn device_waiter_safety_slice_times_out_when_no_signal_arrives() {
    // PHASE78 §3: the former poll cadence survives as the
    // missed-signal safety slice — the wait returns on bound when no
    // bump arrives (the waiter re-reads authoritative state there).
    let watch = DeviceWatch::new();
    let started = Instant::now();
    watch.wait(Duration::from_millis(200));
    assert!(
        started.elapsed() >= Duration::from_millis(180),
        "without a bump the wait must hold for (about) the full slice"
    );
}

#[test]
fn device_waiter_resets_between_waits() {
    // One bump is consumed by exactly ONE wait: a second wait must
    // block again (§13: a stale event must not masquerade as a fresh
    // one for a later waiter).
    let watch = DeviceWatch::new();
    watch.bump();
    watch.wait(Duration::from_secs(5)); // consumes the bump at once
    let started = Instant::now();
    watch.wait(Duration::from_millis(150)); // nothing pending: full slice
    assert!(
        started.elapsed() >= Duration::from_millis(130),
        "the second wait must not inherit the first wait's bump"
    );
}

// ---------------------------------------------------------------------
// 2. Mock-bus: the monitor's live signal loop wakes the waiters
// ---------------------------------------------------------------------

struct BusStack {
    /// The bus wrapped in an Arc<Mutex> so the flip thread (§3) can
    /// reach the SAME mock bus — `set_property` needs `&self`, and it
    /// updates the server-side state AND emits the PropertiesChanged
    /// with the sender name the monitor's match rule accepts.
    bus: Arc<std::sync::Mutex<MockBus>>,
    gatt: Arc<GattClient>,
    monitor: Arc<Monitor>,
    watch: Arc<DeviceWatch>,
}

fn bus_stack() -> BusStack {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    let resolver = Resolver::new(
        blocking.clone(),
        async_conn.clone(),
        DbusSettings::default(),
    );
    // r15 wiring, as in the manager: ONE latch, both consumers.
    let watch = Arc::new(DeviceWatch::new());
    let gatt = GattClient::with_device_watch(
        blocking.clone(),
        async_conn.clone(),
        Arc::clone(&resolver),
        DbusSettings::default(),
        Arc::clone(&watch),
    );
    let gate_conn = zbus::blocking::Connection::from(bus.client_async());
    let gate_resolver = Resolver::new(
        gate_conn.clone(),
        bus.client_async(),
        DbusSettings::default(),
    );
    let monitor = Monitor::with_device_watch(
        blocking,
        async_conn,
        resolver,
        DbusSettings::default(),
        MonitorSettings::default(),
        PairBeforeConnectGate::new(
            PairGateSettings { enabled: false },
            &DbusSettings::default(),
            gate_conn,
            gate_resolver,
        ),
        Arc::clone(&watch),
    );
    monitor.start().expect("monitor start");
    BusStack {
        bus: Arc::new(std::sync::Mutex::new(bus)),
        gatt,
        monitor,
        watch,
    }
}

/// A waiter parked on the shared watch measures the wake latency of a
/// real Device1 PropertiesChanged signal from the monitor's loop.
#[test]
fn properties_changed_signal_wakes_a_parked_device_waiter() {
    let stack = bus_stack();
    let device = stack
        .bus
        .lock()
        .unwrap()
        .add_device("AA:BB:CC:DD:EE:01", "Test Aid", true);
    // Park a waiter on the SAME latch the monitor bumps.
    let watch = Arc::clone(&stack.watch);
    let woken_ms = Arc::new(AtomicU32::new(u32::MAX));
    let shared = Arc::clone(&woken_ms);
    let handle = std::thread::spawn(move || {
        let started = Instant::now();
        // A 5 s safety slice — the signal must cut this short.
        watch.wait(Duration::from_secs(5));
        shared.store(started.elapsed().as_millis() as u32, Ordering::SeqCst);
    });
    assert!(
        wait_for(
            || matches!(stack.monitor.devices().as_slice(),
                        [d] if d.mac == "AA:BB:CC:DD:EE:01"),
            5_000
        ),
        "monitor must enumerate the added device first"
    );
    std::thread::sleep(Duration::from_millis(200)); // let the waiter park
                                                    // Flip a relevant device property: a REAL PropertiesChanged on
                                                    // the mock bus, processed by the monitor's live signal loop.
    stack.bus.lock().unwrap().set_property(
        &device,
        "org.bluez.Device1",
        "Paired",
        common::ov(true),
    );
    handle.join().expect("waiter thread");
    let latency = woken_ms.load(Ordering::SeqCst);
    assert!(
        latency < 2_000,
        "the PropertiesChanged signal must wake the waiter (woke after {latency} ms)"
    );
    stack.monitor.stop();
}

/// The safety slice still bounds a wait when NO relevant signal ever
/// arrives: the waiter holds for its full slice (this is what keeps
/// the connect re-check windows and the ServicesResolved deadline
/// safe against a missed signal).
#[test]
fn waiter_holds_its_slice_when_no_signal_arrives() {
    let stack = bus_stack();
    stack
        .bus
        .lock()
        .unwrap()
        .add_device("AA:BB:CC:DD:EE:01", "Test Aid", true);
    let started = Instant::now();
    stack.watch.wait(Duration::from_millis(300));
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(280),
        "without a signal the wait must hold its slice (elapsed {elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "and it must not hang past the slice (elapsed {elapsed:?})"
    );
    stack.monitor.stop();
}

// ---------------------------------------------------------------------
// 3. GATT ServicesResolved verdicts preserved (mock bus)
// ---------------------------------------------------------------------

/// Fresh: a device that was NOT resolved on entry flips
/// ServicesResolved after the connect — the event-driven wait
/// observes it and classifies Fresh. The flip is posted AFTER the
/// wait parks, so only the signal-loop bump can wake the waiter.
#[test]
fn services_resolved_fresh_verdict_survives_the_event_wait() {
    let stack = bus_stack();
    let mac = "AA:BB:CC:DD:EE:01";
    let path = stack.bus.lock().unwrap().add_device(mac, "Test Aid", true);
    // Connected but NOT resolved: the wait must park, the mock's
    // ServicesResolved flip must wake it.
    {
        let bus = stack.bus.lock().unwrap();
        bus.set_property(&path, "org.bluez.Device1", "Connected", common::ov(true));
        bus.set_property(
            &path,
            "org.bluez.Device1",
            "ServicesResolved",
            common::ov(false),
        );
    }

    let flip_path = path;
    // The delayed flip: a second thread fires the mock's REAL
    // set_property — server-state update + PropertiesChanged
    // emission — 400 ms in, AFTER ensure_connected_reported's wait
    // has parked on the shared latch. Only the monitor's signal-loop
    // bump can wake the waiter.
    let flip_bus = Arc::clone(&stack.bus);
    let flipper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        flip_bus.lock().unwrap().set_property(
            &flip_path,
            "org.bluez.Device1",
            "ServicesResolved",
            common::ov(true),
        );
    });

    let verdict = stack.gatt.ensure_connected_reported(mac);
    flipper.join().expect("flip thread");
    assert!(
        matches!(verdict, Ok(ServicesResolution::Fresh)),
        "the Fresh verdict must survive the event-driven wait (got {verdict:?})"
    );
    stack.monitor.stop();
}
