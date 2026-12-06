// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Asha-audio tests: the packet-loss engine's decision scenarios
//! (the Python suite's semantics, differentially), the combiner
//! State machine over a scripted pactl runner, and the wire-format
//! Assertions.

use std::collections::BTreeSet;

use asha_audio::combiner::{Combiner, PactlProtocol, PactlRunner, StartOutcome, Topology};
use asha_audio::packet_loss::{
    AffectSink, DetectionMode, ManualLatencyChange, PacketLossAdjuster, PacketLossSettings, Stats,
    TestClock,
};
use asha_audio::routing::PactlBackend;

/// Wrap a scripted runner in the legacy pactl backend (: the
/// Combiner consumes the [`asha_audio::routing::RoutingBackend`]
/// Boundary; the wire arguments the scripts assert are exactly what
/// [`PactlBackend`] issues).
fn backend<R: PactlRunner>(runner: &mut R) -> PactlBackend<&mut R> {
    PactlBackend::new(runner, PactlProtocol::default())
}

fn settings(enabled: bool) -> PacketLossSettings {
    PacketLossSettings {
        enabled,
        ..Default::default()
    }
}

// ------------------------------------------------------------ packet loss

#[test]
fn disabled_feeds_never_fire() {
    let adjuster = PacketLossAdjuster::new(settings(false));
    for _ in 0..10 {
        assert!(!adjuster.feed(&Stats::deltas(5, 5, 5)));
    }
    assert!(!adjuster.should_reconnect_on_loss());
}

#[test]
fn simple_mode_fires_after_threshold_consecutive_lossy_samples() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.threshold = 3;
    let adjuster = PacketLossAdjuster::new(s);
    // The first sample is the baseline.
    assert!(!adjuster.feed(&Stats::deltas(10, 10, 10)));
    // Two lossy samples: below the threshold.
    assert!(!adjuster.feed(&Stats::deltas(12, 10, 10)));
    assert!(!adjuster.feed(&Stats::deltas(15, 10, 10)));
    // A clean sample resets the run.
    assert!(!adjuster.feed(&Stats::deltas(15, 10, 10)));
    // Three consecutive lossy samples: the third fires.
    assert!(!adjuster.feed(&Stats::deltas(20, 10, 10)));
    assert!(!adjuster.feed(&Stats::deltas(25, 10, 10)));
    assert!(adjuster.feed(&Stats::deltas(30, 10, 10)));
}

#[test]
fn drift_spike_mode_needs_history_drift_and_spike_count() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::DriftSpike;
    s.threshold = 1;
    s.drift_limit = 6.0;
    s.spike_threshold = 20.0;
    s.spike_count = 2;
    let adjuster = PacketLossAdjuster::new(s);
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    // Drift 4 (< 6) on every counter: not even a candidate.
    assert!(!adjuster.feed(&Stats::deltas(4, 4, 4)));
    assert!(!adjuster.feed(&Stats::deltas(8, 8, 8)));
    // Drift 7 on one counter but no counter above the spike
    // Threshold: candidate, but spike_count = 2 not met.
    assert!(!adjuster.feed(&Stats::deltas(15, 8, 8)));
    // Two counters spike by > 20 between consecutive samples.
    assert!(adjuster.feed(&Stats::deltas(40, 30, 8)));
}

#[test]
fn cooldown_suppresses_and_releases() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.threshold = 1;
    s.cooldown = 10.0;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock.clone());
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    assert!(
        adjuster.feed(&Stats::deltas(1, 0, 0)),
        "first fire: no prior adjustment"
    );
    // Immediately lossy again: suppressed by the cooldown.
    assert!(!adjuster.feed(&Stats::deltas(2, 0, 0)));
    clock.advance(9.9);
    assert!(!adjuster.feed(&Stats::deltas(3, 0, 0)));
    clock.advance(0.2);
    assert!(adjuster.feed(&Stats::deltas(4, 0, 0)), "past the cooldown");
}

#[test]
fn compute_new_steps_to_the_ceiling_and_feed_stops_when_maxed() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.threshold = 1;
    s.cooldown = 0.0;
    s.step = 5;
    s.max_latency = 12;
    s.affect_sink = AffectSink::Both;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock);
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    assert!(adjuster.feed(&Stats::deltas(1, 0, 0)));
    assert_eq!(adjuster.compute_new(4, 4), (9, 9));
    assert!(adjuster.feed(&Stats::deltas(2, 0, 0)));
    assert_eq!(adjuster.compute_new(9, 9), (12, 12));
    assert!(adjuster.is_maxed_out());
    // Every affected sink is at the ceiling: no further trigger.
    assert!(!adjuster.feed(&Stats::deltas(3, 0, 0)));
    // A single-sink mode stops on its own ceiling only.
    let mut s2 = settings(true);
    s2.detection_mode = DetectionMode::Simple;
    s2.affect_sink = AffectSink::Asha;
    let adjuster2 = PacketLossAdjuster::new(s2);
    adjuster2.compute_new(200, 0);
    assert!(adjuster2.is_maxed_out());
}

#[test]
fn sustained_loss_is_its_own_reconnect_trigger() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.sustained_loss_seconds = 5.0;
    s.reconnect_on_loss = false;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock.clone());
    // Samples with rising cumulative drop totals, one per second.
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(0), Some(0))));
    for t in 1..=4 {
        clock.advance(1.0);
        assert!(!adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(t), Some(0))));
        assert!(!adjuster.should_reconnect_on_loss(), "not yet {t}s");
    }
    clock.advance(1.0);
    adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(5), Some(0)));
    assert!(
        adjuster.should_reconnect_on_loss(),
        "5 s of uninterrupted loss"
    );
}

#[test]
fn rising_silence_is_not_sustained_loss_and_clean_samples_end_the_run() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.sustained_loss_seconds = 3.0;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock.clone());
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(0), Some(0))));
    // Only the silence total rises (idle playback): NOT loss.
    for t in 1..=6 {
        clock.advance(1.0);
        adjuster.feed(&Stats::deltas(0, 0, t).with_totals(Some(0), Some(0)));
        assert!(!adjuster.should_reconnect_on_loss(), "silence at {t}s");
    }
    // Real loss for a while, then a clean sample ends the run.
    clock.advance(1.0);
    adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(2), Some(0)));
    clock.advance(1.0);
    adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(3), Some(0)));
    assert!(!adjuster.should_reconnect_on_loss());
    clock.advance(1.0);
    adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(3), Some(0)));
    clock.advance(5.0);
    assert!(
        !adjuster.should_reconnect_on_loss(),
        "the clean sample ended the run"
    );
}

#[test]
fn repeated_adjustments_trigger_only_with_reconnect_on_loss() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.threshold = 1;
    s.cooldown = 0.0;
    s.reconnect_on_loss = false;
    s.reconnect_loss_count = 2;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s.clone(), clock);
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    assert!(adjuster.feed(&Stats::deltas(1, 0, 0)));
    assert!(
        !adjuster.should_reconnect_on_loss(),
        "RECONNECT_ON_LOSS off"
    );
    s.reconnect_on_loss = true;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock);
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    assert!(adjuster.feed(&Stats::deltas(1, 0, 0)));
    assert!(!adjuster.should_reconnect_on_loss(), "1 < 2 adjustments");
    assert!(adjuster.feed(&Stats::deltas(2, 0, 0)));
    assert!(adjuster.should_reconnect_on_loss(), "2 adjustments");
}

#[test]
fn reset_policy_and_the_manual_decrease_hook() {
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.threshold = 1;
    s.cooldown = 0.0;
    s.reset_on_reconnect = true;
    s.reset_on_manual_adjust = true;
    s.max_latency = 200;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock);
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    assert!(!adjuster.should_reset_on_reconnect(), "never adjusted");
    assert!(adjuster.feed(&Stats::deltas(1, 0, 0)));
    assert!(adjuster.should_reset_on_reconnect(), "adjusted once");
    // A manual latency DECREASE from the ceiling resets.
    adjuster.compute_new(200, 0);
    adjuster.on_manual_latency_change(&ManualLatencyChange {
        old_asha: 200,
        new_asha: 100,
        old_bt: 0,
        new_bt: 0,
    });
    assert!(
        !adjuster.should_reset_on_reconnect(),
        "reset by the manual decrease"
    );
}

// --------------------------------------------------------------- combiner

/// A scripted pactl runner: records every command; answers from a
/// Queue of replies (default "1" — a module id).
#[derive(Default)]
struct ScriptedRunner {
    commands: Vec<String>,
    replies: std::collections::VecDeque<String>,
    /// Targets reported by list-short-sinks (empty = none).
    visible_sinks: Vec<String>,
    /// Module names whose load-module must fail.
    fail_module: Option<String>,
    /// The reply to get-default-sink (None = empty output: no prior
    /// default is remembered, no restore is attempted).
    default_sink: Option<String>,
}

impl ScriptedRunner {
    fn with_targets(targets: &[&str]) -> Self {
        ScriptedRunner {
            visible_sinks: targets.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        }
    }
}

impl PactlRunner for ScriptedRunner {
    fn run(&mut self, args: &[String]) -> String {
        let line = args.join(" ");
        self.commands.push(line.clone());
        if line.starts_with("list short sinks") {
            let mut out = String::new();
            for name in &self.visible_sinks {
                out.push_str(&format!("0\t{name}\tmodule\n"));
            }
            return out;
        }
        if line.starts_with("load-module") {
            if let Some(fail) = &self.fail_module {
                if line.contains(fail) {
                    return String::new();
                }
            }
            return self.replies.pop_front().unwrap_or_else(|| "1".into());
        }
        if line.starts_with("get-sink-volume") {
            return "Volume: front-left: 65536 / 100% / -0.00 dB".into();
        }
        if line.starts_with("get-default-sink") {
            return self.default_sink.clone().unwrap_or_default();
        }
        String::new()
    }

    fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
        // The scripted double never fails; a FAILING command is
        // modeled only by the gate tests in routing.rs.
        Ok(self.run(args))
    }
}

fn combiner() -> Combiner {
    Combiner::new(Topology::default(), PactlProtocol::default(), 34, 0)
}

#[test]
fn a_full_start_creates_the_documented_topology() {
    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    let mut comb = combiner();
    let outcome = comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {});
    assert_eq!(outcome, StartOutcome::Running);
    assert!(comb.is_running());
    // The exact pactl wire sequence for the documented topology.
    // The REGISTRY-default wire format (AUDIO.*): names, targets and
    // The device.description property key — verified against the
    // Registry in (the Phase-9 spellings were wrong).
    let expected = [
        "load-module module-null-sink sink_name=asha_null sink_properties=\"device.description='ASHA Null'\"",
        "load-module module-null-sink sink_name=bt_null sink_properties=\"device.description='BT Null'\"",
        // Chan1/chan2 default to "both": no channel_map argument.
        "load-module module-loopback source=asha_null.monitor sink=asha_sink latency_msec=34",
        "load-module module-loopback source=bt_null.monitor sink=bt_sink latency_msec=0",
        "load-module module-combine-sink sink_name=combined_asha slaves=asha_null,bt_null sink_properties=\"device.description='Combined'\"",
        "set-default-sink combined_asha",
    ];
    let loads: Vec<&String> = runner
        .commands
        .iter()
        .filter(|c| c.starts_with("load-module") || c.starts_with("set-default-sink"))
        .collect();
    assert_eq!(loads.len(), expected.len(), "{loads:?}");
    for (got, want) in loads.iter().zip(expected.iter()) {
        assert_eq!(got, want, "the pactl wire format");
    }
    assert_eq!(comb.bookkeeping.module_ids.len(), 3);
    assert_eq!(comb.bookkeeping.loopback_ids.len(), 2);
    assert!(comb.health().combined_sink_loaded);
}

#[test]
fn main_audio_routes_through_the_combiner_and_the_exit_restores_it() {
    // The MAIN AUDIO routing: a successful start remembers the PRIOR
    // default (get-default-sink), moves the default to the combined
    // sink, and stop RESTORES the remembered prior — the session's
    // default never points at an unloaded sink after the combiner
    // goes away. The loopback's source (the null sink) opens at 0%
    // (the attach state) and reaches 100% when the side routes; the
    // loopback TARGET (the user's device) is never volume-written.
    let mut runner = ScriptedRunner {
        default_sink: Some("alsa_output.pci-0000_00_1f.3".into()),
        ..ScriptedRunner::with_targets(&["asha_sink", "bt_sink"])
    };
    let mut comb = combiner();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::Running
    );
    // The loopback source policy: 0 at the null's creation, 100 once
    // the loopback exists (the side is routed).
    let volumes: Vec<&String> = runner
        .commands
        .iter()
        .filter(|c| c.starts_with("set-sink-volume"))
        .collect();
    assert_eq!(
        volumes,
        vec![
            &"set-sink-volume asha_null 0%".to_string(),
            &"set-sink-volume bt_null 0%".to_string(),
            &"set-sink-volume asha_null 100%".to_string(),
            &"set-sink-volume bt_null 100%".to_string(),
        ],
        "the loopback source: silent while attaching, open when routed: {volumes:?}"
    );
    // The take: the prior default is READ once, then the combined
    // sink becomes the default.
    let defaults: Vec<&String> = runner
        .commands
        .iter()
        .filter(|c| c.starts_with("set-default-sink"))
        .collect();
    assert_eq!(
        defaults,
        vec![&"set-default-sink combined_asha".to_string()]
    );

    comb.stop(&mut backend(&mut runner));
    // The restore: the LAST set-default-sink returns the session's
    // own sink (BEFORE the modules unload).
    let defaults: Vec<&String> = runner
        .commands
        .iter()
        .filter(|c| c.starts_with("set-default-sink"))
        .collect();
    assert_eq!(
        defaults.last().copied(),
        Some(&"set-default-sink alsa_output.pci-0000_00_1f.3".to_string()),
        "stop restores the remembered prior default: {defaults:?}"
    );
    // And the last routing action is an unload.
    let routing: Vec<&String> = runner
        .commands
        .iter()
        .filter(|c| c.starts_with("load-module") || c.starts_with("unload-module"))
        .collect();
    assert!(
        routing
            .last()
            .is_some_and(|c| c.starts_with("unload-module")),
        "the modules unloaded after the restore: {routing:?}"
    );
    // The DEVICE sinks (the loopback targets) were never written.
    assert!(
        !runner
            .commands
            .iter()
            .any(|c| c.starts_with("set-sink-volume asha_sink")
                || c.starts_with("set-sink-volume bt_sink")),
        "the user's output devices were never volume-written"
    );
}

#[test]
fn take_default_can_be_disabled_by_the_topology() {
    // AUDIO.COMBINER_TAKE_DEFAULT=false: the combiner runs WITHOUT
    // touching the session's default sink at all.
    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    let mut comb = combiner();
    comb.set_take_default(false);
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::Running
    );
    assert!(
        !runner
            .commands
            .iter()
            .any(|c| c.starts_with("set-default-sink")),
        "the default sink was never taken"
    );
}

#[test]
fn second_start_is_already_running_and_shutdown_refuses_start() {
    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    let mut comb = combiner();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::Running
    );
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::AlreadyRunning
    );
    comb.stop(&mut backend(&mut runner));
    comb.begin_shutdown();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::RefusedShutdownPending,
        "a process-terminal shutdown never restarts"
    );
}

#[test]
fn a_missing_target_fails_the_start_and_a_failing_module_cleans_up() {
    let mut runner = ScriptedRunner::with_targets(&[]);
    let mut comb = combiner();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 0.05, 0.01, |_| {}),
        StartOutcome::TargetMissing
    );
    assert!(!comb.is_running());

    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    runner.fail_module = Some("module-loopback".into());
    let mut comb = combiner();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::ModuleCreationFailed
    );
    // The already-created null sinks were torn back down.
    assert!(
        comb.bookkeeping.module_ids.is_empty(),
        "{:?}",
        comb.bookkeeping
    );
    assert!(!comb.is_running());
}

#[test]
fn monitor_recreates_vanished_loopbacks_and_updates_the_slaves() {
    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    let mut comb = combiner();
    comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {});
    // The right loopback vanished (a module unload from outside).
    comb.sink2
        .cleanup_loopback(&mut backend(&mut runner), &mut comb.bookkeeping);
    let visible: BTreeSet<String> = ["asha_sink", "bt_sink"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let decision = comb.monitor_decide(&visible);
    assert!(decision.create_sink2_loopback);
    assert!(!decision.create_sink1_loopback);
    assert_eq!(
        decision.update_slaves,
        Some(vec!["asha_null".into(), "bt_null".into()])
    );
    comb.monitor_apply(&decision, &mut backend(&mut runner));
    assert!(comb.sink2.loopback_id.is_some());
    // Nothing to do once both are live.
    let decision = comb.monitor_decide(&visible);
    assert!(!decision.create_sink1_loopback && !decision.create_sink2_loopback);
    assert_eq!(decision.update_slaves, None);
    // A stopped combiner decides nothing.
    comb.stop(&mut backend(&mut runner));
    let decision = comb.monitor_decide(&visible);
    assert!(!decision.create_sink1_loopback && !decision.create_sink2_loopback);
}

#[test]
fn latency_application_recreates_loopbacks_and_rolls_back_on_failure() {
    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    let mut comb = combiner();
    comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {});
    let applied = comb
        .set_latencies(60, 40, &mut backend(&mut runner))
        .unwrap();
    assert_eq!(
        applied,
        asha_audio::combiner::LatencyApplication::Applied((60, 40))
    );
    assert_eq!(comb.latencies(), (60, 40));
    // The new latency reached the pactl arguments.
    assert!(runner
        .commands
        .iter()
        .any(|c| c.contains("latency_msec=60")));
    // The no-op gate: nothing changes, nothing re-applies.
    let before = runner.commands.len();
    assert_eq!(
        comb.set_latencies(60, 40, &mut backend(&mut runner))
            .unwrap(),
        asha_audio::combiner::LatencyApplication::NoOp
    );
    assert_eq!(runner.commands.len(), before);

    // A rejected application restores the AUTHORITATIVE old values.
    runner.fail_module = Some("module-loopback".into());
    let rejection = comb
        .set_latencies(120, 80, &mut backend(&mut runner))
        .unwrap_err();
    assert_eq!(rejection.requested, (120, 80));
    assert_eq!(rejection.authoritative, (60, 40));
    assert_eq!(
        comb.latencies(),
        (60, 40),
        "the rejected request never lands"
    );
    assert_eq!(comb.sink1.latency, 60);
    assert_eq!(comb.sink2.latency, 40);
}

#[test]
fn wire_format_helpers() {
    use asha_audio::combiner::{description_property, parse_module_id, short_sink_names};
    assert_eq!(
        description_property("sink_properties", "ASHA Null"),
        "sink_properties=\"sink_properties='ASHA Null'\""
    );
    let names = short_sink_names("0\tASHA\tmodule\n1\tOther\tmodule\njunk\n");
    assert_eq!(
        names,
        ["ASHA", "Other"]
            .iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<_>>()
    );
    assert_eq!(parse_module_id("Module \"1\" loaded."), Some("1".into()));
    assert_eq!(parse_module_id("Failure: ..."), None);
}

// ------------------------------------------- the named Phase-9E scenarios

#[test]
fn burst_loss_fires_once_per_cooldown_not_per_sample() {
    // A long burst of lossy samples: with threshold 3 / cooldown 10
    // The burst yields exactly ONE adjustment, not one per sample.
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.threshold = 3;
    s.cooldown = 10.0;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock.clone());
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0)));
    let mut fires = 0;
    for i in 1..=30 {
        clock.advance(0.1);
        if adjuster.feed(&Stats::deltas(i, i, i)) {
            fires += 1;
        }
    }
    assert_eq!(fires, 1, "one adjustment per cooldown window");
    // And another once the cooldown has fully elapsed — the cooldown
    // Suppression resets the consecutive run (the Python does the
    // Same), so a fresh threshold's worth of lossy samples is needed.
    clock.advance(10.0);
    assert!(!adjuster.feed(&Stats::deltas(100, 0, 0)));
    assert!(!adjuster.feed(&Stats::deltas(101, 0, 0)));
    assert!(adjuster.feed(&Stats::deltas(102, 0, 0)));
}

#[test]
fn a_backwards_total_ends_the_run_like_a_sink_restart() {
    // A sink restart resets the cumulative counters: the run must
    // End, not read the drop as "negative loss" or keep the streak.
    let mut s = settings(true);
    s.detection_mode = DetectionMode::Simple;
    s.sustained_loss_seconds = 4.0;
    let clock = TestClock::default();
    let adjuster = PacketLossAdjuster::with_clock(s, clock.clone());
    assert!(!adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(10), Some(0))));
    for t in 11..=13 {
        clock.advance(1.0);
        adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(t), Some(0)));
    }
    assert!(!adjuster.should_reconnect_on_loss());
    // The sink restarted: totals went backwards.
    clock.advance(1.0);
    adjuster.feed(&Stats::deltas(0, 0, 0).with_totals(Some(0), Some(0)));
    clock.advance(10.0);
    assert!(
        !adjuster.should_reconnect_on_loss(),
        "the restart ended the run; the new baseline needs its own run"
    );
}

#[test]
fn a_stream_restarts_after_stop_but_never_after_shutdown() {
    // Stream shutdown + restart (a device reconnect path): stop
    // Tears down, a fresh start rebuilds; the process-terminal
    // Shutdown gate refuses forever.
    let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
    let mut comb = combiner();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::Running
    );
    comb.stop(&mut backend(&mut runner));
    assert!(!comb.is_running());
    assert!(comb.bookkeeping.module_ids.is_empty());
    assert!(comb.bookkeeping.loopback_ids.is_empty());
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::Running
    );
    comb.stop(&mut backend(&mut runner));
    comb.begin_shutdown();
    assert_eq!(
        comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
        StartOutcome::RefusedShutdownPending
    );
}

// ---------------------------------------------: event-driven audio

mod subscriber_events {
    use super::*;
    use asha_audio::pulse_subscribe::{PulseEvent, PulseEventKind, PulseEventSource};
    use std::sync::Mutex;
    use std::time::Duration;

    /// A runner whose visible sinks change per call: the FIRST
    /// List-short-sinks answers `initial`, every later one `after`
    /// (models a sink appearing). Records every command.
    struct TwoPhaseRunner {
        commands: Vec<String>,
        initial: Vec<String>,
        after: Vec<String>,
        calls: usize,
        modules: String,
    }

    impl TwoPhaseRunner {
        fn new(initial: &[&str], after: &[&str]) -> Self {
            TwoPhaseRunner {
                commands: Vec::new(),
                initial: initial.iter().map(|t| t.to_string()).collect(),
                after: after.iter().map(|t| t.to_string()).collect(),
                calls: 0,
                modules: String::new(),
            }
        }
        fn list_calls(&self) -> usize {
            self.commands
                .iter()
                .filter(|c| c.starts_with("list short sinks"))
                .count()
        }
    }

    impl PactlRunner for TwoPhaseRunner {
        fn run(&mut self, args: &[String]) -> String {
            let line = args.join(" ");
            self.commands.push(line.clone());
            if line.starts_with("list short sinks") {
                self.calls += 1;
                let names = if self.calls == 1 {
                    &self.initial
                } else {
                    &self.after
                };
                let mut out = String::new();
                for n in names {
                    out.push_str(&format!("0\t{n}\tmodule\n"));
                }
                return out;
            }
            if line.starts_with("list short modules") {
                return self.modules.clone();
            }
            if line.starts_with("get-sink-volume") {
                return "Volume: front-left: 65536 / 100% / -0.00 dB".into();
            }
            "1".into()
        }

        fn try_run(&mut self, args: &[String]) -> Result<String, ()> {
            // The scripted double never fails.
            Ok(self.run(args))
        }
    }

    /// A scripted event source: pre-queued events, non-blocking.
    struct QueuedSource {
        evs: Mutex<Vec<PulseEvent>>,
    }

    impl PulseEventSource for QueuedSource {
        fn recv_timeout(&self, _b: Duration) -> Option<PulseEvent> {
            self.try_recv()
        }
        fn try_recv(&self) -> Option<PulseEvent> {
            self.evs.lock().unwrap().pop()
        }
    }

    fn sink_event(name: &str) -> PulseEvent {
        PulseEvent::Sink {
            kind: PulseEventKind::New,
            name: name.into(),
        }
    }

    #[test]
    fn event_wait_finds_target_after_the_sink_event() {
        // Subscribe -> snapshot (absent) -> the event arrives -> the
        // Authoritative re-read finds it: exactly TWO list calls (the
        // Legacy poll would have spawned one per 50 ms tick).
        let mut runner = TwoPhaseRunner::new(&[], &["asha_sink"]);
        let comb = combiner();
        let src = QueuedSource {
            evs: Mutex::new(vec![sink_event("asha_sink")]),
        };
        assert!(comb.wait_target_with_events(
            &mut backend(&mut runner),
            "asha_sink",
            2.0,
            0.05,
            &src
        ));
        assert_eq!(runner.list_calls(), 2, "snapshot + one post-event re-read");
    }

    #[test]
    fn event_wait_timeout_keeps_the_snapshot_only() {
        // No events, no target: the 0.4 s budget elapses with the
        // Single snapshot call (the 2 s missed-event re-verify never
        // Fires) — the legacy poll would have spawned ~8 lists.
        let mut runner = TwoPhaseRunner::new(&[], &[]);
        let comb = combiner();
        let src = QueuedSource {
            evs: Mutex::new(Vec::new()),
        };
        assert!(!comb.wait_target_with_events(
            &mut backend(&mut runner),
            "asha_sink",
            0.4,
            0.05,
            &src
        ));
        assert_eq!(runner.list_calls(), 1);
    }

    #[test]
    fn event_wait_coalesces_a_burst_into_one_reread() {
        // A queued burst (three events in one slice) collapses into
        // ONE verification pass — no stampede.
        let mut runner = TwoPhaseRunner::new(&[], &["asha_sink"]);
        let comb = combiner();
        let src = QueuedSource {
            evs: Mutex::new(vec![
                sink_event("bt_sink"),
                sink_event("asha_sink"),
                PulseEvent::ServerChanged,
            ]),
        };
        assert!(comb.wait_target_with_events(
            &mut backend(&mut runner),
            "asha_sink",
            2.0,
            0.05,
            &src
        ));
        assert_eq!(
            runner.list_calls(),
            2,
            "the burst collapses into one re-read"
        );
    }

    #[test]
    fn event_wait_honors_the_abort_flag() {
        let mut runner = TwoPhaseRunner::new(&[], &["asha_sink"]);
        let comb = combiner();
        comb.begin_shutdown();
        let src = QueuedSource {
            evs: Mutex::new(vec![sink_event("asha_sink")]),
        };
        assert!(!comb.wait_target_with_events(
            &mut backend(&mut runner),
            "asha_sink",
            2.0,
            0.05,
            &src
        ));
    }

    #[test]
    fn start_with_events_builds_the_full_topology() {
        let mut runner = TwoPhaseRunner::new(&[], &["asha_sink", "bt_sink"]);
        let mut comb = combiner();
        let src = QueuedSource {
            evs: Mutex::new(vec![sink_event("asha_sink"), sink_event("bt_sink")]),
        };
        let outcome = comb.start_with_events(&mut backend(&mut runner), 2.0, 0.05, &src, |_| {});
        assert_eq!(outcome, StartOutcome::Running);
        assert!(comb.is_running());
    }

    #[test]
    fn zombie_reconcile_unloads_only_foreign_topology_modules() {
        // A foreign module-loopback + a foreign module-null-sink
        // Referencing OUR names, one OWNED module row ("1" — the
        // Scripted runner answers "1" for every load), and an
        // Unrelated module: only the two foreign indexes are reaped.
        let mut runner = TwoPhaseRunner::new(&["asha_sink", "bt_sink"], &[]);
        runner.modules = "1\tmodule-loopback\tsink=asha_sink latency_msec=34\n\
             42\tmodule-loopback\tsink=asha_sink latency_msec=34\n\
             43\tmodule-null-sink\tsink_name=bt_null\n\
             50\tmodule-suspend-sink\t(whatever)\n"
            .to_owned();
        let mut comb = combiner();
        assert_eq!(
            comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
            StartOutcome::Running
        );
        let before = runner.commands.len();
        let reaped = comb.reconcile_foreign_modules(&mut backend(&mut runner));
        assert_eq!(reaped, 2);
        let unloads: Vec<&String> = runner
            .commands
            .iter()
            .filter(|c| c.starts_with("unload-module"))
            .collect();
        assert!(unloads.iter().any(|c| c.ends_with(" 42")));
        assert!(unloads.iter().any(|c| c.ends_with(" 43")));
        // The OWNED row ("1") and the unrelated module (50) stay.
        assert!(!unloads.iter().any(|c| c.ends_with(" 1")));
        assert!(!unloads.iter().any(|c| c.ends_with(" 50")));
        // One list + two unloads were issued.
        assert_eq!(runner.commands.len(), before + 3);
    }

    #[test]
    fn reset_server_state_drops_bookkeeping_without_unloads() {
        // The audio server restarted: reset must issue NO unload
        // Calls (there is nothing to unload on a fresh server) and a
        // Subsequent start re-creates the whole topology (the static
        // Runner keeps both targets visible for BOTH starts).
        let mut runner = ScriptedRunner::with_targets(&["asha_sink", "bt_sink"]);
        let mut comb = combiner();
        assert_eq!(
            comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
            StartOutcome::Running
        );
        let loads_before: usize = runner
            .commands
            .iter()
            .filter(|c| c.starts_with("load-module"))
            .count();
        let commands_before = runner.commands.len();
        comb.reset_server_state();
        assert!(!comb.is_running());
        assert_eq!(
            runner.commands.len(),
            commands_before,
            "no pactl calls on reset"
        );
        // The fresh start re-creates every module.
        assert_eq!(
            comb.start(&mut backend(&mut runner), 1.0, 0.01, |_| {}),
            StartOutcome::Running
        );
        let loads_after: usize = runner
            .commands
            .iter()
            .filter(|c| c.starts_with("load-module"))
            .count();
        assert_eq!(loads_after, loads_before * 2);
    }
}
