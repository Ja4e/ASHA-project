// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The IDENTITY-BASED RECONNECTION contract, end to end: a hearing
//! aid whose Bluetooth address ROTATES after failed connection
//! attempts is recognized by its advertised (ear, HiSyncId) identity,
//! the current address is updated, and the reconnect worker targets
//! the NEW address — never the stale one.
//!
//! The full path each test drives (the same chain the application
//! wires at runtime):
//!
//! 1. an ASHA Service Data advertisement (the `asha_advert` parser —
//!    what `BluezDevice::from_managed` extracts off `ServiceData`);
//! 2. the known-aids RESOLVER (`resolve_advert` → the store's
//!    `(hi_sync_id, side)` key) — the `ManagerEvent::DeviceAdded`
//!    Stage C branch;
//! 3. the CLAIM (one live MAC per identity, generation-stamped);
//! 4. the reconnect engine's worker over a REAL
//!    `SecondaryReconnectionManager` whose transport asks the SAME
//!    resolver question the app's `AppReconnectTransport` asks
//!    (`find_current_address`);
//! 5. the transport's `try_connect` target — asserted to be the
//!    rediscovered address, deterministically (a gate that records
//!    connects; no sleeps beyond the engine's own bounded backoff
//!    waits, which the fake backoff keeps at 10 ms).
//!
//! The GATT ReadOnlyProperties parsing (the verified-identity write
//! side) is exercised directly: the same 17-byte blob BlueZ returns
//! at DeviceReady, including the little-endian codecs u16.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use asha_app::app::device_lifecycle::{parse_asha_props, Side};
use asha_app::app::known_aids::KnownAidsStore;
use asha_app::app::known_aids_resolver::{AdvertResolution, KnownAidResolver};
use asha_bluetooth::reconnect::{
    ReconnectBackoff, ReconnectTransport, SecondaryReconnectionManager,
};

// ---------------------------------------------------------------------
// Fakes and helpers
// ---------------------------------------------------------------------

const HI: u64 = 0x1122334455667788;
/// The advertisement prefix of `HI`: its first four LE bytes.
fn hi_prefix() -> [u8; 4] {
    (HI as u32).to_le_bytes()
}

/// The ASHA Service Data payload BlueZ reports for one aid.
fn advert_payload(right: bool, prefix: [u8; 4]) -> asha_bluetooth::asha_advert::AshaAdvert {
    let caps = if right { 0x03 } else { 0x02 }; // binaural + side bit
    asha_bluetooth::asha_advert::parse_payload(&[
        0x01, caps, prefix[0], prefix[1], prefix[2], prefix[3],
    ])
    .expect("valid advert payload")
}

/// The 17-byte ReadOnlyProperties blob of one aid (the GATT shape:
/// version, capabilities, HiSyncId LE, feature map, render delay,
/// reserved, codecs u16 LE — G.722 = 0x0002).
fn rop_blob(right: bool, hi: u64) -> Vec<u8> {
    let mut b = vec![0x01u8, if right { 0x03 } else { 0x02 }];
    b.extend_from_slice(&hi.to_le_bytes());
    b.push(0x00); // feature map
    b.extend_from_slice(&0x0064u16.to_le_bytes()); // render delay 100 ms
    b.extend_from_slice(&0x0000u16.to_le_bytes()); // reserved
    b.extend_from_slice(&0x0002u16.to_le_bytes()); // codecs: G.722
    assert_eq!(b.len(), 17);
    b
}

/// The app's Stage C event branch, extracted verbatim in behavior:
/// an advert for an UNKNOWN MAC that matches a known aid claims the
/// identity and reports the aid (the application pokes the worker
/// for the aid's known address right after).
fn stage_c_on_advert(
    resolver: &KnownAidResolver,
    mac: &str,
    generation: u64,
    right: bool,
) -> Option<(String, u64)> {
    let advert = advert_payload(right, hi_prefix());
    let side = if advert.right {
        Side::Right
    } else {
        Side::Left
    };
    match resolver.resolve_advert(advert.hi_sync_prefix, side) {
        AdvertResolution::Matched { aid } => {
            let rotated = !aid.last_mac.eq_ignore_ascii_case(mac);
            if rotated {
                assert!(
                    resolver.claim(aid.hi_sync_id, aid.side, mac, generation),
                    "the claim for the rotated address is granted"
                );
                Some((aid.last_mac.clone(), aid.hi_sync_id))
            } else {
                None
            }
        }
        AdvertResolution::Ambiguous { candidates } => {
            panic!("ambiguous advert must not happen in this scenario ({candidates})");
        }
        _ => None,
    }
}

/// The connect-recording transport: `find_current_address` asks the
/// SAME resolver the app's transport asks; `try_connect` records its
/// target (the assertion surface).
struct RotationTransport {
    resolver: Arc<KnownAidResolver>,
    connects: Mutex<Vec<String>>,
    /// try_connect succeeds for these MACs only.
    accept: Mutex<Vec<String>>,
    present: AtomicBool,
    connects_counted: AtomicUsize,
}

impl ReconnectTransport for RotationTransport {
    fn try_connect(&self, mac: &str) -> bool {
        self.connects_counted.fetch_add(1, Ordering::SeqCst);
        self.connects.lock().unwrap().push(mac.to_owned());
        self.accept
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mac))
    }
    fn device_present(&self, _mac: &str) -> bool {
        self.present.load(Ordering::SeqCst)
    }
    fn find_current_address(&self, mac: &str) -> (String, bool) {
        self.resolver.find_current_address(mac)
    }
}

fn quick_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        mode: "constant".into(),
        initial_delay_s: 0.01,
        max_delay_s: 0.02,
        max_attempts: 40,
        backoff_multiplier: 1.0,
        retry_attempts: 1,
        retry_delay_s: 0.01,
        immediate_first: false,
        ..asha_bluetooth::reconnect::ReconnectBackoff::default()
    }
}

/// The engine with the pair gate DISABLED (no D-Bus traffic; the gate
/// has its own suites) over the recording transport.
fn engine_with(transport: Arc<RotationTransport>) -> Arc<SecondaryReconnectionManager> {
    let bus = asha_mock_bluez::MockBus::start();
    let dbus = asha_bluetooth::settings::DbusSettings::default();
    let conn = zbus::blocking::Connection::from(bus.client_async());
    let resolver = asha_bluetooth::resolver::Resolver::new(conn.clone(), bus.client_async(), dbus);
    let gate = asha_bluetooth::pairing::PairBeforeConnectGate::new(
        asha_bluetooth::settings::PairGateSettings { enabled: false },
        &asha_bluetooth::settings::DbusSettings::default(),
        conn,
        resolver,
    );
    Arc::clone(&SecondaryReconnectionManager::new(
        transport,
        gate,
        quick_backoff(),
    ))
}

/// Wait for the engine to connect `mac` (bounded polling over the
/// recorded connects — deterministic because the fake backoff paces
/// attempts at 10 ms).
fn wait_connected(transport: &RotationTransport, mac: &str, ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < deadline {
        if transport
            .connects
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mac))
        {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

fn temp_store(tag: &str) -> (KnownAidsStore, tempfile::TempDir) {
    let dir = tempfile::Builder::new()
        .prefix(&format!("asha_rotation_{tag}_"))
        .tempdir()
        .unwrap();
    let path = dir.path().join("known_hearing_aids.json");
    (KnownAidsStore::open(&path).unwrap(), dir)
}

const LEFT_A: &str = "AA:00:00:00:00:01";
const RIGHT_B: &str = "BB:00:00:00:00:02";
const LEFT_C: &str = "CC:00:00:00:00:03";
const RIGHT_D: &str = "DD:00:00:00:00:04";

/// A store with BOTH aids of the pair verified at their original
/// addresses (what two DeviceReady writes produced).
fn pair_store(tag: &str) -> (KnownAidsStore, tempfile::TempDir) {
    let (store, dir) = temp_store(tag);
    let left = parse_asha_props(LEFT_A, &rop_blob(false, HI)).expect("left identity");
    let right = parse_asha_props(RIGHT_B, &rop_blob(true, HI)).expect("right identity");
    store.remember(&left);
    store.remember(&right);
    (store, dir)
}

// ---------------------------------------------------------------------
// The identity extraction (Phase 2)
// ---------------------------------------------------------------------

#[test]
fn the_rop_blob_parses_both_ears_and_the_full_hisync() {
    let left = parse_asha_props(LEFT_A, &rop_blob(false, HI)).expect("left");
    assert_eq!(
        (left.side, left.hi_sync_id, left.binaural),
        (Side::Left, HI, true)
    );
    let right = parse_asha_props(RIGHT_B, &rop_blob(true, HI)).expect("right");
    assert_eq!(right.side, Side::Right);
    // THE CODECS FIX: a little-endian u16 at bytes 15..17 — the
    // G.722 bit (0x0002) must survive (the pre-fix shape read byte
    // 16, the high byte, and recorded 0).
    assert_eq!(left.codecs, 0x2, "codecs is the LE u16, not the high byte");
    assert_eq!(right.codecs, 0x2);
    // Both ears share the pair id; the identity KEY (hi, side)
    // differs exactly by the ear.
    assert_eq!(left.hi_sync_id, right.hi_sync_id);
    assert_ne!(left.side, right.side);
}

#[test]
fn malformed_or_short_rop_blobs_are_rejected() {
    for len in [0usize, 1, 5, 16] {
        assert!(
            parse_asha_props(LEFT_A, &vec![0u8; len]).is_none(),
            "a {len}-byte blob is not a ReadOnlyProperties value"
        );
    }
}

// ---------------------------------------------------------------------
// The Phase 4 sequence: both aids rotate after failed attempts
// ---------------------------------------------------------------------

#[test]
fn both_aids_rotating_reconnects_at_the_new_addresses() {
    let (store, _dir) = pair_store("both");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    let transport = Arc::new(RotationTransport {
        resolver: Arc::clone(&resolver),
        connects: Mutex::new(Vec::new()),
        accept: Mutex::new(vec![LEFT_C.to_owned(), RIGHT_D.to_owned()]),
        present: AtomicBool::new(true),
        connects_counted: AtomicUsize::new(0),
    });
    let engine = engine_with(Arc::clone(&transport));

    // 1-3. Both workers start (the disconnect path) under the OLD
    // addresses; several attempts FAIL against them.
    *transport.accept.lock().unwrap() = Vec::new();
    engine.start(LEFT_A, "Left");
    engine.start(RIGHT_B, "Right");
    assert!(
        wait_connected(&transport, LEFT_A, 300),
        "attempts ran against the old LEFT address"
    );
    assert!(wait_connected(&transport, RIGHT_B, 300));

    // 4-6. The aids rotate: each connection attempt failed and the
    // addresses changed.
    // 7-8. Rediscovery: the same identities advertise at C and D
    // (Stage C: resolve + claim), in either order.
    let poke_left = stage_c_on_advert(&resolver, LEFT_C, 1, false);
    let poke_right = stage_c_on_advert(&resolver, RIGHT_D, 1, true);
    assert_eq!(
        poke_left.as_ref().map(|(m, _)| m.as_str()),
        Some(LEFT_A.to_ascii_lowercase().as_str())
    );
    assert_eq!(
        poke_right.as_ref().map(|(m, _)| m.as_str()),
        Some(RIGHT_B.to_ascii_lowercase().as_str())
    );
    // The workers wake (the app pokes the tracked OLD address).
    engine.poke(LEFT_A);
    engine.poke(RIGHT_B);

    // The transports now ACCEPT the new addresses (the rediscovery
    // found them; the aid is there).
    *transport.accept.lock().unwrap() = vec![LEFT_C.to_owned(), RIGHT_D.to_owned()];

    // 9-12. LEFT reconnects at C and RIGHT at D — never A/B again.
    assert!(
        wait_connected(&transport, LEFT_C, 2_000),
        "LEFT reconnected at its new address"
    );
    assert!(
        wait_connected(&transport, RIGHT_D, 2_000),
        "RIGHT reconnected at its new address"
    );
    engine.stop_all();
    let connects = transport.connects.lock().unwrap().clone();
    let stale_after_rotation = connects
        .iter()
        .skip_while(|m| !m.eq_ignore_ascii_case(LEFT_C) && !m.eq_ignore_ascii_case(RIGHT_D))
        .any(|m| m.eq_ignore_ascii_case(LEFT_A) || m.eq_ignore_ascii_case(RIGHT_B));
    assert!(
        !stale_after_rotation,
        "no stale-address attempt follows the rediscovery: {connects:?}"
    );
}

#[test]
fn only_left_rotating_keeps_right_on_its_own_address() {
    let (store, _dir) = pair_store("leftonly");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    let transport = Arc::new(RotationTransport {
        resolver: Arc::clone(&resolver),
        connects: Mutex::new(Vec::new()),
        accept: Mutex::new(vec![RIGHT_B.to_owned()]),
        present: AtomicBool::new(true),
        connects_counted: AtomicUsize::new(0),
    });
    let engine = engine_with(Arc::clone(&transport));

    engine.start(LEFT_A, "Left");
    engine.start(RIGHT_B, "Right");
    // Only LEFT rotates.
    stage_c_on_advert(&resolver, LEFT_C, 1, false);
    engine.poke(LEFT_A);
    *transport.accept.lock().unwrap() = vec![LEFT_C.to_owned(), RIGHT_B.to_owned()];
    assert!(wait_connected(&transport, LEFT_C, 2_000));
    assert!(wait_connected(&transport, RIGHT_B, 2_000));
    engine.stop_all();
    // RIGHT's worker targeted exactly its own (unchanged) address:
    // every RIGHT_B connect in the record, and never a stale one.
    let connects = transport.connects.lock().unwrap().clone();
    assert!(
        connects.iter().any(|m| m.eq_ignore_ascii_case(RIGHT_B)),
        "RIGHT connected its own address"
    );
    assert!(
        !connects.iter().any(|m| m.eq_ignore_ascii_case(RIGHT_D)),
        "RIGHT was never driven to a phantom rotated address: {connects:?}"
    );
}

#[test]
fn several_consecutive_rotations_never_create_duplicate_identities() {
    let (store, _dir) = pair_store("multi");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    // A sequence of rotations: C1 → C2 → C3, each claimed at a newer
    // generation (the observation hub's generation advances).
    for (i, mac) in [
        "CC:00:00:00:00:03",
        "CE:00:00:00:00:13",
        "CF:00:00:00:00:23",
    ]
    .iter()
    .enumerate()
    {
        stage_c_on_advert(&resolver, mac, (i + 1) as u64, false);
    }
    // The identity resolution still finds ONE aid for the LEFT side,
    // and the CURRENT address is the LATEST claim.
    assert_eq!(
        resolver.resolve_advert(hi_prefix(), Side::Left),
        AdvertResolution::Matched {
            aid: asha_app::app::known_aids::KnownAid {
                hi_sync_id: HI,
                side: Side::Left,
                binaural: true,
                codecs: 0x2,
                last_mac: LEFT_A.to_ascii_lowercase(),
            }
        }
    );
    let transport = Arc::new(RotationTransport {
        resolver: Arc::clone(&resolver),
        connects: Mutex::new(Vec::new()),
        accept: Mutex::new(vec!["CF:00:00:00:00:23".to_owned()]),
        present: AtomicBool::new(true),
        connects_counted: AtomicUsize::new(0),
    });
    let engine = engine_with(Arc::clone(&transport));
    engine.start(LEFT_A, "Left");
    assert!(
        wait_connected(&transport, "CF:00:00:00:00:23", 2_000),
        "the worker follows the LATEST rotation"
    );
    engine.stop_all();
}

#[test]
fn a_failed_connection_never_erases_the_saved_identity() {
    let (store, dir) = temp_store("failkeep");
    let path = dir.path().join("known_hearing_aids.json");
    let left = parse_asha_props(LEFT_A, &rop_blob(false, HI)).unwrap();
    store.remember(&left);
    drop(store);
    // A "failed connection" never touches the store (there is no
    // forget path at all) — the file still carries the identity.
    let reopened = KnownAidsStore::open(&path).unwrap();
    let known = reopened
        .find(HI, Side::Left)
        .expect("identity survived the failure");
    assert_eq!(known.last_mac, LEFT_A.to_ascii_lowercase());
}

#[test]
fn the_identity_survives_an_application_restart() {
    let (store, dir) = temp_store("restart");
    let path = dir.path().join("known_hearing_aids.json");
    store.remember(&parse_asha_props(LEFT_A, &rop_blob(false, HI)).unwrap());
    store.remember(&parse_asha_props(RIGHT_B, &rop_blob(true, HI)).unwrap());
    drop(store);
    // A fresh process: a new store, a new resolver over the same file.
    let store2 = KnownAidsStore::open(&path).unwrap();
    let resolver = KnownAidResolver::new(Some(Arc::new(store2)));
    // The rotated advertisement resolves to the saved identity.
    match resolver.resolve_advert(hi_prefix(), Side::Right) {
        AdvertResolution::Matched { aid } => {
            assert_eq!(aid.hi_sync_id, HI);
            assert_eq!(aid.side, Side::Right);
        }
        other => panic!("the saved RIGHT aid survives the restart: {other:?}"),
    }
}

#[test]
fn the_same_hisync_opposite_ear_is_not_an_identity_collision() {
    let (store, _dir) = pair_store("sides");
    let resolver = KnownAidResolver::new(Some(Arc::new(store)));
    // LEFT's prefix on the RIGHT side: the pair's OTHER aid — a
    // different identity key, not LEFT's.
    match resolver.resolve_advert(hi_prefix(), Side::Right) {
        AdvertResolution::Matched { aid } => {
            assert_eq!((aid.side, aid.hi_sync_id), (Side::Right, HI));
            assert_eq!(aid.last_mac, RIGHT_B.to_ascii_lowercase());
        }
        other => panic!("the right aid is its own record: {other:?}"),
    }
    // A claim for the LEFT identity does not touch the RIGHT record.
    assert!(resolver.claim(HI, Side::Left, LEFT_C, 1));
    let right = resolver.candidate_for(RIGHT_B).expect("RIGHT unaffected");
    assert_eq!(right.side, Side::Right);
    assert_eq!(right.last_mac, RIGHT_B.to_ascii_lowercase());
}

#[test]
fn the_same_ear_different_hisync_is_a_different_pair() {
    let (store, _dir) = temp_store("pairs");
    store.remember(&parse_asha_props(LEFT_A, &rop_blob(false, HI)).unwrap());
    let resolver = KnownAidResolver::new(Some(Arc::new(store)));
    // A different pair advertises the same EAR with a different
    // HiSyncId prefix: unknown, never matched to the saved aid.
    let other = ((HI + 1) as u32).to_le_bytes();
    assert_eq!(
        resolver.resolve_advert(other, Side::Left),
        AdvertResolution::Unknown
    );
    // Its MAC is not known, and the worker for it would connect
    // exactly that MAC (the stored-address behavior).
    assert_eq!(
        resolver.find_current_address("99:00:00:00:00:99"),
        ("99:00:00:00:00:99".to_owned(), false)
    );
}

#[test]
fn a_stale_discovery_cannot_overwrite_the_newer_address() {
    let (store, _dir) = pair_store("stale");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    // The CURRENT generation (2) claims C (the newest observation).
    assert!(resolver.claim(HI, Side::Left, LEFT_C, 2));
    // A STALE event (generation 1, an old discovery completion) tries
    // to claim the OLD address A back: refused by the generation
    // guard — the newer claim owns the identity.
    assert!(
        !resolver.claim(HI, Side::Left, LEFT_A, 1),
        "a stale claim is refused"
    );
    assert_eq!(
        resolver.find_current_address(LEFT_A),
        (LEFT_C.to_ascii_lowercase(), true),
        "the worker still targets the NEWER address"
    );
}

#[test]
fn reverse_discovery_order_matches_both_sides() {
    let (store, _dir) = pair_store("reverse");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    // RIGHT is rediscovered FIRST, LEFT second: order is irrelevant
    // to the (prefix, side) key.
    let poke_right = stage_c_on_advert(&resolver, RIGHT_D, 1, true);
    let poke_left = stage_c_on_advert(&resolver, LEFT_C, 1, false);
    assert_eq!(
        poke_right.map(|(m, _)| m),
        Some(RIGHT_B.to_ascii_lowercase())
    );
    assert_eq!(poke_left.map(|(m, _)| m), Some(LEFT_A.to_ascii_lowercase()));
    // Each rotated address resolves to its own side.
    assert_eq!(
        resolver.find_current_address(LEFT_A),
        (LEFT_C.to_ascii_lowercase(), true)
    );
    assert_eq!(
        resolver.find_current_address(RIGHT_B),
        (RIGHT_D.to_ascii_lowercase(), true)
    );
}

#[test]
fn old_and_new_bluez_objects_coexisting_prefer_the_claimed_current() {
    let (store, _dir) = pair_store("coexist");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    // Both the OLD object (still in BlueZ) and the NEW one advertise:
    // the old address re-advertises (its object lingers), the new
    // one claims at a newer generation.
    assert!(resolver.claim(HI, Side::Left, LEFT_C, 2));
    // The lingering OLD object's advert (generation 1 — the stale
    // event) cannot steal the claim back.
    assert!(!resolver.claim(HI, Side::Left, LEFT_A, 1));
    assert_eq!(
        resolver.find_current_address(LEFT_A),
        (LEFT_C.to_ascii_lowercase(), true)
    );
}

#[test]
fn one_aid_rediscovered_before_the_other_stays_independent() {
    let (store, _dir) = pair_store("onefirst");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    // Only LEFT is rediscovered; RIGHT's record is untouched.
    stage_c_on_advert(&resolver, LEFT_C, 1, false);
    assert_eq!(
        resolver.find_current_address(LEFT_A),
        (LEFT_C.to_ascii_lowercase(), true)
    );
    // RIGHT has no claim: its worker keeps its stored address.
    assert_eq!(
        resolver.find_current_address(RIGHT_B),
        (RIGHT_B.to_ascii_lowercase(), true)
    );
    // ... and RIGHT's identity is still its own record.
    let right = resolver.candidate_for(RIGHT_B).unwrap();
    assert_eq!(right.side, Side::Right);
}

#[test]
fn an_ambiguous_prefix_is_rejected_not_guessed() {
    let (store, _dir) = temp_store("ambig");
    // Two saved aids share the 4-byte prefix on the SAME side (the
    // advertisement cannot distinguish them).
    store.remember(&parse_asha_props(LEFT_A, &rop_blob(false, HI)).unwrap());
    store.remember(
        &parse_asha_props("AA:00:00:00:00:77", &rop_blob(false, 0x9999888855667788)).unwrap(),
    );
    let resolver = KnownAidResolver::new(Some(Arc::new(store)));
    match resolver.resolve_advert(hi_prefix(), Side::Left) {
        AdvertResolution::Ambiguous { candidates } => assert_eq!(candidates, 2),
        other => panic!("an ambiguous match is rejected, not guessed: {other:?}"),
    }
    // And no claim was made for either identity: nothing was guessed.
    assert!(resolver.candidate_for(LEFT_A).is_some()); // the direct record stays
    assert!(!resolver.mac_is_known("CC:00:00:00:00:99"));
}

#[test]
fn the_worker_connects_the_old_address_only_before_the_rotation() {
    // The ORDERING proof: the recorded connect sequence for the LEFT
    // worker is [.. A attempts .., C attempts ..] — the stale address
    // appears only BEFORE the rediscovery, never after.
    let (store, _dir) = pair_store("ordering");
    let resolver = Arc::new(KnownAidResolver::new(Some(Arc::new(store))));
    let transport = Arc::new(RotationTransport {
        resolver: Arc::clone(&resolver),
        connects: Mutex::new(Vec::new()),
        accept: Mutex::new(Vec::new()),
        present: AtomicBool::new(true),
        connects_counted: AtomicUsize::new(0),
    });
    let engine = engine_with(Arc::clone(&transport));
    engine.start(LEFT_A, "Left");
    assert!(wait_connected(&transport, LEFT_A, 300));
    stage_c_on_advert(&resolver, LEFT_C, 1, false);
    engine.poke(LEFT_A);
    *transport.accept.lock().unwrap() = vec![LEFT_C.to_owned()];
    assert!(wait_connected(&transport, LEFT_C, 2_000));
    engine.stop_all();
    let connects = transport.connects.lock().unwrap().clone();
    let first_new = connects
        .iter()
        .position(|m| m.eq_ignore_ascii_case(LEFT_C))
        .expect("the new address was targeted");
    let stale_after = connects[first_new..]
        .iter()
        .any(|m| m.eq_ignore_ascii_case(LEFT_A));
    assert!(
        !stale_after,
        "no stale attempt after the new address: {connects:?}"
    );
    // The old address WAS tried before (the worker was genuinely
    // working against the then-current address).
    assert!(
        connects[..first_new]
            .iter()
            .any(|m| m.eq_ignore_ascii_case(LEFT_A)),
        "the old address was the target before the rotation"
    );
}
