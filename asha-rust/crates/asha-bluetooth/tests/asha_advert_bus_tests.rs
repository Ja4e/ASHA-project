// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! R2 integration tests (the BlueCaster reconnection investigation):
//! ASHA Service Data advertisements — end to end through the mock
//! BlueZ bus into the real monitor — recognize a hearing aid BEFORE
//! any connection, including an aid whose RPA rotated (a NEW device
//! object at a new address advertising the same HiSyncId prefix).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_bluetooth::manager::{BluetoothManager, ManagerSettings};
use asha_mock_bluez as common;

use common::MockBus;

static BUS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

fn manager_settings(address: &str) -> ManagerSettings {
    ManagerSettings {
        bus_address: Some(address.to_owned()),
        scan_reconcile_interval_s: 0.1,
        ..ManagerSettings::default()
    }
}

fn event_kinds(events: &Mutex<Vec<String>>) -> Vec<String> {
    events.lock().unwrap().clone()
}

/// An ASHA Service Data payload as BlueZ reports it in the ServiceData
/// dict value (bytes AFTER the 16-bit UUID): version 1, capabilities,
/// HiSyncId prefix (LE). `caps` bit 0: right, bit 1: binaural.
fn asha_service_data(caps: u8, prefix: [u8; 4]) -> Vec<u8> {
    let mut v = vec![0x01, caps];
    v.extend_from_slice(&prefix);
    v
}

const LEFT_RPA_1: &str = "5C:09:B0:21:F6:95";
const LEFT_RPA_2: &str = "6D:1A:C2:33:E7:A4";

/// An aid advertising ASHA service data at a rotating RPA is a
/// discovery candidate WITHOUT any characteristics (before GATT
/// resolution) and is recognized by the same HiSyncId prefix at its
/// next address.
#[test]
fn an_asha_advertisement_makes_a_device_a_candidate_before_resolution() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    // A device with NO characteristics and NO name filter match: only
    // the ASHA Service Data identifies it.
    let device = bus.add_device(LEFT_RPA_1, "Mystery", false);
    bus.set_service_data(
        &device,
        "fdf0",
        &asha_service_data(0x02, [0x2D, 0x2C, 0x2B, 0x2A]),
    );

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    // The monitor classified it as a candidate and reported it —
    // without a single GATT characteristic.
    assert!(
        wait_for(
            || event_kinds(&events)
                .iter()
                .any(|k| k.contains("DeviceAdded")),
            10_000
        ),
        "the ASHA advertiser is reported"
    );
    let tracked = manager
        .devices()
        .into_iter()
        .find(|d| d.mac == LEFT_RPA_1)
        .expect("tracked");
    let advert = tracked.asha_advert.expect("the advert was parsed");
    assert!(!advert.right);
    assert!(advert.binaural);
    assert_eq!(advert.hi_sync_prefix, [0x2D, 0x2C, 0x2B, 0x2A]);

    // It is NOT ready: readiness still demands the five resolved
    // characteristics (recognition is separate from verification).
    assert!(!event_kinds(&events)
        .iter()
        .any(|k| k.contains("DeviceReady")));

    manager.shutdown();
}

/// The RPA rotation: the same aid disappears from its old address and
/// appears at a new one, advertising the SAME HiSyncId prefix and
/// side. Both observations are recognized as ASHA adverts (the R1/R5
/// layers match them to one known aid); no duplicate READY record can
/// exist because readiness is per-MAC and the old object is gone.
#[test]
fn the_same_aid_at_a_new_rpa_is_recognized_by_its_advert() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    // First sighting at RPA 1 (left aid of pair 0x2A2B2C2D).
    let d1 = bus.add_device(LEFT_RPA_1, "Mystery", false);
    bus.set_service_data(
        &d1,
        "fdf0",
        &asha_service_data(0x02, [0x2D, 0x2C, 0x2B, 0x2A]),
    );

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || manager
            .device(LEFT_RPA_1)
            .is_some_and(|d| d.asha_advert.is_some()),
        10_000
    ));

    // The rotation: the old object goes away, the aid advertises at a
    // new RPA with the SAME advert identity.
    bus.remove_device_object(LEFT_RPA_1);
    let d2 = bus.add_device(LEFT_RPA_2, "Mystery", false);
    bus.set_service_data(
        &d2,
        "fdf0",
        &asha_service_data(0x02, [0x2D, 0x2C, 0x2B, 0x2A]),
    );

    assert!(wait_for(
        || manager
            .device(LEFT_RPA_2)
            .is_some_and(|d| d.asha_advert.is_some()),
        10_000
    ));
    let a1 = manager.device(LEFT_RPA_1).map(|d| d.asha_advert);
    let a2 = manager.device(LEFT_RPA_2).and_then(|d| d.asha_advert);
    assert!(a1.is_none(), "the old RPA's object is gone");
    let a2 = a2.expect("the new RPA carries the advert");
    assert_eq!(a2.hi_sync_prefix, [0x2D, 0x2C, 0x2B, 0x2A]);
    assert!(!a2.right && a2.binaural);

    manager.shutdown();
}

/// A non-ASHA Service Data (some other service) does NOT make a
/// device a candidate: the filter is the fdf0 key, not "any
/// ServiceData".
#[test]
fn a_non_asha_service_data_is_not_a_candidate() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    let device = bus.add_device("11:22:33:44:55:66", "Tracker", false);
    // The battery service's Service Data: not ASHA.
    bus.set_service_data(&device, "180f", &[0x64]);
    // And a malformed (too-short) fdf0 payload: rejected.
    bus.set_service_data(&device, "fdf0", &[0x01, 0x02]);

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    manager.set_event_callback(move |e| {
        sink.lock().unwrap().push(format!("{e:?}"));
    });

    std::thread::sleep(Duration::from_millis(600));
    assert!(
        !event_kinds(&events)
            .iter()
            .any(|k| k.contains("DeviceAdded")),
        "no ASHA advert, no candidate"
    );
    assert!(manager.devices().iter().all(|d| d.asha_advert.is_none()));

    manager.shutdown();
}

/// The left/right pair: both sides advertise the same HiSyncId prefix
/// with the side bit telling them apart — the monitor parses each
/// independently (the R1 store keys on exactly this pair).
#[test]
fn both_sides_of_a_pair_advertise_independently() {
    let _guard = BUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bus = MockBus::start();
    bus.add_manager_interfaces();

    // Left: caps 0x02 (binaural, left). Right: caps 0x03.
    let left = bus.add_device("AA:00:00:00:00:01", "PairL", false);
    bus.set_service_data(&left, "fdf0", &asha_service_data(0x02, [1, 2, 3, 4]));
    let right = bus.add_device("AA:00:00:00:00:02", "PairR", false);
    bus.set_service_data(&right, "fdf0", &asha_service_data(0x03, [1, 2, 3, 4]));

    let manager = BluetoothManager::start(manager_settings(&bus.address)).expect("manager start");
    assert!(wait_for(
        || {
            manager
                .device("AA:00:00:00:00:01")
                .is_some_and(|d| d.asha_advert.is_some())
                && manager
                    .device("AA:00:00:00:00:02")
                    .is_some_and(|d| d.asha_advert.is_some())
        },
        10_000
    ));
    let l = manager
        .device("AA:00:00:00:00:01")
        .unwrap()
        .asha_advert
        .unwrap();
    let r = manager
        .device("AA:00:00:00:00:02")
        .unwrap()
        .asha_advert
        .unwrap();
    assert!(!l.right && r.right);
    assert_eq!(l.hi_sync_prefix, r.hi_sync_prefix, "one pair, one prefix");
    assert_eq!(l.prefix_le(), 0x04030201);

    manager.shutdown();
}
