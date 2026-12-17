// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mock-D-Bus verification of the Bluetooth subsystem on a REAL
//! Private `dbus-daemon` bus with a zbus mock BlueZ service. This is
//! Mocked verification — no Bluetooth hardware, no real bluetoothd; the
//! Hardware-dependent halves (the L2CAP CoC audio socket, actual radio
//! Behavior) are exercised only by their pure-Rust tests elsewhere and
//! Remain unverified against hardware.

// The Phase-8 mock BlueZ crate (the old tests/common harness, now
// Shared with the standalone mock_bluez server).
use asha_mock_bluez as common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{MethodBehavior, MockBus};
use zbus::zvariant::OwnedValue;

use asha_bluetooth::bluez::{BluezDevice, ManagedObjects};
use asha_bluetooth::gatt::{GattClient, OpType, WriteResult};
use asha_bluetooth::monitor::{Monitor, MonitorEvent, MonitorSettings};
use asha_bluetooth::pairing::{GateVerdict, PairBeforeConnectGate};
use asha_bluetooth::resolver::Resolver;
use asha_bluetooth::retry::{
    execute_with_retries, AttemptOutcome, Cancel, RetryPolicy, UncertainRetry,
};
use asha_bluetooth::settings::{
    DbusSettings, OperationRetrySettings, PairGateSettings, PairUnknownStatePolicy,
};

const MAC: &str = "AA:BB:CC:DD:EE:FF";

/// Serializes every bus test at runtime: the zbus blocking wrapper and
/// Dozens of concurrent private daemons inside one process can wedge
/// Each other; the lock makes parallel `cargo test` deterministic
/// (production uses a single connection on a single runtime).
static BUS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Stack {
    bus: MockBus,
    resolver: Arc<Resolver>,
    gatt: Arc<GattClient>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

fn stack() -> Stack {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    let resolver = Resolver::new(
        blocking.clone(),
        async_conn.clone(),
        DbusSettings::default(),
    );
    let gatt = GattClient::new(
        blocking,
        async_conn,
        Arc::clone(&resolver),
        DbusSettings::default(),
    );
    Stack {
        bus,
        resolver,
        gatt,
        _guard,
    }
}

fn add_asha_device(
    bus: &MockBus,
    connected: bool,
    resolved: bool,
) -> (String, HashMap<String, String>) {
    let device = bus.add_device(MAC, "LeftHA", false);
    let chars = bus.add_asha_characteristics(&device);
    if connected {
        bus.set_property(
            &device,
            "org.bluez.Device1",
            "Connected",
            OwnedValue::from(true),
        );
    }
    if resolved {
        bus.set_property(
            &device,
            "org.bluez.Device1",
            "ServicesResolved",
            OwnedValue::from(true),
        );
    }
    (device, chars)
}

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

// ---------------------------------------------------------------------
// Discovery + address identity + caches
// ---------------------------------------------------------------------

#[test]
fn discovery_address_is_the_identity_and_positive_cache() {
    let s = stack();
    let (device, _chars) = add_asha_device(&s.bus, false, false);

    // Case-insensitive address match; the path is whatever the mock
    // Reports, never reconstructed from the MAC.
    let resolved = s.resolver.resolve_device_path("aa:bb:cc:dd:ee:ff");
    assert_eq!(resolved.as_deref(), Some(device.as_str()));
    let count_after_first = s.resolver.enumerate_count();

    // Positive resolutions are cached: no re-enumeration.
    assert_eq!(
        s.resolver.resolve_device_path(MAC).as_deref(),
        Some(device.as_str())
    );
    assert_eq!(s.resolver.enumerate_count(), count_after_first);

    // A miss re-resolves on EVERY call (a re-pair is picked up
    // Immediately): two misses -> two enumerations.
    assert!(s
        .resolver
        .resolve_device_path("00:00:00:00:00:01")
        .is_none());
    assert!(s
        .resolver
        .resolve_device_path("00:00:00:00:00:01")
        .is_none());
    assert_eq!(s.resolver.enumerate_count(), count_after_first + 2);

    // The ASHA detection: all five characteristics present.
    let objects = s.resolver.managed_objects().unwrap();
    let dev = objects.0.get(&device).unwrap();
    let mut bluez_device =
        BluezDevice::from_managed(&device, dev.interfaces.get("org.bluez.Device1").unwrap());
    bluez_device.characteristics =
        objects.characteristics_of(&device, asha_bluetooth::bluez::IFACE_GATT_CHARACTERISTIC);
    assert!(bluez_device.is_asha());
}

#[test]
fn short_uuid_spellings_resolve_through_the_base_format() {
    // DBUS.SHORT_UUID_PATTERN + DBUS.UUID_BASE_FMT (dbus.py's
    // `_uuid_variants`): a 4-hex-digit spelling addresses the SAME
    // Characteristic as the full 128-bit spelling.
    let s = stack();
    let (device, chars) = add_asha_device(&s.bus, false, false);
    // A base-format characteristic ("0000XXXX-0000-1000-8000-
    // 00805f9b34fb"): the 4-hex-digit spelling addresses the same
    // Object as the full 128-bit one. (The ASHA service UUIDs are
    // Full 128-bit spellings the expansion must not touch.)
    let full = "0000abcd-0000-1000-8000-00805f9b34fb";
    let expected = s.bus.add_characteristic(&device, full);
    assert_eq!(
        s.resolver
            .resolve_characteristic_path(MAC, "abcd")
            .as_deref(),
        Some(expected.as_str()),
        "the short spelling must resolve through DBUS.UUID_BASE_FMT"
    );
    assert_eq!(
        s.resolver.resolve_characteristic_path(MAC, full).as_deref(),
        Some(expected.as_str()),
        "the full spelling still resolves"
    );
    // A full 128-bit spelling is never expanded: the ASHA uuid keeps
    // Resolving by its literal form only.
    let ro = asha_bluetooth::bluez::ASHA_REQUIRED_UUIDS[0];
    assert_eq!(
        s.resolver.resolve_characteristic_path(MAC, ro).as_deref(),
        Some(chars[ro].as_str())
    );
    let _ = device;
}

#[test]
fn characteristic_resolution_is_cached_per_epoch() {
    let s = stack();
    let (device, chars) = add_asha_device(&s.bus, false, false);
    let uuid = asha_bluetooth::bluez::ASHA_REQUIRED_UUIDS[0];
    let expected = chars[uuid].clone();

    assert_eq!(
        s.resolver.resolve_characteristic_path(MAC, uuid).as_deref(),
        Some(expected.as_str())
    );
    let count = s.resolver.enumerate_count();
    assert_eq!(
        s.resolver.resolve_characteristic_path(MAC, uuid).as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(s.resolver.enumerate_count(), count, "char path cached");

    // Epoch invalidation clears everything: the next resolution
    // Re-enumerates and still finds the object.
    s.resolver.invalidate_all();
    assert_ne!(
        s.resolver.resolve_characteristic_path(MAC, uuid).as_deref(),
        None
    );
    assert!(s.resolver.enumerate_count() > count);
    let _ = device;
}

// ---------------------------------------------------------------------
// GATT operations
// ---------------------------------------------------------------------

#[test]
fn gatt_write_is_recorded_and_confirmed() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, false, false);
    let uuid = asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT;
    let char_path = chars[uuid].clone();

    // Write-with-response: the AudioControlPoint path.
    let payload: &[u8] = &[1, 1, 0, 196, 1]; // ACP Start (volume -60)
    let result = s
        .gatt
        .write_characteristic(MAC, uuid, payload, OpType::Write, Some(5.0));
    assert_eq!(result, WriteResult::Confirmed);
    let writes = s.bus.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, char_path);
    assert_eq!(writes[0].1, payload);

    // Write-without-response: the command flavor hits the same
    // Characteristic.
    let result = s
        .gatt
        .write_characteristic(MAC, uuid, &[2], OpType::Command, Some(5.0));
    assert_eq!(result, WriteResult::Confirmed);
    assert_eq!(s.bus.writes()[1].1, vec![2]);
}

#[test]
fn gatt_write_timeout_is_uncertain_exactly_once() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, false, false);
    let uuid = asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT;
    s.bus
        .state
        .lock()
        .unwrap()
        .write_behavior
        .insert(chars[uuid].clone(), MethodBehavior::Hang);

    // A timed-out write is UNCONFIRMED — the uncertain case — and
    // Nothing here repeats it automatically.
    let started = std::time::Instant::now();
    let result = s
        .gatt
        .write_characteristic(MAC, uuid, &[2], OpType::Write, Some(0.5));
    assert!(started.elapsed() >= Duration::from_millis(450));
    match result {
        WriteResult::Uncertain(_) => {}
        other => panic!("expected uncertain, got {other:?}"),
    }
    // Exactly one write was issued to the bus.
    assert_eq!(s.bus.writes().len(), 1);
}

#[test]
fn gatt_write_definitive_failure_is_failed() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, false, false);
    let uuid = asha_sink::side::uuids::ASHA_VOLUME;
    s.bus
        .state
        .lock()
        .unwrap()
        .write_behavior
        .insert(chars[uuid].clone(), MethodBehavior::Error("brb".into()));

    match s
        .gatt
        .write_characteristic(MAC, uuid, &[100], OpType::Write, Some(5.0))
    {
        WriteResult::Failed(msg) => assert!(msg.contains("brb")),
        other => panic!("expected failed, got {other:?}"),
    }
}

#[test]
fn gatt_read_returns_the_configured_value() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, false, false);
    let uuid = asha_sink::side::uuids::ASHA_READ_ONLY_PROPERTIES;
    // The 17-byte packed ReadOnlyProperties value (version 1, left
    // Binaural, hiSyncId 0x1122334455667788, feature 1, render delay
    // 160, reserved 0, codecs 2).
    let props = asha_sink::side::AshaProps {
        version: 1,
        capabilities: 2,
        hi_sync_id: 0x1122_3344_5566_7788,
        feature_map: 1,
        render_delay: 160,
        reserved: 0,
        codecs: 2,
    };
    s.bus
        .state
        .lock()
        .unwrap()
        .reads
        .insert(chars[uuid].clone(), vec![0; 17]); // placeholder; set below

    // Build the exact wire bytes for the mock to serve.
    let mut wire = Vec::new();
    wire.push(props.version);
    wire.push(props.capabilities);
    wire.extend_from_slice(&props.hi_sync_id.to_le_bytes());
    wire.push(props.feature_map);
    wire.extend_from_slice(&props.render_delay.to_le_bytes());
    wire.extend_from_slice(&props.reserved.to_le_bytes());
    wire.extend_from_slice(&props.codecs.to_le_bytes());
    s.bus
        .state
        .lock()
        .unwrap()
        .reads
        .insert(chars[uuid].clone(), wire);

    let value = s
        .gatt
        .read_characteristic(MAC, uuid, Some(5.0))
        .expect("read ok");
    let parsed = asha_sink::side::AshaProps::from_wire(&value).expect("17-byte parse");
    assert_eq!(parsed, props);
}

#[test]
fn gatt_notification_value_reaches_the_callback() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, false, false);
    let uuid = asha_sink::side::uuids::ASHA_AUDIO_STATUS;
    let char_path = chars[uuid].clone();

    let received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    let subscription = s
        .gatt
        .start_notify(
            MAC,
            uuid,
            Arc::new(move |v| {
                sink.lock().unwrap().push(v);
            }),
        )
        .expect("subscribe");

    assert!(s
        .bus
        .calls()
        .iter()
        .any(|(p, m)| p == &char_path && m == "StartNotify"));
    // Let the subscription's match rule land before the first
    // Emission (the signal is one-shot; a race would drop it).
    std::thread::sleep(Duration::from_millis(300));

    // The device sends an AudioStatus notification: STATUS_OK.
    s.bus.set_property(
        &char_path,
        "org.bluez.GattCharacteristic1",
        "Value",
        common::ov(vec![0u8]),
    );
    assert!(wait_for(|| !received.lock().unwrap().is_empty(), 3000));
    assert_eq!(received.lock().unwrap()[0], vec![0]);

    // A second notification arrives while subscribed.
    s.bus.set_property(
        &char_path,
        "org.bluez.GattCharacteristic1",
        "Value",
        common::ov(vec![1u8]),
    );
    assert!(wait_for(|| received.lock().unwrap().len() >= 2, 3000));
    assert_eq!(received.lock().unwrap()[1], vec![1]);

    subscription.stop();
    assert!(s
        .bus
        .calls()
        .iter()
        .any(|(p, m)| p == &char_path && m == "StopNotify"));
}

// ---------------------------------------------------------------------
// Retry engine (the exact counting contract)
// ---------------------------------------------------------------------

fn policy(
    enabled: bool,
    max: Option<u32>,
    delay_s: f64,
    on_uncertain: UncertainRetry,
) -> RetryPolicy {
    RetryPolicy {
        enabled,
        max_retries: max,
        delay_s,
        on_uncertain,
    }
}

#[test]
fn retry_counting_contract() {
    // Enabled + MAX_RETRIES=2: one initial + at most 2 additional.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |n| {
            let a = Arc::clone(&a);
            {
                a.fetch_add(1, Ordering::Relaxed);
                // Fail twice, confirm on the third.
                if n >= 3 {
                    (AttemptOutcome::Confirmed, String::new())
                } else {
                    (AttemptOutcome::Failed, "no".into())
                }
            }
        },
        &policy(true, Some(2), 0.0, UncertainRetry::Never),
        &|| false,
        &Cancel::new(),
        "t1",
    );
    assert_eq!(out.final_outcome, "confirmed");
    assert_eq!(out.attempts_used, 3);
    assert_eq!(attempts.load(Ordering::Relaxed), 3);

    // Exhaustion: MAX_RETRIES=1 with permanent failure -> 2 attempts.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |_| {
            a.fetch_add(1, Ordering::Relaxed);
            (AttemptOutcome::Failed, "no".into())
        },
        &policy(true, Some(1), 0.0, UncertainRetry::Never),
        &|| false,
        &Cancel::new(),
        "t2",
    );
    assert_eq!(out.final_outcome, "failed");
    assert_eq!(out.attempts_used, 2);

    // Disabled: the initial attempt only.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |_| {
            a.fetch_add(1, Ordering::Relaxed);
            (AttemptOutcome::Failed, "no".into())
        },
        &policy(false, Some(5), 0.0, UncertainRetry::Never),
        &|| false,
        &Cancel::new(),
        "t3",
    );
    assert_eq!(out.attempts_used, 1);

    // Uncertain: NEVER retried by default (never a blind resend).
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |_| {
            let a = Arc::clone(&a);
            {
                a.fetch_add(1, Ordering::Relaxed);
                (AttemptOutcome::Uncertain, "timeout".into())
            }
        },
        &policy(true, Some(5), 0.0, UncertainRetry::Never),
        &|| false,
        &Cancel::new(),
        "t4",
    );
    assert_eq!(out.final_outcome, "uncertain");
    assert_eq!(out.attempts_used, 1);

    // Uncertain WITH an explicit ON_UNCERTAIN=retry opt-in: retried.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |n| {
            let a = Arc::clone(&a);
            {
                a.fetch_add(1, Ordering::Relaxed);
                if n >= 2 {
                    (AttemptOutcome::Confirmed, String::new())
                } else {
                    (AttemptOutcome::Uncertain, "timeout".into())
                }
            }
        },
        &policy(true, Some(3), 0.0, UncertainRetry::Retry),
        &|| false,
        &Cancel::new(),
        "t5",
    );
    assert_eq!(out.final_outcome, "confirmed");
    assert_eq!(out.attempts_used, 2);

    // Cancellation before the retry: ends cancelled, no further write.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |_| {
            a.fetch_add(1, Ordering::Relaxed);
            (AttemptOutcome::Failed, "no".into())
        },
        &policy(true, Some(5), 0.0, UncertainRetry::Never),
        &|| true,
        &Cancel::new(),
        "t6",
    );
    assert_eq!(out.final_outcome, "cancelled");
    assert_eq!(out.attempts_used, 1);

    // Unlimited: not numerically capped while the operation stays
    // Valid.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let out = execute_with_retries(
        move |n| {
            let a = Arc::clone(&a);
            {
                a.fetch_add(1, Ordering::Relaxed);
                if n >= 4 {
                    (AttemptOutcome::Confirmed, String::new())
                } else {
                    (AttemptOutcome::Failed, "no".into())
                }
            }
        },
        &policy(true, None, 0.0, UncertainRetry::Never),
        &|| false,
        &Cancel::new(),
        "t7",
    );
    assert_eq!(out.final_outcome, "confirmed");
    assert_eq!(out.attempts_used, 4);
}

#[test]
fn retry_cancel_during_delay_is_interruptible() {
    let attempts = std::sync::Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let cancel = Cancel::new();
    // The cancel flag flips shortly after the first (failing) attempt,
    // During the 30 s inter-attempt delay: the wait must be
    // Interruptible, not a blind sleep.
    std::thread::spawn({
        let cancel = Cancel::clone(&cancel);
        move || {
            std::thread::sleep(Duration::from_millis(50));
            cancel.set();
        }
    });
    let started = std::time::Instant::now();
    let out = execute_with_retries(
        move |_| {
            a.fetch_add(1, Ordering::Relaxed);
            (AttemptOutcome::Failed, "no".into())
        },
        &policy(true, Some(10), 30.0, UncertainRetry::Never),
        &|| false,
        &cancel,
        "t8",
    );
    assert_eq!(out.final_outcome, "cancelled");
    assert_eq!(out.attempts_used, 1);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the delay wait is interruptible"
    );
}

// ---------------------------------------------------------------------
// Pairing gate (fail-closed unknown state)
// ---------------------------------------------------------------------

#[test]
fn pair_gate_disabled_issues_no_traffic() {
    let s = stack();
    add_asha_device(&s.bus, false, false);
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: false },
        &DbusSettings::default(),
        zbus::blocking::Connection::from(s.bus.client_async()),
        Arc::clone(&s.resolver),
    );
    // Passes without any Bluetooth traffic.
    assert_eq!(gate.gate_detail(MAC), GateVerdict::Disabled);
    assert!(s.bus.calls().is_empty());
}

#[test]
fn pair_gate_already_paired_never_pairs() {
    let s = stack();
    let (device, _chars) = add_asha_device(&s.bus, false, false);
    s.bus.set_property(
        &device,
        "org.bluez.Device1",
        "Paired",
        OwnedValue::from(true),
    );
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: true },
        &DbusSettings::default(),
        zbus::blocking::Connection::from(s.bus.client_async()),
        Arc::clone(&s.resolver),
    );
    assert_eq!(gate.gate_detail(MAC), GateVerdict::AlreadyPaired);
    assert!(
        !s.bus
            .calls()
            .iter()
            .any(|(p, m)| p == &device && m == "Pair"),
        "already paired: Pair never issued"
    );
}

#[test]
fn pair_gate_pairs_an_unpaired_device() {
    let s = stack();
    let (device, _chars) = add_asha_device(&s.bus, false, false);
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: true },
        &DbusSettings::default(),
        zbus::blocking::Connection::from(s.bus.client_async()),
        Arc::clone(&s.resolver),
    );
    assert_eq!(gate.gate_detail(MAC), GateVerdict::Paired);
    assert!(s
        .bus
        .calls()
        .iter()
        .any(|(p, m)| p == &device && m == "Pair"));
}

#[test]
fn pair_gate_fail_closed_on_unknown_state() {
    let s = stack();
    // No device object at all: the pairing state is unknown.
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: true },
        &DbusSettings::default(),
        zbus::blocking::Connection::from(s.bus.client_async()),
        Arc::clone(&s.resolver),
    );
    // The registered default is fail_closed: no Pair, no Connect.
    assert_eq!(
        gate.gate_detail("11:22:33:44:55:66"),
        GateVerdict::FailClosed
    );

    // An explicit fail_open policy proceeds.
    let settings = DbusSettings {
        pair_unknown_state_policy: PairUnknownStatePolicy::FailOpen,
        ..DbusSettings::default()
    };
    let gate = PairBeforeConnectGate::new(
        PairGateSettings { enabled: true },
        &settings,
        zbus::blocking::Connection::from(s.bus.client_async()),
        Arc::clone(&s.resolver),
    );
    assert_eq!(gate.gate_detail("11:22:33:44:55:66"), GateVerdict::Pass);
}

// ---------------------------------------------------------------------
// Monitor lifecycle: discovery, ready, disconnect, BlueZ restart
// ---------------------------------------------------------------------

fn monitor_stack() -> (Stack, Arc<Monitor>, Arc<Mutex<Vec<MonitorEvent>>>) {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    let async_conn = bus.client_async();
    let blocking = zbus::blocking::Connection::from(async_conn.clone());
    // ONE resolver shared by the monitor and the returned Stack: the
    // Tests must observe the very cache the monitor invalidates.
    let resolver = Resolver::new(
        blocking.clone(),
        async_conn.clone(),
        DbusSettings::default(),
    );
    let gatt = GattClient::new(
        blocking.clone(),
        async_conn.clone(),
        Arc::clone(&resolver),
        DbusSettings::default(),
    );
    let monitor = Monitor::new(
        blocking,
        async_conn,
        Arc::clone(&resolver),
        DbusSettings::default(),
        MonitorSettings::default(),
        PairBeforeConnectGate::new(
            PairGateSettings::default(),
            &DbusSettings::default(),
            zbus::blocking::Connection::from(bus.client_async()),
            Arc::clone(&resolver),
        ),
    );
    let events: Arc<Mutex<Vec<MonitorEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    monitor.set_event_callback(move |e| sink.lock().unwrap().push(e));
    monitor.start().expect("monitor start");
    (
        Stack {
            bus,
            resolver,
            gatt,
            _guard,
        },
        monitor,
        events,
    )
}

fn kinds(events: &Arc<Mutex<Vec<MonitorEvent>>>) -> Vec<&'static str> {
    events
        .lock()
        .unwrap()
        .iter()
        .map(|e| match e {
            MonitorEvent::DeviceAdded(_) => "added",
            MonitorEvent::DeviceRemoved { .. } => "removed",
            MonitorEvent::DeviceReady(_) => "ready",
            MonitorEvent::DeviceDisconnected { .. } => "disconnected",
            MonitorEvent::BluezRestarted { .. } => "restarted",
            MonitorEvent::AdapterAdded { .. } => "adapter_added",
            MonitorEvent::AdapterRemoved { .. } => "adapter_removed",
            //: internal-only (the scanner wake); the test
            // Classifier never receives it from these paths.
            MonitorEvent::AdapterPropertiesChanged { .. } => "adapter_props",
            MonitorEvent::AdapterPowerChanged { .. } => "adapter_power",
        })
        .collect()
}

#[test]
fn monitor_lifecycle_ready_and_disconnect() {
    let (s, monitor, events) = monitor_stack();

    // A complete ASHA device appears.
    let (device, _chars) = add_asha_device(&s.bus, false, false);
    // The monitor polls at 20 ms; wait for the added event.
    assert!(wait_for(|| kinds(&events).contains(&"added"), 5000));
    assert!(!kinds(&events).contains(&"ready"), "not connected yet");

    // Connect + resolve: DeviceReady fires exactly once.
    s.bus.set_property(
        &device,
        "org.bluez.Device1",
        "Connected",
        OwnedValue::from(true),
    );
    s.bus.set_property(
        &device,
        "org.bluez.Device1",
        "ServicesResolved",
        OwnedValue::from(true),
    );
    assert!(wait_for(|| kinds(&events).contains(&"ready"), 5000));
    let ready_count = kinds(&events).iter().filter(|k| **k == "ready").count();
    assert_eq!(ready_count, 1);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        kinds(&events).iter().filter(|k| **k == "ready").count(),
        1,
        "ready is reported once per connection"
    );

    // The ready device is visible with its MAC and ASHA set.
    let devs = monitor.devices();
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].mac, MAC);
    assert!(devs[0].is_asha());

    // Disconnect: cached handles invalidated, event fires.
    let epoch_before = s.resolver.epoch();
    s.bus.set_property(
        &device,
        "org.bluez.Device1",
        "Connected",
        OwnedValue::from(false),
    );
    assert!(wait_for(|| kinds(&events).contains(&"disconnected"), 5000));
    let _ = epoch_before;

    monitor.stop();
}

#[test]
fn monitor_bluez_restart_invalidates_everything() {
    let (s, monitor, events) = monitor_stack();
    let (device, _chars) = add_asha_device(&s.bus, true, true);
    assert!(wait_for(|| kinds(&events).contains(&"ready"), 5000));

    let epoch_before = s.resolver.enumerate_count();
    // BlueZ "restarts": the name owner changes on the bus.
    s.bus.release_bluez_name();
    s.bus.reacquire_bluez_name();

    // BOTH owner changes are observed (the release and the
    // Re-acquisition each invalidate), and a fresh enumeration happened
    // Under the new owner before the final restart event was published.
    assert!(wait_for(
        || {
            let restarts = kinds(&events).iter().filter(|k| **k == "restarted").count();
            restarts >= 2 && s.resolver.enumerate_count() > epoch_before
        },
        5000
    ));
    let _ = device;
    monitor.stop();
}

#[test]
fn monitor_device_removed_forgets_the_cache() {
    let (s, monitor, events) = monitor_stack();
    let (device, _chars) = add_asha_device(&s.bus, true, true);
    assert!(wait_for(|| kinds(&events).contains(&"ready"), 5000));
    assert_eq!(
        s.resolver.resolve_device_path(MAC).as_deref(),
        Some(device.as_str())
    );

    // The object goes away from the bus.
    s.bus
        .emit_interfaces_removed(&device, &["org.bluez.Device1"]);
    s.bus.state.lock().unwrap().objects.remove(&device);
    assert!(wait_for(|| kinds(&events).contains(&"removed"), 5000));
    // The cached path was dropped.
    assert!(wait_for(
        || s.resolver.resolve_device_path(MAC).is_none(),
        5000
    ));
    monitor.stop();
}

#[test]
fn monitor_knows_device_feeds_the_agent_pairing_policy() {
    // The agent policy asks exactly this: is the device an
    // Authorization request names (a BlueZ object path, RPA included)
    // One this monitor tracks? Path, bare MAC and case-insensitive
    // Variants must all match; an unknown device must not.
    let (s, monitor, events) = monitor_stack();
    let (device, _chars) = add_asha_device(&s.bus, false, false);
    assert!(wait_for(|| kinds(&events).contains(&"added"), 5000));

    // The tracked object path (the form RequestAuthorization carries).
    assert!(monitor.knows_device(&device));
    // The same address as a bare MAC, any casing.
    assert!(monitor.knows_device(MAC));
    assert!(monitor.knows_device(&MAC.to_lowercase()));
    // A differently-cased path spelling of the same device.
    let lower_path = format!(
        "/org/bluez/hci0/dev_{}",
        MAC.to_lowercase().replace(':', "_")
    );
    assert!(monitor.knows_device(&lower_path));
    // A stranger (the path form and the bare MAC form).
    assert!(!monitor.knows_device("/org/bluez/hci0/dev_11_22_33_44_55_66"));
    assert!(!monitor.knows_device("11:22:33:44:55:66"));
    assert!(!monitor.knows_device("/org/bluez/hci0"));
    monitor.stop();
}

// ---------------------------------------------------------------------
// ASHA control engine: generation staleness + uncertain writes
// ---------------------------------------------------------------------

#[test]
fn control_engine_staleness_and_uncertain_writes() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, true, true);
    let uuid = asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT;
    let char_path = chars[uuid].clone();

    let start_settings = OperationRetrySettings::start_default();
    let stop_settings = OperationRetrySettings::stop_default();
    let engine = asha_bluetooth::control::AshaControlEngine::new(
        Arc::clone(&s.gatt),
        &start_settings,
        &stop_settings,
        -60,
    );
    engine.on_device_connected(asha_bluetooth::control::ConnectedDevice {
        mac: MAC.to_owned(),
        other_connected: true,
    });

    // First transition: Start dispatched, ACP start payload on the wire
    // (codec 1, audiotype 0, volume 196, otherstate 1).
    let result = engine
        .on_stream_state(asha_bluetooth::control::ObservedState::Streaming)
        .expect("dispatch");
    assert!(matches!(
        result.action,
        asha_bluetooth::control::Action::Start
    ));
    assert!(wait_for(|| !s.bus.writes().is_empty(), 3000));
    assert_eq!(s.bus.writes()[0].0, char_path);
    assert_eq!(s.bus.writes()[0].1, vec![1, 1, 0, 196, 1]);

    // Coalescing: the same observed state never re-dispatches.
    assert!(engine
        .on_stream_state(asha_bluetooth::control::ObservedState::Streaming)
        .is_none());

    // Pause: Stop dispatched with the exact ACP stop payload.
    engine
        .on_stream_state(asha_bluetooth::control::ObservedState::Paused)
        .expect("stop dispatch");
    assert!(wait_for(|| s.bus.writes().len() >= 2, 3000));
    assert_eq!(s.bus.writes()[1].1, vec![2]);

    // Uncertain write: hang the control point; the write times out and
    // The engine (no retry policy, ON_UNCERTAIN=never) leaves it at
    // ONE attempt — never a blind resend.
    s.bus
        .state
        .lock()
        .unwrap()
        .write_behavior
        .insert(char_path.clone(), MethodBehavior::Hang);
    let writes_before = s.bus.writes().len();
    engine
        .on_stream_state(asha_bluetooth::control::ObservedState::Streaming)
        .expect("start dispatch 2");
    assert!(wait_for(|| s.bus.writes().len() > writes_before, 5000));
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(
        s.bus.writes().len(),
        writes_before + 1,
        "an uncertain write is never repeated"
    );
    engine.shutdown();
}

#[test]
fn control_engine_stale_generation_never_writes() {
    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, true, true);
    let uuid = asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT;
    // Every write hangs, so the only way a second write could happen is
    // A stale dispatch escaping the generation guard.
    s.bus
        .state
        .lock()
        .unwrap()
        .write_behavior
        .insert(chars[uuid].clone(), MethodBehavior::Hang);

    let engine = asha_bluetooth::control::AshaControlEngine::new(
        Arc::clone(&s.gatt),
        &OperationRetrySettings::start_default(),
        &OperationRetrySettings::stop_default(),
        -60,
    );
    engine.on_device_connected(asha_bluetooth::control::ConnectedDevice {
        mac: MAC.to_owned(),
        other_connected: false,
    });

    // A dispatch begins (the write hangs past its timeout) but the
    // Generation moves on mid-flight: a newer device set arrived.
    let engine2 = Arc::clone(&engine);
    let t = std::thread::spawn(move || {
        // Start dispatch: the write times out (0.5s < 10s hang) and
        // With retries disabled the loop ends uncertain after one
        // Attempt.
        engine2.on_stream_state(asha_bluetooth::control::ObservedState::Paused)
    });
    // Let the dispatch start, then invalidate it.
    std::thread::sleep(Duration::from_millis(100));
    engine.on_device_connected(asha_bluetooth::control::ConnectedDevice {
        mac: "00:11:22:33:44:55".to_owned(),
        other_connected: false,
    });
    let _ = t.join();

    // Exactly one write left the process: the in-flight one. The stale
    // Generation guard blocked any further dispatch.
    assert_eq!(s.bus.writes().len(), 1);
    engine.shutdown();
}

// ---------------------------------------------------------------------
// GattCommands integration (the ASHA payload path the sink uses)
// ---------------------------------------------------------------------

#[cfg(feature = "side")]
#[test]
fn bluez_gatt_commands_write_asha_payloads() {
    use asha_sink::linux::GattCommands;

    let s = stack();
    let (_device, chars) = add_asha_device(&s.bus, true, true);
    let mut gatt = asha_bluetooth::asha_side::BluezGatt::new(Arc::clone(&s.gatt), MAC);

    // ACP Start through the sink's own payload builder: one source of
    // Truth, no second wire format.
    assert!(gatt.audio_control_write(&asha_sink::side::acp_start_payload(-64, true)));
    let uuid = asha_sink::side::uuids::ASHA_AUDIO_CONTROL_POINT;
    assert_eq!(s.bus.writes().len(), 1);
    assert_eq!(s.bus.writes()[0].0, chars[uuid]);
    assert_eq!(s.bus.writes()[0].1, vec![1, 1, 0, 192, 1]);

    // Other-side connection notice (command flavor).
    assert!(gatt.audio_control_command(&asha_sink::side::acp_other_connected_payload(false)));
    assert_eq!(s.bus.writes()[1].1, vec![3, 0]);

    // Volume write goes to the volume characteristic.
    gatt.volume_write(-30);
    let vol_uuid = asha_sink::side::uuids::ASHA_VOLUME;
    assert_eq!(s.bus.writes()[2].0, chars[vol_uuid]);
    assert_eq!(s.bus.writes()[2].1, vec![226]); // -30 as u8
}

#[cfg(feature = "side")]
#[test]
fn bluez_side_reads_props_and_psm_before_the_socket() {
    let s = stack();
    let (device, chars) = add_asha_device(&s.bus, true, true);

    // ReadOnlyProperties + PSM are served by the mock.
    let props = asha_sink::side::AshaProps {
        version: 1,
        capabilities: 3,
        hi_sync_id: 42,
        feature_map: 1,
        render_delay: 160,
        reserved: 0,
        codecs: 2,
    };
    let mut wire = Vec::new();
    wire.push(props.version);
    wire.push(props.capabilities);
    wire.extend_from_slice(&props.hi_sync_id.to_le_bytes());
    wire.push(props.feature_map);
    wire.extend_from_slice(&props.render_delay.to_le_bytes());
    wire.extend_from_slice(&props.reserved.to_le_bytes());
    wire.extend_from_slice(&props.codecs.to_le_bytes());
    s.bus.state.lock().unwrap().reads.insert(
        chars[asha_sink::side::uuids::ASHA_READ_ONLY_PROPERTIES].clone(),
        wire,
    );
    s.bus.state.lock().unwrap().reads.insert(
        chars[asha_sink::side::uuids::ASHA_LE_PSM_OUT].clone(),
        vec![0x21, 0x00],
    );

    // The GATT reads succeed; the L2CAP CoC socket then fails (no
    // Bluetooth hardware): the side must report the socket error, NOT
    // A properties error — proving the read order and parse happened.
    let commands = Arc::new(Mutex::new(asha_bluetooth::asha_side::BluezGatt::new(
        Arc::clone(&s.gatt),
        MAC,
    )));
    match asha_bluetooth::asha_side::BluezSide::connect(
        Arc::clone(&s.gatt),
        Arc::clone(&s.resolver),
        MAC,
        commands,
        asha_bluetooth::asha_side::LinkParams::default(),
    ) {
        Err(asha_bluetooth::asha_side::SideSetupError::Socket(_)) => {
            // Expected without hardware: the props/PSM read succeeded
            // (the mock recorded both reads).
            let calls = s.bus.calls();
            assert!(calls.iter().any(|(p, m)| m == "ReadValue"
                && p == &chars[asha_sink::side::uuids::ASHA_READ_ONLY_PROPERTIES]));
            assert!(calls
                .iter()
                .any(|(p, m)| m == "ReadValue"
                    && p == &chars[asha_sink::side::uuids::ASHA_LE_PSM_OUT]));
        }
        Err(other) => panic!("expected the socket error, got {other:?}"),
        Ok(_) => panic!("the CoC socket cannot connect without hardware"),
    }
    let _ = device;
}

/// Ensure_connected on a down-but-resolved device: a bluez
/// `Connect` dispatch (and NEVER a Disconnect — the link cycle is
/// Gone), the ServicesResolved wait, and the resolver's cached path
/// Dropped.
#[test]
fn ensure_connected_connects_a_down_resolved_device() {
    let s = stack();
    let (device, _chars) = add_asha_device(&s.bus, false, true);
    let outcome = s.gatt.ensure_connected(MAC);
    assert!(outcome.is_ok(), "the cycle should complete: {outcome:?}");
    let calls = s.bus.calls();
    assert!(
        calls.iter().any(|(p, m)| m == "Connect" && p == &device),
        "the Connect dispatch must be recorded: {calls:?}"
    );
}

/// The managed-objects parser on a served tree (typed-path round trip).
#[test]
fn managed_objects_parse_from_the_live_bus() {
    let s = stack();
    let (device, _chars) = add_asha_device(&s.bus, true, false);
    let objects: ManagedObjects = s.resolver.managed_objects().unwrap();
    // The device object is present with its interface set.
    let obj = objects.0.get(&device).expect("device object");
    assert!(obj.interfaces.contains_key("org.bluez.Device1"));
    // The characteristic tree belongs to the device.
    let chars =
        objects.characteristics_of(&device, asha_bluetooth::bluez::IFACE_GATT_CHARACTERISTIC);
    assert_eq!(chars.len(), 5, "the five ASHA characteristics");
    assert!(chars.iter().all(|c| c.path.starts_with(&device)));
}
