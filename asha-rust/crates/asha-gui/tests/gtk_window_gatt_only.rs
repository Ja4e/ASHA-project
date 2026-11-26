// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GATT-only window (no latency controls) and `keep_on_reconnect`,
//! on the real GTK4 window under Xvfb. Run with `xvfb-run -a cargo test -p asha-gui`; without a
//! display the tests report themselves skipped.
//!
//! GTK is initialized from one thread per process, so each test file
//! drives exactly one host (as in production).
#![cfg(feature = "gtk")]
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use asha_core::events::Event;
use asha_core::EventBus;
use asha_gui::host::{GtkUiHost, UiSnapshot};
use asha_gui::{GattReadiness, GuiModel, GuiServices, GuiSettings};
use common::*;
use serde_json::json;

fn have_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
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

fn keep_on_reconnect_and_gatt_only_window() {
    let services = FakeServices::new();
    *services.volume.lock().unwrap() = "nonsense".into();
    *services.readiness.lock().unwrap() = Some(GattReadiness {
        text: "Not ready: no connected devices".into(),
        ready: false,
    });
    let bus = Arc::new(EventBus::new());
    let host = host_for(
        &services,
        &bus,
        settings(json!({"GTK": {"KEEP_ON_RECONNECT": true}})),
        false,
    );
    assert!(host.open_ui());
    let s = host.snapshot().unwrap();
    assert_eq!(
        s.title, "ASHA GATT Control",
        "no latency controls -> the GATT-only title"
    );
    assert_eq!(s.latencies, None, "latency controls are hidden");
    assert_eq!(s.gatt_entry, "");
    assert_eq!(s.gatt_placeholder, "Invalid configured volume");
    assert_eq!(s.gatt_status, "Not ready: no connected devices");
    // keep_on_reconnect: a backend restart leaves the window alone.
    bus.publish(&Event::AshaRestart);
    std::thread::sleep(Duration::from_millis(300));
    assert!(host.is_open());
    // A ready controller with an invalid entry is not ready.
    *services.readiness.lock().unwrap() = Some(GattReadiness {
        text: "Ready".into(),
        ready: true,
    });
    bus.publish(&Event::ManualGattResult {
        request_id: 0,
        volume: String::new(),
        state: "readiness".into(),
        message: "Ready".into(),
        outcome: String::new(),
        mac: String::new(),
        device_name: String::new(),
    });
    eventually(&host, "entry invalid text", |s| {
        s.gatt_status == "Not ready: enter one hex byte"
    });
    assert!(host.type_gatt_entry("0xE0"));
    eventually(&host, "ready text", |s| s.gatt_status == "Ready");
    host.destroy();
}

#[test]
fn the_gatt_only_window() {
    if !have_display() {
        eprintln!("SKIPPED: no display (run under xvfb-run)");
        return;
    }
    keep_on_reconnect_and_gatt_only_window();
}
