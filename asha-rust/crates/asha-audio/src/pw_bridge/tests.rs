// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `pw_bridge.rs`.

use super::*;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64 as Gen;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

/// Deterministic deps: recorded writes, scriptable confirmations,
/// per-MAC connection generations.
struct FakeDeps {
    #[allow(dead_code)]
    writes: StdMutex<Vec<(String, i8)>>,
    generations: StdMutex<HashMap<String, u64>>,
    logs: StdMutex<Vec<(u8, String)>>,
    next_gen: Gen,
}

impl FakeDeps {
    fn new() -> Self {
        FakeDeps {
            writes: StdMutex::new(Vec::new()),
            generations: StdMutex::new(HashMap::new()),
            logs: StdMutex::new(Vec::new()),
            next_gen: Gen::new(1),
        }
    }

    fn connect(&self, mac: &str) -> u64 {
        let g = self.next_gen.fetch_add(1, Ordering::SeqCst);
        self.generations.lock().unwrap().insert(mac.to_owned(), g);
        g
    }

    #[allow(dead_code)]
    fn writes(&self) -> Vec<(String, i8)> {
        self.writes.lock().unwrap().clone()
    }
}

impl VolumeBridgeDeps for FakeDeps {
    fn connection_generation(&self, mac: &str) -> u64 {
        self.generations
            .lock()
            .unwrap()
            .get(mac)
            .copied()
            .unwrap_or(0)
    }
    fn log(&self, level: u8, message: &str) {
        self.logs.lock().unwrap().push((level, message.to_owned()));
    }
}

fn parsed(channel: Vec<f32>) -> PropsObservation {
    PropsObservation {
        channel,
        hardware: false,
        muted: false,
    }
}

fn bridge() -> (VolumeBridge<FakeDepsHandle>, Arc<FakeDeps>) {
    let deps = Arc::new(FakeDeps::new());
    deps.connect("AA");
    deps.connect("BB");
    let b = VolumeBridge::new(
        "asha_combined",
        FakeDepsHandle(deps.clone()),
        &[("AA".into(), -64), ("BB".into(), -64)],
    );
    (b, deps)
}

// A tiny adapter so the tests can share one FakeDeps between the
// bridge and the assertions (the bridge takes ownership).
struct FakeDepsHandle(Arc<FakeDeps>);
impl VolumeBridgeDeps for FakeDepsHandle {
    fn connection_generation(&self, mac: &str) -> u64 {
        self.0.connection_generation(mac)
    }
    fn log(&self, level: u8, message: &str) {
        self.0.log(level, message)
    }
}

#[test]
fn echo_of_publication_is_ignored() {
    let (b, _deps) = bridge();
    let publication = b.publish(-64, 2);
    // The exact channel vector we published comes back as a Props
    // event: it is an echo, nothing is dispatched.
    let actions = b.on_props(
        &parsed(publication.channel_volumes.clone()),
        Some(&publication.soft_volumes),
    );
    assert!(actions.dispatch.is_empty());
    assert!(!actions.republish_guard);
    assert_eq!(b.stats().echoes, 1);
    assert_eq!(b.stats().requests, 0);
}

#[test]
fn user_request_dispatches_to_all_devices() {
    let (b, _deps) = bridge();
    // GNOME sets ~43.75% linear -> byte -72 (0.4375*128-128 = -72).
    let actions = b.on_props(&parsed(vec![0.4375, 0.4375]), None);
    // MAC-sorted deterministic order (BTreeMap), one DISTINCT
    // request ID per device.
    assert_eq!(actions.dispatch.len(), 2);
    let (mac_a, byte_a, id_a) = &actions.dispatch[0];
    let (mac_b, byte_b, id_b) = &actions.dispatch[1];
    assert_eq!((mac_a.as_str(), *byte_a), ("AA", -72));
    assert_eq!((mac_b.as_str(), *byte_b), ("BB", -72));
    assert_ne!(id_a, id_b, "each device's write carries its own request ID");
    // The bridge ARBITRATES: the host performs the writes, so no
    // deps method fired during classification (the trait has no
    // write surface at all).
    assert_eq!(b.stats().requests, 1);
}

/// THE DUAL-AID PROOF (the combined-topology contract): ONE
/// request on the combined surface must move BOTH aids' hardware
/// volume in the SAME dispatch. The bridge's device set is
/// topology-independent; the surface only names the watched node.
#[test]
fn one_combined_surface_request_controls_both_aids_simultaneously() {
    let (b, deps) = bridge();
    // The combined surface publishes its prior display state first
    // (0.5 linear = byte -64): the watch on the combined node
    // starts from a KNOWN value.
    let _publication = b.publish(-64, 2);
    // ONE GNOME request on the combined surface: 0.6875 linear
    // -> byte -40.
    let actions = b.on_props(&parsed(vec![0.6875, 0.6875]), Some(&[1.0, 1.0]));
    // BOTH aids dispatched the SAME byte in ONE dispatch batch
    // (MAC-sorted, each with its own request ID).
    assert_eq!(actions.dispatch.len(), 2);
    assert_eq!(actions.dispatch[0].0, "AA");
    assert_eq!(actions.dispatch[1].0, "BB");
    assert!(
        actions.dispatch.iter().all(|(_, byte, _)| *byte == -40),
        "one slider request must fan out to both aids simultaneously"
    );
    // Both devices' requested state advanced together.
    assert_eq!(b.device_state("AA").unwrap().requested, -40);
    assert_eq!(b.device_state("BB").unwrap().requested, -40);
    // Both completions land -> agreed publication (both aids
    // CONFIRMED -40: the "both hardware volumes moved" outcome).
    // Each completion carries ITS device's request ID.
    let (_, _, id_a) = actions.dispatch[0].clone();
    let (_, _, id_b) = actions.dispatch[1].clone();
    let gen_a = deps.connection_generation("AA");
    let gen_b = deps.connection_generation("BB");
    assert_eq!(b.on_completion("AA", id_a, gen_a, true, -40), None);
    assert_eq!(
        b.on_completion("BB", id_b, gen_b, true, -40),
        Some(-40),
        "both aids confirmed: the agreed volume publishes"
    );
}

/// A topology transition restarts the HOST's watch on a different
/// surface name, but the arbitration state (requested/confirmed
/// per device) is topology-independent and survives: the new
/// surface's first publication is the LAST AGREED volume, and a
/// fresh request on the new surface still fans to both aids.
#[test]
fn topology_restart_preserves_dual_device_state() {
    let (b, deps) = bridge();
    // Establish an agreed volume on the DIRECT surface.
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // byte -32
    let (id_a, id_b) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
    let gen_a = deps.connection_generation("AA");
    let gen_b = deps.connection_generation("BB");
    assert_eq!(b.on_completion("AA", id_a, gen_a, true, -32), None);
    assert_eq!(b.on_completion("BB", id_b, gen_b, true, -32), Some(-32));
    // The host restarts its watch on the COMBINED surface: a NEW
    // bridge instance seeded with the SAME per-device confirmed
    // bytes (exactly what hw_volume_ensure constructs on a
    // topology change).
    let seeds: Vec<(String, i8)> = ["AA", "BB"]
        .into_iter()
        .map(|mac| (mac.to_owned(), b.device_state(mac).unwrap().confirmed))
        .collect();
    let deps2 = Arc::new(FakeDeps::new());
    deps2.connect("AA");
    deps2.connect("BB");
    let b2 = VolumeBridge::new("combined_asha", FakeDepsHandle(deps2), &seeds);
    // The new surface's initial publication is the agreed byte.
    let p = b2.publish(-32, 2);
    assert_eq!(p.byte, -32);
    // A fresh GNOME request on the COMBINED surface still fans out
    // to BOTH aids with the same byte (MAC-sorted — the exact,
    // deterministic dispatch order).
    let actions = b2.on_props(&parsed(vec![0.5, 0.5]), None); // byte -64
    assert_eq!(actions.dispatch.len(), 2);
    assert_eq!(actions.dispatch[0].0, "AA");
    assert_eq!(actions.dispatch[0].1, -64);
    assert_eq!(actions.dispatch[1].0, "BB");
    assert_eq!(actions.dispatch[1].1, -64);
    // The prior surface's echo does not leak into the new one.
    assert!(b2
        .on_props(&parsed(p.channel_volumes.clone()), Some(&p.soft_volumes))
        .dispatch
        .is_empty());
}

#[test]
fn noop_request_when_byte_equals_confirmed() {
    let (b, _deps) = bridge();
    // Confirmed starts at -64; linear 0.5 is exactly byte -64.
    let actions = b.on_props(&parsed(vec![0.5, 0.5]), None);
    assert!(actions.dispatch.is_empty());
    assert_eq!(b.stats().noops, 1);
}

#[test]
fn completion_publishes_only_when_all_devices_agree() {
    let (b, deps) = bridge();
    let dispatched = b.on_props(&parsed(vec![0.25, 0.25]), None); // byte -96
    let (id_a, id_b) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
    // Only AA confirms: no agreed publication yet.
    assert_eq!(
        b.on_completion("AA", id_a, deps.connection_generation("AA"), true, -96),
        None
    );
    assert_eq!(b.agreed_confirmed(), None);
    // BB confirms: agreement reached.
    assert_eq!(
        b.on_completion("BB", id_b, deps.connection_generation("BB"), true, -96),
        Some(-96)
    );
    assert_eq!(b.agreed_confirmed(), Some(-96));
}

#[test]
fn failed_completion_keeps_display_and_counts() {
    let (b, deps) = bridge();
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // byte -32
    let (mac, _, id) = dispatched.dispatch[0].clone();
    let gen = deps.connection_generation(&mac);
    assert_eq!(b.on_completion(&mac, id, gen, false, -32), None);
    assert_eq!(b.stats().failures, 1);
    // The confirmed value did NOT change.
    assert_eq!(b.device_state(&mac).unwrap().confirmed, -64);
}

#[test]
fn stale_generation_completion_is_dropped() {
    let (b, deps) = bridge();
    let old_gen = deps.connection_generation("AA");
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // byte -32
    let id = dispatched.dispatch[0].2;
    // The device reconnects mid-write: a NEW generation.
    let _new = deps.connect("AA");
    // The OLD connection's completion (even a successful one) is
    // stale: dropped with zero side effects, and the NEW
    // connection's pending (the reconnect re-apply below) is
    // untouched.
    let reapply = b.on_reconnect("AA").expect("re-apply dispatched");
    assert_eq!(
        b.on_completion("AA", id, old_gen, true, -32),
        None,
        "a dead connection's completion must never publish"
    );
    assert_eq!(b.stats().stale_completions, 1);
    assert_eq!(b.device_state("AA").unwrap().confirmed, -64);
    // The reconnect re-apply's pending SURVIVED the stale completion.
    assert_eq!(
        b.device_state("AA")
            .unwrap()
            .pending
            .map(|op| op.request_id),
        Some(reapply.2),
        "a stale completion must not erase a newer pending operation"
    );
}

/// THE ABA PROOF: request -32, then -64, then -32 again. The FIRST
/// -32 operation's completion must NOT match the THIRD operation
/// (same byte, different request ID) — the byte alone never
/// establishes identity.
#[test]
fn aba_same_byte_completion_matches_only_its_own_request() {
    let (b, deps) = bridge();
    let gen = deps.connection_generation("AA");
    // Request A: byte -32.
    let dispatch_a = b.on_props(&parsed(vec![0.75, 0.75]), None);
    let id_a = dispatch_a.dispatch[0].2;
    assert_eq!(dispatch_a.dispatch[0].1, -32);
    // Request B supersedes: byte -16.
    let dispatch_b = b.on_props(&parsed(vec![0.875, 0.875]), None);
    let id_b = dispatch_b.dispatch[0].2;
    assert_eq!(dispatch_b.dispatch[0].1, -16);
    // Request A again: byte -32, a NEW request ID.
    let dispatch_a2 = b.on_props(&parsed(vec![0.75, 0.75]), None);
    let id_a2 = dispatch_a2.dispatch[0].2;
    assert_eq!(dispatch_a2.dispatch[0].1, -32);
    assert_ne!(id_a, id_a2, "the same byte re-requested gets a fresh ID");
    // The FIRST A's completion arrives: it must be dropped (it is
    // not the current pending operation — the current one is A2).
    assert_eq!(
        b.on_completion("AA", id_a, gen, true, -32),
        None,
        "the ABA completion must not match the newer same-byte request"
    );
    assert_eq!(b.stats().stale_completions, 1);
    // B's completion is stale too (A2 superseded it).
    assert_eq!(b.on_completion("AA", id_b, gen, true, -16), None);
    assert_eq!(b.stats().stale_completions, 2);
    // Only A2's completion lands — and it publishes only when the
    // OTHER device also confirms -32 (which it never requested:
    // BB still holds -64 confirmed, so no publication).
    assert_eq!(b.on_completion("AA", id_a2, gen, true, -32), None);
    assert_eq!(b.device_state("AA").unwrap().confirmed, -32);
    // The stale completions NEVER changed confirmed through B:
    assert_eq!(b.stats().confirmations, 1);
}

#[test]
fn superseded_byte_completion_is_dropped() {
    let (b, deps) = bridge();
    let gen = deps.connection_generation("AA");
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32 dispatched
    let id_old = dispatched.dispatch[0].2;
    // The user drags on before the write lands: -16 requested.
    let dispatched2 = b.on_props(&parsed(vec![0.875, 0.875]), None);
    let (id_new_a, id_new_b) = (dispatched2.dispatch[0].2, dispatched2.dispatch[1].2);
    // The OLD byte's completion arrives: dropped.
    assert_eq!(b.on_completion("AA", id_old, gen, true, -32), None);
    assert_eq!(b.stats().stale_completions, 1);
    // The NEW byte's completions land — but publication waits for
    // BOTH devices (dual-aid: one confirmation is not agreement).
    assert_eq!(b.on_completion("AA", id_new_a, gen, true, -16), None);
    assert_eq!(
        b.on_completion("BB", id_new_b, deps.connection_generation("BB"), true, -16),
        Some(-16)
    );
}

/// THE RECONNECT-DURING-WRITE PROOF: a stale (dead-connection)
/// completion arrives AFTER the reconnect re-apply scheduled a new
/// write. The new operation's pending must survive; its own
/// completion then lands cleanly.
#[test]
fn stale_completion_never_erases_newer_pending_after_reconnect() {
    let (b, deps) = bridge();
    // Request -32 under generation 1.
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None);
    let (id_old, gen_old) = (dispatched.dispatch[0].2, deps.connection_generation("AA"));
    // The device drops and reconnects: generation 2, the reconnect
    // path schedules the re-apply of the REQUESTED byte.
    deps.connect("AA"); // -> generation 2
    let (mac, byte, id_new) = b.on_reconnect("AA").expect("re-apply dispatched");
    assert_eq!((mac.as_str(), byte), ("AA", -32));
    let gen_new = deps.connection_generation("AA");
    assert_ne!(gen_old, gen_new);
    // The OLD write's completion arrives now (out of order): it is
    // stale (its generation is dead AND its request ID is not the
    // current pending) — dropped WITHOUT erasing the re-apply.
    assert_eq!(b.on_completion("AA", id_old, gen_old, true, -32), None);
    assert_eq!(b.stats().stale_completions, 1);
    assert_eq!(
        b.device_state("AA").unwrap().pending,
        Some(PendingOp {
            request_id: id_new,
            byte: -32,
            generation: gen_new
        }),
        "the newer operation's pending survived the stale completion"
    );
    // The NEW operation's completion lands: AA confirmed, and the
    // publication waits for BB (which was never dispatched for
    // this request — the re-apply is per-device).
    assert_eq!(b.on_completion("AA", id_new, gen_new, true, -32), None);
    assert_eq!(b.device_state("AA").unwrap().confirmed, -32);
    assert_eq!(b.device_state("AA").unwrap().pending, None);
}

/// THE DYNAMIC-REGISTRATION PROOF: the second aid connects AFTER
/// the bridge started. register_device adds it without
/// reconstruction; a subsequent request fans out to BOTH; the
/// newcomer's state joins the agreement discipline.
#[test]
fn late_joining_device_becomes_a_participant() {
    let deps = Arc::new(FakeDeps::new());
    deps.connect("AA");
    // The bridge starts with ONE aid (AA only, confirmed -64).
    let b = VolumeBridge::new(
        "asha_ab",
        FakeDepsHandle(deps.clone()),
        &[("AA".into(), -64)],
    );
    // One request while single: dispatches to AA only, publishes
    // on its sole confirmation (a single-device group's agreement
    // is its one member's confirmation).
    let d1 = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32
    assert_eq!(d1.dispatch.len(), 1);
    assert_eq!(d1.dispatch[0].0, "AA");
    assert_eq!(
        b.on_completion(
            "AA",
            d1.dispatch[0].2,
            deps.connection_generation("AA"),
            true,
            -32
        ),
        Some(-32),
        "single-device agreement is the one device's confirmation"
    );
    // The second aid joins mid-session.
    deps.connect("BB");
    assert!(b.register_device("BB", -32));
    assert_eq!(b.participants(), vec!["AA".to_owned(), "BB".to_owned()]);
    // Idempotent: re-registering is a no-op that PRESERVES state.
    assert!(!b.register_device("BB", -64));
    assert_eq!(b.device_state("BB").unwrap().confirmed, -32);
    // A fresh request now fans out to BOTH, and the publication
    // waits for BOTH confirmations.
    let d2 = b.on_props(&parsed(vec![0.5, 0.5]), None); // -64
    assert_eq!(d2.dispatch.len(), 2);
    assert_eq!(d2.dispatch[0].0, "AA");
    assert_eq!(d2.dispatch[1].0, "BB");
    assert_eq!(
        b.on_completion(
            "AA",
            d2.dispatch[0].2,
            deps.connection_generation("AA"),
            true,
            -64
        ),
        None,
        "one of two confirmations is not agreement"
    );
    assert_eq!(
        b.on_completion(
            "BB",
            d2.dispatch[1].2,
            deps.connection_generation("BB"),
            true,
            -64
        ),
        Some(-64)
    );
    assert_eq!(b.agreed_confirmed(), Some(-64));
}

/// A departing device's in-flight completion finds no state (it is
/// stale by construction) and the REMAINING device's operations
/// are untouched.
#[test]
fn removed_device_completion_is_stale_and_survivors_untouched() {
    let (b, deps) = bridge();
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32 to both
    let (id_aa, id_bb) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
    // BB leaves before its write lands.
    let removed = b.remove_device("BB").expect("BB was a participant");
    assert_eq!(removed.requested, -32);
    // BB's late completion: no state -> stale, zero side effects.
    assert_eq!(
        b.on_completion("BB", id_bb, deps.connection_generation("BB"), true, -32),
        None
    );
    assert_eq!(b.stats().stale_completions, 1);
    // AA's operation survived; its confirmation now publishes
    // alone (the group shrank to one member).
    assert_eq!(
        b.on_completion("AA", id_aa, deps.connection_generation("AA"), true, -32),
        Some(-32)
    );
}

#[test]
fn reconnect_reapplies_requested_byte() {
    let (b, deps) = bridge();
    let _ = b.on_props(&parsed(vec![0.25, 0.25]), None); // requested -96
    let _ = deps.connect("AA"); // reconnect: new generation
    let dispatched = b.on_reconnect("AA");
    assert_eq!(
        dispatched,
        Some(("AA".into(), -96, dispatched.as_ref().unwrap().2))
    );
}

#[test]
fn guard_violation_triggers_republish() {
    let (b, _deps) = bridge();
    let _ = b.publish(-64, 2);
    // A foreign actor writes softVolumes 0.5 with channelVolumes 1.0.
    let actions = b.on_props(&parsed(vec![1.0, 1.0]), Some(&[0.5, 0.5]));
    assert!(actions.republish_guard);
    assert!(!b.guard_intact());
    let fixed = b.republish_guard(2);
    assert!(fixed.soft_volumes.iter().all(|v| (*v - 1.0).abs() < 1e-6));
    assert_eq!(b.stats().guard_republished, 1);
    assert!(b.guard_intact());
}

/// THE ECHO-HOLE GUARD PROOF: a foreign actor changes softVolumes
/// while leaving channelVolumes EXACTLY at our published vector.
/// The event classifies as an ECHO (the channel vector matches),
/// but the non-unity soft vector is STILL a guard violation — the
/// invariant check is independent of the echo classification.
#[test]
fn echo_with_foreign_soft_volume_is_still_a_guard_violation() {
    let (b, _deps) = bridge();
    let publication = b.publish(-64, 2);
    // channelVolumes unchanged (our exact published vector),
    // softVolumes scaled to 0.5 by a foreign actor.
    let actions = b.on_props(
        &parsed(publication.channel_volumes.clone()),
        Some(&[0.5, 0.5]),
    );
    assert!(
        actions.republish_guard,
        "a non-unity soft vector must trip the guard even when the channel \
         vector matches our own publication"
    );
    assert_eq!(b.stats().guard_violations, 1);
    // And it is STILL an echo on the channel-vector side: no GATT
    // dispatch (the channel volume did not change — only the
    // software gain did).
    assert!(actions.dispatch.is_empty());
    assert_eq!(b.stats().echoes, 1);
    // The corrective publication restores BOTH vectors at once.
    let fixed = b.republish_guard(2);
    assert!(fixed.soft_volumes.iter().all(|v| (*v - 1.0).abs() < 1e-6));
}

#[test]
fn own_echo_with_unity_soft_is_not_a_violation() {
    let (b, _deps) = bridge();
    let publication = b.publish(-64, 2);
    let actions = b.on_props(
        &parsed(publication.channel_volumes),
        Some(&publication.soft_volumes),
    );
    assert!(!actions.republish_guard);
    assert_eq!(b.stats().guard_violations, 0);
}

#[test]
fn publish_bumps_generation_and_matches_echo() {
    let (b, _deps) = bridge();
    let p1 = b.publish(-64, 2);
    let p2 = b.publish(-32, 2);
    assert_eq!(p2.generation, p1.generation + 1);
    // The OLD publication's vector is NOT an echo anymore (the
    // generation moved). Both devices still hold -64 confirmed, so
    // the old vector (-64's) classifies as a NOOP request: exactly
    // zero dispatch (the byte equals confirmed), and the
    // classification counters prove WHICH branch ran.
    let actions_old = b.on_props(&parsed(p1.channel_volumes), Some(&p1.soft_volumes));
    assert_eq!(b.stats().noops, 1, "the old vector is a no-op request");
    assert_eq!(b.stats().requests, 0, "the old vector must not dispatch");
    assert!(actions_old.dispatch.is_empty());
    // The CURRENT vector is an echo: no dispatch, echoed once.
    let actions_new = b.on_props(&parsed(p2.channel_volumes), Some(&p2.soft_volumes));
    assert!(actions_new.dispatch.is_empty());
    assert_eq!(b.stats().echoes, 1);
}

#[test]
fn dual_device_partial_failure_reports_disagreement() {
    let (b, deps) = bridge();
    let dispatched = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32 to both
    let (id_a, id_b) = (dispatched.dispatch[0].2, dispatched.dispatch[1].2);
    assert_eq!(
        b.on_completion("AA", id_a, deps.connection_generation("AA"), true, -32),
        None
    );
    assert_eq!(
        b.on_completion("BB", id_b, deps.connection_generation("BB"), false, -32),
        None
    );
    // Disagreement: AA confirmed -32, BB still -64. No fabricated
    // agreement.
    assert_eq!(b.agreed_confirmed(), None);
    // The failed device's requested intent survives: a reconnect
    // re-applies it.
    assert_eq!(
        b.on_reconnect("BB").map(|(m, b, _)| (m, b)),
        Some(("BB".into(), -32))
    );
}

#[test]
fn volume_zero_linear_is_silence_not_mute_semantics() {
    // 0.0 linear maps to byte -128: the aid's minimum volume. Mute
    // is a SEPARATE Props property and never conflated here.
    let (b, deps) = bridge();
    let actions = b.on_props(&parsed(vec![0.0, 0.0]), None);
    assert!(actions.dispatch.iter().all(|(_, byte, _)| *byte == -128));
    assert_eq!(actions.dispatch.len(), 2);
    let _ = deps;
}

/// A device with NO connection (generation 0) is never dispatched:
/// the request is recorded and re-applies on reconnect instead of
/// burning a retry cycle against a dead device.
#[test]
fn unconnected_device_is_not_dispatched() {
    let deps = Arc::new(FakeDeps::new());
    deps.connect("AA"); // BB stays at generation 0 (never connected)
    let b = VolumeBridge::new(
        "asha_ab",
        FakeDepsHandle(deps.clone()),
        &[("AA".into(), -64), ("BB".into(), -64)],
    );
    let actions = b.on_props(&parsed(vec![0.75, 0.75]), None); // -32
    assert_eq!(
        actions.dispatch.len(),
        1,
        "only the connected device dispatches"
    );
    assert_eq!(actions.dispatch[0].0, "AA");
    // BB's REQUESTED intent is still recorded (reconnect re-applies).
    assert_eq!(b.device_state("BB").unwrap().requested, -32);
    assert_eq!(b.device_state("BB").unwrap().pending, None);
    // And BB reconnecting later picks the request up.
    deps.connect("BB");
    assert_eq!(
        b.on_reconnect("BB").map(|(m, b, _)| (m, b)),
        Some(("BB".into(), -32))
    );
}
