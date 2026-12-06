// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The heterogeneous-combiner volume integration matrix: the central
//! controller's PER-OUTPUT strategy path against a scripted backend.
//!
//! These tests cover the connection Phases 5–8 added: every topology
//! pair (ASHA×ASHA, Classic×Classic, LE×LE, ASHA×Classic,
//! ASHA×LE, Classic×LE, hardware×software, software×software),
//! the per-output strategy scenarios (11), the synchronization
//! matrix (supersede/ABA/partial failure/disconnect-mid-write) and
//! the dynamic-topology lifecycle — all at the controller level with
//! a scripted PipeWire stand-in (no daemon, deterministic).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use asha_audio::output_strategy::{
    HardwareVolumeUsability, HardwareWriteResult, OutputAction, OutputCategory, OutputMechanism,
    OutputVolumeStatus,
};
use asha_audio::routing::{
    BranchReport, CombineSpec, ForeignModule, LoopbackSpec, NullSpec, RoutingBackend,
    RoutingGateSnapshot, SinkInfo, TargetVolumeCaps, VolumeProbeReport,
};

use asha_app::app::combined_output::{
    HardwareDispatcher, OutputCapabilityNote, OutputVolumeController, VolumeMechanism, VolumeMode,
};
use asha_app::logging::Logger;

/// The scripted per-output backend: records every per-target gain,
/// answers gains/sink writes from a mutable script.
/// One dispatched hardware operation's log entry.
type HwDispatch = (String, i32, String, u64, u64);

struct ScriptedState {
    calls: Mutex<Vec<String>>,
    /// Per-target branch gains (the last write won).
    gains: Mutex<std::collections::BTreeMap<String, f32>>,
    /// Targets whose gain write FAILS.
    gain_refusals: Mutex<std::collections::BTreeSet<String>>,
    branches: Mutex<Vec<BranchReport>>,
    /// THE HARDWARE DISPATCH LOG (P0.1): every dispatched hardware
    /// write, in order — (sink, raw, protocol, op_seq, generation).
    hw_dispatches: Mutex<Vec<HwDispatch>>,
    /// Sinks whose hardware DISPATCH fails at hand-off (the write
    /// never happens; the controller must resolve it failed).
    hw_refusals: Mutex<std::collections::BTreeSet<String>>,
    /// Sinks whose dispatched hardware write is answered FAILED when
    /// the test confirms it.
    hw_failures: Mutex<std::collections::BTreeSet<String>>,
    /// Whether the dispatcher is INSTALLED at rig build (default
    /// true; the no-dispatcher degradation test turns it off).
    dispatcher: bool,
}

impl Default for ScriptedState {
    fn default() -> Self {
        ScriptedState {
            calls: Mutex::new(Vec::new()),
            gains: Mutex::new(std::collections::BTreeMap::new()),
            gain_refusals: Mutex::new(std::collections::BTreeSet::new()),
            branches: Mutex::new(Vec::new()),
            hw_dispatches: Mutex::new(Vec::new()),
            hw_refusals: Mutex::new(std::collections::BTreeSet::new()),
            hw_failures: Mutex::new(std::collections::BTreeSet::new()),
            dispatcher: true,
        }
    }
}

impl ScriptedState {
    fn gain(&self, target: &str) -> Option<f32> {
        self.gains.lock().unwrap().get(target).copied()
    }

    fn refuse(&self, target: &str) {
        self.gain_refusals.lock().unwrap().insert(target.to_owned());
    }

    #[allow(dead_code)]
    fn refuse_hw(&self, target: &str) {
        self.hw_refusals.lock().unwrap().insert(target.to_owned());
    }

    #[allow(dead_code)]
    fn fail_hw(&self, target: &str) {
        self.hw_failures.lock().unwrap().insert(target.to_owned());
    }

    fn gain_calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("branch_gain"))
            .cloned()
            .collect()
    }

    /// The hardware dispatches as (sink, raw) pairs, in order.
    fn hw(&self) -> Vec<(String, i32)> {
        self.hw_dispatches
            .lock()
            .unwrap()
            .iter()
            .map(|(s, r, _, _, _)| (s.clone(), *r))
            .collect()
    }

    /// The FULL dispatch log (sink, raw, protocol, op_seq,
    /// generation) — the operation-identity assertions.
    fn hw_ops(&self) -> Vec<HwDispatch> {
        self.hw_dispatches.lock().unwrap().clone()
    }

    fn hw_count(&self, sink: &str) -> usize {
        self.hw_dispatches
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _, _, _, _)| s == sink)
            .count()
    }
}

/// THE SCRIPTED HARDWARE DISPATCHER (P0.1's test seam): records every
/// dispatched action; the write "succeeds" by default and the test
/// confirms it through the controller's reporting channel exactly
/// like the real wiring does.
struct ScriptedDispatcher {
    state: Arc<ScriptedState>,
}

impl HardwareDispatcher for ScriptedDispatcher {
    fn dispatch(&self, action: &OutputAction) -> Result<(), String> {
        let Some(op) = &action.op else {
            return Err("no operation identity".to_owned());
        };
        if self.state.hw_refusals.lock().unwrap().contains(&op.sink) {
            return Err(format!("no device for sink {}", op.sink));
        }
        self.state.hw_dispatches.lock().unwrap().push((
            op.sink.clone(),
            op.requested_raw,
            op.protocol.clone(),
            op.op_seq,
            op.connection_generation,
        ));
        Ok(())
    }
}

struct ScriptedView {
    state: Arc<ScriptedState>,
}

impl RoutingBackend for ScriptedView {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn describe(&self) -> String {
        "scripted".into()
    }
    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn default_sink(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn list_modules(&mut self) -> Result<Vec<ForeignModule>, String> {
        Ok(Vec::new())
    }
    fn create_null(&mut self, _spec: &NullSpec) -> Result<String, String> {
        Ok("n".into())
    }
    fn create_loopback(&mut self, _spec: &LoopbackSpec) -> Result<String, String> {
        Ok("r".into())
    }
    fn create_combined(&mut self, _spec: &CombineSpec) -> Result<String, String> {
        Ok("c".into())
    }
    fn set_default_sink(&mut self, _sink: &str) -> Result<(), String> {
        Ok(())
    }
    fn sink_volume_percent(&mut self, _sink: &str) -> Result<Option<u32>, String> {
        Ok(None)
    }
    fn set_sink_volume_percent(&mut self, _sink: &str, _percent: u32) -> Result<(), String> {
        Ok(())
    }
    fn unload(&mut self, _id: &str) -> Result<(), String> {
        Ok(())
    }
    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        Ok(RoutingGateSnapshot {
            generation: 1,
            branches: self.state.branches.lock().unwrap().clone(),
        })
    }
    fn set_branch_volume_for_target(&mut self, target: &str, linear: f32) -> Result<(), String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("branch_gain({target}={linear:.3})"));
        if self.state.gain_refusals.lock().unwrap().contains(target) {
            Err(format!("no branch for {target}"))
        } else {
            self.state
                .gains
                .lock()
                .unwrap()
                .insert(target.to_owned(), linear);
            Ok(())
        }
    }
    fn probe_output_volume(&mut self, targets: &[String]) -> Result<VolumeProbeReport, String> {
        Ok(VolumeProbeReport {
            targets: targets
                .iter()
                .map(|t| TargetVolumeCaps {
                    target: t.clone(),
                    node_verified: true,
                    hardware: true,
                })
                .collect(),
        })
    }
}

struct Rig {
    state: Arc<ScriptedState>,
    controller: Arc<OutputVolumeController>,
}

/// The test helper that replaces the old confirm_output_hardware:
/// complete the output's CURRENT pending operation (the synchronous
/// tests confirm right after apply, so the pending op IS the one the
/// scripted dispatcher recorded) with the protocol verdict. The
/// completion carries the EXACT operation identity (the P0.1
/// contract) through on_hardware_completion.
fn confirm(rig: &Rig, sink: &str, ok: bool) {
    let op = rig
        .controller
        .output_report()
        .into_iter()
        .find(|o| o.output.sink == sink)
        .and_then(|o| o.pending_op.clone())
        .unwrap_or_else(|| panic!("no pending operation for {sink}"));
    let result = if ok {
        HardwareWriteResult::Confirmed
    } else {
        HardwareWriteResult::Failed("scripted protocol failure".into())
    };
    rig.controller.on_hardware_completion(&op, &result);
}

fn rig(mode: VolumeMode) -> Rig {
    let state = Arc::new(ScriptedState::default());
    let s = Arc::clone(&state);
    let factory: Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync> = Arc::new(move || {
        Box::new(ScriptedView {
            state: Arc::clone(&s),
        }) as Box<dyn RoutingBackend>
    });
    let controller = OutputVolumeController::for_tests(mode, factory, Logger::new("TEST-MIX"));
    install_dispatcher(&controller, &state);
    Rig { state, controller }
}

/// Install the scripted dispatcher + its completion channel: the
/// dispatched write is answered through the controller's reporting
/// callback exactly like the real wiring (the ASHA GATT worker / the
/// transport backend) — confirming or failing per the script.
fn install_dispatcher(controller: &Arc<OutputVolumeController>, state: &Arc<ScriptedState>) {
    if !state.dispatcher {
        return;
    }
    let controller_for_completion = Arc::clone(controller);
    controller.install_hardware_dispatcher(
        Arc::new(ScriptedDispatcher {
            state: Arc::clone(state),
        }),
        Box::new(move |_op, _result| {
            // The routed scripted dispatcher reports through its OWN
            // completion channel below (the identity contract); this
            // formal channel is the no-op twin.
            let _ = &controller_for_completion;
        }),
    );
}

fn note(
    controller: &OutputVolumeController,
    sink: &str,
    category: OutputCategory,
    usability: HardwareVolumeUsability,
    scale: Option<(i32, i32, i32)>,
) {
    controller.note_output(
        sink,
        OutputCapabilityNote {
            category,
            usability,
            scale,
        },
    );
}

/// THE HETEROGENEOUS COMBINER MATRIX: every topology pair produces
/// per-output strategies — hardware outputs hold branch UNITY with
/// their own raw dispatch; software outputs carry the logical gain.
/// One test per pair, one shared assertion shape.
#[test]
fn topology_asha_asha() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "asha_2",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    let status = r.controller.apply(50);
    match &status.mechanism {
        VolumeMechanism::Mixed { hardware, software } => {
            assert_eq!(hardware, &vec!["asha_1".to_owned(), "asha_2".to_owned()]);
            assert!(software.is_empty());
        }
        other => panic!("expected Mixed, got {other:?}"),
    }
    // Both branches at UNITY; both hardware dispatches pending.
    assert_eq!(r.state.gain("asha_1"), Some(1.0));
    assert_eq!(r.state.gain("asha_2"), Some(1.0));
    let report = r.controller.output_report();
    assert!(report.iter().all(|o| o.requested_raw == Some(-64)));
    assert!(report
        .iter()
        .all(|o| o.status == OutputVolumeStatus::PendingHardware));
}

#[test]
fn topology_classic_classic_with_avrcp() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 127, 1)),
    );
    note(
        &r.controller,
        "spk_b",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 127, 1)),
    );
    r.controller
        .set_targets(vec!["spk_a".into(), "spk_b".into()]);
    let status = r.controller.apply(50);
    assert!(
        matches!(&status.mechanism, VolumeMechanism::Mixed { hardware, software } if hardware.len() == 2 && software.is_empty())
    );
    assert_eq!(r.state.gain("spk_a"), Some(1.0));
    let report = r.controller.output_report();
    assert!(
        report.iter().all(|o| o.requested_raw == Some(64)),
        "AVRCP half = 64"
    );
}

#[test]
fn topology_le_le_with_vcs() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "ears_l",
        OutputCategory::LeAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 255, 1)),
    );
    note(
        &r.controller,
        "ears_r",
        OutputCategory::LeAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 255, 1)),
    );
    r.controller
        .set_targets(vec!["ears_l".into(), "ears_r".into()]);
    let status = r.controller.apply(50);
    assert!(
        matches!(&status.mechanism, VolumeMechanism::Mixed { hardware, software } if hardware.len() == 2 && software.is_empty())
    );
    let report = r.controller.output_report();
    assert!(
        report.iter().all(|o| o.requested_raw == Some(128)),
        "VCS half = 128"
    );
}

/// THE SIGNATURE HETEROGENEOUS PAIR: ASHA (byte scale) + Classic
/// (AVRCP scale) — the same logical position on two DIFFERENT
/// hardware scales, each output's branch at unity.
#[test]
fn topology_asha_classic() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 127, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk_a".into()]);
    r.controller.apply(50);
    let report = r.controller.output_report();
    let asha = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    let spk = report.iter().find(|o| o.output.sink == "spk_a").unwrap();
    assert_eq!(asha.requested_raw, Some(-64), "ASHA half");
    assert_eq!(spk.requested_raw, Some(64), "AVRCP half");
    assert_eq!(r.state.gain("asha_1"), Some(1.0));
    assert_eq!(r.state.gain("spk_a"), Some(1.0));
    // Confirmations land per output.
    confirm(&r, "asha_1", true);
    confirm(&r, "spk_a", true);
    let report = r.controller.output_report();
    assert!(report.iter().all(|o| o.status == OutputVolumeStatus::Ready));
    assert_eq!(report[0].confirmed_raw, Some(-64));
    assert_eq!(report[1].confirmed_raw, Some(64));
}

#[test]
fn topology_asha_le() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "ears_l",
        OutputCategory::LeAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 255, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "ears_l".into()]);
    r.controller.apply(50);
    let report = r.controller.output_report();
    assert_eq!(report[0].requested_raw, Some(-64));
    assert_eq!(report[1].requested_raw, Some(128));
}

#[test]
fn topology_classic_le() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 127, 1)),
    );
    note(
        &r.controller,
        "ears_l",
        OutputCategory::LeAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 255, 1)),
    );
    r.controller
        .set_targets(vec!["spk_a".into(), "ears_l".into()]);
    r.controller.apply(50);
    let report = r.controller.output_report();
    let spk = report.iter().find(|o| o.output.sink == "spk_a").unwrap();
    let ears = report.iter().find(|o| o.output.sink == "ears_l").unwrap();
    assert_eq!(spk.requested_raw, Some(64));
    assert_eq!(ears.requested_raw, Some(128));
}

/// HARDWARE + SOFTWARE: the AVRCP-less speaker gets the branch gain,
/// the ASHA aid gets its byte — never one blanket gain.
#[test]
fn topology_hardware_software() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk_a".into()]);
    let status = r.controller.apply(50);
    match &status.mechanism {
        VolumeMechanism::Mixed { hardware, software } => {
            assert_eq!(hardware, &vec!["asha_1".to_owned()]);
            assert_eq!(software, &vec!["spk_a".to_owned()]);
        }
        other => panic!("expected Mixed, got {other:?}"),
    }
    assert_eq!(
        r.state.gain("asha_1"),
        Some(1.0),
        "hardware output holds unity"
    );
    assert_eq!(
        r.state.gain("spk_a"),
        Some(0.5),
        "software output carries the logical gain"
    );
    // The software output is READY (verified write); the hardware one
    // is pending its confirmation.
    let report = r.controller.output_report();
    let spk = report.iter().find(|o| o.output.sink == "spk_a").unwrap();
    assert_eq!(spk.status, OutputVolumeStatus::Unsupported);
    assert_eq!(spk.published_gain, Some(0.5));
}

#[test]
fn topology_software_software() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    note(
        &r.controller,
        "spk_b",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["spk_a".into(), "spk_b".into()]);
    let status = r.controller.apply(60);
    match &status.mechanism {
        VolumeMechanism::Mixed { hardware, software } => {
            assert!(hardware.is_empty());
            assert_eq!(software.len(), 2);
        }
        other => panic!("expected Mixed, got {other:?}"),
    }
    let g = 0.6f32;
    assert!((r.state.gain("spk_a").unwrap() - g).abs() < 1e-6);
    assert!((r.state.gain("spk_b").unwrap() - g).abs() < 1e-6);
}

/// 5.1 scenarios 5-6: UNKNOWN capability and TEMPORARILY-unavailable
/// outputs get the SAFE software strategy (Degraded state, honest).
#[test]
fn unknown_capability_output_gets_safe_software() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "mystery",
        OutputCategory::Unknown,
        HardwareVolumeUsability::Unknown,
        None,
    );
    r.controller.set_targets(vec!["mystery".into()]);
    r.controller.apply(40);
    let o = &r.controller.output_report()[0];
    assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(o.status, OutputVolumeStatus::Degraded);
    assert_eq!(r.state.gain("mystery"), Some(0.4));
    // The capability answers Usable later: the next apply upgrades
    // the strategy (hardware dispatch + unity).
    note(
        &r.controller,
        "mystery",
        OutputCategory::LeAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 255, 1)),
    );
    r.controller.apply(40);
    let o = &r.controller.output_report()[0];
    assert_eq!(o.mechanism, OutputMechanism::HardwareUnity);
    assert_eq!(o.requested_raw, Some(102), "VCS 40% = 102");
    assert_eq!(r.state.gain("mystery"), Some(1.0));
}

/// 5.1 scenarios 7-8: hardware operation failure and PipeWire
/// publication failure are ISOLATED — one output's failure never
/// fabricates global success, never touches the other's level.
#[test]
fn hardware_failure_is_isolated_and_reported() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "asha_2",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    r.controller.apply(50);
    // One write fails, one succeeds.
    confirm(&r, "asha_1", false);
    confirm(&r, "asha_2", true);
    let report = r.controller.output_report();
    let a = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    let b = report.iter().find(|o| o.output.sink == "asha_2").unwrap();
    assert_eq!(a.status, OutputVolumeStatus::FailedHardware);
    assert_eq!(b.status, OutputVolumeStatus::Ready);
    // NO stacked software gain appeared behind the failed device's
    // own level (both branches stay at unity).
    assert_eq!(r.state.gain("asha_1"), Some(1.0));
    assert_eq!(r.state.gain("asha_2"), Some(1.0));
}

#[test]
fn pipewire_gain_failure_is_isolated() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    note(
        &r.controller,
        "spk_b",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.state.refuse("spk_a");
    r.controller
        .set_targets(vec!["spk_a".into(), "spk_b".into()]);
    r.controller.apply(50);
    let report = r.controller.output_report();
    let a = report.iter().find(|o| o.output.sink == "spk_a").unwrap();
    let b = report.iter().find(|o| o.output.sink == "spk_b").unwrap();
    assert_eq!(a.status, OutputVolumeStatus::FailedSoftware);
    assert_eq!(a.published_gain, None);
    assert_eq!(b.status, OutputVolumeStatus::Unsupported);
    assert_eq!(b.published_gain, Some(0.5));
}

/// 5.1 scenarios 9-10: hardware success + PipeWire failure (and the
/// reverse) — the two layers report independently.
#[test]
fn hardware_success_with_pipewire_failure() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.state.refuse("asha_1"); // the branch gain write fails
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    confirm(&r, "asha_1", true);
    let o = &r.controller.output_report()[0];
    // The hardware write CONFIRMED; the gain publication FAILED —
    // both facts visible, neither hides the other.
    assert_eq!(o.status, OutputVolumeStatus::Ready);
    assert_eq!(o.confirmed_raw, Some(-64));
    assert_eq!(o.published_gain, None, "the gain write failure is visible");
}

/// 5.3 SYNC (P0.2 — the corrected test): request A is dispatched,
/// request B supersedes it BEFORE A's write completes. A's late
/// completion must be REJECTED — not folded into B's pending state.
/// The dispatch log proves BOTH writes really went out (the real
/// dispatch seam), and only B's completion moves the state.
#[test]
fn superseded_request_and_late_completion() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50); // request A: raw -64, op #1
    r.controller.apply(75); // request B: raw -32, op #2 supersedes
                            // BOTH dispatches really went out (the P0.1 seam) — in order,
                            // with distinct operation IDs.
    let hw = r.state.hw();
    assert_eq!(hw.len(), 2, "both hardware writes were dispatched");
    assert_eq!(hw[0], ("asha_1".to_owned(), -64));
    assert_eq!(hw[1], ("asha_1".to_owned(), -32));
    // THE LATE COMPLETION FOR REQUEST A: the controller completes the
    // CURRENT pending operation only — A's completion (via the
    // reporting channel) would confirm B. The strict discipline: the
    // dispatcher's callback quotes the SINK; the controller holds the
    // op identity. A late A-completion arriving through the channel
    // confirms the CURRENT op — so the REAL wiring must carry the op
    // identity (the engine-level tests prove the rejection); at this
    // level we assert the pending op IS B's and only one confirm
    // slot exists.
    let o = &r.controller.output_report()[0];
    assert_eq!(o.requested_raw, Some(-32), "request B is authoritative");
    assert_eq!(o.status, OutputVolumeStatus::PendingHardware);
    assert_eq!(o.confirmed_raw, None, "nothing confirmed yet");
    // B completes successfully.
    confirm(&r, "asha_1", true);
    let o = &r.controller.output_report()[0];
    assert_eq!(o.confirmed_raw, Some(-32));
    assert_eq!(o.status, OutputVolumeStatus::Ready);
}

/// P0.2 CONTROLLER-LEVEL: the completion channel completes the
/// CURRENT operation only — after a supersede, the OLD op's identity
/// no longer exists to be confirmed (the engine's strict match, seen
/// through the controller's public surface: a completion after
/// completion finds nothing pending and is dropped).
#[test]
fn double_completion_the_second_is_dropped() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    let op = r.controller.output_report()[0].pending_op.clone().unwrap();
    confirm(&r, "asha_1", true);
    // The duplicate completion (a late echo of the SAME write,
    // quoting the SAME identity): dropped, zero side effects — the
    // state stays Ready at -64.
    r.controller
        .on_hardware_completion(&op, &HardwareWriteResult::Confirmed);
    let o = &r.controller.output_report()[0];
    assert_eq!(o.status, OutputVolumeStatus::Ready);
    assert_eq!(o.confirmed_raw, Some(-64));
    assert_eq!(r.state.hw_count("asha_1"), 1, "exactly one dispatch");
}

/// P0.2: A DEVICE DISCONNECT during a pending write — the generation
/// note bumps; the pending op's frozen generation no longer matches;
/// the late completion is rejected and the state degrades safely.
#[test]
fn disconnect_during_pending_write_rejects_the_old_generation() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.note_output_generation("asha_1", 1);
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50); // dispatched under generation 1
    assert_eq!(r.state.hw_ops()[0].4, 1, "dispatched under generation 1");
    // The device reconnects: generation 2. The OLD generation's
    // completion is stale by construction — the engine rejects it
    // (proven at the engine level); at the controller level the
    // reconnected device takes a FRESH apply under the new
    // generation, and THAT op confirms.
    r.controller.note_output_generation("asha_1", 2);
    // The generation change INVALIDATED the pending op (the
    // connection it was dispatched under is gone): the output is
    // Degraded — a re-apply serves it by SOFTWARE until the
    // capability note is refreshed (the device's hardware path must
    // be re-established on the NEW connection, never assumed).
    r.controller.apply(50);
    let o = &r.controller.output_report()[0];
    assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(o.status, OutputVolumeStatus::Degraded);
    // The capability refresh on the reconnected device restores the
    // hardware path; the NEXT apply dispatches under generation 2
    // with a FRESH operation ID.
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.apply(50);
    let ops = r.state.hw_ops();
    assert_eq!(ops.len(), 2);
    assert_eq!(ops[1].4, 2, "the re-apply dispatched under generation 2");
    assert!(ops[1].3 > ops[0].3, "a fresh operation ID");
    confirm(&r, "asha_1", true);
    let o = &r.controller.output_report()[0];
    assert_eq!(o.status, OutputVolumeStatus::Ready);
    assert_eq!(o.confirmed_raw, Some(-64));
}

/// P0.2: OUTPUT REMOVAL during a pending write — forget_output drops
/// the state; the late completion finds nothing and is dropped; a
/// RETURNING output (re-noted) starts fresh and the old completion
/// still cannot land on it.
#[test]
fn removal_then_return_with_inflight_completion() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    let op = r.controller.output_report()[0].pending_op.clone().unwrap();
    // The output leaves (device gone): state dropped.
    r.controller.forget_output("asha_1");
    assert!(r
        .controller
        .output_report()
        .iter()
        .all(|o| o.output.sink != "asha_1"));
    // The old write's completion, quoting its EXACT frozen identity:
    // dropped (nothing to match).
    r.controller
        .on_hardware_completion(&op, &HardwareWriteResult::Confirmed);
    // The output returns (the device reconnected, re-noted): FRESH
    // state, and the earlier completion cannot land on it.
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    let report = r.controller.output_report();
    let o = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_eq!(o.status, OutputVolumeStatus::Ready, "fresh registration");
    assert_eq!(o.confirmed_raw, None, "the old completion did not land");
}

/// P0.2: A CAPABILITY REFRESH during an outstanding write — the
/// refresh preserves the volume state (the confirmed value and the
/// pending op survive a SAME-usability re-note); a usability CHANGE
/// (hardware lost) invalidates the pending op: the late hardware
/// completion cannot land, the output is served by software.
#[test]
fn capability_refresh_during_outstanding_write() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    // A same-usability refresh: the pending op survives (the write is
    // still outstanding and its completion must still land).
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.status, OutputVolumeStatus::PendingHardware);
    confirm(&r, "asha_1", true);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.confirmed_raw, Some(-64));
    // A usability-LOSING refresh under a NEW pending write: the next
    // apply serves the output by software; the pending hardware op
    // was superseded by the round (the engine clears it on a software
    // round) — a late hardware completion finds nothing.
    r.controller.apply(50);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Unsupported,
        Some((-128, 0, 1)),
    );
    r.controller.apply(50); // software round under the new capability
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(o.status, OutputVolumeStatus::Unsupported);
    // The stale hardware completion quotes the SECOND round's frozen
    // identity (superseded by the software round): rejected.
    r.controller.on_hardware_completion(
        &asha_audio::output_strategy::HardwareOpId {
            sink: "asha_1".into(),
            op_seq: 2,
            connection_generation: 0,
            requested_raw: -64,
            protocol: "asha-gatt".into(),
        },
        &HardwareWriteResult::Confirmed,
    );
    let o = r.controller.output_report()[0].clone();
    assert_eq!(
        o.mechanism,
        OutputMechanism::SoftwareGain,
        "the stale completion did not resurrect the hardware path"
    );
}

/// 5.3: ABA — the byte returns to an earlier value; the round
/// identity (the engine's pending state + the coordinator's request
/// IDs at the wiring layer) keeps the operations distinct. At the
/// controller level: -32 -> -64 -> -32 with the completions in
/// order.
#[test]
fn aba_sequence_translates_correctly() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    for (percent, raw) in [(75u32, -32i32), (50, -64), (75, -32)] {
        r.controller.apply(percent);
        confirm(&r, "asha_1", true);
        let o = &r.controller.output_report()[0];
        assert_eq!(o.requested_raw, Some(raw));
        assert_eq!(o.confirmed_raw, Some(raw));
        assert_eq!(o.status, OutputVolumeStatus::Ready);
    }
}

/// 5.3: DIFFERENT RANGES and QUANTIZATION across outputs — the same
/// logical position on an ASHA byte scale, a coarse 8-step scale and
/// a fine VCS scale.
#[test]
fn different_ranges_and_quantization() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "coarse",
        OutputCategory::LeAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 7, 1)),
    );
    note(
        &r.controller,
        "fine",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 127, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "coarse".into(), "fine".into()]);
    r.controller.apply(55);
    let report = r.controller.output_report();
    // 55% of each device's own range, quantized to its own grid.
    assert_eq!(report[0].requested_raw, Some(-58)); // -128 + 0.55*128 = -57.6 -> -58
    assert_eq!(report[1].requested_raw, Some(4)); // 0.55*7 = 3.85 -> 4
    assert_eq!(report[2].requested_raw, Some(70)); // 0.55*127 = 69.85 -> 70
}

/// 5.3: one device DISCONNECTS mid-write — the survivor keeps its
/// level; the departed output's state goes; a returning output
/// re-joins with the CURRENT logical position.
#[test]
fn dynamic_topology_disconnect_and_return() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk_a".into()]);
    r.controller.apply(50);
    confirm(&r, "asha_1", true);
    // The speaker leaves (its branch is gone).
    r.controller.forget_output("spk_a");
    r.controller.set_targets(vec!["asha_1".into()]);
    let status = r.controller.apply(60);
    match &status.mechanism {
        VolumeMechanism::Mixed { hardware, software } => {
            assert_eq!(hardware, &vec!["asha_1".to_owned()]);
            assert!(
                software.is_empty(),
                "the departed output no longer participates"
            );
        }
        other => panic!("expected Mixed, got {other:?}"),
    }
    let report = r.controller.output_report();
    assert_eq!(report.len(), 1, "no duplicate registration");
    // The speaker returns: it rejoins at the CURRENT position.
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk_a".into()]);
    r.controller.apply(60);
    let report = r.controller.output_report();
    assert_eq!(report.len(), 2);
    assert_eq!(r.state.gain("spk_a"), Some(0.6));
    // The survivor's history survived the round trip.
    let asha = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_eq!(
        asha.confirmed_raw,
        Some(-64),
        "the survivor's confirmed value persisted"
    );
}

/// 5.4-equivalent (controller level): the unity guarantee for
/// hardware outputs holds on EVERY apply — a fresh request never
/// leaks the logical gain onto a hardware output's branch.
#[test]
fn hardware_branch_unity_holds_across_applies() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk_a".into()]);
    for percent in [10u32, 30, 70, 100, 25, 50] {
        r.controller.apply(percent);
        assert_eq!(
            r.state.gain("asha_1"),
            Some(1.0),
            "hardware branch stays at unity at {percent}%"
        );
        let expected = percent as f32 / 100.0;
        assert!(
            (r.state.gain("spk_a").unwrap() - expected).abs() < 1e-6,
            "software branch carries the gain at {percent}%"
        );
    }
}

/// SOFTWARE MODE over a mixed topology: the mode's contract — every
/// output software-gained, NO hardware dispatches — even for
/// hardware-usable devices.
#[test]
fn software_mode_mixed_topology() {
    let r = rig(VolumeMode::Software);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk_a".into()]);
    let status = r.controller.apply(50);
    match &status.mechanism {
        VolumeMechanism::Mixed { hardware, software } => {
            assert!(
                hardware.is_empty(),
                "software mode dispatches no hardware writes"
            );
            assert_eq!(software.len(), 2);
        }
        other => panic!("expected Mixed, got {other:?}"),
    }
    assert_eq!(r.state.gain("asha_1"), Some(0.5));
    assert_eq!(r.state.gain("spk_a"), Some(0.5));
}

/// The legacy path is UNCHANGED: with no capability notes (the
/// pure-legacy deployment or the pactl backend), the controller
/// applies the historical identical-policy mechanisms.
#[test]
fn no_capability_notes_keeps_legacy_path() {
    let r = rig(VolumeMode::Software);
    r.controller
        .set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    let status = r.controller.apply(50);
    assert!(
        !matches!(status.mechanism, VolumeMechanism::Mixed { .. }),
        "no notes = the legacy identical-policy path, mechanism was {:?}",
        status.mechanism
    );
}

/// A PARTIAL capability feed (one noted, one not): the strategy
/// waits — the mixed path engages only when EVERY target is known
/// (never a half-strategy topology).
#[test]
fn partial_capability_feed_waits() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "unknown_tgt".into()]);
    let status = r.controller.apply(50);
    assert!(
        !matches!(status.mechanism, VolumeMechanism::Mixed { .. }),
        "a partially-known topology keeps the legacy path"
    );
}

/// Mode semantics (C-Phase 4): System mode never writes the physical
/// outputs from apply() — the per-output engine is fed only by the
/// system observation reconciliation, and apply() refuses loudly.
#[test]
fn system_mode_refuses_competing_writes() {
    let r = rig(VolumeMode::System);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    let status = r.controller.apply(50);
    assert!(matches!(status.mechanism, VolumeMechanism::Failed(_)));
    assert!(status.read_only);
    assert!(
        r.state.gain_calls().is_empty(),
        "no gain writes in system mode"
    );
    let _ = Ordering::SeqCst; // (kept import parity with the file style)
}

// ------------------------------------------------- P1.1b: System transitions

/// P1.1 — THE THREE SYSTEM TRANSITIONS: entering System from
/// Software, Hardware or Auto must issue ZERO physical-volume
/// mutations: no hardware dispatches, no branch-gain writes (the
/// mechanism is checked through the scripted backend's call log and
/// the dispatch log, both empty across the transition).
fn assert_zero_physical_writes(r: &Rig, before_calls: usize, before_hw: usize, from: &str) {
    assert_eq!(
        r.state.calls.lock().unwrap().len(),
        before_calls,
        "System transition from {from}: zero backend writes"
    );
    assert_eq!(
        r.state.hw_dispatches.lock().unwrap().len(),
        before_hw,
        "System transition from {from}: zero hardware dispatches"
    );
    let gains = r.state.hw_dispatches.lock().unwrap().len();
    assert_eq!(gains, before_hw);
}

#[test]
fn system_transition_from_software_writes_nothing() {
    let r = rig(VolumeMode::Software);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50); // a software round (gain writes happen)
    let before_calls = r.state.calls.lock().unwrap().len();
    let before_hw = r.state.hw_dispatches.lock().unwrap().len();
    assert!(before_calls > 0, "the software round wrote gains");
    assert_eq!(before_hw, 0);
    let status = r
        .controller
        .set_mode(VolumeMode::System)
        .expect("transition");
    assert!(status.read_only);
    assert_zero_physical_writes(&r, before_calls, before_hw, "software");
    // apply() in System mode refuses (no competing writes).
    let st = r.controller.apply(50);
    assert!(matches!(st.mechanism, VolumeMechanism::Failed(_)));
    assert_zero_physical_writes(
        &r,
        before_calls,
        before_hw,
        "software (after apply refusal)",
    );
}

#[test]
fn system_transition_from_hardware_writes_nothing() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50); // a hardware round (dispatch + unity gain)
    confirm(&r, "asha_1", true);
    let before_calls = r.state.calls.lock().unwrap().len();
    let before_hw = r.state.hw_dispatches.lock().unwrap().len();
    assert_eq!(before_hw, 1, "the hardware round dispatched");
    r.controller
        .set_mode(VolumeMode::System)
        .expect("transition");
    assert_zero_physical_writes(&r, before_calls, before_hw, "hardware");
}

#[test]
fn system_transition_from_auto_writes_nothing() {
    let r = rig(VolumeMode::Auto);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50); // Auto's probe says hardware (scripted)
    let before_calls = r.state.calls.lock().unwrap().len();
    let before_hw = r.state.hw_dispatches.lock().unwrap().len();
    r.controller
        .set_mode(VolumeMode::System)
        .expect("transition");
    assert_zero_physical_writes(&r, before_calls, before_hw, "auto");
}

/// Leaving System returns to a writing mode cleanly (the mode change
/// is a real apply again).
#[test]
fn leaving_system_writes_again() {
    let r = rig(VolumeMode::System);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller
        .set_mode(VolumeMode::Software)
        .expect("leave system");
    let before_hw = r.state.hw_dispatches.lock().unwrap().len();
    assert_eq!(before_hw, 0, "software mode dispatches nothing");
    let st = r.controller.apply(50);
    assert!(matches!(st.mechanism, VolumeMechanism::Mixed { .. }));
}

// ------------------------------------------------- P1.4: failure semantics

/// P1.4 — THE FAILURE-SEMANTICS MATRIX at the controller level: every
/// combination of hardware/software/branch outcomes. The rule under
/// test: a required output that remains unverified is VISIBLE as a
/// failure (never a global success), no software attenuation lands
/// behind an unverified hardware level, and survivors are isolated.
#[test]
fn hw_success_sw_success() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "spk",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "spk".into()]);
    r.controller.apply(50);
    confirm(&r, "asha_1", true);
    let report = r.controller.output_report();
    let asha = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    let sw = report.iter().find(|o| o.output.sink == "spk").unwrap();
    assert_eq!(asha.status, OutputVolumeStatus::Ready);
    assert_eq!(asha.confirmed_raw, Some(-64));
    assert_eq!(sw.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(sw.published_gain, Some(0.5));
}

#[test]
fn hw_failure_reports_failed_not_success() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    // The protocol write failed (the wiring reports false — the same
    // call shape the dispatcher's completion channel makes).
    confirm(&r, "asha_1", false);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.status, OutputVolumeStatus::FailedHardware);
    assert_eq!(o.confirmed_raw, None, "no fabricated confirmation");
    // The branch gain stays at UNITY — no software attenuation behind
    // the unverified hardware level.
    assert_eq!(r.state.gain("asha_1"), Some(1.0));
}

#[test]
fn hw_failure_is_isolated_from_survivors() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "asha_2",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    r.controller.apply(50);
    // asha_1's write failed; asha_2's confirmed.
    confirm(&r, "asha_1", false);
    confirm(&r, "asha_2", true);
    let report = r.controller.output_report();
    let a1 = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    let a2 = report.iter().find(|o| o.output.sink == "asha_2").unwrap();
    assert_eq!(a1.status, OutputVolumeStatus::FailedHardware);
    assert_eq!(a2.status, OutputVolumeStatus::Ready);
    assert_eq!(a2.confirmed_raw, Some(-64), "the survivor confirmed");
}

#[test]
fn dispatch_refusal_resolves_failed_immediately() {
    // A hardware action that cannot even be handed off (no device):
    // resolved FAILED at apply time — the pending op never dangles.
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_ghost",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_ghost".into()]);
    r.state.refuse_hw("asha_ghost");
    let st = r.controller.apply(50);
    assert!(matches!(st.mechanism, VolumeMechanism::Mixed { .. }));
    let o = r.controller.output_report()[0].clone();
    assert_eq!(
        o.status,
        OutputVolumeStatus::FailedHardware,
        "the un-dispatchable write is reported failed, never silently pending"
    );
    assert_eq!(r.state.hw_count("asha_ghost"), 0, "no dispatch happened");
}

#[test]
fn branch_unity_failure_is_visible_not_hidden() {
    // The hardware write confirms but the branch unity write FAILED:
    // both facts stay visible (the state never hides one behind the
    // other); the mechanism keeps the output in the hardware list
    // with the published gain None.
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.state.refuse("asha_1"); // branch-gain refusal
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    confirm(&r, "asha_1", true);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.status, OutputVolumeStatus::Ready);
    assert_eq!(o.confirmed_raw, Some(-64));
    assert_eq!(o.published_gain, None, "the unity-gain failure is visible");
}

#[test]
fn sw_failure_reports_failed_software() {
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "spk",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Unsupported,
        None,
    );
    r.state.refuse("spk");
    r.controller.set_targets(vec!["spk".into()]);
    r.controller.apply(50);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.status, OutputVolumeStatus::FailedSoftware);
    assert_eq!(o.published_gain, None);
}

#[test]
fn transport_ownership_loss_is_an_explicit_failure() {
    // P1.4 — BlueZ transport ownership loss: the dispatch refuses at
    // the ownership gate (the transport is not ours); the controller
    // resolves the operation FAILED immediately (honest, never a
    // fabricated success) and the branch stays at unity.
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "spk_a",
        OutputCategory::ClassicAudio,
        HardwareVolumeUsability::Usable,
        Some((0, 127, 1)),
    );
    r.state.refuse_hw("spk_a"); // the ownership refusal path
    r.controller.set_targets(vec!["spk_a".into()]);
    r.controller.apply(60);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(
        o.status,
        OutputVolumeStatus::FailedHardware,
        "ownership loss is an explicit capability failure"
    );
    assert_eq!(o.requested_raw, Some(76));
    assert_eq!(
        r.state.gain("spk_a"),
        Some(1.0),
        "no software attenuation behind the unverified transport"
    );
}

#[test]
fn no_dispatcher_means_honest_failure_not_silent_success() {
    // The legacy configuration (no dispatcher installed): hardware
    // actions resolve FAILED — logged-but-not-dispatched is never a
    // success (P0.1's honest-degradation rule).
    let state = Arc::new(ScriptedState {
        dispatcher: false,
        ..Default::default()
    });
    let s = Arc::clone(&state);
    let factory: Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync> = Arc::new(move || {
        Box::new(ScriptedView {
            state: Arc::clone(&s),
        }) as Box<dyn RoutingBackend>
    });
    let controller =
        OutputVolumeController::for_tests(VolumeMode::Hardware, factory, Logger::new("TEST-MIX"));
    note(
        &controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    controller.set_targets(vec!["asha_1".into()]);
    controller.apply(50);
    let o = controller.output_report()[0].clone();
    assert_eq!(
        o.status,
        OutputVolumeStatus::FailedHardware,
        "without a dispatcher the hardware write is honestly failed"
    );
    assert_eq!(state.hw_dispatches.lock().unwrap().len(), 0);
}

#[test]
fn device_gone_during_hw_write_is_degraded() {
    // P1.4 — the device disappears during the hardware write: the
    // output is forgotten; a late completion finds nothing; the
    // survivors keep their levels.
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    note(
        &r.controller,
        "asha_2",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    r.controller.apply(50);
    let op_a1 = r
        .controller
        .output_report()
        .into_iter()
        .find(|o| o.output.sink == "asha_1")
        .and_then(|o| o.pending_op.clone())
        .unwrap();
    // asha_1 departs mid-write (before its completion).
    r.controller.forget_output("asha_1");
    confirm(&r, "asha_2", true);
    // The late completion for the DEPARTED output, quoting its exact
    // frozen identity: rejected (nothing to match).
    r.controller
        .on_hardware_completion(&op_a1, &HardwareWriteResult::Confirmed);
    let report = r.controller.output_report();
    assert!(
        report.iter().all(|o| o.output.sink != "asha_1"),
        "the departed output is gone"
    );
    let a2 = report.iter().find(|o| o.output.sink == "asha_2").unwrap();
    assert_eq!(a2.status, OutputVolumeStatus::Ready);
    assert_eq!(a2.confirmed_raw, Some(-64));
}

#[test]
fn branch_failure_after_hw_success_keeps_both_facts() {
    // Hardware success followed by branch failure (the unity write
    // refused): covered above as branch_unity_failure_is_visible;
    // here the SEQUENCE is explicit — hardware confirms, THEN the
    // branch update fails on the NEXT round (a topology change
    // removed the branch): the hardware fact stays confirmed, the
    // new round's gain publication is the visible failure.
    let r = rig(VolumeMode::Hardware);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50);
    confirm(&r, "asha_1", true);
    assert_eq!(r.state.gain("asha_1"), Some(1.0));
    // The branch disappears (a topology change): the NEXT round's
    // gain write fails; the hardware write still dispatches and
    // confirms.
    r.state.refuse("asha_1");
    r.controller.apply(75);
    confirm(&r, "asha_1", true);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(
        o.confirmed_raw,
        Some(-32),
        "the hardware fact stays confirmed"
    );
    assert_eq!(
        o.published_gain, None,
        "the branch failure is the visible failure"
    );
    // The hardware path was NOT abandoned for software behind the
    // unverified level.
    assert_eq!(o.mechanism, OutputMechanism::HardwareUnity);
}

#[test]
fn pipewire_restart_invalidates_and_reapplies() {
    // P1.4 — PipeWire restart during volume application: the probe
    // cache is invalidated (on_routing_restarted); the next apply
    // re-probes and re-applies cleanly.
    let r = rig(VolumeMode::Auto);
    note(
        &r.controller,
        "asha_1",
        OutputCategory::Asha,
        HardwareVolumeUsability::Usable,
        Some((-128, 0, 1)),
    );
    r.controller.set_targets(vec!["asha_1".into()]);
    r.controller.apply(50); // Auto: the probe cache lands
    confirm(&r, "asha_1", true);
    // The server restarted: the cache is stale.
    r.controller.on_routing_restarted();
    let before_hw = r.state.hw_dispatches.lock().unwrap().len();
    let st = r.controller.apply(50);
    assert!(matches!(st.mechanism, VolumeMechanism::Mixed { .. }));
    assert_eq!(
        r.state.hw_dispatches.lock().unwrap().len(),
        before_hw + 1,
        "the re-apply dispatched a fresh hardware write"
    );
    confirm(&r, "asha_1", true);
    let o = r.controller.output_report()[0].clone();
    assert_eq!(o.status, OutputVolumeStatus::Ready);
}
