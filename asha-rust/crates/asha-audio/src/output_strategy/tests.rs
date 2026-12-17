// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests extracted from `output_strategy.rs`.

use super::*;

/// A scripted backend: records every write, answers per sink.
struct FakeBackend {
    gains: BTreeMap<String, Result<f32, String>>, // target -> expected gain or refusal
    writes: std::sync::Mutex<Vec<(&'static str, String, f32)>>,
}

impl FakeBackend {
    fn new() -> Self {
        FakeBackend {
            gains: BTreeMap::new(),
            writes: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn on_gain(&mut self, sink: &str, result: Result<f32, String>) {
        self.gains.insert(sink.to_owned(), result);
    }

    fn wrote(&self) -> Vec<(String, f32)> {
        self.writes
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s, g)| (s.clone(), *g))
            .collect()
    }
}

impl RoutingBackend for FakeBackend {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn describe(&self) -> String {
        "fake".into()
    }
    fn list_sinks(&mut self) -> Result<Vec<crate::routing::SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn describe_sinks(&mut self) -> Result<Vec<crate::routing::SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn default_sink(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn list_modules(&mut self) -> Result<Vec<crate::routing::ForeignModule>, String> {
        Ok(Vec::new())
    }
    fn create_null(&mut self, _spec: &crate::routing::NullSpec) -> Result<String, String> {
        Err("unused".into())
    }
    fn create_loopback(&mut self, _spec: &crate::routing::LoopbackSpec) -> Result<String, String> {
        Err("unused".into())
    }
    fn create_combined(&mut self, _spec: &crate::routing::CombineSpec) -> Result<String, String> {
        Err("unused".into())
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
    fn set_branch_volume_for_target(&mut self, target: &str, linear: f32) -> Result<(), String> {
        self.writes
            .lock()
            .unwrap()
            .push(("gain", target.to_owned(), linear));
        match self.gains.get(target) {
            Some(Ok(expected)) if (*expected - linear).abs() < 1e-6 => Ok(()),
            Some(Ok(_)) => Ok(()), // accept any write the test armed
            Some(Err(e)) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

fn output(sink: &str, category: OutputCategory) -> OutputId {
    OutputId {
        sink: sink.into(),
        category,
    }
}

/// THE MIXED-TOPOLOGY PROOF: ASHA (hardware) + Classic
/// (software, AVRCP unavailable) + LE Audio (hardware): ONE
/// logical request produces per-output strategies — hardware
/// outputs hold branch UNITY and dispatch their own raw values;
/// the software output carries the logical gain.
#[test]
fn mixed_topology_gets_per_output_strategies() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    engine.register(
        output("classic_a2dp", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Unsupported,
    );
    engine.register(
        output("le_ears", OutputCategory::LeAudio),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (actions, report) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |sink| match sink {
            "asha_1" => Some((-128, 0, 1)), // ASHA byte
            "le_ears" => Some((0, 255, 1)), // VCS
            _ => None,
        },
        |_| 1,
    );
    // ASHA dispatches ITS byte (-64); LE Audio dispatches ITS
    // raw (128); Classic dispatches NOTHING.
    let hw: Vec<(&str, i32)> = actions
        .iter()
        .filter_map(|a| a.hardware_raw.map(|r| (a.output.sink.as_str(), r)))
        .collect();
    assert_eq!(hw, vec![("asha_1", -64), ("le_ears", 128)]);
    // The branch gains: unity for BOTH hardware outputs, the
    // logical gain for the software output — never one blanket.
    assert_eq!(
        backend.wrote(),
        vec![
            ("asha_1".to_owned(), 1.0),
            ("classic_a2dp".to_owned(), 0.5),
            ("le_ears".to_owned(), 1.0),
        ]
    );
    // The report distinguishes every output's mechanism.
    assert!(
        report.all_verified()
            || report
                .outputs
                .iter()
                .any(|o| o.status == OutputVolumeStatus::PendingHardware)
    );
    let classic = report
        .outputs
        .iter()
        .find(|o| o.output.sink == "classic_a2dp")
        .unwrap();
    assert_eq!(classic.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(classic.status, OutputVolumeStatus::Unsupported);
    assert_eq!(classic.requested_gain, 0.5);
    // And the hardware outputs' states are pending until the
    // caller confirms.
    let asha = report
        .outputs
        .iter()
        .find(|o| o.output.sink == "asha_1")
        .unwrap();
    assert_eq!(asha.status, OutputVolumeStatus::PendingHardware);
    assert_eq!(asha.requested_raw, Some(-64));
    assert_eq!(asha.confirmed_raw, None);
    assert_eq!(asha.requested_gain, 1.0);
}

/// HARDWARE CONFIRMATION: the caller reports the backend result;
/// only then is the output Ready. A failure marks ONLY that
/// output; the branch gain stays at unity (no stacked software
/// attenuation behind a leftover hardware level).
#[test]
fn hardware_confirmation_is_per_output() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    engine.register(
        output("asha_2", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (actions, report) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.75,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    assert_eq!(actions.len(), 2);
    assert!(!report.all_verified(), "pending hardware is not verified");
    // A confirms; B fails — each quoting its own operation.
    let op_a = actions[0].op.clone().expect("op for asha_1");
    let op_b = actions[1].op.clone().expect("op for asha_2");
    assert_ne!(op_a.op_seq, op_b.op_seq, "per-output operation IDs differ");
    engine.confirm_hardware(&op_a, &HardwareWriteResult::Confirmed);
    engine.confirm_hardware(
        &op_b,
        &HardwareWriteResult::Failed("protocol write failed".into()),
    );
    let states = engine.outputs();
    let a = states.iter().find(|s| s.output.sink == "asha_1").unwrap();
    let b = states.iter().find(|s| s.output.sink == "asha_2").unwrap();
    assert_eq!(a.status, OutputVolumeStatus::Ready);
    assert_eq!(a.confirmed_raw, Some(-32));
    assert_eq!(b.status, OutputVolumeStatus::FailedHardware);
    // B's branch gain is STILL unity (the write list shows no
    // second software write for asha_2).
    assert!(
        !backend
            .wrote()
            .iter()
            .any(|(s, g)| s == "asha_2" && (*g - 0.75).abs() < 1e-6),
        "a failed hardware write must not silently become software gain"
    );
}

/// A STALE hardware confirmation (a superseded round) is
/// REJECTED: request A's completion after request B was
/// dispatched must not touch B's pending state (P0.2).
#[test]
fn stale_hardware_confirmation_is_dropped() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (first, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op_a = first[0].op.clone().expect("op A");
    // A new request supersedes before A's completion lands.
    let (second, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.75,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op_b = second[0].op.clone().expect("op B");
    assert!(op_b.op_seq > op_a.op_seq);
    // THE LATE COMPLETION FOR A: rejected with zero side effects —
    // B stays pending, nothing is confirmed.
    let state = engine.confirm_hardware(&op_a, &HardwareWriteResult::Confirmed);
    assert!(
        state.is_none(),
        "request A's late completion must be rejected"
    );
    let s = engine.outputs()[0].clone();
    assert_eq!(
        s.status,
        OutputVolumeStatus::PendingHardware,
        "B remains pending"
    );
    assert_eq!(s.requested_raw, Some(-32));
    assert_eq!(s.confirmed_raw, None);
    // B completes successfully.
    let state = engine.confirm_hardware(&op_b, &HardwareWriteResult::Confirmed);
    assert!(state.is_some());
    assert_eq!(engine.outputs()[0].confirmed_raw, Some(-32));
}

/// THE ABA SEQUENCE: A -> B -> A (the same logical position
/// again). The third round is a FRESH operation (a new seq), and
/// the FIRST round's still-outstanding completion is rejected
/// against it — the same raw value does not make an old
/// completion current.
#[test]
fn aba_sequence_rejects_the_first_rounds_completion() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (a, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op_a = a[0].op.clone().unwrap();
    let _ = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.75,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let (a3, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5, // back to A's position
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op_a3 = a3[0].op.clone().unwrap();
    assert_eq!(
        op_a.requested_raw, op_a3.requested_raw,
        "same raw, different op"
    );
    assert!(op_a3.op_seq > op_a.op_seq);
    // A's late completion (same raw as the current pending!):
    // rejected — the OP SEQ differs.
    assert!(engine
        .confirm_hardware(&op_a, &HardwareWriteResult::Confirmed)
        .is_none());
    assert_eq!(
        engine.outputs()[0].status,
        OutputVolumeStatus::PendingHardware
    );
    // The current one completes.
    assert!(engine
        .confirm_hardware(&op_a3, &HardwareWriteResult::Confirmed)
        .is_some());
    assert_eq!(engine.outputs()[0].confirmed_raw, Some(-64));
}

/// A GENERATION MISMATCH: the device disconnected and
/// reconnected between dispatch and completion — the completion
/// carries the OLD generation and is rejected even though the op
/// seq would otherwise match a pending view.
#[test]
fn generation_mismatch_is_rejected() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (a, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1, // generation 1 at dispatch
    );
    let op = a[0].op.clone().unwrap();
    assert_eq!(op.connection_generation, 1);
    // The device reconnects: generation 2. A dispatch under the
    // new generation takes a FRESH op; the old generation's
    // completion is stale by construction.
    let (b, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 2, // generation 2 now
    );
    let op_b = b[0].op.clone().unwrap();
    assert_eq!(op_b.connection_generation, 2);
    assert!(op_b.op_seq > op.op_seq);
    assert!(engine
        .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
        .is_none());
    assert!(engine
        .confirm_hardware(&op_b, &HardwareWriteResult::Confirmed)
        .is_some());
}

/// A WRONG-PROTOCOL completion (the dispatch went through the
/// ASHA GATT path; the completion claims the AVRCP path) is
/// rejected: the operation identity includes the protocol.
#[test]
fn wrong_protocol_completion_is_rejected() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (a, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op = a[0].op.clone().unwrap();
    assert_eq!(op.protocol, "asha-gatt");
    let wrong = HardwareOpId {
        protocol: "avrcp".to_owned(),
        ..op.clone()
    };
    assert!(engine
        .confirm_hardware(&wrong, &HardwareWriteResult::Confirmed)
        .is_none());
    assert_eq!(
        engine.outputs()[0].status,
        OutputVolumeStatus::PendingHardware
    );
    assert!(engine
        .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
        .is_some());
}

/// INVALIDATION (disconnect/removal/capability change): the
/// pending op is cleared; a late completion — even the EXACT
/// operation — finds nothing to match and is rejected.
#[test]
fn invalidated_operation_rejects_its_own_completion() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (a, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op = a[0].op.clone().unwrap();
    engine.invalidate_output("asha_1");
    assert!(engine.pending_operation("asha_1").is_none());
    assert!(
        engine
            .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
            .is_none(),
        "even the exact op is rejected after invalidation"
    );
    assert_eq!(engine.outputs()[0].status, OutputVolumeStatus::Degraded);
}

/// UNREGISTERED-AND-REREGISTERED: the state is fresh; the OLD
/// connection's completion must not land on the new
/// registration.
#[test]
fn removal_then_reregistration_rejects_old_completions() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (a, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op = a[0].op.clone().unwrap();
    engine.unregister("asha_1");
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    // Fresh registration has no pending op — the old completion
    // is stale by construction.
    assert!(engine.pending_operation("asha_1").is_none());
    assert!(engine
        .confirm_hardware(&op, &HardwareWriteResult::Confirmed)
        .is_none());
}

/// SYSTEM MODE (P1.1): ZERO hardware dispatches and ZERO branch
/// writes; the per-output states still report (diagnostics stay
/// truthful); pending hardware operations are invalidated.
#[test]
fn system_mode_writes_nothing() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    engine.register(
        output("classic_a2dp", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    // Seed a pending hardware op from an earlier hardware round.
    let _ = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    assert!(engine.pending_operation("asha_1").is_some());
    let wrote_before = backend.wrote().len();
    let (actions, report) = engine.apply(
        &mut backend,
        StrategyMode::System,
        0.7,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    assert!(
        actions.is_empty(),
        "System mode dispatches no hardware writes"
    );
    assert_eq!(
        backend.wrote().len(),
        wrote_before,
        "System mode writes no branch gains"
    );
    assert!(
        engine.pending_operation("asha_1").is_none(),
        "the mode change invalidated the pending op"
    );
    assert_eq!(report.outputs.len(), 2, "the diagnostic view still reports");
    assert!(report
        .outputs
        .iter()
        .all(|o| (o.requested_logical - 0.7).abs() < 1e-6));
}

/// SOFTWARE MODE: every output gets the gain, no hardware writes
/// at all — even hardware-usable ones (the mode's contract).
#[test]
fn software_mode_is_gain_everywhere() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    engine.register(
        output("classic_a2dp", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Unsupported,
    );
    let mut backend = FakeBackend::new();
    let (actions, report) =
        engine.apply(&mut backend, StrategyMode::Software, 0.4, |_| None, |_| 1);
    assert!(
        actions.is_empty(),
        "software mode dispatches no hardware writes"
    );
    assert!(report.all_verified());
    assert!(report
        .outputs
        .iter()
        .all(|o| o.mechanism == OutputMechanism::SoftwareGain));
    assert!(backend.wrote().iter().all(|(_, g)| (*g - 0.4).abs() < 1e-6));
}

/// UNKNOWN capability: the SAFE software strategy serves the
/// output; the state says Degraded (honestly, not Unsupported).
#[test]
fn unknown_capability_gets_safe_software() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("mystery", OutputCategory::Unknown),
        HardwareVolumeUsability::Unknown,
    );
    let mut backend = FakeBackend::new();
    let (actions, report) =
        engine.apply(&mut backend, StrategyMode::Hardware, 0.6, |_| None, |_| 1);
    assert!(
        actions.is_empty(),
        "no blind hardware write on an unknown output"
    );
    let o = &report.outputs[0];
    assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(o.status, OutputVolumeStatus::Degraded);
    assert_eq!(o.requested_gain, 0.6);
    // All-verified still holds: Degraded-with-software is a
    // served output (the strategy worked), not a failure.
    assert!(report.all_verified());
}

/// A MISSING scale on a "usable" output: capability error — the
/// output falls back to software for the round and the state
/// says Degraded (never a fabricated hardware dispatch).
#[test]
fn usable_output_without_scale_degrades_to_software() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("ghost", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (actions, report) =
        engine.apply(&mut backend, StrategyMode::Hardware, 0.5, |_| None, |_| 1);
    assert!(actions.is_empty());
    let o = &report.outputs[0];
    assert_eq!(o.mechanism, OutputMechanism::SoftwareGain);
    assert_eq!(o.status, OutputVolumeStatus::Degraded);
}

/// A SOFTWARE WRITE FAILURE: the output's state says
/// FailedSoftware; the OTHER outputs are untouched; the report's
/// all_verified is false.
#[test]
fn software_write_failure_is_isolated() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("a", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Unsupported,
    );
    engine.register(
        output("b", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Unsupported,
    );
    let mut backend = FakeBackend::new();
    backend.on_gain("a", Err("no branch".into()));
    let (_, report) = engine.apply(&mut backend, StrategyMode::Software, 0.5, |_| None, |_| 1);
    assert!(!report.all_verified());
    assert_eq!(report.failed_outputs().len(), 1);
    assert_eq!(report.failed_outputs()[0].output.sink, "a");
    let b = report
        .outputs
        .iter()
        .find(|o| o.output.sink == "b")
        .unwrap();
    assert_eq!(b.status, OutputVolumeStatus::Unsupported);
    assert_eq!(b.published_gain, Some(0.5));
}

/// DYNAMIC TOPOLOGY: a late joiner gets the CURRENT logical
/// position on its first apply; a leaving output's state goes
/// without touching the survivor.
#[test]
fn dynamic_topology_late_joiner_and_removal() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("a", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Unsupported,
    );
    let mut backend = FakeBackend::new();
    let _ = engine.apply(&mut backend, StrategyMode::Software, 0.3, |_| None, |_| 1);
    // The second output joins later.
    engine.register(
        output("b", OutputCategory::ClassicAudio),
        HardwareVolumeUsability::Unsupported,
    );
    let (_, report) = engine.apply(&mut backend, StrategyMode::Software, 0.3, |_| None, |_| 1);
    assert_eq!(report.outputs.len(), 2);
    assert!(report
        .outputs
        .iter()
        .all(|o| (o.requested_logical - 0.3).abs() < 1e-6));
    // The first leaves: b's state survives intact.
    engine.unregister("a");
    let states = engine.outputs();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].output.sink, "b");
    assert_eq!(states[0].published_gain, Some(0.3));
}

/// A capability REFRESH (register again) preserves the volume
/// state — the confirmed hardware value and published gain are
/// never forgotten by a re-register.
#[test]
fn reregister_preserves_volume_state() {
    let mut engine = OutputStrategyEngine::new();
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let mut backend = FakeBackend::new();
    let (first, _) = engine.apply(
        &mut backend,
        StrategyMode::Hardware,
        0.5,
        |_| Some((-128, 0, 1)),
        |_| 1,
    );
    let op = first[0].op.clone().unwrap();
    engine.confirm_hardware(&op, &HardwareWriteResult::Confirmed);
    // A refresh with the SAME usability.
    engine.register(
        output("asha_1", OutputCategory::Asha),
        HardwareVolumeUsability::Usable,
    );
    let s = engine.outputs()[0].clone();
    assert_eq!(
        s.confirmed_raw,
        Some(-64),
        "the confirmed value survived the refresh"
    );
    assert_eq!(s.requested_raw, Some(-64));
}

/// The translation matches the coordinator's rule exactly (the
/// same position, the same quantization: ASHA -64 at half, VCS
/// 128 at half, AVRCP 64 at half; coarse scales snap).
#[test]
fn translation_matches_the_coordinator_rule() {
    assert_eq!(scale_from_logical(-128, 0, 1, 0.5), -64);
    assert_eq!(scale_from_logical(0, 255, 1, 0.5), 128);
    assert_eq!(scale_from_linear_helper(0.3), (25, 50)); // coarse 0-100/25: 30->25, 40->50
    assert_eq!(scale_from_logical(0, 100, 25, 0.4), 50);
    assert_eq!(scale_from_logical(0, 10, 1, 1.0), 10);
    assert_eq!(scale_from_logical(0, 10, 1, 0.0), 0);
    assert_eq!(scale_from_logical(5, 5, 1, 0.7), 5, "degenerate scale");
    assert_eq!(scale_from_logical(0, 10, 1, 9.9), 10, "clamped");
}

fn scale_from_linear_helper(logical: f32) -> (i32, i32) {
    (
        scale_from_logical(0, 100, 25, logical - 0.1),
        scale_from_logical(0, 100, 25, logical + 0.1),
    )
}
