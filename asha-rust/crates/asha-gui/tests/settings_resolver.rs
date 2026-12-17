// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GUI settings resolve from the real registry and are validated as a whole.
mod common;

use asha_gui::{GuiSettings, ManualGattSettings, ManualGattTexts};
use serde_json::json;

#[test]
fn registry_defaults_resolve_to_the_python_defaults() {
    let r = common::defaults_resolver();
    let s = GuiSettings::from_resolver(&r).expect("defaults are valid");
    assert_eq!(s.window_title, "ASHA Manager");
    assert_eq!(s.factory_window_title, "ASHA Manager");
    // GTK's natural-size sentinel: the window opens at the size its
    // content asks for instead of a fixed 300x200.
    assert_eq!((s.window_width, s.window_height), (-1, -1));
    assert_eq!((s.latency_min, s.latency_max, s.latency_step), (0, 500, 1));
    assert_eq!((s.margin, s.layout_spacing), (10, 10));
    assert_eq!(s.gatt_row_max_width, 480);
    assert_eq!(s.gatt_volume_entry_max_len, 10);
    assert!(!s.keep_on_reconnect);
    assert_eq!(s.restart_button_label, "Restart GUI");
    assert_eq!(s.gatt_queued_template, "Queued: {volume}");
    assert!(s.widget_poll_interval > 0.0);
    assert!(
        asha_gui::settings::valid_application_id(&s.application_id),
        "{}",
        s.application_id
    );
    assert_eq!(s.title_for(true), "ASHA Manager");
    assert_eq!(s.title_for(false), "ASHA Manager");

    let g = ManualGattSettings::from_resolver(&r).expect("gatt defaults valid");
    assert!(g.allow);
    assert_eq!(g.volume_value, "0xff");
    assert_eq!((g.trigger_mode.as_str(), g.frequency_int), ("fixed", 1));
    assert_eq!(g.resolution_strategy, "fresh_per_write");
    let t = ManualGattTexts::from_resolver(&r).expect("texts valid");
    assert_eq!(
        t.completed_template,
        "Completed: {volume} ({written} write(s))"
    );
}

#[test]
fn a_custom_window_title_keeps_its_value_without_latency_controls() {
    let r = common::resolver(json!({"GTK": {"WINDOW_TITLE": "My Title"}}));
    let s = GuiSettings::from_resolver(&r).unwrap();
    assert_eq!(s.title_for(false), "My Title");
}

#[test]
fn explicitly_configured_window_dimensions_are_preserved() {
    // The natural-size default never overrides a valid explicit size:
    // positive configured dimensions reach the settings unchanged,
    // on either axis and both together.
    for (file, want) in [
        (json!({"GTK": {"WINDOW_WIDTH": 300}}), (300, -1)),
        (json!({"GTK": {"WINDOW_HEIGHT": 200}}), (-1, 200)),
        (
            json!({"GTK": {"WINDOW_WIDTH": 640, "WINDOW_HEIGHT": 480}}),
            (640, 480),
        ),
    ] {
        let r = common::resolver(file);
        let s = GuiSettings::from_resolver(&r).expect("explicit sizes are valid");
        assert_eq!((s.window_width, s.window_height), want);
    }
}

#[test]
fn invalid_values_are_reported_by_key() {
    for (file, needle) in [
        (
            json!({"GTK": {"LATENCY_MIN": 300, "LATENCY_MAX": 200}}),
            "LATENCY_MIN must not exceed",
        ),
        (
            json!({"GTK": {"MARGIN": -1}}),
            "GTK.MARGIN requires integer",
        ),
        (
            json!({"GTK": {"GATT_QUEUED_TEMPLATE": "{nope}"}}),
            "may only use the fields {volume}",
        ),
        (
            json!({"GTK": {"GATT_QUEUED_TEMPLATE": "{volume"}}),
            "unbalanced braces",
        ),
        (
            json!({"GTK": {"WIDGET_POLL_INTERVAL": 0}}),
            "must be positive",
        ),
    ] {
        let err = GuiSettings::from_resolver(&common::resolver(file.clone()))
            .expect_err(&format!("{file} must be rejected"));
        assert!(err.contains(needle), "{file}: {err}");
    }
}
