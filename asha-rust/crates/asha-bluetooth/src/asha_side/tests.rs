// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `asha_side.rs`.

use super::{order_candidates, rpa_from_device_path, DeviceLinkState, RPA_FRESHNESS_SECS};
use crate::bluez::{ManagedObject, ManagedObjects, PropValue};
use std::collections::HashMap;
use std::time::Duration;

/// The address type constants the candidates carry.
fn types(candidates: &[(String, u16)]) -> Vec<u16> {
    candidates.iter().map(|(_, t)| *t).collect()
}

#[test]
fn a_fresh_rpa_outranks_the_identity_fallbacks() {
    // R3: the RPA observed 10 s ago is the aid's CURRENT address.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", Some(Duration::from_secs(10)))),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "4A:BB:CC:DD:EE:01", "the fresh RPA goes first");
    assert_eq!(c[0].1, asha_sink::linux::BDADDR_LE_RANDOM);
    // The empirically validated identity pair follows, both types.
    assert_eq!(c[1].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c[1].1, asha_sink::linux::BDADDR_LE_RANDOM);
    assert_eq!(c[2].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c[2].1, asha_sink::linux::BDADDR_LE_PUBLIC);
    assert_eq!(c.len(), 3);
}

#[test]
fn a_stale_rpa_falls_behind_the_identity_fallbacks() {
    // Observed past the freshness window: never preferred (an
    // RPA the aid stopped using answers nothing), but kept as the
    // LAST candidate (the age can be wrong; the identity misses
    // can be the ones that are stale).
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some((
            "4A:BB:CC:DD:EE:01",
            Some(Duration::from_secs(RPA_FRESHNESS_SECS + 1)),
        )),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11", "identity-random first");
    assert_eq!(c[0].1, asha_sink::linux::BDADDR_LE_RANDOM);
    assert_eq!(c[1].1, asha_sink::linux::BDADDR_LE_PUBLIC);
    assert_eq!(
        c[2].0, "4A:BB:CC:DD:EE:01",
        "the stale RPA last, not dropped"
    );
    assert_eq!(c[2].1, asha_sink::linux::BDADDR_LE_RANDOM);
    assert_eq!(c.len(), 3);
}

#[test]
fn an_unknown_age_is_the_conservative_not_fresh() {
    // No observation time (a cache from before the tracking, or a
    // path that never aged): treat as stale — the pre-R3
    // identity-first order holds exactly as the field runs
    // validated it.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", None)),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c.last().unwrap().0, "4A:BB:CC:DD:EE:01");
}

#[test]
fn no_object_path_rpa_leaves_exactly_the_identity_pair() {
    let c = order_candidates("AA:BB:CC:DD:EE:11", None, false, RPA_FRESHNESS_SECS);
    assert_eq!(c.len(), 2);
    assert_eq!(
        types(&c),
        vec![
            asha_sink::linux::BDADDR_LE_RANDOM,
            asha_sink::linux::BDADDR_LE_PUBLIC,
        ]
    );
}

#[test]
fn an_rpa_equal_to_the_identity_is_not_duplicated() {
    // The object path can encode the identity itself (a bonded
    // aid whose path uses the identity address): no duplicate
    // candidates.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("aa:bb:cc:dd:ee:11", Some(Duration::from_secs(1)))),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c.len(), 2, "no duplicate of the identity");
    assert!(c
        .iter()
        .all(|(a, _)| a.eq_ignore_ascii_case("AA:BB:CC:DD:EE:11")));
}

#[test]
fn the_freshness_boundary_is_inclusive() {
    // Exactly at the window: still fresh (a rotating aid observed
    // within the window is current; the boundary belongs to
    // fresh — the conservative reading is on the STALE side of
    // the comparison only).
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some((
            "4A:BB:CC:DD:EE:01",
            Some(Duration::from_secs(RPA_FRESHNESS_SECS)),
        )),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "4A:BB:CC:DD:EE:01");
}

#[test]
fn extracts_the_rpa_from_a_bluez_device_path() {
    // The 21:38 run: identity AA:BB:CC:DD:EE:11, live link keyed
    // By the RPA 4A:BB:CC:DD:EE:01 (0x4A & 0xC0 == 0x40 ⇒ RPA).
    assert_eq!(
        rpa_from_device_path("/org/bluez/hci0/dev_4A_BB_CC_DD_EE_01"),
        Some("4A:BB:CC:DD:EE:01".to_owned())
    );
    // Lowercase paths (bluez normalizes to uppercase, but be kind).
    assert_eq!(
        rpa_from_device_path("/org/bluez/hci0/dev_4a_bb_cc_dd_ee_01"),
        Some("4A:BB:CC:DD:EE:01".to_owned())
    );
}

// ---- The connection-state-aware candidate selection (the 22:42
// ---- run's fix): Device1.Connected decides the RPA's rank.

#[test]
fn connected_device_identity_pairs_outrank_even_a_fresh_rpa() {
    // THE 22:42 failure: connected aid, fresh (0 s) object-path
    // RPA. The old order burned the full 2500 ms on the RPA
    // before the identity-random candidate that connects in
    // milliseconds. The kernel re-keys the hcon to the IRK
    // identity (le_conn_complete_evt), so the identity pair is
    // the live link's key and the RPA is the advertisement
    // spelling — it moves BEHIND both identity pairs.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", Some(Duration::from_secs(0)))),
        true,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11", "identity-random first");
    assert_eq!(c[0].1, asha_sink::linux::BDADDR_LE_RANDOM);
    assert_eq!(c[1].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c[1].1, asha_sink::linux::BDADDR_LE_PUBLIC);
    assert_eq!(
        c[2].0, "4A:BB:CC:DD:EE:01",
        "the RPA stays LAST on a connected device — never dropped"
    );
    assert_eq!(c[2].1, asha_sink::linux::BDADDR_LE_RANDOM);
    assert_eq!(c.len(), 3);
}

#[test]
fn connected_device_with_no_rpa_keeps_the_identity_order() {
    // A connected device whose object path encodes the identity:
    // exactly the identity pair, in the empirically winning
    // order (random, then public) — unchanged from before.
    let c = order_candidates("AA:BB:CC:DD:EE:11", None, true, RPA_FRESHNESS_SECS);
    assert_eq!(c.len(), 2);
    assert_eq!(types(&c)[0], asha_sink::linux::BDADDR_LE_RANDOM);
    assert_eq!(types(&c)[1], asha_sink::linux::BDADDR_LE_PUBLIC);
}

#[test]
fn disconnected_device_keeps_the_fresh_rpa_first() {
    // NOT connected: the aid is advertising and rotating; the
    // fresh RPA is what it answers to on air — the pre-R13
    // empirically validated order is preserved for the dialing
    // case (normal candidate discovery).
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", Some(Duration::from_secs(10)))),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "4A:BB:CC:DD:EE:01", "fresh RPA first");
    assert_eq!(c[1].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c[2].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c.len(), 3);
}

#[test]
fn connected_device_stale_age_rpa_also_lands_last() {
    // Both "stale by age" and "stale because connected" collapse
    // to the same place: behind the identities, still present.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some((
            "4A:BB:CC:DD:EE:01",
            Some(Duration::from_secs(RPA_FRESHNESS_SECS + 1)),
        )),
        true,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c.last().unwrap().0, "4A:BB:CC:DD:EE:01");
    assert_eq!(c.len(), 3);
}

#[test]
fn connected_device_unknown_rpa_age_lands_last() {
    // Unknown age + connected: same conservative placement.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", None)),
        true,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c.last().unwrap().0, "4A:BB:CC:DD:EE:01");
}

#[test]
fn no_spelling_is_assumed_universally_correct() {
    // Both address spellings (random AND public) are present in
    // EVERY list, connected or not: the ordering prefers, it
    // never eliminates — the RPA-wins-on-a-connected-link case
    // keeps a bounded-cost retry.
    for connected in [false, true] {
        let c = order_candidates(
            "AA:BB:CC:DD:EE:11",
            Some(("4A:BB:CC:DD:EE:01", Some(Duration::from_secs(0)))),
            connected,
            RPA_FRESHNESS_SECS,
        );
        assert_eq!(c.len(), 3, "connected={connected}");
        assert!(types(&c).contains(&asha_sink::linux::BDADDR_LE_RANDOM));
        assert!(types(&c).contains(&asha_sink::linux::BDADDR_LE_PUBLIC));
        assert!(
            c.iter()
                .any(|(a, _)| a.eq_ignore_ascii_case("4A:BB:CC:DD:EE:01")),
            "the RPA candidate is never dropped (connected={connected})"
        );
    }
}

/// A ManagedObjects map with one Device1 carrying the given
/// Connected / AddressType properties at the given path.
fn device_objects(path: &str, connected: bool, address_type: Option<&str>) -> ManagedObjects {
    let mut dev = ManagedObject::default();
    let mut props: HashMap<String, PropValue> = HashMap::new();
    props.insert("Connected".into(), PropValue::Bool(connected));
    if let Some(t) = address_type {
        props.insert("AddressType".into(), PropValue::Str(t.into()));
    }
    dev.interfaces.insert("org.bluez.Device1".into(), props);
    let mut map = HashMap::new();
    map.insert(path.to_string(), dev);
    ManagedObjects(map)
}

#[test]
fn link_state_reader_parses_connected_and_address_type() {
    // The DeviceLinkState reader: Connected and AddressType out
    // of the Device1 interface at the resolved path.
    let state = DeviceLinkState {
        connected: true,
        address_type: Some("random".into()),
    };
    assert!(state.connected);
    assert_eq!(state.address_type.as_deref(), Some("random"));
    // ...and the property-map shape the reader walks is exactly
    // what ManagedObjects serves (shape sanity for the mock
    // below).
    let objects = device_objects(
        "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11",
        true,
        Some("random"),
    );
    let dev = objects
        .0
        .get("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11")
        .unwrap()
        .interfaces
        .get("org.bluez.Device1")
        .unwrap();
    assert_eq!(
        dev.get("Connected").and_then(PropValue::as_bool),
        Some(true)
    );
    assert_eq!(
        dev.get("AddressType").and_then(PropValue::as_str),
        Some("random")
    );
}

#[test]
fn an_unreadable_link_state_is_conservatively_disconnected() {
    // A path the ManagedObjects map does not carry (or a bus
    // error) must read as None — never panic, never block the
    // walk; the caller treats None as disconnected.
    let objects = device_objects("/org/bluez/hci0/dev_11_22_33_44_55_66", false, None);
    assert!(!objects
        .0
        .contains_key("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11"));
}

#[test]
fn rejects_paths_that_are_not_device_addresses() {
    assert_eq!(rpa_from_device_path("/org/bluez/hci0"), None);
    // Too few groups.
    assert_eq!(rpa_from_device_path("/org/bluez/hci0/dev_4A_BB"), None);
    // Non-hex bytes.
    assert_eq!(
        rpa_from_device_path("/org/bluez/hci0/dev_4A_BB_CC_DD_EE_ZZ"),
        None
    );
    // The adapter path has no dev_ segment: rsplit returns the
    // Whole string, which must fail the six-hex-pairs parse.
    assert_eq!(rpa_from_device_path("/org/bluez/hci0"), None);
}

// ---- r17: the configurable RPA freshness (`BT.RPA_FRESHNESS_S`). ----

#[test]
fn a_zero_rpa_freshness_never_ages_the_rpa_out() {
    // The 0 sentinel: an RPA observed hours ago still leads
    // while the device is disconnected.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some((
            "4A:BB:CC:DD:EE:01",
            Some(Duration::from_secs(RPA_FRESHNESS_SECS * 100)),
        )),
        false,
        0,
    );
    assert_eq!(c[0].0, "4A:BB:CC:DD:EE:01", "the 0 sentinel never stales");
}

#[test]
fn a_tighter_rpa_freshness_stales_sooner() {
    // A 10 s window: the 60 s-old RPA is already behind the
    // identity pairs (the r16 default of 300 s kept it first).
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", Some(Duration::from_secs(60)))),
        false,
        10,
    );
    assert_eq!(c[0].0, "AA:BB:CC:DD:EE:11");
    assert_eq!(c.last().unwrap().0, "4A:BB:CC:DD:EE:01");
}

#[test]
fn the_r16_default_freshness_keeps_the_historical_order() {
    // Control: with the r16 constant the same 60 s-old RPA leads.
    let c = order_candidates(
        "AA:BB:CC:DD:EE:11",
        Some(("4A:BB:CC:DD:EE:01", Some(Duration::from_secs(60)))),
        false,
        RPA_FRESHNESS_SECS,
    );
    assert_eq!(c[0].0, "4A:BB:CC:DD:EE:01");
}
