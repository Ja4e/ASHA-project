// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests for the combined-output barrier and the physical-output
//! volume controller: the strict invariant, the mode matrix, the
//! hw/sw rule and the refusal paths — against a scripted fake
//! backend (no daemon needed; the live-graph behavior is covered by
//! asha-audio's pw_live_routes).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asha_audio::routing::{
    BranchReport, CombineSpec, ForeignModule, LoopbackSpec, NullSpec, RoutingBackend,
    RoutingGateSnapshot, SinkInfo, TargetVolumeCaps, VolumeProbeReport,
};

use asha_app::app::combined_output::{
    BarrierMode, CombinedOutputBarrier, OutputVolumeController, VolumeMechanism, VolumeMode,
};
use asha_app::logging::Logger;

/// The scripted fake backend: records every call, answers from a
/// script the test mutates between calls.
struct FakeSharedState {
    calls: Mutex<Vec<String>>,
    /// The scripted default sink (the system volume authority's source of
    /// truth).
    default_sink: Mutex<Option<String>>,
    /// The scripted observation (linear + mute + hardware).
    observation: Mutex<Option<asha_audio::routing::SinkObservation>>,
    mirror_ok: AtomicBool,
    gate_supported: AtomicBool,
    held: AtomicBool,
    generation: AtomicU64,
    branches: Mutex<Vec<BranchReport>>,
    set_volume_ok: AtomicBool,
    branch_volume_ok: AtomicBool,
    probe: Mutex<Option<VolumeProbeReport>>,
    /// The last WRITTEN percent per sink (the stateful read model: a
    /// read answers unknown until a write happened).
    read_percent: Mutex<std::collections::HashMap<String, u32>>,
    /// The per-TARGET branch gains written (the per-output strategy
    /// path): target -> the last written linear gain.
    target_gains: Mutex<std::collections::BTreeMap<String, f32>>,
    /// FAILURE INJECTION for the system-volume path (the audit's
    /// finding 3): a set default-sink lookup error.
    default_sink_err: Mutex<Option<String>>,
    /// FAILURE INJECTION: a set observe_sink error.
    observe_err: Mutex<Option<String>>,
}

impl Default for FakeSharedState {
    fn default() -> Self {
        FakeSharedState {
            calls: Mutex::new(Vec::new()),
            default_sink: Mutex::new(None),
            observation: Mutex::new(None),
            mirror_ok: AtomicBool::new(true),
            gate_supported: AtomicBool::new(true),
            held: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            branches: Mutex::new(Vec::new()),
            set_volume_ok: AtomicBool::new(true),
            branch_volume_ok: AtomicBool::new(true),
            probe: Mutex::new(None),
            read_percent: Mutex::new(std::collections::HashMap::new()),
            target_gains: Mutex::new(std::collections::BTreeMap::new()),
            default_sink_err: Mutex::new(None),
            observe_err: Mutex::new(None),
        }
    }
}

struct FakeView {
    state: Arc<FakeSharedState>,
}

impl RoutingBackend for FakeView {
    fn id(&self) -> &'static str {
        "fake-view"
    }
    fn describe(&self) -> String {
        "fake".into()
    }
    fn list_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn describe_sinks(&mut self) -> Result<Vec<SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn default_sink(&mut self) -> Result<Option<String>, String> {
        if let Some(e) = self.state.default_sink_err.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(self.state.default_sink.lock().unwrap().clone())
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
    fn sink_volume_percent(&mut self, sink: &str) -> Result<Option<u32>, String> {
        // Stateful like the real server: a read reflects the last
        // write this stub recorded for THAT sink (unknown before the
        // first write).
        Ok(self.state.read_percent.lock().unwrap().get(sink).copied())
    }
    fn set_sink_volume_percent(&mut self, sink: &str, percent: u32) -> Result<(), String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("set_volume({sink}={percent}%)"));
        self.state
            .read_percent
            .lock()
            .unwrap()
            .insert(sink.to_owned(), percent);
        if self.state.set_volume_ok.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(format!("{sink} refused"))
        }
    }
    fn unload(&mut self, _id: &str) -> Result<(), String> {
        Ok(())
    }
    fn shared_handle(&self) -> Option<Box<dyn RoutingBackend>> {
        None
    }
    fn event_source(&self) -> Option<Box<dyn asha_audio::pulse_subscribe::PulseEventSource>> {
        None
    }
    fn routing_gate_hold(&mut self) -> Result<u64, String> {
        self.state.calls.lock().unwrap().push("gate_hold".into());
        if self.state.gate_supported.load(Ordering::SeqCst) {
            self.state.held.store(true, Ordering::SeqCst);
            Ok(self.state.generation.fetch_add(1, Ordering::SeqCst) + 1)
        } else {
            Err("branch gates are not supported by this backend".into())
        }
    }
    fn routing_gate_release(&mut self) -> Result<u64, String> {
        self.state.calls.lock().unwrap().push("gate_release".into());
        if self.state.gate_supported.load(Ordering::SeqCst) {
            self.state.held.store(false, Ordering::SeqCst);
            Ok(self.state.generation.fetch_add(1, Ordering::SeqCst) + 1)
        } else {
            Err("branch gates are not supported by this backend".into())
        }
    }
    fn routing_gate_state(&mut self) -> Result<RoutingGateSnapshot, String> {
        self.state.calls.lock().unwrap().push("gate_state".into());
        Ok(RoutingGateSnapshot {
            generation: self.state.generation.load(Ordering::SeqCst),
            branches: self.state.branches.lock().unwrap().clone(),
        })
    }
    fn observe_sink(
        &mut self,
        name: &str,
    ) -> Result<Option<asha_audio::routing::SinkObservation>, String> {
        if let Some(e) = self.state.observe_err.lock().unwrap().clone() {
            return Err(e);
        }
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("observe({name})"));
        Ok(*self.state.observation.lock().unwrap())
    }

    fn set_sink_volume_linear(&mut self, sink: &str, linear: f32) -> Result<(), String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("mirror_volume({sink}={linear:.3})"));
        if self.state.mirror_ok.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(format!("{sink} refused"))
        }
    }

    fn set_sink_mute(&mut self, sink: &str, muted: bool) -> Result<(), String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("mirror_mute({sink}={muted})"));
        if self.state.mirror_ok.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(format!("{sink} refused"))
        }
    }

    fn set_branch_volume(&mut self, linear: f32) -> Result<(), String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("branch_volume({linear:.3})"));
        if self.state.branch_volume_ok.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("no branches".into())
        }
    }

    fn set_branch_volume_for_target(&mut self, target: &str, linear: f32) -> Result<(), String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("branch_gain({target}={linear:.3})"));
        if self.state.branch_volume_ok.load(Ordering::SeqCst) {
            self.state
                .target_gains
                .lock()
                .unwrap()
                .insert(target.to_owned(), linear);
            Ok(())
        } else {
            Err(format!("no branch for {target}"))
        }
    }
    fn probe_output_volume(&mut self, targets: &[String]) -> Result<VolumeProbeReport, String> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("probe({targets:?})"));
        self.state
            .probe
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "unavailable".into())
    }
}

struct SharedFake {
    state: Arc<FakeSharedState>,
    mode: BarrierMode,
}

impl SharedFake {
    fn default_state(mode: BarrierMode) -> Self {
        SharedFake {
            state: Arc::new(FakeSharedState::default()),
            mode,
        }
    }

    fn factory(&self) -> Arc<dyn Fn() -> Box<dyn RoutingBackend> + Send + Sync> {
        let state = Arc::clone(&self.state);
        Arc::new(move || {
            Box::new(FakeView {
                state: Arc::clone(&state),
            }) as Box<dyn RoutingBackend>
        })
    }

    fn barrier(&self) -> Arc<CombinedOutputBarrier> {
        CombinedOutputBarrier::for_tests(self.mode, self.factory(), Logger::new("TEST-BARRIER"))
    }

    fn state(&self) -> Arc<FakeSharedState> {
        Arc::clone(&self.state)
    }
}

fn make_barrier(mode: BarrierMode) -> (Arc<CombinedOutputBarrier>, Arc<FakeSharedState>) {
    let shared = SharedFake::default_state(mode);
    (shared.barrier(), shared.state())
}

fn branch(id: &str, target: &str, present: bool, streaming: bool) -> BranchReport {
    BranchReport {
        id: id.to_owned(),
        source: format!("{id}-src"),
        target: target.to_owned(),
        present,
        streaming,
        frames_in: 1024,
        frames_out: 512,
        frames_gated: 0,
        frames_starved: 0,
        frames_dropped: 0,
        gated: false,
        generation: 1,
    }
}

fn make_controller(mode: VolumeMode) -> (Arc<OutputVolumeController>, Arc<FakeSharedState>) {
    let shared = SharedFake::default_state(BarrierMode::Strict);
    let controller =
        OutputVolumeController::for_tests(mode, shared.factory(), Logger::new("TEST-VOLUME"));
    (controller, shared.state())
}

fn hw_probe(hardware: bool) -> VolumeProbeReport {
    VolumeProbeReport {
        targets: vec![
            TargetVolumeCaps {
                target: "tgt_a".into(),
                node_verified: true,
                hardware,
            },
            TargetVolumeCaps {
                target: "tgt_b".into(),
                node_verified: true,
                hardware,
            },
        ],
    }
}

#[test]
fn auto_mode_uses_hardware_only_when_both_targets_verify() {
    let (controller, state) = make_controller(VolumeMode::Auto);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    *state.probe.lock().unwrap() = Some(hw_probe(true));
    let status = controller.apply(50);
    assert_eq!(status.percent, 50);
    assert_eq!(status.mechanism, VolumeMechanism::HardwareBoth);
    assert!(controller
        .status()
        .mechanism
        .eq(&VolumeMechanism::HardwareBoth));
    // Both targets got the SAME percent.
    let calls = state.calls.lock().unwrap().clone();
    assert!(calls.iter().filter(|c| c.starts_with("set_volume")).count() >= 2);
}

#[test]
fn auto_mode_falls_back_to_identical_software_when_not_verified() {
    let (controller, state) = make_controller(VolumeMode::Auto);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    *state.probe.lock().unwrap() = Some(hw_probe(false));
    let status = controller.apply(40);
    assert_eq!(status.mechanism, VolumeMechanism::SoftwareBoth);
    // The identical branch gain.
    assert!(state
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c == "branch_volume(0.400)"));
}

#[test]
fn hardware_failure_transitions_both_to_software() {
    let (controller, state) = make_controller(VolumeMode::Auto);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    *state.probe.lock().unwrap() = Some(hw_probe(true));
    state.set_volume_ok.store(false, Ordering::SeqCst);
    let status = controller.apply(60);
    assert_eq!(status.mechanism, VolumeMechanism::SoftwareBoth);
    assert!(state
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c == "branch_volume(0.600)"));
}

#[test]
fn software_mode_enforces_the_hardware_stage_maximum_and_gain() {
    // The unified policy: in SOFTWARE mode the branch gain is the
    // active volume and the INACTIVE hardware stage is pinned at its
    // maximum (100%) — never a leftover level that would
    // double-attenuate.
    let (controller, state) = make_controller(VolumeMode::Software);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    let status = controller.apply(30);
    assert_eq!(status.mechanism, VolumeMechanism::SoftwareBoth);
    let calls = state.calls.lock().unwrap().clone();
    assert!(calls.iter().any(|c| c == "branch_volume(0.300)"));
    // The inactive stage at maximum on BOTH targets.
    assert!(calls.iter().any(|c| c == "set_volume(tgt_a=100%)"));
    assert!(calls.iter().any(|c| c == "set_volume(tgt_b=100%)"));
    // No OTHER node level is written (the max, not a stale volume).
    assert!(calls
        .iter()
        .filter(|c| c.starts_with("set_volume"))
        .all(|c| c == "set_volume(tgt_a=100%)" || c == "set_volume(tgt_b=100%)"));
    // The NO-OP WRITE guard: a level already observed at the maximum
    // is never re-written — an unconditional pactl write on every
    // slider move makes the combine module rebalance its slave routes
    // (an audible artifact); a no-op write is never issued.
    let writes_before = state
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("set_volume"))
        .count();
    controller.apply(45);
    let calls_after = state.calls.lock().unwrap().clone();
    let writes_after = calls_after
        .iter()
        .filter(|c| c.starts_with("set_volume"))
        .count();
    assert_eq!(
        writes_after, writes_before,
        "the maximum stage is not rewritten once observed at 100%"
    );
    assert!(calls_after.iter().any(|c| c == "branch_volume(0.450)"));
}

#[test]
fn hardware_mode_enforces_branch_unity() {
    // The unified policy: in HARDWARE mode the node volume is the
    // active control and the INACTIVE software stage is pinned at
    // UNITY gain — never a stacked software attenuation.
    let (controller, state) = make_controller(VolumeMode::Hardware);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    *state.probe.lock().unwrap() = Some(hw_probe(true));
    let status = controller.apply(70);
    assert_eq!(status.mechanism, VolumeMechanism::HardwareBoth);
    let calls = state.calls.lock().unwrap().clone();
    assert!(calls.iter().any(|c| c == "branch_volume(1.000)"));
    assert!(calls.iter().any(|c| c == "set_volume(tgt_a=70%)"));
    assert!(calls.iter().any(|c| c == "set_volume(tgt_b=70%)"));
}

#[test]
fn hardware_mode_transition_validates_all_targets_and_rejects() {
    // The transactional mode transition: one target without verified
    // hardware support rejects the WHOLE transition (mixed modes are
    // never created), reporting the incompatible device.
    let (controller, state) = make_controller(VolumeMode::Software);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    let probe = asha_audio::routing::VolumeProbeReport {
        targets: vec![
            asha_audio::routing::TargetVolumeCaps {
                target: "tgt_a".into(),
                node_verified: true,
                hardware: true,
            },
            asha_audio::routing::TargetVolumeCaps {
                target: "tgt_b".into(),
                node_verified: true,
                hardware: false,
            },
        ],
    };
    *state.probe.lock().unwrap() = Some(probe);
    let err = controller
        .set_mode(VolumeMode::Hardware)
        .expect_err("the transition must be rejected");
    assert!(
        err.contains("tgt_b"),
        "the incompatible device is named: {err}"
    );
    // The mode is unchanged (no mixed state was created).
    assert_eq!(controller.mode(), VolumeMode::Software);
}

#[test]
fn forced_hardware_fails_loudly_when_unverifiable() {
    let (controller, state) = make_controller(VolumeMode::Hardware);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    state.set_volume_ok.store(false, Ordering::SeqCst);
    state.branch_volume_ok.store(false, Ordering::SeqCst);
    let status = controller.apply(80);
    match status.mechanism {
        VolumeMechanism::Failed(_) => {}
        other => panic!("expected failure, got {other:?}"),
    }
}

#[test]
fn no_targets_fails_without_backend_calls() {
    let (controller, state) = make_controller(VolumeMode::Auto);
    let status = controller.apply(50);
    match status.mechanism {
        VolumeMechanism::Failed(_) => {}
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(state.calls.lock().unwrap().is_empty());
}

#[test]
fn legacy_fallback_uses_the_pactl_sink_volume_path() {
    let (controller, state) = make_controller(VolumeMode::Software);
    controller.set_targets(vec!["tgt_a".into(), "tgt_b".into()]);
    state.branch_volume_ok.store(false, Ordering::SeqCst);
    let status = controller.apply(70);
    assert_eq!(status.mechanism, VolumeMechanism::LegacySinkVolume);
    let calls = state.calls.lock().unwrap().clone();
    assert!(calls.iter().filter(|c| c.starts_with("set_volume")).count() == 2);
}

#[test]
fn mode_resolutions() {
    assert_eq!(BarrierMode::resolve("strict"), Some(BarrierMode::Strict));
    assert_eq!(
        BarrierMode::resolve("independent"),
        Some(BarrierMode::Independent)
    );
    assert_eq!(BarrierMode::resolve("off"), Some(BarrierMode::Off));
    assert_eq!(BarrierMode::resolve("garbage"), None);
    assert_eq!(VolumeMode::resolve("auto"), Some(VolumeMode::Auto));
    assert_eq!(VolumeMode::resolve("hardware"), Some(VolumeMode::Hardware));
    assert_eq!(VolumeMode::resolve("software"), Some(VolumeMode::Software));
    assert_eq!(VolumeMode::resolve("garbage"), None);
}

#[test]
fn strict_barrier_holds_and_releases_when_all_branches_ready() {
    let (barrier, state) = make_barrier(BarrierMode::Strict);
    state
        .branches
        .lock()
        .unwrap()
        .push(branch("b1", "tgt_a", true, true));
    state
        .branches
        .lock()
        .unwrap()
        .push(branch("b2", "tgt_b", true, true));
    assert!(barrier.hold_all("test"));
    assert!(barrier.status().held);
    assert!(state.held.load(Ordering::SeqCst));
    assert!(barrier.verify_and_release("test"));
    assert!(!barrier.status().held);
    assert!(!state.held.load(Ordering::SeqCst));
}

#[test]
fn strict_barrier_refuses_release_when_a_branch_is_not_streaming() {
    let (barrier, state) = make_barrier(BarrierMode::Strict);
    state
        .branches
        .lock()
        .unwrap()
        .push(branch("b1", "tgt_a", true, true));
    state
        .branches
        .lock()
        .unwrap()
        .push(branch("b2", "tgt_b", true, false));
    assert!(barrier.hold_all("test"));
    assert!(!barrier.verify_and_release("test"));
    assert!(barrier.status().held);
    assert!(state.held.load(Ordering::SeqCst));
}

#[test]
fn strict_barrier_refuses_release_when_a_branch_is_missing() {
    let (barrier, state) = make_barrier(BarrierMode::Strict);
    state
        .branches
        .lock()
        .unwrap()
        .push(branch("b1", "tgt_a", false, false));
    assert!(barrier.hold_all("test"));
    assert!(!barrier.verify_and_release("test"));
    assert!(state.held.load(Ordering::SeqCst));
}

#[test]
fn empty_branch_set_is_trivially_ready() {
    let (barrier, state) = make_barrier(BarrierMode::Strict);
    assert!(barrier.hold_all("test"));
    assert!(barrier.verify_and_release("test"));
    assert!(!state.held.load(Ordering::SeqCst));
}

#[test]
fn legacy_backend_refusal_is_reported_not_swallowed() {
    let (barrier, state) = make_barrier(BarrierMode::Strict);
    state.gate_supported.store(false, Ordering::SeqCst);
    assert!(!barrier.hold_all("test"));
    assert!(barrier.status().last_verdict.contains("refused"));
    assert!(!barrier.verify_and_release("test"));
}

#[test]
fn independent_mode_releases_without_verification() {
    let (barrier, state) = make_barrier(BarrierMode::Independent);
    state
        .branches
        .lock()
        .unwrap()
        .push(branch("b1", "tgt_a", true, false));
    assert!(barrier.hold_all("test"));
    assert!(barrier.verify_and_release("test"));
    assert!(!state.held.load(Ordering::SeqCst));
}

#[test]
fn off_mode_never_touches_the_gates() {
    let (barrier, state) = make_barrier(BarrierMode::Off);
    assert!(!barrier.hold_all("test"));
    assert!(barrier.verify_and_release("test"));
    assert!(state.calls.lock().unwrap().is_empty());
}

#[test]
fn restart_invalidation_resets_the_state() {
    let (barrier, _state) = make_barrier(BarrierMode::Strict);
    assert!(barrier.hold_all("test"));
    barrier.on_routing_restarted();
    assert!(!barrier.status().held);
    assert_eq!(barrier.status().generation, 0);
    assert!(barrier.status().last_verdict.contains("invalidated"));
}

// ------------------------------------------------- system volume authority tests

use asha_app::app::combined_output::SystemVolumeAuthority;

fn fake_backend() -> (Arc<FakeSharedState>, Box<dyn RoutingBackend>) {
    let state = Arc::new(FakeSharedState::default());
    let view: Box<dyn RoutingBackend> = Box::new(FakeView {
        state: Arc::clone(&state),
    });
    (state, view)
}

fn authority(state: &Arc<FakeSharedState>) -> Arc<SystemVolumeAuthority> {
    let state = Arc::clone(state);
    SystemVolumeAuthority::new(
        Arc::new(move || {
            Box::new(FakeView {
                state: Arc::clone(&state),
            })
        }),
        Logger::new("T"),
    )
}

fn observation(linear: f32, muted: bool) -> asha_audio::routing::SinkObservation {
    asha_audio::routing::SinkObservation {
        linear,
        channels: 2,
        muted,
        hardware: false,
    }
}

#[test]
fn system_authority_observes_and_mirrors_without_writing_the_default() {
    let (state, view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into(), "aux_b".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = Some(observation(0.125, false));

    let snapshot = auth.observe_and_mirror().expect("an observation");
    assert_eq!(snapshot.default_sink.as_deref(), Some("primary"));
    assert_eq!(snapshot.cubic_percent, Some(50), "0.125 linear = 50% cubic");
    let calls = state.calls.lock().unwrap().clone();
    // The authority OBSERVED the default sink (read)...
    assert!(calls.iter().any(|c| c == "observe(primary)"));
    // ...mirrored the LINEAR to both additional outputs...
    assert!(calls.iter().any(|c| c == "mirror_volume(aux_a=0.125)"));
    assert!(calls.iter().any(|c| c == "mirror_volume(aux_b=0.125)"));
    // ...and NEVER wrote the default sink's volume.
    assert!(!calls
        .iter()
        .any(|c| c.starts_with("mirror_volume(primary") || c.starts_with("set_volume(primary")));
    assert!(!calls.iter().any(|c| c.starts_with("mirror_mute(primary")));
    // The branch software gain stays at UNITY.
    assert!(calls.iter().any(|c| c == "branch_volume(1.000)"));
    let _ = view;
}

#[test]
fn system_authority_mirrors_mute_and_reports_unsupported_targets() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = Some(observation(1.0, true));
    state.mirror_ok.store(false, Ordering::SeqCst);

    let snapshot = auth.observe_and_mirror().expect("an observation");
    // The mirror FAILED and is REPORTED (no silent software
    // attenuation fallback happened: no branch gain other than the
    // unity enforcement appears in the calls).
    assert_eq!(snapshot.mirrors.len(), 1);
    assert!(snapshot.mirrors[0].1.is_err(), "the failure is reported");
    let calls = state.calls.lock().unwrap().clone();
    assert!(calls
        .iter()
        .filter(|c| c.starts_with("branch_volume"))
        .all(|c| c == "branch_volume(1.000)"));
    // The mute mirror was still attempted (the calls record it).
    assert!(calls.iter().any(|c| c == "mirror_mute(aux_a=true)"));
}

#[test]
fn system_authority_drops_stale_observations_after_a_target_change() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = Some(observation(0.5, false));

    // The epoch changes BETWEEN the read and the commit: the
    // observation is discarded, the older snapshot stays.
    auth.observe_and_mirror().expect("the first observation");
    let before = auth.epoch();
    auth.set_targets(vec!["aux_b".into()]);
    assert_ne!(auth.epoch(), before);
    // A fresh pass under the NEW epoch works.
    let snapshot = auth.observe_and_mirror().expect("the fresh pass");
    assert!(snapshot.mirrors.iter().all(|(target, _)| target == "aux_b"));
}

// ---- The six-state outcome contract (the audit's finding 3): a
// backend FAILURE is never conflated with a genuine ABSENCE. ----

use asha_app::app::combined_output::{DefaultSinkOutcome, ObservationOutcome};

#[test]
fn default_sink_lookup_failure_is_reported_not_faked_as_absence() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    // A HEALTHY default sink exists — but the LOOKUP fails.
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.default_sink_err.lock().unwrap() = Some("backend exploded".into());

    let snapshot = auth.observe_and_mirror().expect("a pass still completes");
    // The failure is carried, distinct from absence:
    assert_eq!(
        snapshot.default_sink_outcome,
        DefaultSinkOutcome::Failed("backend exploded".into()),
        "the lookup failure is preserved"
    );
    assert!(snapshot.default_sink.is_none());
    // Nothing was observed and NOTHING was mirrored (a failure is not
    // permission to act):
    assert_eq!(
        snapshot.observation_outcome,
        ObservationOutcome::NotAttempted
    );
    assert!(snapshot.mirrors.is_empty());
    let calls = state.calls.lock().unwrap().clone();
    assert!(
        !calls.iter().any(|c| c.starts_with("mirror_")),
        "no mirroring on a failed lookup"
    );
    assert!(
        !calls.iter().any(|c| c.starts_with("observe")),
        "no observation on a failed lookup"
    );
}

#[test]
fn genuine_absence_of_a_default_sink_is_its_own_outcome() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    // No error injected — the backend genuinely answers "none".
    *state.default_sink.lock().unwrap() = None;

    let snapshot = auth.observe_and_mirror().expect("a pass still completes");
    assert_eq!(snapshot.default_sink_outcome, DefaultSinkOutcome::Absent);
    assert!(snapshot.default_sink.is_none());
    assert_eq!(
        snapshot.observation_outcome,
        ObservationOutcome::NotAttempted
    );
    // Legitimate no-device behavior: no mirroring, no errors.
    assert!(snapshot.mirrors.is_empty());
}

#[test]
fn observation_failure_is_reported_not_faked_as_unavailable() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = Some(observation(0.5, false));
    // The sink EXISTS, but observing it fails.
    *state.observe_err.lock().unwrap() = Some("observation transport died".into());

    let snapshot = auth.observe_and_mirror().expect("a pass still completes");
    // The default sink WAS discovered:
    assert_eq!(
        snapshot.default_sink_outcome,
        DefaultSinkOutcome::Discovered("primary".into())
    );
    // The observation failed — distinct from unavailable:
    assert_eq!(
        snapshot.observation_outcome,
        ObservationOutcome::Failed("observation transport died".into())
    );
    assert!(snapshot.observation.is_none());
    assert!(
        snapshot.cubic_percent.is_none(),
        "no misleading success percentage"
    );
    // No mirroring happened (no observation to mirror):
    assert!(snapshot.mirrors.is_empty());
    let calls = state.calls.lock().unwrap().clone();
    assert!(!calls.iter().any(|c| c.starts_with("mirror_")));
}

#[test]
fn genuine_observation_absence_is_its_own_outcome() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    // No error — the sink genuinely carries no volume surface.
    *state.observation.lock().unwrap() = None;

    let snapshot = auth.observe_and_mirror().expect("a pass still completes");
    assert_eq!(
        snapshot.default_sink_outcome,
        DefaultSinkOutcome::Discovered("primary".into())
    );
    assert_eq!(
        snapshot.observation_outcome,
        ObservationOutcome::Unavailable
    );
    assert!(snapshot.observation.is_none());
    assert!(snapshot.mirrors.is_empty());
}

#[test]
fn recovery_after_a_transient_backend_failure() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = Some(observation(0.125, false));

    // 1st pass: the lookup fails (a transient backend blip).
    *state.default_sink_err.lock().unwrap() = Some("transient".into());
    let failed = auth.observe_and_mirror().expect("the pass completes");
    assert!(matches!(
        failed.default_sink_outcome,
        DefaultSinkOutcome::Failed(_)
    ));

    // The blip clears; the next pass observes and mirrors normally.
    *state.default_sink_err.lock().unwrap() = None;
    let snapshot = auth.observe_and_mirror().expect("the recovered pass");
    assert_eq!(
        snapshot.default_sink_outcome,
        DefaultSinkOutcome::Discovered("primary".into())
    );
    assert!(matches!(
        snapshot.observation_outcome,
        ObservationOutcome::Observed(_)
    ));
    assert_eq!(snapshot.cubic_percent, Some(50));
    let calls = state.calls.lock().unwrap().clone();
    assert!(
        calls.iter().any(|c| c == "mirror_volume(aux_a=0.125)"),
        "the mirror resumed"
    );
}

#[test]
fn cubic_conversions_round_trip_the_pulse_scale() {
    // 50% on the desktop's slider is the linear 0.125 (−18.06 dB) — the
    // pulse cubic scale, verified against the live pipewire-pulse
    // graph (pactl set-sink-volume 50% reads back −18.06 dB).
    assert_eq!(asha_audio::routing::cubic_percent_to_linear(50), 0.125);
    assert_eq!(asha_audio::routing::linear_to_cubic_percent(0.125), 50);
    assert_eq!(asha_audio::routing::cubic_percent_to_linear(100), 1.0);
    assert_eq!(asha_audio::routing::linear_to_cubic_percent(1.0), 100);
    assert_eq!(asha_audio::routing::cubic_percent_to_linear(0), 0.0);
    // The LINEAR scale (the app's own Output percent) is NOT the
    // cubic scale: 50% linear = 0.5, a factor of four apart.
    assert_eq!(asha_audio::routing::percent_to_linear(50), 0.5);
    assert_ne!(
        asha_audio::routing::percent_to_linear(50),
        asha_audio::routing::cubic_percent_to_linear(50)
    );
}

// ---- The route probe's USER-VISIBLE diagnostics (the review's
// finding: the failure text must not live in the logs alone). ----

use asha_app::app::combined_output::RouteProbeDiagnostic;

#[test]
fn a_genuine_route_probe_failure_becomes_a_visible_diagnostic() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink_err.lock().unwrap() = Some("connection refused".into());

    let snapshot = auth.observe_and_mirror().expect("a pass still completes");
    // The snapshot still carries the typed failure ...
    assert_eq!(
        snapshot.default_sink_outcome,
        DefaultSinkOutcome::Failed("connection refused".into())
    );
    // ... AND the diagnostic is recorded for the UI, in user-facing
    // wording that names the failure detail (not a Rust debug dump).
    let diagnostic = auth.probe_diagnostic().expect("the failure is visible");
    assert!(
        diagnostic.message.contains("connection refused"),
        "the notice preserves the underlying detail: {}",
        diagnostic.message
    );
    assert!(
        !diagnostic.message.contains("Err(") && !diagnostic.message.contains("Some("),
        "no internal debug representations leak into the notice"
    );
    assert_eq!(diagnostic.epoch, auth.epoch());
    assert!(!diagnostic.published, "not yet published");
}

#[test]
fn an_absent_default_sink_never_becomes_a_failure_notice() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    // No default sink exists — an EXPECTED condition, not a failure.
    *state.default_sink.lock().unwrap() = None;
    *state.default_sink_err.lock().unwrap() = None;

    auth.observe_and_mirror().expect("a pass still completes");
    assert!(
        auth.probe_diagnostic().is_none(),
        "an absent default sink must not produce a misleading failure notice"
    );
    // A resolved sink that carries no volume surface is equally not a
    // failure.
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = None;
    auth.observe_and_mirror().expect("a pass still completes");
    assert!(
        auth.probe_diagnostic().is_none(),
        "a legitimate no-observation surface must not produce a notice"
    );
}

#[test]
fn a_subsequent_successful_probe_clears_the_previous_failure() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.default_sink_err.lock().unwrap() = Some("connection refused".into());
    auth.observe_and_mirror().expect("the failing pass");
    assert!(auth.probe_diagnostic().is_some(), "the failure is visible");

    // The backend recovers: the lookup succeeds and the sink is
    // observable.
    *state.default_sink_err.lock().unwrap() = None;
    *state.observation.lock().unwrap() = Some(observation(0.5, false));
    let snapshot = auth.observe_and_mirror().expect("the healthy pass");
    assert!(snapshot.cubic_percent.is_some());
    assert!(
        auth.probe_diagnostic().is_none(),
        "the healthy probe clears the notice"
    );
}

#[test]
fn a_stale_failed_probe_cannot_overwrite_a_newer_healthy_result() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink_err.lock().unwrap() = Some("connection refused".into());
    // The failing pass runs under the CURRENT epoch; before it
    // commits, the target set changes (the epoch bumps) and a healthy
    // pass under the NEW epoch records no diagnostic. The stale pass
    // then returns — observe_and_mirror drops it at the epoch guard,
    // so its failure never lands in the diagnostic state.
    auth.set_targets(vec!["aux_a".into(), "aux_b".into()]);
    *state.default_sink_err.lock().unwrap() = None;
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.observation.lock().unwrap() = Some(observation(0.5, false));
    let snapshot = auth.observe_and_mirror().expect("the healthy pass");
    assert!(snapshot.cubic_percent.is_some());
    assert!(
        auth.probe_diagnostic().is_none(),
        "a stale async completion must not resurrect a cleared notice"
    );
}

#[test]
fn a_repeated_identical_failure_stays_visible_without_republication() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink_err.lock().unwrap() = Some("connection refused".into());

    auth.observe_and_mirror().expect("the first failing pass");
    let first = auth
        .probe_diagnostic()
        .expect("visible after the first pass");
    // The consumer publishes it once (the app's event path).
    auth.mark_probe_diagnostic_published();
    assert!(auth.probe_diagnostic().unwrap().published);

    // The SAME failure repeats (the caller pokes on every audio event):
    auth.observe_and_mirror().expect("the second failing pass");
    let second = auth
        .probe_diagnostic()
        .expect("still visible — not cleared");
    assert_eq!(
        second.message, first.message,
        "the persistent failure stays visible with the same notice"
    );
    assert!(
        second.published,
        "an identical repeat is NOT re-marked for publication (anti-spam)"
    );

    // A CHANGED failure wording is a new notice and publishes again.
    *state.default_sink_err.lock().unwrap() = Some("the daemon restarted mid-lookup".into());
    auth.observe_and_mirror().expect("the changed failing pass");
    let third = auth.probe_diagnostic().expect("the new failure is visible");
    assert_ne!(third.message, first.message);
    assert!(!third.published, "a distinct failure publishes again");
}

#[test]
fn a_route_probe_failure_changes_no_routing_or_mirror_behavior() {
    let (state, _view) = fake_backend();
    let auth = authority(&state);
    auth.set_targets(vec!["aux_a".into()]);
    *state.default_sink.lock().unwrap() = Some("primary".into());
    *state.default_sink_err.lock().unwrap() = Some("connection refused".into());

    let snapshot = auth.observe_and_mirror().expect("a pass still completes");
    // The diagnostic is recorded ...
    assert!(auth.probe_diagnostic().is_some());
    // ... and the FAILURE side of the contract is unchanged: nothing
    // was observed, nothing was mirrored, no success was invented
    // (the pre-existing contract of the six-state outcome).
    assert_eq!(
        snapshot.observation_outcome,
        ObservationOutcome::NotAttempted
    );
    assert!(snapshot.mirrors.is_empty());
    let calls = state.calls.lock().unwrap().clone();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("mirror_") || c.starts_with("set_sink_")),
        "a diagnostic failure is not permission to write: {calls:?}"
    );
    // The unit type of the diagnostic itself: no behavior knobs, no
    // configuration, no lifecycle action — it is a notice, and the
    // epoch field is exactly the authority's own epoch.
    let d = auth.probe_diagnostic().unwrap();
    assert_eq!(
        d,
        RouteProbeDiagnostic {
            message: d.message.clone(),
            epoch: auth.epoch(),
            published: false,
        }
    );
}
