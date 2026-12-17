// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The REAL GTK4 window, driven under a virtual X display (Xvfb):
//! creation, content, clicks, event-driven updates, close/reopen and
//! teardown. Run with `xvfb-run -a cargo test -p asha-gui`; without a
//! display the tests report themselves skipped.
//!
//! GTK is initialized from one thread per process, so each test file
//! drives exactly one host (as in production).
#![cfg(feature = "gtk")]
mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asha_core::events::Event;
use asha_core::EventBus;
use asha_gui::host::{GtkUiHost, UiButton, UiSnapshot};
use asha_gui::{GuiModel, GuiServices, GuiSettings};
use common::*;
use serde_json::json;

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Task 10-B: skip-vs-run must be VISIBLE, never a silent pass.
/// - Without a display the test SKIPS (headless dev flows keep
///   working) and prints a machine-greppable marker.
/// - With ASHA_REQUIRE_DISPLAY=1 (the GUI-capable CI steps) a missing
///   display FAILS the test loudly: the CI job that promises a
///   display can never report skipped-GUI coverage as green.
fn require_display() {
    if have_display() {
        return;
    }
    if std::env::var_os("ASHA_REQUIRE_DISPLAY").is_some_and(|v| v == "1") {
        panic!(
            "GUI test requires a display (ASHA_REQUIRE_DISPLAY=1): \
             this CI step promises a GUI-capable environment (xvfb-run); \
             the display is missing, so the suite must fail RED here \
             instead of skipping silently."
        );
    }
    eprintln!("SKIPPED_GUI: no display (run under xvfb-run)");
}

fn settings(file: serde_json::Value) -> GuiSettings {
    GuiSettings::from_resolver(&resolver(file)).expect("valid settings")
}

fn host_for(
    services: &Arc<FakeServices>,
    bus: &Arc<EventBus>,
    settings: GuiSettings,
    show_latency: bool,
) -> GtkUiHost {
    let model = Arc::new(GuiModel::new(
        settings,
        services.clone() as Arc<dyn GuiServices>,
        bus.clone(),
    ));
    GtkUiHost::new(model, bus, show_latency)
}

/// Poll the window until `ok(snapshot)` (events are applied through idle
/// callbacks, so assertions on the window must wait for them).
fn eventually(host: &GtkUiHost, what: &str, ok: impl Fn(&UiSnapshot) -> bool) -> UiSnapshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(s) = host.snapshot() {
            if ok(&s) {
                return s;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for: {what}; last snapshot: {s:#?}");
            }
        } else if Instant::now() >= deadline {
            panic!("timed out waiting for a window: {what}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn content_and_clicks() {
    let services = FakeServices::new();
    let bus = Arc::new(EventBus::new());
    let triggers: Arc<Mutex<Vec<(String, i64)>>> = Arc::default();
    let t = triggers.clone();
    let _sub = bus.subscribe("ManualGattTrigger", move |e| {
        if let Event::ManualGattTrigger { volume, request_id } = e {
            t.lock().unwrap().push((volume.clone(), *request_id));
        }
    });
    let host = host_for(&services, &bus, settings(json!({})), true);
    assert!(!host.is_open());
    assert!(host.open_ui(), "the window must open");
    assert!(host.is_open() && host.context_is_ready());
    assert!(host.open_ui(), "open_ui is idempotent while open");
    assert_eq!(
        *services.opened.lock().unwrap(),
        1,
        "readback hook fires once per window"
    );

    let s = host.snapshot().expect("snapshot");
    assert_eq!(s.title, "ASHA Manager");
    assert_eq!(s.devices_text, "Devices: none");
    assert_eq!(s.latencies, Some((34, 0)));
    assert_eq!(
        s.gatt_entry, "0xE0",
        "configured volume is normalized into the entry"
    );
    assert_eq!(s.gatt_placeholder, "");
    assert_eq!(s.gatt_status, "Ready: manual GATT can be triggered");

    // Device events update the list through the authoritative source.
    *services.devices.list.lock().unwrap() = vec![
        dev("AA", "Left", "primary"),
        dev("BB", "Right", "secondary"),
    ];
    bus.publish(&Event::DeviceConnected { mac: "AA".into() });
    eventually(&host, "device list", |s| {
        s.devices_text == "Devices: Left (primary), Right (secondary)"
    });
    services.devices.list.lock().unwrap().clear();
    bus.publish(&Event::DeviceDisconnected {
        mac: "AA".into(),
        device_name: "Left".into(),
        dtype: "primary".into(),
    });
    eventually(&host, "device list cleared", |s| {
        s.devices_text == "Devices: none"
    });

    // Apply sends BOTH values as one pair.
    assert!(host.set_latency_spins(70, 80));
    assert!(host.click(UiButton::Apply));
    assert_eq!(*services.applied.lock().unwrap(), vec![(70, 80)]);
    // A refused apply puts the live values back into the controls.
    services
        .accept
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(host.set_latency_spins(1, 2));
    assert!(host.click(UiButton::Apply));
    eventually(&host, "controls restored after refusal", |s| {
        s.latencies == Some((70, 80))
    });
    services
        .accept
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // Reset applies the configured startup values.
    assert!(host.click(UiButton::Reset));
    eventually(&host, "reset values", |s| s.latencies == Some((50, 60)));
    assert_eq!(services.applied.lock().unwrap().last(), Some(&(50, 60)));

    // Event-driven spin updates.
    bus.publish(&Event::ManualLatencyChange {
        old_asha: 0,
        old_bt: 0,
        new_asha: 11,
        new_bt: 22,
    });
    eventually(&host, "ManualLatencyChange", |s| {
        s.latencies == Some((11, 22))
    });
    *services.latencies.lock().unwrap() = (33, 44);
    bus.publish(&Event::LatencyAdjusted {
        asha_latency: 33,
        bt_latency: 44,
        reason: "x".into(),
    });
    eventually(&host, "LatencyAdjusted", |s| s.latencies == Some((33, 44)));
    *services.latencies.lock().unwrap() = (5, 6);
    bus.publish(&Event::ConfigChanged {
        key: "AUDIO.LAT1".into(),
        old_value: json!(1),
        new_value: json!(5),
        source: "x".into(),
        applied_live: true,
        restart_backend: false,
    });
    eventually(&host, "ConfigChanged AUDIO.LAT1", |s| {
        s.latencies == Some((5, 6))
    });

    // Manual GATT: invalid / empty entry never publish a trigger.
    assert!(host.type_gatt_entry(""));
    assert!(host.click(UiButton::TriggerGatt));
    eventually(&host, "empty status", |s| {
        s.gatt_status == "Enter a hex volume value"
    });
    assert!(host.type_gatt_entry("12345"));
    assert!(host.click(UiButton::TriggerGatt));
    eventually(&host, "invalid status", |s| {
        s.gatt_status == "Enter one hex byte, e.g. 0xE0"
    });
    assert!(triggers.lock().unwrap().is_empty());
    // A valid entry queues request 1; only ITS result may update the label.
    assert!(host.type_gatt_entry("0xE0"));
    assert!(host.click(UiButton::TriggerGatt));
    eventually(&host, "queued status", |s| s.gatt_status == "Queued: 0xE0");
    assert_eq!(*triggers.lock().unwrap(), vec![("0xE0".to_owned(), 1)]);
    let result = |id: i64, msg: &str| Event::ManualGattResult {
        request_id: id,
        volume: "0xE0".into(),
        state: "completed".into(),
        message: msg.into(),
        outcome: "BACKEND_CONFIRMED".into(),
        mac: String::new(),
        device_name: String::new(),
    };
    bus.publish(&result(99, "stale"));
    bus.publish(&result(1, "Completed: 0xE0 (2 write(s))"));
    eventually(&host, "current result", |s| {
        s.gatt_status == "Completed: 0xE0 (2 write(s))"
    });

    // Closing the window does not end anything; it can be reopened.
    host.close_ui();
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.is_open() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!host.is_open());
    assert!(host.snapshot().is_none());
    assert!(host.open_ui(), "reopen in the same session");
    assert_eq!(
        host.snapshot().unwrap().gatt_status,
        "Ready: manual GATT can be triggered"
    );
    assert!(*services.opened.lock().unwrap() >= 2);

    // The restart button recreates the window.
    assert!(host.click(UiButton::Restart));
    let deadline = Instant::now() + Duration::from_secs(10);
    while *services.opened.lock().unwrap() < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        *services.opened.lock().unwrap() >= 3,
        "restart reopened the window"
    );
    eventually(&host, "window back after restart", |_| true);

    // A backend restart closes the window (default: keep_on_reconnect off).
    bus.publish(&Event::AshaRestart);
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.is_open() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!host.is_open(), "AshaRestart closes the window");
    assert!(host.open_ui());

    host.destroy();
    assert!(!host.is_open());
    assert!(!host.context_is_ready());
    assert_eq!(
        bus.listener_count("ManualGattResult"),
        0,
        "destroy unsubscribes everything"
    );
    assert_eq!(bus.listener_count("DeviceConnected"), 0);
    assert!(
        !host.open_ui(),
        "a destroyed host never reopens (GTK cannot be re-initialized)"
    );
}

#[test]
fn the_real_window_end_to_end() {
    if !have_display() {
        require_display();
        return;
    }
    content_and_clicks();
}
