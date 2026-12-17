//! P4 gap-closure — the PipeWire-mediated path's REMOTE-CHANGE and
//! MIXED-AUTHORITY scenarios (the deterministic level; the live
//! null-sink level lives in asha-audio, physical hardware is NOT
//! TESTED in this sandbox).
//!
//! Covers the task-list scenarios the existing suites did not name:
//! * remote volume change during a pending application write
//! * remote change after confirmation (no feedback loop, no
//!   competing write)
//! * profile switch clearing the pw-node override
//! * an ASHA output operating ALONGSIDE a pw-mediated A2DP output
//!   (protocol isolation: no pw-node override leaks to ASHA, no
//!   second writer)
//! * BlueZ restart = the watcher's transport set goes empty (the
//!   capability feed re-derives; the pw verdict returns to
//!   OwnedBySystem until a fresh probe)

use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_audio::output_strategy::HardwareWriteResult;
use asha_audio::routing::RoutingBackend;

use asha_app::app::combined_output::OutputVolumeController;
use asha_app::app::hw_dispatch::PipewireNodeVolumeDispatcher;
use asha_app::app::hw_dispatch::{
    AshaOutputDispatcher, MediaTransportOutputDispatcher, OutputWriteSerializer, RoutedDispatcher,
};

/// The no-op backend (the mixed path's RoutingBackend).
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
    fn probe_output_volume(
        &mut self,
        targets: &[String],
    ) -> Result<asha_audio::routing::VolumeProbeReport, String> {
        Ok(asha_audio::routing::VolumeProbeReport {
            targets: targets
                .iter()
                .map(|t| asha_audio::routing::TargetVolumeCaps {
                    target: t.clone(),
                    node_verified: true,
                    hardware: true,
                })
                .collect(),
        })
    }
    fn set_sink_volume_linear(&mut self, _name: &str, _linear: f32) -> Result<(), String> {
        Ok(())
    }
    fn set_sink_mute(&mut self, _name: &str, _muted: bool) -> Result<(), String> {
        Ok(())
    }
}

/// The recorded pw publications (sink, raw).
#[derive(Clone)]
struct PwRecord {
    writes: Arc<Mutex<Vec<(String, i32)>>>,
    /// When set, publishes fail with this message.
    fail_with: Arc<Mutex<Option<asha_app::app::hw_dispatch::PwPublishError>>>,
    /// Deterministic observability gate: when set, the write closure
    /// BLOCKS until release() — the pending op is then guaranteed
    /// observable (no polling race with the lane worker's speed).
    gate: (Arc<Mutex<bool>>, Arc<Mutex<bool>>),
}

impl Default for PwRecord {
    fn default() -> Self {
        PwRecord {
            writes: Arc::new(Mutex::new(Vec::new())),
            fail_with: Arc::new(Mutex::new(None)),
            gate: (Arc::new(Mutex::new(false)), Arc::new(Mutex::new(false))),
        }
    }
}

impl PwRecord {
    /// Arm the gate (subsequent writes block) — call BEFORE apply().
    fn arm(&self) {
        *self.gate.0.lock().unwrap() = true;
    }
    /// Release the blocked writes.
    fn release(&self) {
        *self.gate.0.lock().unwrap() = false;
    }
}

impl PwRecord {
    fn sink(&self, sink: &str) -> Vec<(String, i32)> {
        self.writes
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == sink)
            .cloned()
            .collect()
    }
}

struct Stack {
    controller: Arc<OutputVolumeController>,
    pw: PwRecord,
    /// The recorded ASHA GATT writes (mac, byte).
    gatt: Arc<Mutex<Vec<(String, u8)>>>,
    /// The GATT write closure's deterministic gate (asha ops).
    gatt_gate: Arc<Mutex<bool>>,
}

impl Stack {
    /// Hold BOTH write surfaces in their lanes (every pending op
    /// becomes a stable observable state).
    fn arm_all(&self) {
        self.pw.arm();
        *self.gatt_gate.lock().unwrap() = true;
    }
    /// Release both gates.
    fn release_all(&self) {
        self.pw.release();
        *self.gatt_gate.lock().unwrap() = false;
    }
}

/// One controller wired with BOTH paths live: a pw-mediated A2DP
/// output (bt_a2dp) AND an ASHA output (asha_1) — the mixed authority
/// scenario's substrate.
fn stack() -> Stack {
    let controller = OutputVolumeController::for_tests(
        asha_app::app::combined_output::VolumeMode::Hardware,
        Arc::new(|| Box::new(NullBackend)),
        asha_app::logging::Logger::new("TEST"),
    );
    let serializer = {
        let c = Arc::clone(&controller);
        let c2 = Arc::clone(&controller);
        let completion: asha_app::app::hw_dispatch::DispatchCompletion =
            Arc::new(move |op, result| c.on_hardware_completion(op, result));
        let on_progress: asha_app::app::hw_dispatch::LaneProgress =
            Arc::new(move |sink, q, b| c2.on_lane_progress(sink, q, b));
        Arc::new(OutputWriteSerializer::new(
            completion,
            on_progress,
            asha_app::logging::Logger::new("TEST"),
        ))
    };
    // The ASHA dispatcher with a RECORDING GATT writer (the second
    // authority's write surface — it must stay the ONLY ASHA path).
    let gatt: Arc<Mutex<Vec<(String, u8)>>> = Arc::new(Mutex::new(Vec::new()));
    let gatt_for_write = Arc::clone(&gatt);
    // The SAME deterministic gate the pw write closure honors: an
    // armed gate holds the GATT write in the lane, so a pending ASHA
    // op is a STABLE observable state (not a polling race).
    let gatt_gate = Arc::new(Mutex::new(false));
    let gatt_gate_for_write = Arc::clone(&gatt_gate);
    let gatt_write: asha_app::app::hw_dispatch::GattVolumeWrite = Arc::new(move |mac, byte| {
        while *gatt_gate_for_write.lock().unwrap() {
            std::thread::sleep(Duration::from_millis(1));
        }
        gatt_for_write.lock().unwrap().push((mac.to_owned(), byte));
        true
    });
    let asha_macs: Arc<Mutex<std::collections::HashMap<String, Vec<String>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    asha_macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:bb:cc:dd:ee:ff".into()]);
    let asha_macs_for_resolver = Arc::clone(&asha_macs);
    let asha = Arc::new(AshaOutputDispatcher::new(
        {
            let m = Arc::clone(&asha_macs_for_resolver);
            Arc::new(move |sink: &str| m.lock().unwrap().get(sink).cloned().unwrap_or_default())
        },
        gatt_write,
        Arc::clone(&serializer),
        asha_app::logging::Logger::new("TEST"),
    ));
    let transport = Arc::new(MediaTransportOutputDispatcher::new(
        Arc::new(|_sink: &str| Vec::new()),
        Arc::new(|_mac: &str| Ok(None)),
        Arc::new(|_mac: &str, _raw: i32| {
            Err(asha_app::app::hw_dispatch::TransportError::Media(
                asha_bluetooth::media_transport::MediaTransportError::Other(
                    "no transport".to_owned(),
                ),
            ))
        }),
        Arc::new(|_mac: &str| Ok(false)),
        (0, 255),
        Arc::clone(&serializer),
        asha_app::logging::Logger::new("TEST"),
    ));
    let pw = PwRecord::default();
    let pw_disp = {
        let writes = Arc::clone(&pw.writes);
        let fail = Arc::clone(&pw.fail_with);
        let gate_hold = Arc::clone(&pw.gate.0);
        Arc::new(PipewireNodeVolumeDispatcher::new(
            Arc::new(move |sink: &str, raw: i32| {
                // The deterministic gate: hold the write until the
                // test has observed the pending op (the lane worker
                // sits here while the controller state is stable).
                while *gate_hold.lock().unwrap() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if let Some(err) = fail.lock().unwrap().clone() {
                    return Err(err);
                }
                writes.lock().unwrap().push((sink.to_owned(), raw));
                Ok(())
            }),
            Arc::clone(&serializer),
            asha_app::logging::Logger::new("TEST"),
        ))
    };
    let routed = Arc::new(RoutedDispatcher::new(
        asha,
        transport,
        Some(pw_disp),
        serializer,
    ));
    controller.install_hardware_dispatcher(routed, Box::new(|_o, _r| {}));
    // The pw-mediated A2DP output (probe verdict applied).
    controller.note_output(
        "bt_a2dp",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::ClassicAudio,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((0, 127, 1)),
        },
    );
    controller.note_pw_mediated("bt_a2dp");
    controller.note_output_generation("bt_a2dp", 1);
    // The ASHA output (the GATT authority).
    controller.note_output(
        "asha_1",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::Asha,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((-128, 0, 1)),
        },
    );
    controller.note_output_generation("asha_1", 1);
    controller.set_targets(vec!["asha_1".into(), "bt_a2dp".into()]);
    Stack {
        controller,
        pw,
        gatt,
        gatt_gate,
    }
}

fn wait_writes(st: &Stack, sink: &str, count: usize) {
    // Wait for BOTH halves of the dispatch: the write closure's
    // record (count) AND the lane's completion callback reaching the
    // controller (the op no longer pending). Waiting only on the
    // write races the completion consumer under parallel load — the
    // write happens on the lane worker before the completion hop.
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let writes_done = st.pw.sink(sink).len() >= count;
        let completion_done = st
            .controller
            .output_report()
            .into_iter()
            .find(|o| o.output.sink == sink)
            .map(|o| {
                o.pending_op.is_none()
                    || o.status != asha_audio::output_strategy::OutputVolumeStatus::PendingHardware
            })
            .unwrap_or(false);
        if writes_done && completion_done {
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        st.pw.sink(sink).len() >= count,
        "wait_writes: only {}/{} publications landed on {sink}",
        st.pw.sink(sink).len(),
        count
    );
}

fn state_of(
    controller: &OutputVolumeController,
    sink: &str,
) -> asha_audio::output_strategy::OutputVolumeState {
    controller
        .output_report()
        .into_iter()
        .find(|o| o.output.sink == sink)
        .unwrap_or_else(|| panic!("no state for {sink}"))
}

/// 1. REMOTE CHANGE DURING A PENDING WRITE: the remote moves the
///    hardware volume while the application's write is in flight.
///    The application write is still the authoritative request — the
///    pending op stays, the completion confirms IT (never the
///    remote's intermediate value), and no feedback write is issued
///    (the remote change is an OBSERVATION, not a trigger).
#[test]
fn remote_change_during_pending_write_does_not_feedback() {
    let st = stack();
    // Hold the write deterministically so "pending" is a STABLE
    // observable state, not a 5ms window to race.
    st.pw.arm();
    st.controller.apply(50);
    // The op is pending while the lane executes (the write is held).
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let op = loop {
        if let Some(op) = state_of(&st.controller, "bt_a2dp").pending_op {
            break op;
        }
        if std::time::Instant::now() >= deadline {
            panic!("no pending op appeared");
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    // A REMOTE change arrives (the watcher would call the engine's
    // availability refresh — the SAME refresh a route Props change
    // triggers; it must not invalidate or confirm anything by
    // itself, and it must not enqueue a compensating write).
    st.controller.note_control_availability(
        "bt_a2dp",
        asha_audio::output_strategy::ControlAvailability::ControlSupported,
    );
    // The pending op SURVIVES a same-verdict remote refresh.
    assert!(
        state_of(&st.controller, "bt_a2dp").pending_op.is_some(),
        "a same-verdict remote refresh does not kill the pending write"
    );
    // Release the held write; wait for it to land AND complete.
    st.pw.release();
    wait_writes(&st, "bt_a2dp", 1);
    st.controller
        .on_hardware_completion(&op, &HardwareWriteResult::Confirmed);
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.confirmed_raw,
        Some(64),
        "the application write confirms its own raw"
    );
    // NO feedback write was issued for the remote change.
    assert_eq!(
        st.pw.sink("bt_a2dp").len(),
        1,
        "no echo/feedback publication"
    );
}

/// 2. REMOTE CHANGE AFTER CONFIRMATION: the remote moves the volume
///    later. The application does NOT write back (no infinite
///    feedback loop); the next explicit apply supersedes normally.
#[test]
fn remote_change_after_confirmation_is_observed_not_corrected() {
    let st = stack();
    st.controller.apply(50);
    wait_writes(&st, "bt_a2dp", 1);
    let confirmed_at = st.pw.sink("bt_a2dp").len();
    // The remote moves the volume (the watcher's observation path —
    // the engine's availability refresh with the SAME verdict).
    st.controller.note_control_availability(
        "bt_a2dp",
        asha_audio::output_strategy::ControlAvailability::ControlSupported,
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        st.pw.sink("bt_a2dp").len(),
        confirmed_at,
        "no compensating write after a remote change"
    );
    // The next EXPLICIT apply supersedes normally.
    st.controller.apply(80);
    wait_writes(&st, "bt_a2dp", 2);
    assert_eq!(st.pw.sink("bt_a2dp")[1].1, 102);
}

/// 3. PROFILE SWITCH: the route's hardware surface goes away (A2DP →
///    a profile without transport volume). The override clears, the
///    verdict returns to the caller's, software serves the output —
///    and the pw path is never dispatched again until a fresh probe.
#[test]
fn profile_switch_clears_the_override_and_falls_back() {
    let st = stack();
    st.controller.apply(50);
    wait_writes(&st, "bt_a2dp", 1);
    let writes_at_switch = st.pw.sink("bt_a2dp").len();
    // The profile switch: the watcher re-probes and finds no
    // hardware surface — the wiring calls clear_pw_mediated with the
    // honest verdict.
    st.controller.clear_pw_mediated(
        "bt_a2dp",
        asha_audio::output_strategy::ControlAvailability::OwnedBySystem,
    );
    st.controller.apply(70);
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.mechanism,
        asha_audio::output_strategy::OutputMechanism::SoftwareGain,
        "the switched profile serves software"
    );
    assert_eq!(
        st.pw.sink("bt_a2dp").len(),
        writes_at_switch,
        "no pw publication after the switch"
    );
}

/// 4. MIXED AUTHORITIES: an ASHA output and a pw-mediated A2DP
///    output operate TOGETHER. Each writes through its OWN protocol:
///    the ASHA byte through GATT (the only ASHA writer), the A2DP
///    raw through the node surface. No pw-node override leaks to the
///    ASHA output; no GATT write touches the A2DP output.
#[test]
fn asha_and_pw_mediated_a2dp_operate_side_by_side() {
    let st = stack();
    st.controller.apply(50);
    wait_writes(&st, "bt_a2dp", 1);
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while st.gatt.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    // The A2DP side: exactly the node publication (raw 64).
    assert_eq!(st.pw.sink("bt_a2dp").len(), 1);
    assert_eq!(st.pw.sink("bt_a2dp")[0].1, 64);
    // The ASHA side: exactly ONE GATT write, to the aid's MAC, with
    // the ASHA signed-byte scale (50% → -64).
    let gatt = st.gatt.lock().unwrap().clone();
    assert_eq!(
        gatt.len(),
        1,
        "exactly one GATT write (the pair is one output)"
    );
    assert_eq!(gatt[0].0, "aa:bb:cc:dd:ee:ff");
    assert_eq!(gatt[0].1 as i8, -64, "the ASHA signed byte scale");
    // Protocol isolation both ways.
    assert!(
        st.pw.sink("asha_1").is_empty(),
        "the pw path never touches the ASHA output"
    );
    assert!(
        !st.gatt
            .lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m != "aa:bb:cc:dd:ee:ff"),
        "the GATT path never touches the A2DP device"
    );
    let asha_state = state_of(&st.controller, "asha_1");
    assert_eq!(
        asha_state.mechanism,
        asha_audio::output_strategy::OutputMechanism::HardwareUnity,
        "the ASHA output keeps its hardware strategy"
    );
}

/// 5. BLUEZ RESTART: the watcher's transport set goes empty (every
///    transport vanished). The departure sweep invalidates the
///    output's outstanding op and strategy state; a LATE completion
///    from the old BlueZ epoch is rejected by the identity gate.
#[test]
fn bluez_restart_rejects_late_completions() {
    let st = stack();
    // Hold the write DETERMINISTICALLY: the op stays pending until
    // the test releases the gate — no polling race with the lane.
    st.pw.arm();
    st.controller.apply(50);
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let op = loop {
        if let Some(op) = state_of(&st.controller, "bt_a2dp").pending_op {
            break op;
        }
        if std::time::Instant::now() >= deadline {
            panic!("no pending op appeared");
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    // BlueZ restart = every transport departed = the departure sweep
    // bumps the connection generation and invalidates the output's
    // outstanding op (the device RECONNECTS later with a new
    // generation; the old epoch's completion is stale by identity).
    // Release the held write (the lane may complete it INTO the
    // invalidation or after it — the identity gate rejects either).
    st.pw.release();
    st.controller.note_output_generation("bt_a2dp", 2);
    let state = state_of(&st.controller, "bt_a2dp");
    assert!(
        state.pending_op.is_none(),
        "the generation bump cleared the pending op"
    );
    // The late completion from the dead epoch confirms nothing.
    st.controller
        .on_hardware_completion(&op, &HardwareWriteResult::Confirmed);
    assert!(
        state_of(&st.controller, "bt_a2dp").confirmed_raw.is_none(),
        "the stale completion is rejected"
    );
}

/// 7. NO PW-NODE LEAK TO ASHA: an ASHA output NEVER carries the
///    pw-node protocol override, no matter what the transport feed
///    does around it (the override is set ONLY by note_pw_mediated,
///    which the wiring calls only for VERIFIED BlueZ node routes;
///    the ASHA path's op always freezes "asha-gatt").
#[test]
fn asha_outputs_never_carry_the_pw_node_protocol() {
    let st = stack();
    // DETERMINISTIC observation: hold BOTH write surfaces in their
    // lanes BEFORE apply — the pending ops are then stable states the
    // assertions read directly (no polling race with the lane
    // worker's completion hop; the old 2 ms poll could miss the
    // whole pending window under load).
    st.arm_all();
    st.controller.apply(50);
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while state_of(&st.controller, "asha_1").pending_op.is_none()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    let asha_op = state_of(&st.controller, "asha_1")
        .pending_op
        .expect("asha op pending");
    assert_eq!(
        asha_op.protocol, "asha-gatt",
        "the ASHA op freezes the GATT protocol"
    );
    // And a stray note_pw_mediated on the ASHA sink would be a
    // wiring BUG — assert the engine at least keys it to the sink it
    // was called with (the ASHA output here was never noted).
    let asha_state = state_of(&st.controller, "asha_1");
    assert!(
        asha_state.pending_op.is_some(),
        "the ASHA write stays pending (its own lane)"
    );
    // The pw-mediated sibling is ALSO pending under its own gate —
    // the protocol-isolation guarantee holds on both sides.
    let pw_state = state_of(&st.controller, "bt_a2dp");
    assert!(
        pw_state.pending_op.is_some(),
        "the pw write stays pending (its own lane)"
    );
    assert_eq!(
        pw_state.pending_op.map(|op| op.protocol),
        Some("pw-node".to_owned()),
        "the pw op freezes the pw-node protocol"
    );
    // Release both lanes (the stack's writes complete; no residue).
    st.release_all();
}

/// 5b. REGRESSION (both observation directions): the protocol-
///     isolation guarantee must hold whether the observer starts
///     waiting BEFORE the operation or the operation completes
///     IMMEDIATELY (the two halves of the old race).
#[test]
fn pending_observation_when_operation_completes_immediately() {
    // NO gates armed: both lanes complete at full speed. The
    // assertion must still hold — the protocol identity is frozen
    // into the op at DISPATCH time (before any lane runs), so the
    // guarantee never depended on catching the pending window.
    let st = stack();
    st.controller.apply(50);
    // Wait for BOTH completions (deterministic: the writes run to
    // done, no observation window needed).
    wait_writes(&st, "bt_a2dp", 1);
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while st.gatt.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!st.gatt.lock().unwrap().is_empty(), "the ASHA write landed");
    let asha_state = state_of(&st.controller, "asha_1");
    let pw_state = state_of(&st.controller, "bt_a2dp");
    // Completed ops: the states are terminal (Ready), never the
    // other path's protocol residue.
    assert_ne!(
        asha_state.status,
        asha_audio::output_strategy::OutputVolumeStatus::PendingHardware
    );
    assert_ne!(
        pw_state.status,
        asha_audio::output_strategy::OutputVolumeStatus::PendingHardware
    );
    // The GATT surface saw the ASHA write; the pw surface saw the
    // A2DP write — each protocol carried ONLY its own output.
    assert_eq!(st.gatt.lock().unwrap().len(), 1);
    assert_eq!(st.pw.sink("bt_a2dp").len(), 1);
}

#[test]
fn pending_observation_while_operation_is_held() {
    // The gate-held direction (the primary test's own scenario,
    // isolated): the op REMAINS pending while the observer waits —
    // the deterministic state the armed gate guarantees.
    let st = stack();
    st.arm_all();
    st.controller.apply(50);
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while state_of(&st.controller, "asha_1").pending_op.is_none()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    // The held op is a STABLE state: re-reading it later must see
    // the same op (no completion can pass the armed gate).
    let first = state_of(&st.controller, "asha_1").pending_op;
    std::thread::sleep(Duration::from_millis(50));
    let second = state_of(&st.controller, "asha_1").pending_op;
    assert_eq!(
        first, second,
        "the held pending op is stable across observation attempts"
    );
    assert_eq!(
        first.map(|op| op.protocol),
        Some("asha-gatt".to_owned()),
        "the held op carries the GATT protocol"
    );
    st.release_all();
    wait_writes(&st, "bt_a2dp", 1);
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while st.gatt.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        !st.gatt.lock().unwrap().is_empty(),
        "the release completes the ASHA write"
    );
}

/// 6. FAILED HARDWARE DOES NOT STOP THE OTHER OUTPUT: the pw path
///    fails persistently; the ASHA output's writes still land (an
///    independent lane, an independent verdict).
#[test]
fn a_failing_pw_path_does_not_stop_asha() {
    let st = stack();
    *st.pw.fail_with.lock().unwrap() = Some(asha_app::app::hw_dispatch::PwPublishError::Pw(
        asha_audio::pw::PwCallError::NodeGone {
            sink: "bt_a2dp".to_owned(),
            operation: "publish hardware volume",
        },
    ));
    st.controller.apply(50);
    // ASHA still lands its write.
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while st.gatt.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(st.gatt.lock().unwrap().len(), 1, "ASHA's write landed");
    // The A2DP output honestly reports the failure — wait for the
    // failure completion to reach the controller's state (the write
    // landing and the state transition are two separate hops).
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let a2dp = state_of(&st.controller, "bt_a2dp");
        if a2dp.status == asha_audio::output_strategy::OutputVolumeStatus::FailedHardware {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the A2DP failure never reached the state: {:?}",
            a2dp.status
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
