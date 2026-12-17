// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Test G at the CONTENT level: backend state that changes WHILE the
//! window is closed must be what the reopened window shows — the live
//! backend state, not stale GUI state. Real GTK4 window under Xvfb
//! (`xvfb-run -a cargo test -p asha-gui`); without a display the test
//! reports itself skipped. The process-level half (the second
//! invocation reopening the real application's window) lives in
//! asha-app/tests/gui_reopen_lifecycle.rs.
//!
//! GTK is initialized from one thread per process, so each test file
//! drives exactly one host (as in production).
#![cfg(feature = "gtk")]
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use asha_core::EventBus;
use asha_gui::host::{GtkUiHost, UiSnapshot};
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

/// Poll the window until `ok(snapshot)` (events are applied through
/// idle callbacks, so assertions on the window must wait for them).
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

#[test]
fn reopened_window_shows_backend_state_changed_while_closed() {
    if !have_display() {
        require_display();
        return;
    }
    let services = FakeServices::new();
    // The initial live backend state: one device, one latency pair.
    services
        .devices
        .list
        .lock()
        .unwrap()
        .push(dev("11:22:33:44:55:66", "LeftAid", "Primary"));
    *services.latencies.lock().unwrap() = (120, 140);

    let bus = Arc::new(EventBus::new());
    let host = host_for(&services, &bus, settings(json!({})), true);

    // The window opens showing the live state.
    assert!(host.open_ui());
    eventually(&host, "the initial live state", |s| {
        s.latencies == Some((120, 140)) && s.devices_text.contains("LeftAid")
    });

    // Close the window; the backend state keeps living in this process.
    host.close_ui();
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.is_open() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!host.is_open(), "the window is closed");
    assert!(host.snapshot().is_none());

    // The backend state changes while NO window exists: a second
    // device appears and the live latency pair changes.
    services
        .devices
        .list
        .lock()
        .unwrap()
        .push(dev("77:88:99:AA:BB:CC", "RightAid", "Secondary"));
    *services.latencies.lock().unwrap() = (200, 220);

    // Reopen: the rebuilt window must show the CURRENT backend state,
    // not the state the closed window used to show.
    assert!(host.open_ui(), "reopen in the same session");
    let snap = eventually(&host, "the state changed while closed", |s| {
        s.latencies == Some((200, 220))
            && s.devices_text.contains("LeftAid")
            && s.devices_text.contains("RightAid")
    });
    assert_eq!(snap.latencies, Some((200, 220)));
    assert_eq!(
        *services.opened.lock().unwrap(),
        2,
        "the window was rebuilt"
    );

    host.destroy();
}
