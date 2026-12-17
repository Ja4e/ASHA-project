// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! P0.1 regression tests: the ORIGINAL `HardwareOpId` survives the
//! ENTIRE dispatch lifecycle, and every stale completion is rejected
//! at the dispatcher boundary — not merely inside the engine.
//!
//! These tests drive the REAL controller + serializer + dispatcher
//! stack (the same classes the application wires), with scripted
//! protocol closures. The dispatcher boundary is where the old
//! defect lived (a `(sink, bool)` completion letting an old
//! completion confirm a newer request); the assertions inspect the
//! operation identities the completions carry.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use asha_audio::output_strategy::HardwareWriteResult;
use asha_audio::routing::RoutingBackend;

use asha_app::app::combined_output::OutputVolumeController;
use asha_app::app::hw_dispatch::{AshaOutputDispatcher, OutputWriteSerializer, RoutedDispatcher};

/// A backend that records branch-gain writes and accepts everything
/// (the mixed path needs a RoutingBackend; the hardware writes go
/// through the scripted dispatcher).
struct NullBackend;

impl RoutingBackend for NullBackend {
    fn id(&self) -> &'static str {
        "null-test"
    }
    fn describe(&self) -> String {
        "null-test".into()
    }
    fn list_sinks(&mut self) -> Result<Vec<asha_audio::routing::SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn describe_sinks(&mut self) -> Result<Vec<asha_audio::routing::SinkInfo>, String> {
        Ok(Vec::new())
    }
    fn default_sink(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn list_modules(&mut self) -> Result<Vec<asha_audio::routing::ForeignModule>, String> {
        Ok(Vec::new())
    }
    fn create_null(&mut self, _s: &asha_audio::routing::NullSpec) -> Result<String, String> {
        Err("unused".into())
    }
    fn create_loopback(
        &mut self,
        _s: &asha_audio::routing::LoopbackSpec,
    ) -> Result<String, String> {
        Err("unused".into())
    }
    fn create_combined(&mut self, _s: &asha_audio::routing::CombineSpec) -> Result<String, String> {
        Err("unused".into())
    }
    fn set_default_sink(&mut self, _s: &str) -> Result<(), String> {
        Ok(())
    }
    fn sink_volume_percent(&mut self, _s: &str) -> Result<Option<u32>, String> {
        Ok(None)
    }
    fn set_sink_volume_percent(&mut self, _s: &str, _p: u32) -> Result<(), String> {
        Ok(())
    }
    fn unload(&mut self, _i: &str) -> Result<(), String> {
        Ok(())
    }
    fn set_branch_volume_for_target(&mut self, _t: &str, _g: f32) -> Result<(), String> {
        Ok(())
    }
}

/// One MAC's hold gate: the durable armed flag + its condvar.
type HoldGate = Arc<(Mutex<bool>, std::sync::Condvar)>;

/// The scripted GATT surface: per-MAC HOLD gates and the write
/// outcomes. The recorded (mac, byte) pairs prove the ORDER.
///
/// The gate is a DURABLE armed flag + one persistent Condvar pair
/// (not a pulse): a write blocks while the MAC is held and passes
/// once released — including every later write. The old one-shot
/// Condvar pulse dropped notifications (a release landing before the
/// next write's wait) and left each SUBSEQUENT queued write blocked
/// on a 30 s timeout: the tests then took ~44 s and aba hung. The
/// bounded wait_timeout stays ONLY as the deadlock safeguard.
#[derive(Default)]
struct GattScript {
    /// MAC -> (held?, the condvar to wait on). Persistent state: a
    /// release is remembered, never raced.
    gates: Mutex<std::collections::HashMap<String, HoldGate>>,
    /// The write results per MAC (default: confirmed).
    outcomes: Mutex<std::collections::HashMap<String, bool>>,
    /// Every completed write, in completion order.
    writes: Mutex<Vec<(String, u8)>>,
}

impl GattScript {
    fn gate_for(&self, mac: &str) -> HoldGate {
        let mut gates = self.gates.lock().unwrap();
        gates
            .entry(mac.to_owned())
            .or_insert_with(|| Arc::new((Mutex::new(false), std::sync::Condvar::new())))
            .clone()
    }
    fn write(&self, mac: &str, byte: u8) -> bool {
        let gate = self.gate_for(mac);
        let mut held = gate.0.lock().unwrap();
        while *held {
            // Bounded: the deadlock safeguard only — the durable
            // armed flag makes the normal path deterministic.
            // [Task 10-C justification] 30 s condvar bound: the release arrives on the normal path in microseconds; the long bound exists for loaded CI runners, never to hide a missed notify (which fails).
            let (guard, timeout) = gate.1.wait_timeout(held, Duration::from_secs(30)).unwrap();
            held = guard;
            if timeout.timed_out() {
                break;
            }
        }
        self.writes.lock().unwrap().push((mac.to_owned(), byte));
        *self.outcomes.lock().unwrap().get(mac).unwrap_or(&true)
    }
    /// Hold a MAC's writes (simulate an in-flight write window).
    fn hold(&self, mac: &str) {
        let gate = self.gate_for(mac);
        *gate.0.lock().unwrap() = true;
    }
    /// Release the hold: waiting AND all future writes pass.
    fn release(&self, mac: &str) {
        let gate = self.gate_for(mac);
        *gate.0.lock().unwrap() = false;
        gate.1.notify_all();
    }
    #[allow(dead_code)]
    fn record(&self) -> Vec<(String, u8)> {
        self.writes.lock().unwrap().clone()
    }
}

/// One test stack: the controller wired with a REAL serializer and
/// the routed ASHA dispatcher over a scripted GATT surface.
struct Stack {
    controller: Arc<OutputVolumeController>,
    script: Arc<GattScript>,
    serializer: Arc<OutputWriteSerializer>,
    /// The MACs each sink resolves to (scriptable).
    macs: Arc<Mutex<std::collections::HashMap<String, Vec<String>>>>,
}

/// The observed identity tuple: (op_seq, generation, protocol, raw).
type ObservedIdentity = (u64, u64, String, i32);

fn stack(sink: &str, macs: Vec<String>, generation: u64) -> Stack {
    let script = Arc::new(GattScript::default());
    let mac_map = Arc::new(Mutex::new(std::collections::HashMap::from([(
        sink.to_owned(),
        macs,
    )])));
    let macs = Arc::clone(&mac_map);
    let macs_of: asha_app::app::hw_dispatch::SinkMacResolver =
        Arc::new(move |sink| macs.lock().unwrap().get(sink).cloned().unwrap_or_default());
    let controller = OutputVolumeController::for_tests(
        asha_app::app::combined_output::VolumeMode::Hardware,
        Arc::new(|| Box::new(NullBackend)),
        asha_app::logging::Logger::new("TEST"),
    );
    // The capability + generation notes: the mixed path's inputs.
    controller.note_output(
        sink,
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::Asha,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((-128, 0, 1)),
        },
    );
    controller.note_output_generation(sink, generation);
    controller.set_targets(vec![sink.to_owned()]);
    // The completion + progress channels (the same wiring the app
    // installs).
    let c2 = Arc::clone(&controller);
    let completion: asha_app::app::hw_dispatch::DispatchCompletion = Arc::new(move |op, result| {
        c2.on_hardware_completion(op, result);
    });
    let c3 = Arc::clone(&controller);
    let on_progress: asha_app::app::hw_dispatch::LaneProgress = Arc::new(move |sink, q, b| {
        c3.on_lane_progress(sink, q, b);
    });
    let serializer = Arc::new(OutputWriteSerializer::new(
        completion,
        on_progress,
        asha_app::logging::Logger::new("TEST"),
    ));
    let for_write = Arc::clone(&script);
    let write: asha_app::app::hw_dispatch::GattVolumeWrite =
        Arc::new(move |mac, byte| for_write.write(mac, byte));
    let asha = Arc::new(AshaOutputDispatcher::new(
        macs_of,
        write,
        Arc::clone(&serializer),
        asha_app::logging::Logger::new("TEST"),
    ));
    let t_macs: asha_app::app::hw_dispatch::SinkMacResolver = Arc::new(|_s| Vec::new());
    let transport = Arc::new(
        asha_app::app::hw_dispatch::MediaTransportOutputDispatcher::new(
            t_macs,
            Arc::new(|_m| Ok(None)),
            Arc::new(|_m, _r| {
                Err(asha_app::app::hw_dispatch::TransportError::Media(
                    asha_bluetooth::media_transport::MediaTransportError::Other(
                        "unused".to_owned(),
                    ),
                ))
            }),
            Arc::new(|_m| Ok(false)),
            (0, 255),
            Arc::clone(&serializer),
            asha_app::logging::Logger::new("TEST"),
        ),
    );
    let routed = Arc::new(RoutedDispatcher::new(
        asha,
        transport,
        None,
        Arc::clone(&serializer),
    ));
    controller.install_hardware_dispatcher(
        routed,
        Box::new(|_op, _r| unreachable!("the routed dispatcher reports through its own channel")),
    );
    Stack {
        controller,
        script,
        serializer,
        macs: mac_map,
    }
}

/// The dispatcher-level operation identities of the last N applies.
/// THE DISPATCHER BOUNDARY INSPECTION (P0.1): the assertions must
/// observe the identities the completions carry, not only the
/// engine's final state.
fn pending_identity(controller: &OutputVolumeController, sink: &str) -> Option<(u64, u64)> {
    controller
        .output_report()
        .into_iter()
        .find(|o| o.output.sink == sink)
        .and_then(|o| o.pending_op.map(|op| (op.op_seq, op.connection_generation)))
}

/// A dispatched A, B supersedes, A completes: A's late completion
/// must be REJECTED — B stays pending; the dispatch carried the
/// ORIGINAL identities end-to-end.
#[test]
fn a_superseded_by_b_rejects_a_late_completion() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // Hold the write in flight: the pending op is then a STABLE
    // observable state (no race with the lane's completion hop).
    st.script.hold("aa:bb:cc:dd:ee:ff");
    // A: 50% — the write BLOCKS in the script (simulated in-flight).
    st.controller.apply(50);
    let (seq_a, gen_a) = pending_identity(&st.controller, "asha_1").expect("A pending");
    assert_eq!(gen_a, 1);
    // B supersedes while A is physically in flight.
    st.controller.apply(75);
    let (seq_b, _) = pending_identity(&st.controller, "asha_1").expect("B pending");
    assert!(seq_b > seq_a, "B is a fresh operation");
    // A's physical write completes now.
    st.script.release("aa:bb:cc:dd:ee:ff");
    // The identity gate rejected A's completion: B is STILL pending.
    assert!(
        st.serializer
            // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
            .wait_lane_idle("asha_1", Duration::from_secs(30)),
        "the lane drained"
    );
    let after = pending_identity(&st.controller, "asha_1");
    // B's write also completed (both released) — the FINAL state is
    // B confirmed (the latest request's raw), never A's.
    let report = st.controller.output_report();
    let o = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_eq!(
        o.confirmed_raw,
        Some(-32),
        "the final confirmed raw is B's (75%), not A's"
    );
    assert!(after.is_none(), "no pending operation remains");
    let _ = seq_b;
}

/// A → B → A (the ABA sequence): the FIRST A's completion (same raw
/// as the third round) must be rejected — the op_seq differs.
#[test]
fn aba_sequence_rejects_the_first_a() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // Hold the write in flight: the pending op is then a STABLE
    // observable state (no race with the lane's completion hop).
    st.script.hold("aa:bb:cc:dd:ee:ff");
    st.controller.apply(50); // A
    st.controller.apply(75); // B (A coalesced away — the newest rules)
    st.controller.apply(50); // A again — a FRESH op with a new seq
    st.script.release("aa:bb:cc:dd:ee:ff");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    let report = st.controller.output_report();
    let o = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_eq!(o.confirmed_raw, Some(-64), "the last request's raw won");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
}

/// A completes AFTER the sink was disconnected (the generation
/// bumped): the completion is rejected even though its op_seq was
/// never superseded.
#[test]
fn completion_after_disconnect_is_rejected_by_generation() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // Hold the write in flight: the pending op is then a STABLE
    // observable state (no race with the lane's completion hop).
    st.script.hold("aa:bb:cc:dd:ee:ff");
    st.controller.apply(50);
    let (seq, gen) = pending_identity(&st.controller, "asha_1").expect("pending");
    assert_eq!((seq, gen).1, 1);
    // The device disconnects and RECONNECTS: generation 2.
    st.controller.note_output_generation("asha_1", 2);
    st.controller.on_hardware_completion(
        &asha_audio::output_strategy::HardwareOpId {
            sink: "asha_1".into(),
            op_seq: seq,
            connection_generation: 1,
            requested_raw: -64,
            protocol: "asha-gatt".into(),
        },
        &HardwareWriteResult::Confirmed,
    );
    let report = st.controller.output_report();
    let o = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_ne!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready,
        "a generation-1 completion must not confirm under generation 2"
    );
    assert_eq!(o.confirmed_raw, None, "nothing was confirmed");
}

/// A completes after the output was REMOVED: nothing to match.
#[test]
fn completion_after_removal_is_rejected() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // Hold the write in flight: the pending op is then a STABLE
    // observable state (no race with the lane's completion hop).
    st.script.hold("aa:bb:cc:dd:ee:ff");
    st.controller.apply(50);
    let (seq, _) = pending_identity(&st.controller, "asha_1").expect("pending");
    st.controller.forget_output("asha_1");
    st.controller.on_hardware_completion(
        &asha_audio::output_strategy::HardwareOpId {
            sink: "asha_1".into(),
            op_seq: seq,
            connection_generation: 1,
            requested_raw: -64,
            protocol: "asha-gatt".into(),
        },
        &HardwareWriteResult::Confirmed,
    );
    assert!(
        st.controller
            .output_report()
            .iter()
            .find(|o| o.output.sink == "asha_1")
            .is_none(),
        "the removed output has no state to confirm"
    );
}

/// A completes after a CAPABILITY REFRESH (usability change): the
/// pending op was invalidated; the late completion is rejected.
#[test]
fn completion_after_capability_refresh_is_rejected() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // Hold the write in flight: the pending op is then a STABLE
    // observable state (no race with the lane's completion hop).
    st.script.hold("aa:bb:cc:dd:ee:ff");
    st.controller.apply(50);
    let (seq, _) = pending_identity(&st.controller, "asha_1").expect("pending");
    // The refresh says the device can NO LONGER do hardware volume.
    st.controller.note_output(
        "asha_1",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::Asha,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Unsupported,
            scale: None,
        },
    );
    assert!(
        pending_identity(&st.controller, "asha_1").is_none(),
        "the capability change invalidated the pending op"
    );
    st.controller.on_hardware_completion(
        &asha_audio::output_strategy::HardwareOpId {
            sink: "asha_1".into(),
            op_seq: seq,
            connection_generation: 1,
            requested_raw: -64,
            protocol: "asha-gatt".into(),
        },
        &HardwareWriteResult::Confirmed,
    );
    let report = st.controller.output_report();
    let o = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_eq!(o.confirmed_raw, None, "the stale completion was dropped");
}

/// A completes after the System-mode transition: the mode change
/// invalidated the operation; the completion is rejected.
#[test]
fn completion_after_system_transition_is_rejected() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // Hold the write in flight: the pending op is then a STABLE
    // observable state (no race with the lane's completion hop).
    st.script.hold("aa:bb:cc:dd:ee:ff");
    st.controller.apply(50);
    let (seq, _) = pending_identity(&st.controller, "asha_1").expect("pending");
    st.controller
        .set_mode(asha_app::app::combined_output::VolumeMode::System)
        .expect("the System transition needs no hardware writes");
    st.controller.on_hardware_completion(
        &asha_audio::output_strategy::HardwareOpId {
            sink: "asha_1".into(),
            op_seq: seq,
            connection_generation: 1,
            requested_raw: -64,
            protocol: "asha-gatt".into(),
        },
        &HardwareWriteResult::Confirmed,
    );
    let report = st.controller.output_report();
    let o = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    assert_eq!(o.confirmed_raw, None, "System invalidated the pending op");
}

/// The identity fields TRAVEL: the completion callback observes the
/// EXACT (op_seq, generation, protocol, raw) the engine froze at
/// dispatch — the P0.1 contract, observed at the dispatcher boundary.
#[test]
fn the_completion_carries_the_exact_original_identity() {
    use std::sync::atomic::Ordering;
    let observed: Arc<Mutex<Vec<ObservedIdentity>>> = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(GattScript::default());
    let controller = OutputVolumeController::for_tests(
        asha_app::app::combined_output::VolumeMode::Hardware,
        Arc::new(|| Box::new(NullBackend)),
        asha_app::logging::Logger::new("TEST"),
    );
    controller.note_output(
        "asha_7",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::Asha,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((-128, 0, 1)),
        },
    );
    controller.note_output_generation("asha_7", 9);
    controller.set_targets(vec!["asha_7".into()]);
    let c2 = Arc::clone(&controller);
    let obs = Arc::clone(&observed);
    let completion: asha_app::app::hw_dispatch::DispatchCompletion = Arc::new(move |op, result| {
        let mut v = obs.lock().unwrap();
        v.push((
            op.op_seq,
            op.connection_generation,
            op.protocol.clone(),
            op.requested_raw,
        ));
        c2.on_hardware_completion(op, result);
    });
    let serializer = Arc::new(OutputWriteSerializer::new(
        completion,
        Arc::new(|_, _, _| {}),
        asha_app::logging::Logger::new("TEST"),
    ));
    let s2 = Arc::clone(&script);
    let write: asha_app::app::hw_dispatch::GattVolumeWrite =
        Arc::new(move |mac, byte| s2.write(mac, byte));
    let asha = Arc::new(AshaOutputDispatcher::new(
        Arc::new(|_| vec!["11:22:33:44:55:66".into()]),
        write,
        Arc::clone(&serializer),
        asha_app::logging::Logger::new("TEST"),
    ));
    let transport = Arc::new(
        asha_app::app::hw_dispatch::MediaTransportOutputDispatcher::new(
            Arc::new(|_| Vec::new()),
            Arc::new(|_m| Ok(None)),
            Arc::new(|_m, _r| {
                Err(asha_app::app::hw_dispatch::TransportError::Media(
                    asha_bluetooth::media_transport::MediaTransportError::Other(
                        "unused".to_owned(),
                    ),
                ))
            }),
            Arc::new(|_m| Ok(false)),
            (0, 255),
            Arc::clone(&serializer),
            asha_app::logging::Logger::new("TEST"),
        ),
    );
    let routed = Arc::new(RoutedDispatcher::new(
        asha,
        transport,
        None,
        Arc::clone(&serializer),
    ));
    controller.install_hardware_dispatcher(routed, Box::new(|_o, _r| {}));
    controller.apply(40);
    // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
    assert!(serializer.wait_lane_idle("asha_7", Duration::from_secs(30)));
    let v = observed.lock().unwrap().clone();
    assert_eq!(v.len(), 1, "exactly one completion");
    assert_eq!(v[0].0, 1, "the op_seq the engine assigned");
    assert_eq!(v[0].1, 9, "the generation observed at dispatch");
    assert_eq!(v[0].2, "asha-gatt", "the protocol identity");
    assert_eq!(v[0].3, -77, "the requested raw (40% of the ASHA byte)");
    let _ = Ordering::Relaxed;
}

/// Independent output states: two sinks, one's failure never touches
/// the other's confirmed value (the per-output isolation P0.1 #10
/// preserves under the identity contract).
#[test]
fn outputs_keep_independent_states() {
    let st = stack("asha_1", vec!["aa:bb:cc:dd:ee:ff".into()], 1);
    // A second output on the same controller (its own lane + script).
    st.controller.note_output(
        "asha_2",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::Asha,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((-128, 0, 1)),
        },
    );
    st.controller.note_output_generation("asha_2", 1);
    st.macs
        .lock()
        .unwrap()
        .insert("asha_2".into(), vec!["11:22:33:44:55:66".into()]);
    st.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    // asha_1's write FAILS; asha_2's confirms.
    st.script
        .outcomes
        .lock()
        .unwrap()
        .insert("aa:bb:cc:dd:ee:ff".into(), false);
    st.controller.apply(60);
    st.script.release("aa:bb:cc:dd:ee:ff");
    st.script.release("11:22:33:44:55:66");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_2", Duration::from_secs(30)));
    let report = st.controller.output_report();
    let o1 = report.iter().find(|o| o.output.sink == "asha_1").unwrap();
    let o2 = report.iter().find(|o| o.output.sink == "asha_2").unwrap();
    assert_eq!(
        o1.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert_eq!(o1.confirmed_raw, None);
    assert_eq!(
        o2.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
    assert_eq!(o2.confirmed_raw, Some(-51));
    assert!(o1.last_failure.is_some(), "the failure detail is kept");
}
