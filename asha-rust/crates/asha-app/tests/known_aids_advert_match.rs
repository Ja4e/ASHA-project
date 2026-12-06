// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The R1+R2 cross-layer contract: an ASHA advertisement (parsed by
//! `asha-bluetooth`, R2) matches a persisted known aid (written by the
//! R1 store from a GATT-verified identity) — the recognition query the
//! reconnect path (R5) uses to find an aid whose RPA rotated.

use asha_app::app::device_lifecycle::{AshaIdentity, Side};
use asha_app::app::known_aids::KnownAidsStore;

/// The ASHA Service Data payload as BlueZ reports it (bytes after the
/// 16-bit UUID): version 1, capabilities (bit 0 right, bit 1
/// binaural), the HiSyncId's first four bytes (LE).
fn asha_service_data(caps: u8, prefix: [u8; 4]) -> Vec<u8> {
    let mut v = vec![0x01, caps];
    v.extend_from_slice(&prefix);
    v
}

fn store_in_temp(tag: &str) -> KnownAidsStore {
    let dir = std::env::temp_dir().join(format!(
        "asha_cross_{tag}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    KnownAidsStore::open(dir.join("known_hearing_aids.json")).unwrap()
}

#[test]
fn an_advertisement_matches_the_persisted_known_aid() {
    let store = store_in_temp("match");

    // What DeviceReady writes: the GATT-verified identity.
    store.remember(&AshaIdentity {
        mac: "5C:09:B0:21:F6:95".to_owned(),
        side: Side::Left,
        hi_sync_id: 0x2A2B2C2D,
        binaural: true,
        codecs: 0x2,
    });

    // What the aid advertises later, at a NEW RPA: its prefix + side.
    let advert = asha_bluetooth::asha_advert::parse_payload(&asha_service_data(
        0x02,
        [0x2D, 0x2C, 0x2B, 0x2A],
    ))
    .expect("valid advert");
    assert!(!advert.right, "the left aid's advert");
    let known = store
        .find_by_advert(
            advert.hi_sync_prefix,
            if advert.right {
                Side::Right
            } else {
                Side::Left
            },
        )
        .expect("the rotated RPA is matched to the known aid");
    assert_eq!(known.hi_sync_id, 0x2A2B2C2D);
    // The record's MAC is the IDENTITY-side hint, not the new RPA:
    // identity is the key, the address is advisory.
    assert_eq!(known.last_mac, "5c:09:b0:21:f6:95");
}

#[test]
fn the_right_side_of_the_same_pair_is_a_different_record() {
    let store = store_in_temp("sides");
    store.remember(&AshaIdentity {
        mac: "AA:00:00:00:00:01".to_owned(),
        side: Side::Left,
        hi_sync_id: 0x01020304,
        binaural: true,
        codecs: 0x2,
    });
    store.remember(&AshaIdentity {
        mac: "AA:00:00:00:00:02".to_owned(),
        side: Side::Right,
        hi_sync_id: 0x01020304,
        binaural: true,
        codecs: 0x2,
    });

    // The right aid's advert (caps bit 0 set) finds the RIGHT record.
    let right_advert =
        asha_bluetooth::asha_advert::parse_payload(&asha_service_data(0x03, [4, 3, 2, 1]))
            .expect("valid");
    let known = store
        .find_by_advert(right_advert.hi_sync_prefix, Side::Right)
        .expect("matched");
    assert_eq!(known.last_mac, "aa:00:00:00:00:02");
}

#[test]
fn an_unknown_advert_finds_nothing() {
    let store = store_in_temp("unknown");
    store.remember(&AshaIdentity {
        mac: "AA:00:00:00:00:01".to_owned(),
        side: Side::Left,
        hi_sync_id: 0x01020304,
        binaural: false,
        codecs: 0x2,
    });
    // A different pair's prefix.
    assert!(store
        .find_by_advert([0xDE, 0xAD, 0xBE, 0xEF], Side::Left)
        .is_none());
    // The right side of a known pair's prefix is not known.
    assert!(store.find_by_advert([4, 3, 2, 1], Side::Right).is_none());
}
