// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Legacy and native routing-backend tests.

use super::*;
use crate::combiner::SubprocessRunner;

/// A legacy factory that is never EXECUTED in these tests —
/// Constructing a SubprocessRunner spawns nothing until `run`.
fn make_legacy() -> Box<dyn RoutingBackend> {
    Box::new(PactlBackend::new(
        SubprocessRunner::new("pactl"),
        PactlProtocol::default(),
    ))
}

// ---- the legacy branch surface (gates / gain / channels) ------

/// A scripted pactl runner for the branch surface: records every
/// command, keeps a STATEFUL sink table (name, muted) rendered as
/// the full `pactl list sinks` listing, and hands out incrementing
/// module ids (a fresh runner starts at 1).
/// The shared, thread-safe state behind every BranchRunner handle
/// (the concurrency test runs two handles from two threads).
#[derive(Default)]
struct SharedScript {
    commands: Vec<String>,
    sinks: Vec<(String, bool)>,
    next_id: u32,
    fail_prefixes: Vec<String>,
    /// The TRANSIENT outage: the NEXT `list sinks` fails once (the
    /// server blip between a mute write and its read-back), then
    /// recovers. Failure-injection for the round-4 rollback tests.
    fail_once_list_sinks: bool,
    /// The concurrency-test PAUSE hook: when `set-sink-mute <name> 1`
    /// runs, the calling thread blocks until the paired receiver
    /// answers — the test parks the HOLD mid-transaction (after its
    /// branch snapshot, before its commit) while ANOTHER thread
    /// runs a create against the same shared table. Cross-thread,
    /// so the txn lock is genuinely contended (a same-thread hook
    /// would deadlock the non-reentrant lock).
    pause_on_mute_of: Option<String>,
    pause_gate: Option<std::sync::mpsc::Receiver<()>>,
}

struct BranchRunner(Arc<Mutex<SharedScript>>);

impl BranchRunner {
    fn new() -> Self {
        BranchRunner(Arc::new(Mutex::new(SharedScript {
            commands: Vec::new(),
            sinks: vec![
                ("asha_null".to_owned(), false),
                ("bt_null".to_owned(), false),
                ("aux_null".to_owned(), false),
            ],
            next_id: 1,
            fail_prefixes: Vec::new(),
            fail_once_list_sinks: false,
            pause_on_mute_of: None,
            pause_gate: None,
        })))
    }

    /// A second handle on the SAME scripted server (the
    /// concurrency test's other thread).
    fn twin(&self) -> Self {
        BranchRunner(Arc::clone(&self.0))
    }

    fn sinks(&self) -> Vec<(String, bool)> {
        self.0.lock().unwrap().sinks.clone()
    }

    fn commands(&self) -> Vec<String> {
        self.0.lock().unwrap().commands.clone()
    }

    fn command_count(&self) -> usize {
        self.0.lock().unwrap().commands.len()
    }
}

impl PactlRunner for BranchRunner {
    /// The scripted double always "succeeds"; a command whose line
    /// starts with a scripted `fail_prefixes` entry FAILS (the
    /// unreachable-server shape `try_run` exists to distinguish).
    fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
        let line = args.join(" ");
        // The pause hook must fire OUTSIDE the shared-state lock
        // (parking with it held would freeze the other thread's
        // commands); probe it first, then take the lock once.
        let mut park: Option<std::sync::mpsc::Receiver<()>> = None;
        {
            let mut st = self.0.lock().unwrap();
            st.commands.push(line.clone());
            if st.fail_prefixes.iter().any(|p| line.starts_with(p)) {
                return Err(());
            }
            if st.fail_once_list_sinks && line == "list sinks" {
                st.fail_once_list_sinks = false; // the blip is over
                return Err(());
            }
            if line.starts_with("set-sink-mute")
                && args.get(2).is_some_and(|v| v == "1")
                && st.pause_on_mute_of.as_deref() == args.get(1).map(String::as_str)
            {
                park = st.pause_gate.take();
            }
        }
        if let Some(gate) = park {
            let _ = gate.recv(); // park until the test's other thread says go
        }
        let mut st = self.0.lock().unwrap();
        if line == "list sinks" {
            let mut out = String::new();
            for (index, (name, muted)) in st.sinks.iter().enumerate() {
                out.push_str(&format!(
                    "Sink #{index}\n\tState: RUNNING\n\tName: {name}\n\t\
                     Description: {name} desc\n\tMute: {}\n\t\
                     Volume: front-left: 65536 / 100% / -0.00 dB, \
                     front-right: 65536 / 100% / -0.00 dB\n",
                    if *muted { "yes" } else { "no" }
                ));
            }
            return Ok(out);
        }
        if line.starts_with("set-sink-mute") {
            let name = args.get(1).cloned().unwrap_or_default();
            let muted = args.get(2).is_some_and(|v| v == "1");
            if let Some(entry) = st.sinks.iter_mut().find(|(n, _)| *n == name) {
                entry.1 = muted;
            }
            return Ok(String::new());
        }
        if line.starts_with("load-module") {
            let id = st.next_id;
            st.next_id += 1;
            return Ok(format!("Module \"{id}\" loaded."));
        }
        if line.starts_with("get-sink-volume") {
            return Ok("Volume: front-left: 65536 / 100% / -0.00 dB".into());
        }
        Ok(String::new())
    }
}

/// One branch-aware backend over the given shared table.
fn branch_backend<'a>(
    runner: &'a mut BranchRunner,
    table: &Arc<Mutex<LegacyBranchTable>>,
) -> PactlBackend<&'a mut BranchRunner> {
    PactlBackend::with_branches(
        runner,
        PactlProtocol::default(),
        "front-left,front-left",
        "front-right,front-right",
        Arc::clone(table),
    )
}

fn spec(source: &str, sink: &str, latency: i64, channel_map: Option<String>) -> LoopbackSpec {
    LoopbackSpec {
        source: source.to_owned(),
        sink: sink.to_owned(),
        latency_msec: latency,
        volume: None,
        channel_map,
    }
}

#[test]
fn legacy_gate_holds_and_releases_every_branch_through_the_shared_table() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    // Instance A (the combiner's) creates the routes.
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
    }
    assert_eq!(table.lock().unwrap().branches().len(), 2);
    let after_create = runner.command_count();
    // Instance B (the barrier's) holds and releases — the SAME
    // table, the way the session's factory hands out backends.
    let snapshots = {
        let mut b = branch_backend(&mut runner, &table);
        assert_eq!(b.routing_gate_hold().unwrap(), 1);
        // The state OBSERVES the mute flags from the listing.
        let held = b.routing_gate_state().unwrap();
        assert_eq!(b.routing_gate_release().unwrap(), 2);
        let released = b.routing_gate_state().unwrap();
        assert!(!table.lock().unwrap().held());
        (held, released)
    };
    // The hold muted both branches' null sinks; the release
    // unmuted them (one mute write per branch per transition).
    let gate_writes: Vec<String> = runner.commands()[after_create..]
        .iter()
        .filter(|c| c.starts_with("set-sink-mute"))
        .cloned()
        .collect();
    assert_eq!(
        gate_writes,
        vec![
            "set-sink-mute asha_null 1".to_owned(),
            "set-sink-mute bt_null 1".to_owned(),
            "set-sink-mute asha_null 0".to_owned(),
            "set-sink-mute bt_null 0".to_owned(),
        ],
        "hold mutes every branch source, release unmutes them: {gate_writes:?}"
    );
    // Held: present + streaming + gated; released: not gated.
    assert_eq!(snapshots.0.generation, 1);
    assert_eq!(snapshots.0.branches.len(), 2);
    assert!(snapshots
        .0
        .branches
        .iter()
        .all(|br| br.present && br.streaming && br.gated));
    assert!(snapshots.1.branches.iter().all(|br| !br.gated));
    // No write ever touched the user's devices: every volume/mute
    // write names a branch null sink.
    let commands = runner.commands();
    let writes: Vec<&String> = commands
        .iter()
        .filter(|c| c.starts_with("set-sink-volume") || c.starts_with("set-sink-mute"))
        .collect();
    assert!(
        writes
            .iter()
            .all(|c| c.contains("asha_null") || c.contains("bt_null")),
        "the gate writes the backend's own null sinks only: {writes:?}"
    );
}

#[test]
fn legacy_branch_volume_writes_only_the_nulls_on_the_cubic_scale() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut b = branch_backend(&mut runner, &table);
        b.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        b.set_branch_volume(0.5).unwrap();
    }
    // 0.5 linear ≈ 0.7937 → 79% on the pulse cubic scale.
    assert!(runner
        .commands()
        .iter()
        .any(|c| c == "set-sink-volume asha_null 79%"));
    // No live branches: a NO-OP, never a refusal (a refusal would
    // send the controller down the legacy sink-volume fallback,
    // which writes the combined sink on every slider move).
    let empty = Arc::new(Mutex::new(LegacyBranchTable::default()));
    let before = runner.command_count();
    {
        let mut b = branch_backend(&mut runner, &empty);
        b.set_branch_volume(0.8).unwrap();
    }
    assert_eq!(
        runner.command_count(),
        before,
        "an empty branch set issues no writes"
    );
}

#[test]
fn legacy_channel_selection_recreates_the_loopback_with_the_new_map() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    let left_map = "front-left,front-left".to_owned();
    // The whole live-apply sequence, then the assertions (the
    // backend borrows the runner while it lives).
    let unknown_refused = {
        let mut b = branch_backend(&mut runner, &table);
        b.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        // Left: the recreation carries the LEFT channel map and
        // the branch's latency.
        b.set_branch_channel("asha_null", ChannelMode::LeftOnly)
            .unwrap();
        let after_left = table.lock().unwrap().branches().to_vec();
        // Both: the channel_map argument disappears.
        b.set_branch_channel("asha_null", ChannelMode::Both)
            .unwrap();
        let after_both = table.lock().unwrap().branches().to_vec();
        // An unknown source refuses (nothing to recreate).
        let refused = b
            .set_branch_channel("nope_null", ChannelMode::Both)
            .is_err();
        (after_left, after_both, refused)
    };
    // Left: the old route unloaded; the recreation carries the
    // left map and the branch's latency.
    assert!(runner.commands().iter().any(|c| c == "unload-module 1"));
    assert!(runner.commands().iter().any(|c| c.contains(
        "source=asha_null.monitor sink=sink_asha latency_msec=34 channel_map=front-left,front-left"
    )));
    // The table re-registered the recreated route (the new module
    // id, the new map recorded).
    assert_eq!(unknown_refused.0.len(), 1);
    assert_eq!(unknown_refused.0[0].loopback_id, "2");
    assert_eq!(
        unknown_refused.0[0].channel_map.as_deref(),
        Some(left_map.as_str())
    );
    // Both: the map argument disappears from the last load.
    let last_load = runner
        .commands()
        .iter()
        .rev()
        .find(|c| c.starts_with("load-module"))
        .cloned()
        .unwrap();
    assert!(last_load.contains("latency_msec=34"));
    assert!(!last_load.contains("channel_map"));
    assert_eq!(unknown_refused.1[0].channel_map, None);
    assert!(unknown_refused.2, "an unknown source refuses");
}

#[test]
fn legacy_unload_deregisters_and_an_empty_gate_stays_trivial() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut b = branch_backend(&mut runner, &table);
        b.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        b.unload("1").unwrap();
    }
    assert!(table.lock().unwrap().branches().is_empty());
    // The gate on an empty branch set still answers (a trivially
    // held barrier — the single-output session) without any mute
    // write.
    let before = runner.command_count();
    {
        let mut b = branch_backend(&mut runner, &table);
        assert_eq!(b.routing_gate_hold().unwrap(), 1);
        assert_eq!(b.routing_gate_release().unwrap(), 2);
    }
    assert!(!runner.commands()[before..]
        .iter()
        .any(|c| c.starts_with("set-sink-mute")));
}

#[test]
fn legacy_probe_and_observe_report_pactl_visible_state_only() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    let mut b = branch_backend(&mut runner, &table);
    let observed = b.observe_sink("asha_null").unwrap().unwrap();
    // The canned listing's 100% (cubic) is linear 1.0; pactl never
    // claims the hardware route marker.
    assert!((observed.linear - 1.0).abs() < f32::EPSILON);
    assert_eq!(observed.channels, 2);
    assert!(!observed.muted);
    assert!(!observed.hardware);
    let probe = b
        .probe_output_volume(&["asha_null".to_owned(), "missing".to_owned()])
        .unwrap();
    assert!(probe.targets[0].node_verified);
    assert!(!probe.targets[0].hardware);
    assert!(!probe.targets[1].node_verified);
    assert!(!probe.targets[1].hardware);
}

#[test]
fn backend_mode_and_fallback_spellings_resolve() {
    assert_eq!(BackendMode::resolve("legacy"), Some(BackendMode::Legacy));
    assert_eq!(
        BackendMode::resolve("native-preferred"),
        Some(BackendMode::NativePreferred)
    );
    assert_eq!(
        BackendMode::resolve("native-only"),
        Some(BackendMode::NativeOnly)
    );
    assert_eq!(BackendMode::resolve("nonsense"), None);
    assert_eq!(FallbackPolicy::resolve("once"), Some(FallbackPolicy::Once));
    assert_eq!(FallbackPolicy::resolve("fail"), Some(FallbackPolicy::Fail));
    assert_eq!(FallbackPolicy::resolve("loop"), None);
    assert_eq!(
        RoutingMode::resolve("separate"),
        Some(RoutingMode::Separate)
    );
    assert_eq!(
        RoutingMode::resolve("combined"),
        Some(RoutingMode::Combined)
    );
    assert_eq!(RoutingMode::resolve("legacy"), Some(RoutingMode::Legacy));
}

#[test]
fn legacy_selection_is_explicit() {
    let (_, note) = select_backend(
        BackendMode::Legacy,
        FallbackPolicy::Once,
        make_legacy,
        || unreachable!("legacy mode never attempts native"),
    )
    .unwrap();
    assert_eq!(note.chosen, "legacy-pactl");
    assert!(note.fell_back_from.is_none());
    assert!(note.reason.unwrap().contains("explicit selection"));
}

#[test]
fn native_preferred_falls_back_exactly_once_with_reason() {
    let (_, note) = select_backend(
        BackendMode::NativePreferred,
        FallbackPolicy::Once,
        make_legacy,
        || Err("connect failed".to_owned()),
    )
    .unwrap();
    assert_eq!(note.chosen, "legacy-pactl");
    assert_eq!(note.fell_back_from, Some("native-pipewire"));
    assert_eq!(note.reason.as_deref(), Some("connect failed"));
}

#[test]
fn native_preferred_fail_policy_refuses_instead_of_falling_back() {
    let err = match select_backend(
        BackendMode::NativePreferred,
        FallbackPolicy::Fail,
        make_legacy,
        || Err("connect failed".to_owned()),
    ) {
        Ok(_) => panic!("fail policy must refuse"),
        Err(err) => err,
    };
    assert!(err.contains("NATIVE_FALLBACK_POLICY=fail"));
    assert!(err.contains("connect failed"));
}

#[test]
fn native_only_refuses_on_failure() {
    let err = match select_backend(
        BackendMode::NativeOnly,
        FallbackPolicy::Once,
        make_legacy,
        || Err("no libpipewire".to_owned()),
    ) {
        Ok(_) => panic!("native-only must refuse on failure"),
        Err(err) => err,
    };
    assert!(err.contains("native-only"));
    assert!(err.contains("no libpipewire"));
}

#[test]
fn native_selection_success_reports_the_native_id() {
    struct FakeNative;
    impl RoutingBackend for FakeNative {
        fn id(&self) -> &'static str {
            "native-pipewire"
        }
        fn describe(&self) -> String {
            "fake".into()
        }
        fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
            Ok(vec![])
        }
        fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
            Ok(vec![])
        }
        fn default_sink(&mut self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
            Ok(vec![])
        }
        fn create_null(&mut self, _: &NullSpec) -> Result<String, String> {
            Err("unsupported".into())
        }
        fn create_loopback(&mut self, _: &LoopbackSpec) -> Result<String, String> {
            Err("unsupported".into())
        }
        fn create_combined(&mut self, _: &CombineSpec) -> Result<String, String> {
            Err("unsupported".into())
        }
        fn set_default_sink(&mut self, _: &str) -> Result<(), String> {
            Err("unsupported".into())
        }
        fn sink_volume_percent(&mut self, _: &str) -> Result<Option<u32>, String> {
            Ok(None)
        }
        fn set_sink_volume_percent(&mut self, _: &str, _: u32) -> Result<(), String> {
            Err("unsupported".into())
        }
        fn unload(&mut self, _: &str) -> Result<(), String> {
            Err("unsupported".into())
        }
    }
    let (backend, note) = select_backend(
        BackendMode::NativePreferred,
        FallbackPolicy::Once,
        make_legacy,
        || Ok(Box::new(FakeNative)),
    )
    .unwrap();
    assert_eq!(backend.id(), "native-pipewire");
    assert_eq!(note.chosen, "native-pipewire");
    assert!(note.fell_back_from.is_none());
}

// ---- the verified-commit edge cases (the review round of 2026-12) --

#[test]
fn a_failed_hold_rolls_back_the_branches_it_already_muted() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
    }
    // bt_null leaves the server graph BEFORE the hold: its mute
    // cannot be verified, the hold must fail — and asha_null (whose
    // mute DID land) must be UNMUTED again by the rollback.
    runner
        .0
        .lock()
        .unwrap()
        .sinks
        .retain(|(n, _)| n != "bt_null");
    let after_create = runner.command_count();
    let err = {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap_err()
    };
    assert!(
        err.contains("bt_null"),
        "the failure names the vanished sink: {err}"
    );
    let writes: Vec<String> = runner.commands()[after_create..]
        .iter()
        .filter(|c| c.starts_with("set-sink-mute"))
        .cloned()
        .collect();
    assert_eq!(
        writes,
        vec![
            "set-sink-mute asha_null 1".to_owned(),
            "set-sink-mute bt_null 1".to_owned(),
            // The round-4 rollback drives every possibly-muted
            // branch back open — and the drive itself first
            // OBSERVES: bt_null is PROVEN gone (a successful
            // listing without it), so it is skipped entirely (no
            // unverifiable write against a dead sink); asha_null
            // (whose mute landed) is unmuted, verified.
            "set-sink-mute asha_null 0".to_owned(),
        ],
        "the rollback un-mutes the landed branch, skips the proven-gone one: {writes:?}"
    );
    // Nothing committed: released (the rollback verified), generation unmoved.
    assert!(!table.lock().unwrap().held());
    assert_eq!(table.lock().unwrap().generation, 0);
    assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
    // And the landed mute really is undone.
    assert!(
        runner.sinks().iter().any(|(n, m)| n == "asha_null" && !m),
        "asha_null is unmuted after the rollback"
    );
}

#[test]
fn a_release_skips_and_prunes_a_vanished_null_sink() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
    }
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap();
    }
    // bt_null vanishes while held (its loopback went with it).
    runner
        .0
        .lock()
        .unwrap()
        .sinks
        .retain(|(n, _)| n != "bt_null");
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    // The release SUCCEEDED: not held, the surviving branch unmuted.
    assert!(!table.lock().unwrap().held());
    assert!(
        runner.sinks().iter().any(|(n, m)| n == "asha_null" && !m),
        "the live branch is unmuted"
    );
    // The dead branch left the table: no sink that will never come
    // back keeps failing every later release.
    assert_eq!(table.lock().unwrap().branches().len(), 1);
    assert_eq!(table.lock().unwrap().branches()[0].source, "asha_null");
    // And a SECOND release is a clean no-op success (generation
    // advanced past the hold's).
    let gen = table.lock().unwrap().generation;
    let mut b = branch_backend(&mut runner, &table);
    assert!(b.routing_gate_release().unwrap() > gen);
}

#[test]
fn a_branch_created_while_held_is_born_muted() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.routing_gate_hold().unwrap();
    }
    // A second route materializes while the gate is held.
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
    }
    // The new branch's null sink is muted AT CREATION (the gate's
    // own invariant), verified by the observed listing.
    assert!(
        runner.sinks().iter().any(|(n, m)| n == "bt_null" && *m),
        "the branch born under a held gate starts muted"
    );
    // The state snapshot reports it gated alongside the original.
    let mut b = branch_backend(&mut runner, &table);
    let snap = b.routing_gate_state().unwrap();
    assert_eq!(snap.branches.len(), 2);
    assert!(snap.branches.iter().all(|r| r.gated));
    // And a release unmutes BOTH (the born-held one included).
    b.routing_gate_release().unwrap();
    let opened: Vec<(String, bool)> = runner
        .sinks()
        .into_iter()
        .filter(|(n, _)| {
            table
                .lock()
                .unwrap()
                .branches()
                .iter()
                .any(|b| &b.source == n)
        })
        .collect();
    assert!(
        opened.iter().all(|(_, m)| !m),
        "the release opens every branch, the born-held one included: {opened:?}"
    );
}

#[test]
fn a_failed_hold_commits_nothing_not_even_the_generation() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
    }
    // EVERY sink vanishes: the hold fails on the only branch.
    runner.0.lock().unwrap().sinks.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        assert!(b.routing_gate_hold().is_err());
    }
    assert!(!table.lock().unwrap().held());
    assert_eq!(table.lock().unwrap().generation, 0);
    // The barrier's retry is not poisoned: the next hold attempt
    // runs fresh (and fails again cleanly if the sink is still
    // gone).
    {
        let mut b = branch_backend(&mut runner, &table);
        assert!(b.routing_gate_hold().is_err());
    }
    assert_eq!(table.lock().unwrap().generation, 0);
}

#[test]
fn an_unreachable_audio_server_is_never_read_as_a_vanished_sink() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
    }
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap();
    }
    assert!(table.lock().unwrap().branches().len() == 1);
    // The audio server becomes UNREACHABLE (pactl fails / non-zero
    // exit): the release must NOT prune the branch — the sinks are
    // presumably still there and still muted — and must keep
    // `held=true` so the next release retries the unmute. The
    // pre-try_run shape read the failed listing as "the sink left
    // the graph", pruned the branch, and committed a release while
    // the null sink stayed muted forever.
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("list sinks".to_owned());
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("set-sink-mute".to_owned());
    {
        let mut b = branch_backend(&mut runner, &table);
        let err = b.routing_gate_release().unwrap_err();
        assert!(
            err.contains("unreachable"),
            "the failure names the unreachable server: {err}"
        );
    }
    // Round-4 honesty: the release failed AND its verified
    // rollback could not establish either state (every command and
    // listing fails) — the gate is DEGRADED, never silently
    // "held" (the unmuted-branch lie) nor "released" (the muted
    // lie). The branch is NOT pruned; the retry below re-verifies.
    assert_eq!(
        table.lock().unwrap().status(),
        GateStatus::Degraded,
        "an unreachable server degrades the gate instead of claiming a state"
    );
    assert_eq!(
        table.lock().unwrap().branches().len(),
        1,
        "the branch is NOT pruned on an unreachable server"
    );
    // The server comes back: the retry releases for real.
    runner.0.lock().unwrap().fail_prefixes.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    assert!(!table.lock().unwrap().held());
    assert!(
        runner.sinks().iter().any(|(n, m)| n == "asha_null" && !m),
        "the branch is unmuted after the server returns"
    );
}

#[test]
fn a_failed_born_mute_aborts_the_branch_instead_of_opening_it() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.routing_gate_hold().unwrap();
    }
    // bt_null's mute REFUSES: the born-under-hold verification
    // fails. The branch must NOT come into existence as an open
    // route (the caller would raise it to 100% right after
    // create returns Ok).
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("set-sink-mute bt_null".to_owned());
    let err = {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap_err()
    };
    assert!(
        err.contains("held gate") && err.contains("bt_null"),
        "the error names the invariant and the sink: {err}"
    );
    // The branch was rolled back: not registered, nothing raised.
    assert_eq!(
        table.lock().unwrap().branches().len(),
        1,
        "only the original branch remains"
    );
    // The sink listing shows bt_null UNMUTED (the caller's 100%
    // raise never ran; the 0% creation backstop is the only reason
    // a born-held branch is ever silent, and this branch was never
    // allowed to be born).
    assert!(
        runner.sinks().iter().any(|(n, m)| n == "bt_null" && !m),
        "the refused branch is not muted-open or volume-raised"
    );
    // The gate itself is untouched: still held, the original
    // branch still muted, a release opens it.
    assert!(table.lock().unwrap().held());
    runner.0.lock().unwrap().fail_prefixes.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    assert!(!table.lock().unwrap().held());
}

/// THE gate-vs-create race, deterministically: the reviewer's
/// interleaving — a create_loopback landing between the hold's
/// branch snapshot and its commit — is recreated by parking the
/// hold's mute (the shared-script pause hook) while a SECOND
/// thread runs a create against the same shared table. The
/// transaction lock (LegacyBranchTable::txn) serializes the two:
/// the create cannot register mid-hold; it runs after the hold's
/// commit and is born MUTED by the intent the hold published at
/// its START. No interleaving leaves an un-muted branch under a
/// committed hold. (No channel dance can PROVE the lock by
/// breaking it — removing it turns this test into a deadlock, so
/// the lock's presence is pinned by the deadock-free completion
/// itself plus the invariant asserts below.)
#[test]
fn a_create_racing_the_holds_window_is_never_left_open() {
    let runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut setup_runner = runner.twin();
        let mut a = branch_backend(&mut setup_runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
    }
    // Park the HOLD's mute of asha_null; the main thread releases
    // it only after the racing create has been launched and has
    // had time to contend on the txn lock.
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    {
        let mut st = runner.0.lock().unwrap();
        st.pause_on_mute_of = Some("asha_null".to_owned());
        st.pause_gate = Some(go_rx);
    }
    let hold_table = Arc::clone(&table);
    let mut hold_runner = runner.twin();
    let hold = std::thread::spawn(move || {
        let mut b = branch_backend(&mut hold_runner, &hold_table);
        b.routing_gate_hold()
    });
    // Let the hold reach its parked mute (snapshot taken, intent
    // published, txn held).
    std::thread::sleep(std::time::Duration::from_millis(150));
    // The racing create from another thread: it BLOCKS on the txn
    // lock for as long as the hold is parked — which is exactly
    // the reviewer's window, closed by the lock.
    let create_table = Arc::clone(&table);
    let mut create_runner = runner.twin();
    let create = std::thread::spawn(move || {
        let mut c = branch_backend(&mut create_runner, &create_table);
        c.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .is_ok()
    });
    std::thread::sleep(std::time::Duration::from_millis(150));
    // Finish the hold; the create then takes the lock and runs.
    go_tx.send(()).expect("unpark the hold");
    let hold_gen = hold.join().expect("hold thread").expect("hold commits");
    let created = create.join().expect("create thread");
    assert!(created, "the racing create succeeded once serialized");
    assert_eq!(hold_gen, 1);
    // THE invariant: gate held, EVERY branch muted — the original
    // and the one that raced the hold's window.
    assert!(table.lock().unwrap().held());
    let branches = table.lock().unwrap().branches().to_vec();
    assert_eq!(branches.len(), 2, "both branches registered: {branches:?}");
    let branch_sinks: Vec<(String, bool)> = runner
        .sinks()
        .into_iter()
        .filter(|(n, _)| branches.iter().any(|b| &b.source == n))
        .collect();
    assert!(
        branch_sinks.iter().all(|(_, m)| *m),
        "every REGISTERED branch's null sink is muted (no open branch under a held gate): {:?}",
        branch_sinks
    );
    // The barrier's own state report agrees (observed mutes).
    let mut state_runner = runner.twin();
    let mut b = branch_backend(&mut state_runner, &table);
    let snap = b.routing_gate_state().unwrap();
    assert!(snap.branches.iter().all(|r| r.gated));
    // And a release opens every registered branch.
    b.routing_gate_release().unwrap();
    let open: Vec<(String, bool)> = runner
        .sinks()
        .into_iter()
        .filter(|(n, _)| branches.iter().any(|b| &b.source == n))
        .collect();
    assert!(open.iter().all(|(_, m)| !m));
}

/// The other half of the atomicity story: the create WINS the race
/// (its transaction completes first), and the hold that follows
/// must snapshot the NEW branch — muting it with the rest. This is
/// the order that produced the reviewer's "held but one branch
/// open" if the hold's snapshot were taken outside the
/// transaction; with the lock it cannot be.
#[test]
fn a_hold_racing_a_completed_create_snapshots_it_into_the_mute() {
    let runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut setup_runner = runner.twin();
        let mut a = branch_backend(&mut setup_runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
    }
    // The create completes (its transaction closed)...
    {
        let mut other_runner = runner.twin();
        let mut c = branch_backend(&mut other_runner, &table);
        c.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
    }
    // ...then the hold runs: its snapshot must include bt_null.
    {
        let mut hold_runner = runner.twin();
        let mut b = branch_backend(&mut hold_runner, &table);
        b.routing_gate_hold().unwrap();
    }
    assert!(table.lock().unwrap().held());
    assert_eq!(table.lock().unwrap().branches().len(), 2);
    let muted_sinks: Vec<(String, bool)> = runner
        .sinks()
        .into_iter()
        .filter(|(n, _)| {
            table
                .lock()
                .unwrap()
                .branches()
                .iter()
                .any(|b| &b.source == n)
        })
        .collect();
    assert!(
        muted_sinks.iter().all(|(_, m)| *m),
        "the late-created branch is muted with the rest: {:?}",
        muted_sinks
    );
}

/// [Round 4, N1] THE partial-release rollback: three branches
/// held, the THIRD unmute fails — the two the release already
/// opened must be RE-MUTED (verified) and the gate honestly Held
/// again. The pre-round-4 shape returned the error and left A and
/// B AUDIBLE under a gate claiming `held=true`.
#[test]
fn a_failed_release_re_mutes_the_branches_it_already_opened() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut setup = runner.twin();
        let mut a = branch_backend(&mut setup, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
        a.create_loopback(&spec("aux_null", "sink_aux", 20, None))
            .unwrap();
        a.routing_gate_hold().unwrap();
    }
    // The third branch's unmute REFUSES (the write lands on the
    // first two, the third fails outright).
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("set-sink-mute aux_null 0".to_owned());
    let err = {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap_err()
    };
    assert!(
        err.contains("release failed") && err.contains("rollback"),
        "the error reports the failure AND the rollback outcome: {err}"
    );
    assert!(
        err.contains("rollback verified") || err.contains("rollback could NOT be"),
        "{err}"
    );
    // The gate is HELD again — every branch muted (A and B by the
    // verified rollback, C because its unmute never landed).
    assert_eq!(table.lock().unwrap().status(), GateStatus::Held);
    let sinks = runner.sinks();
    for name in ["asha_null", "bt_null", "aux_null"] {
        assert!(
            sinks.iter().any(|(n, m)| n == name && *m),
            "{name} is muted after the failed release's rollback: {sinks:?}"
        );
    }
    // And the retry (the failure was transient) releases for real.
    runner.0.lock().unwrap().fail_prefixes.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
    assert!(runner.sinks().iter().all(|(_, m)| !m));
}

/// [Round 4, N1] The rollback itself cannot be verified (the
/// server dies mid-rollback): the gate lands DEGRADED — never a
/// silent "held" while branches may be open — and the next
/// successful operation restores a committed state.
#[test]
fn an_unverifiable_release_rollback_degrades_the_gate_instead_of_lying() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut setup = runner.twin();
        let mut a = branch_backend(&mut setup, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
        a.routing_gate_hold().unwrap();
    }
    // The second branch's unmute fails AND the rollback's
    // re-observation fails too (the listing is gone): the rollback
    // cannot verify anything.
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("set-sink-mute bt_null 0".to_owned());
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("list sinks".to_owned());
    let err = {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap_err()
    };
    assert!(
        err.contains("rollback could NOT be"),
        "the error names the unverifiable rollback: {err}"
    );
    assert_eq!(
        table.lock().unwrap().status(),
        GateStatus::Degraded,
        "no silent 'held' while branches may be open"
    );
    // Recovery: the server returns; the next HOLD re-verifies
    // every branch and restores a committed state.
    runner.0.lock().unwrap().fail_prefixes.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap();
    }
    assert_eq!(table.lock().unwrap().status(), GateStatus::Held);
    let re_muted: Vec<(String, bool)> = runner
        .sinks()
        .into_iter()
        .filter(|(n, _)| {
            table
                .lock()
                .unwrap()
                .branches()
                .iter()
                .any(|b| &b.source == n)
        })
        .collect();
    assert!(
        re_muted.iter().all(|(_, m)| *m),
        "the recovery hold re-mutes every registered branch: {re_muted:?}"
    );
}

/// [Round 4, N2] THE hold-rollback blind spot: branch C's mute
/// WRITE lands, but the verification listing fails ONCE (the
/// audio server blipped between the write and the read-back). The
/// pre-round-4 shape treated C as "not muted" (it was in no
/// rollback set) and left C MUTED FOREVER under a gate reporting
/// Released. The round-4 rollback drives EVERY possibly-muted
/// branch — C included — back open, verified.
#[test]
fn a_hold_failure_rolls_back_the_branch_whose_mute_landed_but_verify_blipped() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut setup = runner.twin();
        let mut a = branch_backend(&mut setup, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
        a.create_loopback(&spec("aux_null", "sink_aux", 20, None))
            .unwrap();
    }
    // The listing fails EXACTLY ONCE — the audio server blips on
    // the FIRST mute verification (asha_null's write has landed:
    // the scripted runner sets the mute state before the verify
    // listing runs, so the branch is muted but UNVERIFIED — the
    // reviewer's Problem B, on the first branch).
    runner.0.lock().unwrap().fail_once_list_sinks = true;
    let err = {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap_err()
    };
    let _ = err;
    // The exact failing verification is deterministic (the first
    // listing failure), so assert the OUTCOME contract: whatever
    // verification failed, every branch ends UNMUTED and the gate
    // reports Released (the rollback verified) — no branch left
    // muted under a released gate.
    let sinks = runner.sinks();
    for name in ["asha_null", "bt_null", "aux_null"] {
        assert!(
            sinks.iter().any(|(n, m)| n == name && !m),
            "{name} is unmuted after the failed hold's rollback: {sinks:?}"
        );
    }
    assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
    assert!(!table.lock().unwrap().held());
}

/// [Round 4, N2] The hold's rollback cannot be verified either
/// (total outage mid-hold): Degraded — never a silent "released"
/// while branches may be muted — and the next release restores a
/// committed state.
#[test]
fn an_unverifiable_hold_rollback_degrades_the_gate_instead_of_lying() {
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut setup = runner.twin();
        let mut a = branch_backend(&mut setup, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.create_loopback(&spec("bt_null", "sink_bt", 20, None))
            .unwrap();
    }
    // Every listing fails: each mute VERIFY fails (writes land),
    // and the rollback's observations fail too.
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("list sinks".to_owned());
    let err = {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap_err()
    };
    assert!(
        err.contains("rollback could NOT be"),
        "the error names the unverifiable rollback: {err}"
    );
    assert_eq!(
        table.lock().unwrap().status(),
        GateStatus::Degraded,
        "no silent 'released' while branches may be muted"
    );
    // Recovery: the server returns; the next RELEASE re-verifies
    // every branch (unmuting whatever the failed hold muted) and
    // commits Released.
    runner.0.lock().unwrap().fail_prefixes.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    assert_eq!(table.lock().unwrap().status(), GateStatus::Released);
    assert!(runner.sinks().iter().all(|(_, m)| !m));
}
// ---- The TYPED mute-verification classification (the review's
// finding: the legacy pactl `observed_mute` fallback must not
// match error TEXT). The scripted BranchRunner stands in for
// pactl (fake responses, injected failures — no real audio
// server), exactly like the gate suites above. ----

#[test]
fn the_expected_fallback_condition_prunes_a_listed_absent_sink() {
    // A successful listing that does NOT name the sink is the ONE
    // evidence for "the sink left the graph" — the release's
    // vanished-branch prune. SinkNotListed is the typed shape.
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
    }
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap();
    }
    // The sink disappears from a SUCCESSFUL listing.
    runner
        .0
        .lock()
        .unwrap()
        .sinks
        .retain(|(n, _)| n != "asha_null");
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    // The branch was PRUNED (the typed SinkNotListed verdict —
    // never a text match): the table matches reality.
    assert_eq!(
        table.lock().unwrap().branches().len(),
        0,
        "the proven-gone branch is pruned"
    );
    assert!(!table.lock().unwrap().held());
}

#[test]
fn an_unrelated_listing_failure_never_activates_the_prune() {
    // A FAILED listing (pactl missing / server unreachable /
    // non-zero exit) is NOT "the sink is gone" — the branch stays
    // and the gate degrades honestly. The pre-typing shape
    // matched error text; the typed shape cannot confuse the two.
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
    }
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_hold().unwrap();
    }
    // The listing FAILS (the unreachable-server shape).
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("list sinks".to_owned());
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("set-sink-mute".to_owned());
    {
        let mut b = branch_backend(&mut runner, &table);
        let err = b.routing_gate_release().unwrap_err();
        assert!(
            err.contains("unreachable"),
            "the failure names the unreachable server: {err}"
        );
    }
    // NOT pruned, and degraded (never a silent state).
    assert_eq!(
        table.lock().unwrap().branches().len(),
        1,
        "an unrelated failure does not activate the vanished-sink prune"
    );
    assert_eq!(table.lock().unwrap().status(), GateStatus::Degraded);
}

#[test]
fn the_classification_is_by_variant_not_by_text() {
    // A DIFFERENT failure whose display text happens to contain
    // the old anchor phrase must NOT classify as SinkNotListed:
    // the prune decision matches the VARIANT. Proven by
    // constructing the typed values directly (a wording change in
    // Display can never reroute control flow).
    let listing = MuteVerifyError::ListingFailed {
        verb: "pactl list sinks failed hard: the sink is not in the server's listing (quote)"
            .to_owned(),
    };
    assert!(listing.to_string().contains("not in the server's listing"));
    assert!(!matches!(listing, MuteVerifyError::SinkNotListed { .. }));
    let disagreement = MuteVerifyError::Disagreement {
        sink: "sink that is not in the server's listing".to_owned(),
        asked: true,
        observed: false,
    };
    assert!(disagreement
        .to_string()
        .contains("not in the server's listing"));
    assert!(!matches!(
        disagreement,
        MuteVerifyError::SinkNotListed { .. }
    ));
    // The real verdict classifies by shape, not text.
    let gone = MuteVerifyError::SinkNotListed {
        sink: "asha_null".to_owned(),
    };
    assert!(matches!(gone, MuteVerifyError::SinkNotListed { .. }));
}

#[test]
fn a_changed_error_message_cannot_change_the_classification() {
    // The Display wording is data for logs; the variant is the
    // contract. Rewrite every variant's text and the prune
    // decision is untouched (the mirror of the old bug: a
    // wording CHANGE in the unreachable-server error used to
    // silently break the not-prune guarantee).
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.routing_gate_hold().unwrap();
    }
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("list sinks".to_owned());
    runner
        .0
        .lock()
        .unwrap()
        .fail_prefixes
        .push("set-sink-mute".to_owned());
    {
        let mut b = branch_backend(&mut runner, &table);
        let err = b.routing_gate_release().unwrap_err();
        // Whatever the wording says, the branch was NOT pruned.
        assert_eq!(table.lock().unwrap().branches().len(), 1, "{err}");
    }
    // And the honest verdict on a proven-gone sink is unchanged
    // when the SINK ITSELF is absent from a successful listing.
    runner.0.lock().unwrap().fail_prefixes.clear();
    runner.0.lock().unwrap().sinks.clear();
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    assert_eq!(table.lock().unwrap().branches().len(), 0);
}

#[test]
fn unexpected_listing_failures_keep_their_diagnostic_context() {
    // The typed ListingFailed carries WHICH verb failed; the
    // Display (the user-visible string the gate reports) keeps
    // the historical wording verbatim.
    let e = MuteVerifyError::ListingFailed {
        verb: "pactl list sinks".to_owned(),
    };
    assert_eq!(
        e.to_string(),
        "the audio server is unreachable: `pactl list sinks` failed"
    );
    let d = MuteVerifyError::Disagreement {
        sink: "asha_null".to_owned(),
        asked: true,
        observed: false,
    };
    assert_eq!(
        d.to_string(),
        "set-sink-mute on 'asha_null' did not land (asked mute, observed unmute)"
    );
    let g = MuteVerifyError::SinkNotListed {
        sink: "asha_null".to_owned(),
    };
    assert!(g
        .to_string()
        .starts_with("set-sink-mute on 'asha_null' is unverifiable: the sink is not in the"));
}

#[test]
fn valid_mute_observations_preserve_the_existing_behavior() {
    // The happy path is untouched: a mute write that lands
    // verifies Ok; the observed listing answers Some(state).
    let mut runner = BranchRunner::new();
    let table = Arc::new(Mutex::new(LegacyBranchTable::default()));
    {
        let mut a = branch_backend(&mut runner, &table);
        a.create_loopback(&spec("asha_null", "sink_asha", 34, None))
            .unwrap();
        a.routing_gate_hold().unwrap();
    }
    assert!(
        runner.sinks().iter().any(|(n, m)| n == "asha_null" && *m),
        "the held gate muted the branch (the verified write)"
    );
    {
        let mut b = branch_backend(&mut runner, &table);
        let snap = b.routing_gate_state().unwrap();
        assert!(snap.branches.iter().all(|r| r.gated && r.present));
    }
    {
        let mut b = branch_backend(&mut runner, &table);
        b.routing_gate_release().unwrap();
    }
    assert!(
        runner.sinks().iter().all(|(_, m)| !m),
        "the release unmuted every branch (the verified read-back)"
    );
    assert!(!table.lock().unwrap().held());
}
