// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//!: the application side of the original-design GUI
//! Selection: `GTK.DESIGN` resolution, the model feed from the
//! Per-device lifecycle registry, and the open path.

use std::sync::Mutex;

use crate::app::device_lifecycle::{DeviceLifecycleRegistry, Side};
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
pub fn feed_model(
    registry: &Mutex<DeviceLifecycleRegistry>,
) -> asha_gui::original::OriginalWindowModel {
    let reg = registry.lock().unwrap();
    let mut model = asha_gui::original::OriginalWindowModel::default();
    let mut left_taken = false;
    for snap in reg.snapshot() {
        let device = OriginalDeviceModel {
            alias: snap.identity.clone(),
            battery: None,
            rssi: None,
            stream_volume: None,
            mic_volume: None,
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
                model.sink_name = format!("asha_{:x}", asha.hi_sync_id);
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
