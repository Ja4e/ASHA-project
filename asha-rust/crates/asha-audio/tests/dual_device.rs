// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! //tests: the concurrent dual-device lifecycle over
//! The routing-backend boundary, the legacy backend's identity
//! Surface, and the audio routing modes.
//!
//! The scripted backend (`SharedScript`) records every command into
//! ONE shared log and answers from shared state, so the two per-side
//! Backend instances the dual start constructs are observable as a
//! Single interleaved history.
//!
//! The concurrency proof (`two_sides_start_concurrently…`) is
//! Deterministic: `bt_sink` only becomes visible AFTER side 1 has
//! Created its null sink. A SEQUENTIAL start (wait target 1, wait
//! Target 2, then create) can never see it during side 2's wait —
//! Only the side threads running CONCURRENTLY can.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use asha_audio::combiner::{
    Combiner, PactlProtocol, PactlRunner, SideOutcome, StartOutcome, Topology,
};
use asha_audio::device_registry::{ResolvedTarget, TargetSelector};
use asha_audio::pulse_subscribe::PulseEventSource;
use asha_audio::routing::{PactlBackend, RoutingBackend, RoutingMode};

// ------------------------------------------------------------ the script

#[derive(Clone, Default)]
struct SharedScript {
    log: Arc<Mutex<Vec<String>>>,
    /// Sink names the `list short sinks` calls report.
    sinks: Arc<Mutex<Vec<String>>>,
    /// Module argument substring whose load-module fails.
    fail_module: Arc<Mutex<Option<String>>>,
    /// The concurrency proof: `bt_sink` joins the visible sinks only
    /// AFTER the `asha_null` null sink has been created (a sequential
    /// Start can never observe that during side 2's wait).
    reveal_after_null1: bool,
    null1_created: Arc<AtomicBool>,
}

impl SharedScript {
    fn with_sinks(sinks: &[&str]) -> Self {
        SharedScript {
            sinks: Arc::new(Mutex::new(sinks.iter().map(|s| s.to_string()).collect())),
            ..Default::default()
        }
    }

    /// Arm the bt_sink reveal (the concurrency proof).
    fn reveal(mut self) -> Self {
        self.reveal_after_null1 = true;
        self
    }

    fn record(&self, line: &str) {
        self.log.lock().unwrap().push(line.to_owned());
    }

    fn commands(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn position_of(&self, needle: &str) -> Option<usize> {
        self.commands().iter().position(|c| c.contains(needle))
    }

    /// The dual-start backend factory: every side thread gets its own
    /// `PactlBackend` over a runner sharing THIS script.
    fn factory(self) -> impl Fn() -> Box<dyn RoutingBackend> + Send + Sync + Clone {
        move || {
            Box::new(PactlBackend::new(
                SharedRunner(self.clone()),
                PactlProtocol::default(),
            )) as Box<dyn RoutingBackend>
        }
    }

    /// The single-backend form (sequential paths).
    fn backend(&self) -> PactlBackend<SharedRunner> {
        PactlBackend::new(SharedRunner(self.clone()), PactlProtocol::default())
    }
}

struct SharedRunner(SharedScript);

impl PactlRunner for SharedRunner {
    fn run(&mut self, args: &[String]) -> String {
        let line = args.join(" ");
        self.0.record(&line);
        if line.contains("sink_name=asha_null") && line.starts_with("load-module") {
            self.0.null1_created.store(true, Ordering::SeqCst);
        }
        if line.starts_with("list short sinks") {
            let mut sinks = self.0.sinks.lock().unwrap().clone();
            if self.0.reveal_after_null1
                && !sinks.contains(&"bt_sink".to_owned())
                && self.0.null1_created.load(Ordering::SeqCst)
            {
                sinks.push("bt_sink".into());
                self.0.record("[script] bt_sink became visible");
            }
            let mut out = String::new();
            for name in &sinks {
                out.push_str(&format!("0\t{name}\tmodule\n"));
            }
            return out;
        }
        if line.starts_with("load-module") {
            if let Some(fail) = self.0.fail_module.lock().unwrap().clone() {
                if line.contains(&fail) {
                    return String::new();
                }
            }
            return "1".into();
        }
        if line.starts_with("get-sink-volume") {
            return "Volume: front-left: 65536 / 100% / -0.00 dB".into();
        }
        String::new()
    }
    fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
        // The scripted double never fails; a FAILING command is
        // modeled only by the gate tests in routing.rs.
        Ok(self.run(args))
    }
}

fn dual_combiner() -> Combiner {
    Combiner::new(Topology::default(), PactlProtocol::default(), 34, 0)
}

const NO_EVENTS: Option<&dyn asha_audio::pulse_subscribe::EventSourceFactory> = None;
const NOOP_SLEEP: fn(f64) = |_| {};

// ------------------------------------------------------- the dual start

#[test]
fn two_sides_start_concurrently_and_both_reach_ready() {
    // The concurrency proof: bt_sink appears only AFTER asha_null was
    // Created. With min_sides=2 a sequential start would time out
    // Side 2's wait (TargetMissing) and fail; the concurrent sides
    // Make it succeed.
    let script = SharedScript::with_sinks(&["asha_sink"]).reveal();
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        2.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        2,
    );
    assert_eq!(report.outcome, StartOutcome::Running);
    assert!(report.combined_created);
    assert_eq!(
        report.slaves,
        vec!["asha_null".to_owned(), "bt_null".to_owned()]
    );
    assert_eq!(report.side1.outcome, SideOutcome::Ready);
    assert_eq!(report.side2.outcome, SideOutcome::Ready);
    assert!(report.side1.loopback_module_id.is_some());
    assert!(report.side2.loopback_module_id.is_some());
    assert!(comb.is_running());
    assert_eq!(comb.bookkeeping.module_ids.len(), 3);
    assert_eq!(comb.bookkeeping.loopback_ids.len(), 2);
    // The happens-before edge: the null-sink creation PRECEDES the
    // Moment bt_sink became visible (side 2 was still waiting then).
    let null1 = script.position_of("load-module module-null-sink sink_name=asha_null");
    let revealed = script.position_of("[script] bt_sink became visible");
    let (null1, revealed) = (
        null1.expect("null1 created"),
        revealed.expect("bt_sink revealed"),
    );
    assert!(
        null1 < revealed,
        "side 2's target appeared after side 1 created its null sink (interleaved history)"
    );
    // Both loopbacks exist in the wire log.
    let cmds = script.commands();
    assert!(cmds.iter().any(|c| c.contains("source=asha_null.monitor")));
    assert!(cmds.iter().any(|c| c.contains("source=bt_null.monitor")));
    assert!(cmds
        .iter()
        .any(|c| c.contains("set-default-sink combined_asha")));
}

#[test]
fn dual_start_with_min_one_succeeds_while_side2_target_is_pending() {
    // The legacy contract: only side 1 is required; side 2's
    // Loopback is created even while its target is missing (it idles
    // Until the sink appears, then flows).
    let script = SharedScript::with_sinks(&["asha_sink"]);
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        0.2,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    assert_eq!(report.outcome, StartOutcome::Running);
    assert_eq!(report.side1.outcome, SideOutcome::Ready);
    assert_eq!(report.side2.outcome, SideOutcome::ReadyTargetPending);
    assert!(report.side2.loopback_module_id.is_some());
    assert!(report.combined_created);
    assert_eq!(report.slaves.len(), 2);
}

#[test]
fn a_missing_required_side_fails_the_dual_start() {
    // No sink is ever visible: side 1 (always required) is missing.
    let script = SharedScript::with_sinks(&[]);
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        0.1,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    assert_eq!(report.outcome, StartOutcome::TargetMissing);
    assert_eq!(report.side1.outcome, SideOutcome::TargetMissing);
    assert!(!report.combined_created);
    assert!(!comb.is_running());
    // Min_sides=2 makes side 2 required too.
    let script = SharedScript::with_sinks(&["asha_sink"]);
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        0.1,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        2,
    );
    assert_eq!(report.outcome, StartOutcome::TargetMissing);
    assert_eq!(report.side2.outcome, SideOutcome::TargetMissing);
    assert!(report.side1.outcome != SideOutcome::TargetMissing);
}

#[test]
fn one_side_failing_modules_keeps_the_healthy_side_running() {
    // "Device A fails to start, device B succeeds": the failing
    // Side tears ITSELF down; the healthy side keeps its routes and
    // The combined sink covers it alone.
    let script = SharedScript::with_sinks(&["asha_sink", "bt_sink"]);
    *script.fail_module.lock().unwrap() = Some("sink_name=bt_null".into());
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        1.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    assert_eq!(report.outcome, StartOutcome::Running);
    assert_eq!(report.side1.outcome, SideOutcome::Ready);
    assert_eq!(report.side2.outcome, SideOutcome::ModuleFailed);
    assert!(report.side2.error.is_some());
    assert!(report.side1.loopback_module_id.is_some());
    assert!(report.side2.loopback_module_id.is_none());
    // The combined sink covers ONLY the healthy side.
    assert_eq!(report.slaves, vec!["asha_null".to_owned()]);
    assert!(report.combined_created);
    assert!(comb.is_running());
    // The failed side's null (it succeeded) was unloaded again by the
    // Per-side teardown.
    let cmds = script.commands();
    let created = cmds
        .iter()
        .filter(|c| c.contains("sink_name=bt_null"))
        .count();
    assert!(created >= 1, "the failed side attempted its null sink");
}

#[test]
fn both_sides_failing_fails_the_dual_start_cleanly() {
    let script = SharedScript::with_sinks(&["asha_sink", "bt_sink"]);
    *script.fail_module.lock().unwrap() = Some("module-null-sink".into());
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        1.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    assert_eq!(report.outcome, StartOutcome::ModuleCreationFailed);
    assert_eq!(report.side1.outcome, SideOutcome::ModuleFailed);
    assert_eq!(report.side2.outcome, SideOutcome::ModuleFailed);
    assert!(!report.combined_created);
    assert!(comb.bookkeeping.module_ids.is_empty());
    assert!(!comb.is_running());
}

#[test]
fn shutdown_before_the_dual_start_refuses_it() {
    let script = SharedScript::with_sinks(&["asha_sink", "bt_sink"]);
    let mut comb = dual_combiner();
    comb.begin_shutdown();
    let report = comb.start_dual(
        script.clone().factory(),
        1.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    assert_eq!(report.outcome, StartOutcome::RefusedShutdownPending);
    // A running combiner answers AlreadyRunning (the routine second
    // Submission).
    let script = SharedScript::with_sinks(&["asha_sink"]);
    let mut comb = dual_combiner();
    comb.start_dual(
        script.clone().factory(),
        1.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    let report = comb.start_dual(script.factory(), 1.0, 0.01, NO_EVENTS, &NOOP_SLEEP, 1);
    assert_eq!(report.outcome, StartOutcome::AlreadyRunning);
}

#[test]
fn dual_stop_tears_both_sides_down_concurrently() {
    let script = SharedScript::with_sinks(&["asha_sink"]);
    let mut comb = dual_combiner();
    comb.start_dual(
        script.clone().factory(),
        1.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    assert!(comb.is_running());
    let report = comb.stop_dual(script.clone().factory());
    assert!(report.side1.had_routes && report.side1.unloaded);
    assert!(report.side2.had_routes && report.side2.unloaded);
    assert!(!comb.is_running());
    assert!(comb.bookkeeping.module_ids.is_empty());
    assert!(comb.bookkeeping.loopback_ids.is_empty());
    assert!(comb.sink1.loopback_id.is_none());
    assert!(comb.sink2.loopback_id.is_none());
    // Every created module was unloaded: 5 loads (two nulls, two
    // Loopbacks, the combine), 5 unloads (the combine plus both sides'
    // Null+loopback).
    let cmds = script.commands();
    let loads = cmds.iter().filter(|c| c.starts_with("load-module")).count();
    let unloads = cmds
        .iter()
        .filter(|c| c.starts_with("unload-module"))
        .count();
    assert_eq!(loads, 5);
    assert_eq!(unloads, 5);
    // An idle stop is a no-op with idle reports.
    let report = comb.stop_dual(script.factory());
    assert!(!report.side1.had_routes && report.side1.unloaded);
}

#[test]
fn the_monitor_recreates_one_side_without_touching_the_other() {
    // "One device recovers without restarting the other": side 2's
    // Loopback vanished; the dual monitor recreate rebuilds ONLY side
    // 2 — side 1's route ids are untouched and no side-1 unload is
    // Issued.
    let script = SharedScript::with_sinks(&["asha_sink"]);
    let mut comb = dual_combiner();
    comb.start_dual(
        script.clone().factory(),
        1.0,
        0.01,
        NO_EVENTS,
        &NOOP_SLEEP,
        1,
    );
    let side1_loopback = comb.sink1.loopback_id.clone();
    // The right loopback vanished (an unload from outside).
    {
        let mut backend = script.backend();
        comb.sink2
            .cleanup_loopback(&mut backend, &mut comb.bookkeeping);
    }
    assert!(comb.sink2.loopback_id.is_none());
    let visible: std::collections::BTreeSet<String> = ["asha_sink", "bt_sink"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let decision = comb.monitor_decide(&visible);
    assert!(decision.create_sink2_loopback && !decision.create_sink1_loopback);
    comb.monitor_apply_dual(&decision, script.clone().factory());
    assert!(comb.sink2.loopback_id.is_some());
    assert_eq!(comb.sink1.loopback_id, side1_loopback, "side 1 untouched");
    // No new side-1 commands: the only load after the teardown is the
    // Side-2 loopback (+ its volume read).
    let cmds = script.commands();
    let side1_loads = cmds
        .iter()
        .filter(|c| c.contains("source=asha_null.monitor"))
        .count();
    assert_eq!(side1_loads, 1, "side 1 was never re-created");
}

// ------------------------------------------------------- the routing modes

fn start_with_topology(topology: Topology) -> (Combiner, SharedScript) {
    let script = SharedScript::with_sinks(&["asha_sink", "bt_sink"]);
    let mut comb = Combiner::new(topology, PactlProtocol::default(), 34, 0);
    let mut backend = script.backend();
    let outcome = comb.start(&mut backend, 1.0, 0.01, |_| {});
    assert_eq!(outcome, StartOutcome::Running);
    (comb, script)
}

#[test]
fn separate_mode_routes_left_to_a_and_right_to_b() {
    // Left channel -> side A, right channel -> side B through the
    // Channel_map mechanism — no codec involvement (this layer only
    // Routes PCM).
    let mut topology = Topology::default();
    topology.with_routing_mode(RoutingMode::Separate);
    let (_comb, script) = start_with_topology(topology);
    let cmds = script.commands();
    assert!(cmds.iter().any(|c| c.contains("source=asha_null.monitor")
        && c.contains("channel_map=front-left,front-left")));
    assert!(cmds.iter().any(|c| c.contains("source=bt_null.monitor")
        && c.contains("channel_map=front-right,front-right")));
}

#[test]
fn combined_mode_routes_both_channels_on_both_sides() {
    let mut topology = Topology::default();
    topology.with_routing_mode(RoutingMode::Combined);
    let (_comb, script) = start_with_topology(topology);
    let cmds = script.commands();
    assert!(cmds
        .iter()
        .filter(|c| c.contains("module-loopback"))
        .all(|c| !c.contains("channel_map")));
}

#[test]
fn legacy_mode_keeps_the_configured_channels() {
    let mut topology = Topology {
        chan1: "left".into(), // the user's own configuration
        ..Topology::default()
    };
    topology.with_routing_mode(RoutingMode::Legacy);
    let (_comb, script) = start_with_topology(topology);
    let cmds = script.commands();
    assert!(cmds.iter().any(|c| c.contains("source=asha_null.monitor")
        && c.contains("channel_map=front-left,front-left")));
    assert!(cmds
        .iter()
        .any(|c| c.contains("source=bt_null.monitor") && !c.contains("channel_map")));
}

// ------------------------------------------ legacy backend identity surface

/// A runner that answers the FULL `list sinks` listing (Name:/Description:).
struct DescribingRunner {
    full: String,
}

impl PactlRunner for DescribingRunner {
    fn run(&mut self, args: &[String]) -> String {
        let line = args.join(" ");
        if line == "list sinks" {
            return self.full.clone();
        }
        if line.starts_with("get-default-sink") {
            return "alsa_output.pci-0000_00_1f.3\n".into();
        }
        String::new()
    }
    fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
        // The scripted double never fails; a FAILING command is
        // modeled only by the gate tests in routing.rs.
        Ok(self.run(args))
    }
}

#[test]
fn legacy_backend_enumerates_descriptions_and_the_default_sink() {
    let mut backend = PactlBackend::new(
        DescribingRunner {
            full: "Sink #0\n\tState: RUNNING\n\tName: asha_1\n\tDescription: Left Hearing Aid\n\n\
                   Sink #1\n\tState: RUNNING\n\tName: bluez_sink.9A\n\tDescription: Right Hearing Aid\n"
                .into(),
        },
        PactlProtocol::default(),
    );
    let sinks = backend.describe_sinks().expect("described");
    assert_eq!(sinks.len(), 2);
    assert_eq!(sinks[0].name, "asha_1");
    assert_eq!(sinks[1].description.as_deref(), Some("Right Hearing Aid"));
    assert_eq!(
        backend.default_sink().expect("default"),
        Some("alsa_output.pci-0000_00_1f.3".to_owned())
    );
    // A description-mode target resolves the runtime NAME.
    let mut target = ResolvedTarget::new(TargetSelector::Description, "Right Hearing Aid");
    use asha_audio::device_registry::ResolutionChange;
    match target.refresh(&sinks, None) {
        ResolutionChange::Resolved { name, .. } => assert_eq!(name, "bluez_sink.9A"),
        other => panic!("unexpected {other:?}"),
    }
}

// ---------------------------------------------- dual start with event waits

/// An inexhaustible audio-relevant event source: every WAIT returns a
/// Sink event (the wait loops stay in the event path and re-read the
/// Snapshot after each one — deterministic, bounded by the timeout).
/// `try_recv` answers None: a source with no queue tail must not make
/// The burst-coalescing drain (`while events.try_recv.is_some`)
/// Spin forever.
struct InfiniteSource;

impl PulseEventSource for InfiniteSource {
    fn recv_timeout(
        &self,
        _b: std::time::Duration,
    ) -> Option<asha_audio::pulse_subscribe::PulseEvent> {
        Some(asha_audio::pulse_subscribe::PulseEvent::Sink {
            kind: asha_audio::pulse_subscribe::PulseEventKind::New,
            name: "asha_sink".into(),
        })
    }
    fn try_recv(&self) -> Option<asha_audio::pulse_subscribe::PulseEvent> {
        None
    }
}

/// A factory handing every caller its OWN source (the dual start's
/// Per-side event consumption).
struct InfiniteFactory;

impl asha_audio::pulse_subscribe::EventSourceFactory for InfiniteFactory {
    fn source(&self) -> Box<dyn PulseEventSource> {
        Box::new(InfiniteSource)
    }
}

#[test]
fn dual_start_rides_event_driven_waits_per_side() {
    // The script reveals bt_sink only after asha_null exists (armed
    // Reveal), so side 2's wait MUST ride its own event source: each
    // Event triggers the authoritative snapshot re-read that
    // Eventually observes bt_sink. No fixed sleep is involved.
    let script = SharedScript::with_sinks(&["asha_sink"]).reveal();
    let mut comb = dual_combiner();
    let report = comb.start_dual(
        script.clone().factory(),
        2.0,
        0.01,
        Some(&InfiniteFactory),
        &NOOP_SLEEP,
        2,
    );
    assert_eq!(report.outcome, StartOutcome::Running);
    assert_eq!(report.side1.outcome, SideOutcome::Ready);
    assert_eq!(report.side2.outcome, SideOutcome::Ready);
    assert!(report.combined_created);
}

// ------------------------------------------- the sharing-count topology

/// A single-output topology (sharing_count = 1) materializes side 1's
/// branch ONLY: no side-2 null, no side-2 loopback, and the combined
/// sink's slave list is side 1 alone. The ACTIVE count is exactly the
/// materialized branches — one.
#[test]
fn sharing_count_1_materializes_one_branch_only() {
    let script = SharedScript::with_sinks(&["asha_sink", "bt_sink"]);
    let mut comb = Combiner::new(Topology::default(), PactlProtocol::default(), 34, 0);
    comb.sharing_count = 1;
    let mut backend = script.backend();
    let outcome = comb.start(&mut backend, 1.0, 0.01, |_| {});
    assert_eq!(outcome, StartOutcome::Running);
    assert_eq!(comb.active_shared_outputs(), 1, "the ACTIVE count is 1");
    assert!(comb.sink1.loopback_id.is_some(), "side 1's branch is up");
    assert_eq!(
        comb.sink2.loopback_id, None,
        "side 2's branch was never created"
    );
    let cmds = script.commands();
    assert!(
        cmds.iter().any(|c| c.contains("sink_name=asha_null")),
        "side 1's null exists"
    );
    assert!(
        !cmds.iter().any(|c| c.contains("sink_name=bt_null")),
        "side 2's null was never loaded"
    );
    assert!(
        !cmds.iter().any(|c| c.contains("source=bt_null.monitor")),
        "side 2's loopback was never created"
    );
    // The combined sink slaves list references the created branch only.
    assert_eq!(comb.comb.slaves, vec!["asha_null".to_owned()]);
}

/// The default (dual) topology is byte-identical to the historical
/// behavior: both branches, both slaves, ACTIVE count 2.
#[test]
fn sharing_count_default_materializes_both_branches() {
    let (comb, _script) = start_with_topology(Topology::default());
    assert_eq!(comb.active_shared_outputs(), 2);
    assert!(comb.sink1.loopback_id.is_some() && comb.sink2.loopback_id.is_some());
    assert_eq!(
        comb.comb.slaves,
        vec!["asha_null".to_owned(), "bt_null".to_owned()]
    );
}

/// A side-2 branch loss under a single-output topology is NOT
/// re-created by the monitor (the configured count is honored at
/// every materialization), while side 1 is.
#[test]
fn sharing_count_1_monitor_never_recreates_side_2() {
    let script = SharedScript::with_sinks(&["asha_sink", "bt_sink"]);
    let mut comb = Combiner::new(Topology::default(), PactlProtocol::default(), 34, 0);
    comb.sharing_count = 1;
    let mut backend = script.backend();
    assert_eq!(
        comb.start(&mut backend, 1.0, 0.01, |_| {}),
        StartOutcome::Running
    );
    // Side 1's loopback disappears (a target loss teardown); the
    // monitor reconciles it back — side 2 stays absent.
    comb.sink1.loopback_id = None;
    let visible: std::collections::BTreeSet<String> =
        ["asha_sink".to_owned(), "bt_sink".to_owned()]
            .into_iter()
            .collect();
    let decision = comb.monitor_decide(&visible);
    assert!(decision.create_sink1_loopback, "side 1 reconciles");
    assert!(
        !decision.create_sink2_loopback,
        "side 2 is never re-created"
    );
    let mut backend = script.backend();
    comb.monitor_apply(&decision, &mut backend);
    assert_eq!(comb.active_shared_outputs(), 1);
}

/// A failed start leaves the ACTIVE count at what actually
/// materialized (nothing): the target never appeared, no branch was
/// created — never a false count.
#[test]
fn failed_start_reports_no_materialized_topology() {
    let script = SharedScript::with_sinks(&[]);
    let mut comb = Combiner::new(Topology::default(), PactlProtocol::default(), 34, 0);
    comb.sharing_count = 1;
    let mut backend = script.backend();
    let outcome = comb.start(&mut backend, 0.2, 0.01, |_| {});
    assert_eq!(outcome, StartOutcome::TargetMissing);
    assert_eq!(comb.active_shared_outputs(), 0, "nothing was materialized");
    assert!(!comb.is_running());
}

/// Stopping clears both branches: the ACTIVE count drops to zero (the
/// observation the app records when the topology goes away).
#[test]
fn stop_clears_the_active_count() {
    let (mut comb, script) = start_with_topology(Topology::default());
    assert_eq!(comb.active_shared_outputs(), 2);
    let mut backend = script.backend();
    comb.stop(&mut backend);
    assert_eq!(comb.active_shared_outputs(), 0);
}
