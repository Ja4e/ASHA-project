// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the application side of the original-design GUI
//! Selection: `GTK.DESIGN` resolution, the model feed from the
//! Per-device lifecycle registry, and the open path.

use asha_core::poison::PoisonPolicy;
use std::sync::Mutex;

use crate::app::device_lifecycle::{DeviceLifecycleRegistry, Side, ROUTING_TARGET_PREFIX};
use asha_gui::original::OriginalDeviceModel;
use asha_gui::GtkDesign;

/// `GTK.DESIGN` (default `original`, the ported C++ design; `legacy`
/// Keeps the legacy Rust window).
pub fn resolve_design(resolver: &asha_config::ConfigResolver) -> GtkDesign {
    resolver
        .get("GTK.DESIGN", asha_config::TypeHint::Str, None, None, None)
        .as_str()
        .and_then(GtkDesign::resolve)
        .unwrap_or(GtkDesign::Original)
}

/// Feed the original window model from the lifecycle registry: the
/// LEFT and RIGHT side widgets take the devices whose ASHA identity
/// Says so (the fixed-grid port of the C++ `Left`/`Right` lookups);
/// Devices without a resolved identity keep side-agnostic placement
/// (first seen = left slot).
///
/// The combiner's routing-target records (`routing-target-N`) are NOT
/// audio-streamer devices: they never reach the left/right rows (the
/// audio streamer ASHA and the audio combiner are separate surfaces —
/// a routing branch must not occupy a hearing aid's device slot).
pub fn feed_model(
    registry: &Mutex<DeviceLifecycleRegistry>,
    applied_stream_volume: Option<i8>,
) -> asha_gui::original::OriginalWindowModel {
    let reg = registry.lock_recover();
    // "No device found" only while NO device was ever seen; a
    // later empty state is a REMOVAL (the cleared row).
    let mut model = asha_gui::original::OriginalWindowModel {
        device_seen: reg.ever_had_devices(),
        ..asha_gui::original::OriginalWindowModel::default()
    };
    let mut left_taken = false;
    for snap in reg.snapshot() {
        // The routing-target pseudo-devices are combiner bookkeeping —
        // the ASHA streamer's device surface filters them out.
        if snap.identity.starts_with(ROUTING_TARGET_PREFIX) {
            continue;
        }
        // The live telemetry the registry keeps per device (the
        // BlueZ alias/RSSI/Battery1 and the volumes the application
        // confirmed): the fields the port left hard-coded to None —
        // the GUI's "no device info" symptom.
        // The identity line (v2 "Id:" row): the MAC plus the ASHA
        // HiSync id once verified — whatever the device has provided.
        let identity = match snap.asha.as_ref() {
            Some(asha) => format!("{} · HiSync 0x{:x}", snap.identity, asha.hi_sync_id),
            None if !snap.identity.is_empty() => snap.identity.clone(),
            None => String::new(),
        };
        let device = OriginalDeviceModel {
            alias: snap.alias.clone(),
            battery: snap.battery,
            rssi: snap.rssi,
            // A per-device CONFIRMED GUI write wins over the shared
            // seed the coordinator holds (both are real values; the
            // device-specific one is the more recent authority).
            stream_volume: snap.stream_volume.or(applied_stream_volume),
            mic_volume: snap.mic_volume,
            mic_supported: snap.mic_supported,
            identity,
            streaming: snap.streaming,
            last_error: snap.last_error.clone(),
        };
        match snap.asha.as_ref().map(|id| id.side) {
            Some(Side::Left) => {
                model.left = device;
                left_taken = true;
            }
            Some(Side::Right) => model.right = device,
            None => {
                if !left_taken {
                    model.left = device;
                    left_taken = true;
                } else if model.right.alias.is_empty() {
                    model.right = device;
                }
            }
        }
        if let Some(asha) = snap.asha.as_ref() {
            if model.hisync.is_none() {
                model.hisync = Some(asha.hi_sync_id);
                // The C++ title row is the DEVICE's name
                // (`device.Name()`); the sink identity is only the
                // fallback when BlueZ reported no alias.
                model.sink_name = if snap.alias.is_empty() {
                    format!("asha_{:x}", asha.hi_sync_id)
                } else {
                    snap.alias.clone()
                };
            }
        }
    }
    model
}

/// Resolve the MAC a slider write for `side` targets: the ASHA
/// identity's side bit (the SAME rule `feed_model` uses to place
/// devices in the window's left/right columns), so a slider always
/// writes the device its widget displays. A device whose ASHA
/// identity has not been resolved has no GATT write target — the
/// write is guarded away (the reference C++ `if (m_side)` guard).
pub fn side_mac(reg: &DeviceLifecycleRegistry, side: Side) -> Option<String> {
    reg.snapshot()
        .into_iter()
        .filter_map(|snap| snap.asha)
        .find(|id| id.side == side)
        .map(|id| id.mac)
}

#[cfg(test)]
mod feed_tests {
    use super::*;
    use crate::app::device_lifecycle::{AshaIdentity, DeviceLifecycleRegistry, Side};
    use asha_bluetooth::manager::ManagerEvent;

    fn identity(mac: &str, side: Side) -> AshaIdentity {
        AshaIdentity {
            mac: mac.to_owned(),
            side,
            hi_sync_id: 0x1234,
            binaural: true,
            codecs: 0x2,
        }
    }

    fn registry_with_device(mac: &str, side: Side) -> DeviceLifecycleRegistry {
        let mut reg = DeviceLifecycleRegistry::default();
        // DeviceReady creates the lifecycle entry; DeviceAdded carries
        // the telemetry (alias/RSSI/battery) — the same sequence the
        // manager emits for a real sighting.
        reg.on_manager_event(&ManagerEvent::DeviceAdded {
            mac: mac.to_owned(),
            alias: "Left Aid".to_owned(),
            connected: true,
            rssi: -58,
            battery: Some(87),
            advert: None,
        });
        reg.on_manager_event(&ManagerEvent::DeviceReady {
            mac: mac.to_owned(),
            path: format!("/org/bluez/hci0/dev_{}", mac.replace(':', "_")),
        });
        reg.set_identity(identity(mac, side));
        reg
    }

    fn locked(reg: DeviceLifecycleRegistry) -> Mutex<DeviceLifecycleRegistry> {
        Mutex::new(reg)
    }

    #[test]
    fn feed_carries_the_live_telemetry_and_volumes() {
        let mut reg = registry_with_device("AA:AA:AA:AA:AA:01", Side::Left);
        reg.set_stream_volume("AA:AA:AA:AA:AA:01", -40);
        reg.set_mic_volume("AA:AA:AA:AA:AA:01", 120);
        let model = feed_model(&locked(reg), None);
        assert_eq!(
            model.sink_name, "Left Aid",
            "the title row is the device's name"
        );
        assert_eq!(model.hisync, Some(0x1234));
        assert_eq!(model.left.alias, "Left Aid");
        assert_eq!(model.left.rssi, Some(-58));
        assert_eq!(model.left.battery, Some(87));
        assert_eq!(model.left.stream_volume, Some(-40));
        assert_eq!(model.left.mic_volume, Some(120));
        assert!(model.device_seen, "a seen device");
    }

    #[test]
    fn feed_falls_back_to_the_shared_volume_and_marks_unseen_devices() {
        // Never seen a device: the searching state (empty name, blank
        // widgets — the C++ null-device state, NOT a zero volume).
        let empty = DeviceLifecycleRegistry::default();
        let model = feed_model(&locked(empty), Some(-24));
        assert_eq!(
            model.sink_name, "",
            "never seen: the model carries an empty name (the host shows the searching state)"
        );
        assert!(!model.device_seen);
        assert_eq!(
            model.left.stream_volume, None,
            "no device: the blank state, not the shared seed"
        );
        assert_eq!(model.left.mic_volume, None, "no device: the blank state");

        // A device with no per-device confirmed volume: the
        // coordinator's shared byte seeds the slider (never an
        // unexplained zero).
        let reg = registry_with_device("AA:AA:AA:AA:AA:01", Side::Left);
        let model = feed_model(&locked(reg), Some(-24));
        assert_eq!(model.left.stream_volume, Some(-24));
        assert_eq!(
            model.left.mic_volume, None,
            "no mic state: unavailable, not zero"
        );
    }

    #[test]
    fn a_per_device_confirmed_volume_wins_over_the_shared_seed() {
        let mut reg = registry_with_device("AA:AA:AA:AA:AA:01", Side::Left);
        reg.set_stream_volume("AA:AA:AA:AA:AA:01", -10);
        let model = feed_model(&locked(reg), Some(-24));
        assert_eq!(model.left.stream_volume, Some(-10));
    }

    #[test]
    fn removal_clears_the_telemetry_and_marks_the_device_seen() {
        let mut reg = registry_with_device("AA:AA:AA:AA:AA:01", Side::Left);
        reg.set_stream_volume("AA:AA:AA:AA:AA:01", -40);
        reg.on_manager_event(&ManagerEvent::DeviceRemoved {
            mac: "AA:AA:AA:AA:AA:01".to_owned(),
        });
        assert!(reg.snapshot().is_empty(), "the lifecycle entry is gone");
        let model = feed_model(&locked(reg), None);
        assert!(model.device_seen, "a device WAS seen before the removal");
        // An RSSI of 0 is BlueZ's "not observed": None, not Some(0).
        let mut reg2 = DeviceLifecycleRegistry::default();
        reg2.on_manager_event(&ManagerEvent::DeviceAdded {
            mac: "AA".to_owned(),
            alias: "Aid".to_owned(),
            connected: false,
            rssi: 0,
            battery: None,
            advert: None,
        });
        let model2 = feed_model(&locked(reg2), None);
        assert_eq!(model2.left.rssi, None, "RSSI 0 means not observed");
    }
}

#[cfg(test)]
mod side_mac_tests {
    use super::*;
    use crate::app::device_lifecycle::{AshaIdentity, Side};

    fn identity(mac: &str, side: Side) -> AshaIdentity {
        AshaIdentity {
            mac: mac.to_owned(),
            side,
            hi_sync_id: 0x1234,
            binaural: true,
            codecs: 0x2,
        }
    }

    fn registry_with(identity: AshaIdentity) -> DeviceLifecycleRegistry {
        let mut reg = DeviceLifecycleRegistry::default();
        // The table entry (the manager's sighting) and the resolved
        // ASHA identity — the snapshot needs both.
        // DeviceReady creates the lifecycle table entry (DeviceAdded
        // only assigns a generation).
        reg.on_manager_event(&asha_bluetooth::manager::ManagerEvent::DeviceReady {
            mac: identity.mac.clone(),
            path: format!("/org/bluez/hci0/dev_{}", identity.mac.replace(':', "_")),
        });
        reg.set_identity(identity);
        reg
    }

    #[test]
    fn resolves_the_side_that_matches_and_none_otherwise() {
        // No devices: no write target on either side.
        let reg = DeviceLifecycleRegistry::default();
        assert_eq!(side_mac(&reg, Side::Left), None);
        assert_eq!(side_mac(&reg, Side::Right), None);

        // A right-side aid resolves only the right slider's target.
        let reg = registry_with(identity("AA:AA:AA:AA:AA:01", Side::Right));
        assert_eq!(
            side_mac(&reg, Side::Right),
            Some("AA:AA:AA:AA:AA:01".to_owned())
        );
        assert_eq!(side_mac(&reg, Side::Left), None);
    }

    #[test]
    fn left_and_right_resolve_independently() {
        let mut reg = registry_with(identity("AA:AA:AA:AA:AA:0A", Side::Left));
        reg.on_manager_event(&asha_bluetooth::manager::ManagerEvent::DeviceReady {
            mac: "BB:BB:BB:BB:BB:0B".to_owned(),
            path: "/org/bluez/hci0/dev_BB_BB_BB_BB_BB_0B".to_owned(),
        });
        reg.set_identity(identity("BB:BB:BB:BB:BB:0B", Side::Right));
        assert_eq!(
            side_mac(&reg, Side::Left),
            Some("AA:AA:AA:AA:AA:0A".to_owned())
        );
        assert_eq!(
            side_mac(&reg, Side::Right),
            Some("BB:BB:BB:BB:BB:0B".to_owned())
        );
    }
}
