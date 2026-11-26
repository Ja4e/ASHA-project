// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The manual-GATT controller's contract (`bluetooth/manual_gatt.py`):
//! per-device results, no automatic retry, supersession, honest outcome
//! prefixes, and the startup/teardown gate.
mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_core::events::Event;
use asha_core::{EventBus, Subscription};
use asha_gui::ManualGattController;
use serde_json::{json, Value};

use common::*;

#[derive(Debug, Clone, PartialEq)]
struct Status {
    request_id: i64,
    state: String,
    message: String,
    outcome: String,
    mac: String,
}

struct Rig {
    controller: ManualGattController,
    writer: Arc<FakeWriter>,
    devices: Arc<FakeDevices>,
    statuses: Arc<Mutex<Vec<Status>>>,
    operations: Arc<Mutex<Vec<(String, String)>>>,
    _subs: Vec<Subscription>,
}

fn rig(file: Value, devices: Vec<asha_gui::ConnectedDevice>) -> Rig {
    let r = resolver(file);
    let bus = Arc::new(EventBus::new());
    let statuses: Arc<Mutex<Vec<Status>>> = Arc::default();
    let operations: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let s = statuses.clone();
    let o = operations.clone();
    let subs = vec![
        bus.subscribe("ManualGattResult", move |e| {
            if let Event::ManualGattResult {
                request_id,
                state,
                message,
                outcome,
                mac,
                ..
            } = e
            {
                s.lock().unwrap().push(Status {
                    request_id: *request_id,
                    state: state.clone(),
                    message: message.clone(),
                    outcome: outcome.clone(),
                    mac: mac.clone(),
                });
            }
        }),
        bus.subscribe("GattOperationResult", move |e| {
            if let Event::GattOperationResult(op) = e {
                o.lock().unwrap().push((op.outcome.clone(), op.mac.clone()));
            }
        }),
    ];
    let writer = Arc::new(FakeWriter::default());
    let dev = Arc::new(FakeDevices::default());
    *dev.list.lock().unwrap() = devices;
    let controller = ManualGattController::new(
        asha_gui::ManualGattSettings::from_resolver(&r).unwrap(),
        asha_gui::ManualGattTexts::from_resolver(&r).unwrap(),
        writer.clone(),
        dev.clone(),
        bus,
    );
    Rig {
        controller,
        writer,
        devices: dev,
        statuses,
        operations,
        _subs: subs,
    }
}

fn two() -> Vec<asha_gui::ConnectedDevice> {
    vec![
        dev("AA", "Left", "primary"),
        dev("BB", "Right", "secondary"),
    ]
}

/// Wait for the aggregate (request-level) status of `request_id`.
fn aggregate(r: &Rig, request_id: i64) -> Status {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(s) = r
            .statuses
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.request_id == request_id && s.mac.is_empty() && s.state != "readiness")
        {
            return s.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no aggregate status for request {request_id}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn rows(r: &Rig, request_id: i64) -> Vec<Status> {
    r.statuses
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.request_id == request_id && !s.mac.is_empty())
        .cloned()
        .collect()
}

#[test]
fn closed_gate_before_start_and_after_pause() {
    let r = rig(json!({}), two());
    assert!(
        !r.controller.readiness().ready,
        "not accepting before start"
    );
    assert!(!r.controller.submit("0xE0", 1));
    let s = aggregate(&r, 1);
    assert_eq!(
        (s.state.as_str(), s.message.as_str()),
        ("skipped", "Bluetooth startup/restart/shutdown in progress")
    );
    assert!(r.writer.writes.lock().unwrap().is_empty());

    r.controller.start();
    assert!(r.controller.readiness().ready);
    r.controller.pause();
    assert!(!r.controller.readiness().ready);
    assert!(!r.controller.submit("0xE0", 2));
    assert_eq!(aggregate(&r, 2).state, "skipped");
    r.controller.start();
    assert!(r.controller.readiness().ready);
    r.controller.shutdown();
    r.controller.shutdown(); // idempotent
    assert!(!r.controller.readiness().ready);
}

#[test]
fn both_devices_are_written_by_mac_with_their_own_uuid() {
    let r = rig(json!({"GTK": {"GATT": {"VOLUME_SEC_ID": "00e5"}}}), two());
    r.controller.start();
    assert!(r.controller.submit(" e0 ", 7));
    let s = aggregate(&r, 7);
    assert_eq!(s.state, "completed");
    assert_eq!(s.message, "Completed: e0 (2 write(s))");
    assert_eq!(s.outcome, "BACKEND_CONFIRMED");
    let writes = r.writer.writes.lock().unwrap().clone();
    assert_eq!(
        writes,
        vec![
            (
                "AA".into(),
                "00e4ca9e-ab14-41e4-8823-f9e70c7e91df".into(),
                "e0".into()
            ),
            ("BB".into(), "00e5".into(), "e0".into()),
        ]
    );
    assert_eq!(r.devices.volumes.lock().unwrap().len(), 2);
    r.controller.shutdown();
}

#[test]
fn refusals_are_reported_not_queued() {
    // invalid volume
    let r = rig(json!({}), two());
    r.controller.start();
    assert!(!r.controller.submit("xyz", 1));
    let s = aggregate(&r, 1);
    assert_eq!(
        (s.state.as_str(), s.message.as_str()),
        ("failed", "Volume must be one hex byte, e.g. 0xE0")
    );
    assert_eq!(s.outcome, "NOT_ATTEMPTED");
    // empty volume falls back to the configured automatic value
    assert!(r.controller.submit("", 2));
    assert_eq!(aggregate(&r, 2).message, "Completed: 0xff (2 write(s))");
    // no devices
    r.devices.list.lock().unwrap().clear();
    assert!(!r.controller.submit("0xE0", 3));
    assert_eq!(aggregate(&r, 3).message, "No connected devices");
    assert_eq!(
        r.controller.readiness().text,
        "Not ready: no connected devices"
    );
    r.controller.shutdown();
    // disabled
    let r = rig(json!({"GTK": {"GATT": {"ALLOW": false}}}), two());
    r.controller.start();
    assert!(!r.controller.submit("0xE0", 4));
    let s = aggregate(&r, 4);
    assert_eq!(
        (s.state.as_str(), s.message.as_str()),
        ("disabled", "GTK GATT is disabled")
    );
    assert_eq!(
        r.controller.readiness().text,
        "Not ready: manual GATT is disabled"
    );
    r.controller.shutdown();
}

#[test]
fn one_failing_device_never_hides_the_other() {
    let r = rig(json!({}), two());
    r.writer
        .results
        .lock()
        .unwrap()
        .insert("BB".into(), Ok(false));
    r.controller.start();
    r.controller.submit("0xE0", 1);
    let s = aggregate(&r, 1);
    assert_eq!(s.state, "failed");
    assert_eq!(s.outcome, "BACKEND_CONFIRMED", "one write was confirmed");
    assert!(
        s.message
            .starts_with("Backend confirmed; bookkeeping error: 1 write(s) completed; "),
        "{}",
        s.message
    );
    assert!(s
        .message
        .contains("Right: Write not confirmed; remaining repetitions stopped"));
    assert!(s.message.contains("Left: "));
    let rows = rows(&r, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].mac.as_str(),
            rows[0].state.as_str(),
            rows[0].outcome.as_str()
        ),
        ("BB", "failed", "UNCONFIRMED")
    );
    assert_eq!(
        rows[0].message,
        "Write not confirmed: Write not confirmed; remaining repetitions stopped"
    );
    r.controller.shutdown();
}

#[test]
fn nothing_confirmed_uses_the_unconfirmed_prefix_and_errors_are_per_device() {
    let r = rig(json!({}), two());
    r.writer
        .results
        .lock()
        .unwrap()
        .insert("AA".into(), Ok(false));
    r.writer
        .results
        .lock()
        .unwrap()
        .insert("BB".into(), Err("boom".into()));
    r.controller.start();
    r.controller.submit("0xE0", 1);
    let s = aggregate(&r, 1);
    assert_eq!(s.state, "failed");
    assert_eq!(s.outcome, "UNCONFIRMED");
    assert!(
        s.message
            .starts_with("Write not confirmed: 0 write(s) completed; "),
        "{}",
        s.message
    );
    assert!(s.message.contains("Right: boom"));
    let rows = rows(&r, 1);
    assert!(rows
        .iter()
        .any(|r| r.mac == "BB" && r.message == "Write not confirmed: boom"));
    // every attempt was reported as an outcome event
    assert_eq!(
        r.operations
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == "UNCONFIRMED")
            .count(),
        2
    );
    r.controller.shutdown();
}

#[test]
fn a_device_that_disconnects_mid_request_is_skipped_not_written() {
    let r = rig(json!({}), two());
    let devices = r.devices.clone();
    *r.writer.hook.lock().unwrap() = Some(Box::new(move |mac| {
        if mac == "AA" {
            devices.list.lock().unwrap().retain(|d| d.mac != "BB");
        }
    }));
    r.controller.start();
    r.controller.submit("0xE0", 1);
    let s = aggregate(&r, 1);
    assert_eq!(s.state, "failed");
    let writes = r.writer.writes.lock().unwrap().clone();
    assert_eq!(
        writes.len(),
        1,
        "no stale write to the removed device: {writes:?}"
    );
    assert!(rows(&r, 1)
        .iter()
        .any(|r| r.mac == "BB" && r.message == "Device disconnected before GTK GATT write: BB"));
    assert!(s
        .message
        .contains("Device disconnected before GTK GATT write: BB"));
    r.controller.shutdown();
}

#[test]
fn repetitions_continue_for_healthy_devices_only() {
    let r = rig(json!({"GTK": {"GATT": {"FREQUENCY_INT": 3}}}), two());
    r.writer
        .results
        .lock()
        .unwrap()
        .insert("BB".into(), Ok(false));
    r.controller.start();
    r.controller.submit("0xE0", 1);
    let s = aggregate(&r, 1);
    assert_eq!(s.state, "failed");
    let writes = r.writer.writes.lock().unwrap().clone();
    let aa = writes.iter().filter(|w| w.0 == "AA").count();
    let bb = writes.iter().filter(|w| w.0 == "BB").count();
    assert_eq!(
        (aa, bb),
        (3, 1),
        "BB failed once and was dropped; AA kept going"
    );
    assert!(s.message.contains("3 write(s) completed"), "{}", s.message);
    r.controller.shutdown();
}

#[test]
fn a_newer_request_supersedes_unsent_repetitions() {
    let r = rig(
        json!({"GTK": {"GATT": {"TRIGGER_DURATION": 0.4, "FREQUENCY_INT": 2}}}),
        two(),
    );
    r.controller.start();
    assert!(r.controller.submit("0xE0", 1));
    assert!(r.controller.submit("0xE1", 2));
    let first = aggregate(&r, 1);
    assert_eq!(
        (first.state.as_str(), first.message.as_str()),
        ("superseded", "Unsent GTK GATT writes canceled")
    );
    let second = aggregate(&r, 2);
    assert_eq!(second.state, "completed");
    assert!(
        r.writer
            .writes
            .lock()
            .unwrap()
            .iter()
            .all(|w| w.2 == "0xE1"),
        "the superseded request never wrote"
    );
    r.controller.shutdown();
}
