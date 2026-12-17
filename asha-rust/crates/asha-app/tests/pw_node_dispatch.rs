//! P4 — the PipeWire-mediated hardware-volume path's deterministic
//! tests (NO live PipeWire here; the publish surface is a recording
//! closure — the LIVE null-sink coverage lives in
//! asha-audio/tests/hw_volume_pipewire.rs, and Bluetooth transport
//! nodes CANNOT materialize in this sandbox: no radio, no spa-bluez5
//! device. Nothing here claims Bluetooth hardware behavior).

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

/// The recorded pw-node publications: (sink, raw).
struct PwRecord {
    writes: Arc<Mutex<Vec<(String, i32)>>>,
    fail_with: Arc<Mutex<Option<asha_app::app::hw_dispatch::PwPublishError>>>,
    /// Deterministic observability gate: when armed, the publish
    /// closure BLOCKS inside the lane — the pending op is a stable
    /// observable state (no polling race with the lane's speed).
    gate: Arc<Mutex<bool>>,
    /// DURABLE completion notifications: one message per publish
    /// attempt (success or failure). A channel, not a flag — the
    /// completion can be consumed AFTER it happened (the observer
    /// never misses one that landed before it started waiting).
    completed: Arc<Mutex<std::sync::mpsc::Sender<&'static str>>>,
    /// The receive halves (one per test that wants them; the sender
    /// is shared). unbounded — a publish nobody observes is still
    /// recorded, never dropped.
    rx: std::sync::mpsc::Receiver<&'static str>,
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
    /// Arm the gate (the next publishes block until release).
    fn arm(&self) {
        *self.gate.lock().unwrap() = true;
    }
    /// Release the blocked publishes.
    fn release(&self) {
        *self.gate.lock().unwrap() = false;
    }
    /// Block until the next publish attempt reports (durable: the
    /// message waits; a bounded timeout only as the deadlock
    /// safeguard).
    fn next_completion(&self) -> &'static str {
        self.rx
            // [Task 10-C justification] 30 s bound for one in-band event (delivered in milliseconds on a healthy path); generous for CI stalls only.
            .recv_timeout(Duration::from_secs(30))
            .expect("a publish completion arrived")
    }
}

impl Default for PwRecord {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        PwRecord {
            writes: Arc::new(Mutex::new(Vec::new())),
            fail_with: Arc::new(Mutex::new(None)),
            gate: Arc::new(Mutex::new(false)),
            completed: Arc::new(Mutex::new(tx)),
            rx,
        }
    }
}

struct Stack {
    controller: Arc<OutputVolumeController>,
    pw: PwRecord,
}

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
    let asha = Arc::new(AshaOutputDispatcher::new(
        Arc::new(|_sink: &str| Vec::new()),
        Arc::new(|_mac: &str, _byte: u8| false),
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
        let gate = Arc::clone(&pw.gate);
        let completed = Arc::clone(&pw.completed);
        Arc::new(PipewireNodeVolumeDispatcher::new(
            Arc::new(move |sink: &str, raw: i32| {
                // The deterministic hold: an armed gate keeps this
                // publish inside the lane (the op stays pending).
                while *gate.lock().unwrap() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let verdict = if let Some(err) = fail.lock().unwrap().clone() {
                    Err(err)
                } else {
                    writes.lock().unwrap().push((sink.to_owned(), raw));
                    Ok(())
                };
                // DURABLE completion note (observed or not, it waits).
                let _ = completed.lock().unwrap().send(match &verdict {
                    Ok(()) => "ok",
                    Err(_) => "err",
                });
                verdict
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
    controller.set_targets(vec!["bt_a2dp".into()]);
    Stack { controller, pw }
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

/// 1. THE ROUTE: a pw-mediated output's hardware action reaches the
///    PW dispatcher (NOT the transport path — no BlueZ write exists).
#[test]
fn pw_node_actions_route_to_the_pipewire_path() {
    let st = stack();
    st.controller.apply(50);
    wait_writes(&st, "bt_a2dp", 1);
    let writes = st.pw.sink("bt_a2dp");
    assert_eq!(writes.len(), 1, "exactly one pw-node publication");
    assert_eq!(writes[0].1, 64, "the engine's raw on the registered scale");
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
}

/// 2. THE SCALE AUTHORITY: the raw is quantized onto the registered
///    (0,127) scale — 100% maps to raw 127 (the AVRCP maximum).
#[test]
fn the_registered_scale_governs_the_raw() {
    let st = stack();
    st.controller.apply(100);
    wait_writes(&st, "bt_a2dp", 1);
    assert_eq!(st.pw.sink("bt_a2dp")[0].1, 127);
    st.controller.apply(0);
    wait_writes(&st, "bt_a2dp", 2);
    assert_eq!(st.pw.sink("bt_a2dp")[1].1, 0);
}

/// 3. STALE COMPLETION: an old-seq completion is rejected (the P0.1
///    identity gate applies to the pw-node path unchanged).
#[test]
fn stale_pw_completions_are_rejected() {
    let st = stack();
    // DETERMINISTIC hold: arm the gate BEFORE apply — the publish
    // blocks inside the lane, so the pending op is a STABLE state
    // (the old 2 ms poll raced the instant publish: under load the
    // op completed before the first observation and the test timed
    // out after 30 s).
    st.pw.arm();
    st.controller.apply(50);
    let op = state_of(&st.controller, "bt_a2dp")
        .pending_op
        .expect("the held publish keeps the op pending");
    // Release; the publish lands and the lane confirms it. The
    // durable channel proves the publish ATTEMPT happened even
    // though it ran while we were not watching.
    st.pw.release();
    assert_eq!(st.pw.next_completion(), "ok");
    wait_writes(&st, "bt_a2dp", 1);
    // A NEWER request supersedes; the old op's completion is stale.
    st.controller.apply(60);
    assert_eq!(st.pw.next_completion(), "ok");
    wait_writes(&st, "bt_a2dp", 2);
    // The current state BEFORE the stale completion (op#2 confirmed
    // its own raw — or is still pending; either way the stale
    // completion must not CHANGE it).
    let before = state_of(&st.controller, "bt_a2dp").confirmed_raw;
    st.controller
        .on_hardware_completion(&op, &HardwareWriteResult::Confirmed);
    let after = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        before, after.confirmed_raw,
        "the stale completion changed nothing"
    );
}

/// 4. NODE GONE: a publish failing with "no node in the graph" is a
///    VANISHED surface (TransportVanished), not a generic failure.
#[test]
fn a_vanished_node_is_a_transport_vanished() {
    let st = stack();
    *st.pw.fail_with.lock().unwrap() = Some(asha_app::app::hw_dispatch::PwPublishError::Pw(
        asha_audio::pw::PwCallError::NodeGone {
            sink: "bt_a2dp".to_owned(),
            operation: "publish hardware volume",
        },
    ));
    st.controller.apply(50);
    // DURABLE completion note: the failed publish reports through
    // the channel (no polling of a transient pending state — the
    // failure may land before this observer starts waiting).
    assert_eq!(st.pw.next_completion(), "err");
    // The publish's Err verdict still needs the lane's completion
    // hop to reach the controller: wait for the PENDING state to
    // clear (the failure verdict then stands, deterministically).
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while state_of(&st.controller, "bt_a2dp").pending_op.is_some()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert!(
        state.last_failure.as_deref().unwrap().contains("vanished"),
        "the vanished verdict is honest: {:?}",
        state.last_failure
    );
}

/// 5. THE HONEST FALLBACK: an output whose route probe found NO
///    hardware surface (BAP under BlueZ 5.79) is OwnedBySystem — the
///    software strategy serves it, the pw path is never dispatched.
#[test]
fn a_bap_output_without_a_route_surface_falls_back_to_software() {
    let st = stack();
    st.controller.note_output(
        "bt_bap",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::LeAudio,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Unknown,
            scale: None,
        },
    );
    st.controller.note_control_availability(
        "bt_bap",
        asha_audio::output_strategy::ControlAvailability::OwnedBySystem,
    );
    st.controller.set_targets(vec!["bt_bap".into()]);
    st.controller.apply(50);
    let state = state_of(&st.controller, "bt_bap");
    assert_eq!(
        state.mechanism,
        asha_audio::output_strategy::OutputMechanism::SoftwareGain,
        "no hardware claim for a route without a hardware surface"
    );
    assert!(st.pw.sink("bt_bap").is_empty(), "no pw publication");
}

/// 6. SYSTEM MODE: no pw publication — the desktop owns the volume.
#[test]
fn system_mode_makes_no_pw_mutation() {
    let st = stack();
    st.controller
        .set_mode(asha_app::app::combined_output::VolumeMode::System)
        .expect("the System transition issues no hardware writes");
    let status = st.controller.apply(70);
    assert!(status.read_only, "the System slider is read-only");
    assert!(
        st.pw.sink("bt_a2dp").is_empty(),
        "no pw-node write in System mode"
    );
}

/// 7. TWO OUTPUTS: two pw-mediated outputs publish independently.
#[test]
fn two_pw_outputs_publish_independently() {
    let st = stack();
    st.controller.note_output(
        "bt_a2dp_2",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::ClassicAudio,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((0, 127, 1)),
        },
    );
    st.controller.note_pw_mediated("bt_a2dp_2");
    st.controller.note_output_generation("bt_a2dp_2", 1);
    st.controller
        .set_targets(vec!["bt_a2dp".into(), "bt_a2dp_2".into()]);
    st.controller.apply(80);
    wait_writes(&st, "bt_a2dp", 1);
    wait_writes(&st, "bt_a2dp_2", 1);
    assert_eq!(st.pw.sink("bt_a2dp")[0].1, 102);
    assert_eq!(st.pw.sink("bt_a2dp_2")[0].1, 102);
}

/// 8. THE OVERRIDE IS CLEARED when the surface goes away: the output
///    falls back to the caller's ownership verdict (software).
#[test]
fn clearing_the_override_returns_to_the_ownership_verdict() {
    let st = stack();
    st.controller.clear_pw_mediated(
        "bt_a2dp",
        asha_audio::output_strategy::ControlAvailability::OwnedBySystem,
    );
    st.controller.apply(50);
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.mechanism,
        asha_audio::output_strategy::OutputMechanism::SoftwareGain,
        "the cleared override demotes the output to software"
    );
}

/// 9. REMOVAL BEFORE COMPLETION: a generation bump (the output's
///    node was removed / the connection cycled) between dispatch and
///    completion makes the completion STALE — it is rejected, and
///    the report never shows the dead op's verdict.
#[test]
fn removal_before_completion_rejects_the_completion() {
    let st = stack();
    st.pw.arm();
    st.controller.apply(50);
    let op = state_of(&st.controller, "bt_a2dp")
        .pending_op
        .expect("the held publish keeps the op pending");
    // The node leaves (generation bump): the held op's completion
    // will be a generation mismatch.
    st.controller.note_output_generation("bt_a2dp", 2);
    st.pw.release();
    assert_eq!(st.pw.next_completion(), "ok");
    wait_writes(&st, "bt_a2dp", 1);
    // A late manual completion with the DEAD op changes nothing: the
    // engine's identity gate rejects the old generation.
    let before = state_of(&st.controller, "bt_a2dp");
    st.controller
        .on_hardware_completion(&op, &HardwareWriteResult::Confirmed);
    let after = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        before.confirmed_raw, after.confirmed_raw,
        "the removed-generation completion changed nothing"
    );
    assert_ne!(
        after.pending_op,
        Some(op),
        "the dead op is not re-instated as pending"
    );
}

/// 10. MULTIPLE CONCURRENT OPERATIONS: two rapid applies on the same
///     output serialize on the lane. The lane's SUPERSESSION
///     contract (a queued job is drained when a newer request lands)
///     means one OR two publishes execute, depending on whether the
///     first had already started — both orders are correct, and the
///     durable channel observes EXACTLY the publishes that ran
///     (never zero, never more than two). The NEWEST op's verdict is
///     the accepted one either way.
#[test]
fn rapid_reapplies_serialize_and_the_newest_wins() {
    let st = stack();
    st.controller.apply(50);
    st.controller.apply(60);
    // At least one publish (the newest) must run; a second may have
    // run too (if the first had started before the newer landed).
    let first = st.pw.next_completion();
    assert_eq!(first, "ok", "a publish ran");
    // Whether a second publish ran is the supersession race the lane
    // owns; give it a bounded, DETERMINISTIC settle: the lane's
    // completion hop for the newest op is what the assertions wait
    // for (wait_writes), and any second completion note is drained
    // after — not slept for.
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while st
        .controller
        .output_report()
        .into_iter()
        .find(|o| o.output.sink == "bt_a2dp")
        .map(|o| o.pending_op.is_some())
        .unwrap_or(true)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    // Drain any second completion note (durable: present iff it ran).
    let second = st.pw.rx.try_recv().ok();
    let writes = st.pw.sink("bt_a2dp").len();
    assert!(
        (1..=2).contains(&writes),
        "one or two publishes ran (the lane's supersession contract): {writes}"
    );
    if second.is_some() {
        assert_eq!(second, Some("ok"));
    }
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.confirmed_raw,
        Some(76),
        "the newer request's raw is the confirmed one"
    );
    assert!(
        state.pending_op.is_none(),
        "no residue pending after the completions"
    );
}

/// 11. IMMEDIATE FAILURE: an injected backend failure fails fast —
///     the state is FailedHardware (never stuck pending), and the
///     durable channel observed the failure even though it happened
///     before anyone waited.
#[test]
fn immediate_failure_fails_fast_and_is_observed() {
    let st = stack();
    *st.pw.fail_with.lock().unwrap() = Some(asha_app::app::hw_dispatch::PwPublishError::Pw(
        asha_audio::pw::PwCallError::Other("publish refused".to_owned()),
    ));
    st.controller.apply(50);
    assert_eq!(st.pw.next_completion(), "err");
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while state_of(&st.controller, "bt_a2dp").pending_op.is_some()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    let state = state_of(&st.controller, "bt_a2dp");
    assert_eq!(
        state.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
}
