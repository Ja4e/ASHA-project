// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `controller.rs`.

use super::*;
use crate::session_bus::mock_support::{GnomeState, MockGnomeBus};

/// A backend whose native path points at the mock session bus.
fn gnome_backend(bus: &MockGnomeBus, timeout_s: f64) -> SystemBackend {
    SystemBackend {
        command_timeout_s: timeout_s,
        gdbus: Vec::new(),
        busctl: Vec::new(),
        rfkill_device: std::path::PathBuf::from("/dev/null"),
        sysfs_dir: std::path::PathBuf::from("/tmp"),
        gnome_service: "org.gnome.SettingsDaemon.Rfkill".into(),
        gnome_path: "/org/gnome/SettingsDaemon/Rfkill".into(),
        gnome_iface: "org.gnome.SettingsDaemon.Rfkill".into(),
        gnome_airplane_property: "BluetoothAirplaneMode".into(),
        gnome_properties_iface: "org.freedesktop.DBus.Properties".into(),
        tool: None,
        gnome_bus: GnomeBusState::NotTried,
        session_bus_address: Some(bus.address.clone()),
    }
}

#[test]
fn the_probe_and_the_airplane_write_run_natively() {
    let bus = MockGnomeBus::start(GnomeState::default());
    let mut backend = gnome_backend(&bus, 5.0);
    // Gdbus/busctl do not exist in this sandbox: a TRUE result
    // Can only come from the native session-bus path.
    assert!(ControlBackend::gnome_available(&mut backend));
    assert!(ControlBackend::set_airplane(&mut backend, true));
    let guard = bus.state.lock().unwrap();
    assert!(guard.airplane, "the property write landed");
    assert_eq!(guard.sets, vec![true]);
    drop(guard);
    assert!(ControlBackend::set_airplane(&mut backend, false));
    let guard = bus.state.lock().unwrap();
    assert!(!guard.airplane);
    drop(guard);
    // The fallback tools were never selected.
    assert!(backend.tool.is_none());
}

#[test]
fn a_negative_probe_is_a_valid_answer_without_fallback() {
    // No GNOME owner on the bus: the native probe answers false
    // (the command path would too — but here the native negative
    // Is proven by the mock's absence).
    let (address, mut daemon, _dir) = MockGnomeBus::start_plain();
    let mut backend = SystemBackend {
        command_timeout_s: 5.0,
        gdbus: Vec::new(),
        busctl: Vec::new(),
        rfkill_device: std::path::PathBuf::from("/dev/null"),
        sysfs_dir: std::path::PathBuf::from("/tmp"),
        gnome_service: "org.gnome.SettingsDaemon.Rfkill".into(),
        gnome_path: "/org/gnome/SettingsDaemon/Rfkill".into(),
        gnome_iface: "org.gnome.SettingsDaemon.Rfkill".into(),
        gnome_airplane_property: "BluetoothAirplaneMode".into(),
        gnome_properties_iface: "org.freedesktop.DBus.Properties".into(),
        tool: None,
        gnome_bus: GnomeBusState::NotTried,
        session_bus_address: Some(address),
    };
    assert!(!ControlBackend::gnome_available(&mut backend));
    // A failed probe means no write happens either.
    assert!(!ControlBackend::set_airplane(&mut backend, true));
    let _ = daemon.kill();
    let _ = daemon.wait();
}

#[test]
fn a_definite_write_failure_is_never_rerun_through_the_commands() {
    let bus = MockGnomeBus::start(GnomeState {
        set_error: Some("AccessDenied: polkit".into()),
        ..Default::default()
    });
    let mut backend = gnome_backend(&bus, 5.0);
    assert!(ControlBackend::gnome_available(&mut backend));
    // AccessDenied on the write: false, and (the mock proves it)
    // The write was attempted exactly once — no command rerun
    // Could add a second attempt, since gdbus/busctl are absent
    // Here anyway.
    assert!(!ControlBackend::set_airplane(&mut backend, true));
    let guard = bus.state.lock().unwrap();
    assert_eq!(guard.sets.len(), 1, "exactly one dispatched write");
}

#[test]
fn an_uncertain_write_after_dispatch_is_returned_not_masked() {
    let bus = MockGnomeBus::start(GnomeState {
        set_delay_ms: 3000,
        ..Default::default()
    });
    let mut backend = gnome_backend(&bus, 0.3);
    assert!(ControlBackend::gnome_available(&mut backend));
    let t0 = Instant::now();
    assert!(!ControlBackend::set_airplane(&mut backend, true));
    assert!(t0.elapsed() < Duration::from_secs(3), "bounded");
    let guard = bus.state.lock().unwrap();
    assert_eq!(guard.sets.len(), 1, "dispatched once — never duplicated");
}

#[test]
fn an_unreachable_session_bus_falls_back_to_the_command_tools() {
    // A dead address: the connect fails -> the gdbus/busctl loop
    // (absent in this sandbox) -> false, preserving the
    // Legacy outcome shape.
    let mut backend = SystemBackend {
        command_timeout_s: 0.5,
        // Use deliberately nonexistent executables. An actual GNOME
        // desktop has gdbus/busctl and a live session bus, so relying
        // on those tools being absent makes this test host-dependent.
        gdbus: vec!["/nonexistent/asha-test-gdbus".into()],
        busctl: vec!["/nonexistent/asha-test-busctl".into()],
        rfkill_device: std::path::PathBuf::from("/dev/null"),
        sysfs_dir: std::path::PathBuf::from("/tmp"),
        gnome_service: "org.gnome.SettingsDaemon.Rfkill".into(),
        gnome_path: "/org/gnome/SettingsDaemon/Rfkill".into(),
        gnome_iface: "org.gnome.SettingsDaemon.Rfkill".into(),
        gnome_airplane_property: "BluetoothAirplaneMode".into(),
        gnome_properties_iface: "org.freedesktop.DBus.Properties".into(),
        tool: None,
        gnome_bus: GnomeBusState::NotTried,
        session_bus_address: Some("unix:path=/nonexistent/asha-session".into()),
    };
    assert!(!ControlBackend::gnome_available(&mut backend));
    // The failed connect is terminal: no reconnect attempts.
    assert!(matches!(backend.gnome_bus, GnomeBusState::Unavailable));
    assert!(!ControlBackend::set_airplane(&mut backend, true));
}
