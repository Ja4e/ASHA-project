// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The standalone mock BlueZ server (the out-of-process integration
//! harness).
//!
//! Prints its private D-Bus address on stdout, then answers one
//! command per stdin line (the reply protocol: `ok` on success,
//! `error: <detail>` on failure, and the multi-line `calls` report
//! terminated by `end`):
//!
//! * `add_device MAC ALIAS PAIRED(0|1)` — a Device1 object
//! * `add_asha MAC ALIAS` — an ASHA hearing aid: paired, connected,
//!   services resolved, the ASHA characteristics served
//! * `set_prop MAC KEY VALUE` — a Device1 property change (bool or
//!   number)
//! * `remove_device MAC` — the device object is dropped (the
//!   InterfacesRemoved signal fires)
//! * `seed_read MAC UUID HEXBYTES` — a characteristic's ReadValue
//! * `calls` — the recorded `(path, method)` trail
//! * `restart_bluez` — the org.bluez name owner drops and returns
//! * `remove_adapter` / `restore_adapter` — adapter unplug / replug
//!   (property reads fail while it is gone)

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use asha_mock_bluez::{ov, AdapterState, MockBus};

fn main() {
    let bus = MockBus::start();
    let adapter = bus.add_manager_interfaces();
    println!("{}", bus.address);
    let _ = std::io::stdout().flush();

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        for answer in apply(&bus, &adapter, line) {
            println!("{answer}");
        }
        let _ = std::io::stdout().flush();
    }
    eprintln!("mock_bluez: stdin closed, shutting down");
}

/// One command → its reply lines.
fn apply(bus: &MockBus, adapter: &Arc<Mutex<AdapterState>>, line: &str) -> Vec<String> {
    let mut parts = line.split_whitespace();
    let Some(cmd) = parts.next() else {
        return vec!["error: empty command".to_owned()];
    };
    match cmd {
        "add_device" => {
            let (Some(mac), Some(alias), Some(paired)) = (parts.next(), parts.next(), parts.next())
            else {
                return vec!["error: usage: add_device MAC ALIAS PAIRED(0|1)".to_owned()];
            };
            if bus.device_path_of(mac).is_some() {
                return vec!["error: device exists".to_owned()];
            }
            bus.add_device(mac, alias, paired == "1");
            vec!["ok".to_owned()]
        }
        "add_asha" => {
            let (Some(mac), Some(alias)) = (parts.next(), parts.next()) else {
                return vec!["error: usage: add_asha MAC ALIAS [mic]".to_owned()];
            };
            if bus.device_path_of(mac).is_some() {
                return vec!["error: device exists".to_owned()];
            }
            let path = bus.add_device(mac, alias, true);
            bus.add_asha_characteristics(&path);
            // The optional third argument attaches the BlueCaster
            // EXTERNAL_VOLUME characteristic: a device that carries
            // it reports microphone support (the GUI's mic-row
            // signal) — `add_asha MAC ALIAS mic` vs the bare form
            // exercises both branches.
            if parts.next() == Some("mic") {
                bus.add_characteristic(&path, asha_bluetooth::bluez::ASHA_EXTERNAL_VOLUME_UUID);
            }
            bus.set_property(&path, "org.bluez.Device1", "Connected", ov(true));
            bus.set_property(&path, "org.bluez.Device1", "ServicesResolved", ov(true));
            vec!["ok".to_owned()]
        }
        "set_prop" => {
            let (Some(mac), Some(key), Some(value)) = (parts.next(), parts.next(), parts.next())
            else {
                return vec!["error: usage: set_prop MAC KEY VALUE".to_owned()];
            };
            let Some(path) = bus.device_path_of(mac) else {
                return vec!["error: no such device".to_owned()];
            };
            if let Ok(v) = value.parse::<bool>() {
                bus.set_property(&path, "org.bluez.Device1", key, ov(v));
            } else if let Ok(n) = value.parse::<i16>() {
                bus.set_property(&path, "org.bluez.Device1", key, ov(n));
            } else {
                bus.set_property(&path, "org.bluez.Device1", key, ov(value.to_string()));
            }
            vec!["ok".to_owned()]
        }
        "remove_device" => {
            let Some(mac) = parts.next() else {
                return vec!["error: usage: remove_device MAC".to_owned()];
            };
            if bus.remove_device_object(mac) {
                vec!["ok".to_owned()]
            } else {
                vec!["error: no such device".to_owned()]
            }
        }
        "vanish_on_connect" => {
            let Some(mac) = parts.next() else {
                return vec!["error: usage: vanish_on_connect MAC".to_owned()];
            };
            if bus.vanish_on_connect(mac) {
                vec!["ok".to_owned()]
            } else {
                vec!["error: no such device".to_owned()]
            }
        }
        "seed_read" => {
            let (Some(mac), Some(uuid), Some(hex)) = (parts.next(), parts.next(), parts.next())
            else {
                return vec!["error: usage: seed_read MAC UUID HEXBYTES".to_owned()];
            };
            if hex.len() % 2 != 0 {
                return vec!["error: odd hex length".to_owned()];
            }
            let data = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0))
                .collect::<Vec<u8>>();
            if bus.characteristic_path_of(mac, uuid).is_none() {
                return vec!["error: no such characteristic".to_owned()];
            }
            bus.seed_read(mac, uuid, data);
            vec!["ok".to_owned()]
        }
        "calls" => {
            let mut out: Vec<String> = bus
                .calls()
                .into_iter()
                .map(|(path, method)| format!("{path}|{method}"))
                .collect();
            out.push("end".to_owned());
            out
        }
        "restart_bluez" => {
            bus.release_bluez_name();
            bus.reacquire_bluez_name();
            vec!["ok".to_owned()]
        }
        "remove_adapter" => {
            // The adapter object vanishes; property reads on it must
            // fail (BlueZ gone), exactly as the harness does.
            asha_core::poison::recover(adapter.lock()).read_fails = true;
            bus.remove_adapter();
            vec!["ok".to_owned()]
        }
        "restore_adapter" => {
            asha_core::poison::recover(adapter.lock()).read_fails = false;
            bus.restore_adapter();
            vec!["ok".to_owned()]
        }
        other => vec![format!("error: unknown command: {other}")],
    }
}
