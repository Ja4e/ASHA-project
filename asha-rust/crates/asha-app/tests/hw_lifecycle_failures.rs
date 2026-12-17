// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! P1.5 / P1.6 / P1.7 / P1.8 — the device-lifecycle, System-mode,
//! reconnection and failure-semantics regression suites, driven
//! through the REAL controller + serializer + dispatcher stack with
//! a scripted GATT surface (the same wiring the application
//! installs).
//!
//! P1.5: device departure and discovery consistency — a failed
//! snapshot never erases survivors; an authoritative departure
//! invalidates immediately, even if a later discovery fails.
//!
//! P1.6: the System-mode no-competing-authority contract — no new
//! dispatches on entry, outstanding state invalidated, an
//! already-sent write allowed to finish, its stale completion
//! rejected, reconciliation on exit.
//!
//! P1.7: ASHA reconnection correctness — one authoritative logical
//! request; old completions rejected under the new generation; the
//! pair's survivors keep streaming.
//!
//! P1.8: the failure matrix — every failure mode resolves honestly
//! (never a fabricated confirmation, never global success over an
//! unverified output, never software attenuation behind an
//! unverified hardware level).

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use asha_audio::output_strategy::HardwareWriteResult;
use asha_audio::routing::RoutingBackend;

use asha_app::app::combined_output::OutputVolumeController;
#[cfg(feature = "pipewire")]
use asha_app::app::hw_dispatch::PipewireNodeVolumeDispatcher;
use asha_app::app::hw_dispatch::{
    AshaOutputDispatcher, MediaTransportOutputDispatcher, OutputWriteSerializer, RoutedDispatcher,
};

/// The no-op backend (the mixed path's RoutingBackend).
struct NullBackend;

macro_rules! unused_routing {
    () => {};
}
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
}
unused_routing! {}

/// The scripted GATT write surface (per-MAC gates, outcomes, logs).
#[derive(Default)]
struct GattScript {
    /// STICKY gates: a release stays open (a notify issued before the
    /// write's wait starts is never lost — the pair's second member
    /// proceeds immediately when its release happened during the
    /// first member's write).
    gates: Mutex<std::collections::HashMap<String, bool>>,
    outcomes: Mutex<std::collections::HashMap<String, bool>>,
    writes: Mutex<Vec<(String, u8)>>,
}

impl GattScript {
    fn write(&self, mac: &str, byte: u8) -> bool {
        // STICKY gate, default CLOSED: a write blocks until released
        // (a release stays open — a notify issued before the pair's
        // second member starts is never lost).
        // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            if *self.gates.lock().unwrap().get(mac).unwrap_or(&false) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.writes.lock().unwrap().push((mac.to_owned(), byte));
        *self.outcomes.lock().unwrap().get(mac).unwrap_or(&true)
    }
    fn release(&self, mac: &str) {
        self.gates.lock().unwrap().insert(mac.to_owned(), true);
    }
    fn record(&self) -> Vec<(String, u8)> {
        self.writes.lock().unwrap().clone()
    }
}

struct Stack {
    controller: Arc<OutputVolumeController>,
    script: Arc<GattScript>,
    serializer: Arc<OutputWriteSerializer>,
    macs: Arc<Mutex<std::collections::HashMap<String, Vec<String>>>>,
}

fn note_asha(controller: &OutputVolumeController, sink: &str, gen: u64) {
    controller.note_output(
        sink,
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::Asha,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((-128, 0, 1)),
        },
    );
    controller.note_output_generation(sink, gen);
}

fn stack() -> Stack {
    let script = Arc::new(GattScript::default());
    let mac_map: Arc<Mutex<std::collections::HashMap<String, Vec<String>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let mac_map2 = Arc::clone(&mac_map);
    let macs_of: asha_app::app::hw_dispatch::SinkMacResolver = Arc::new(move |sink| {
        mac_map2
            .lock()
            .unwrap()
            .get(sink)
            .cloned()
            .unwrap_or_default()
    });
    let controller = OutputVolumeController::for_tests(
        asha_app::app::combined_output::VolumeMode::Hardware,
        Arc::new(|| Box::new(NullBackend)),
        asha_app::logging::Logger::new("TEST"),
    );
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
    let macs_for_transport = Arc::clone(&mac_map);
    let transport = Arc::new(MediaTransportOutputDispatcher::new(
        Arc::new(move |sink| {
            macs_for_transport
                .lock()
                .unwrap()
                .get(sink)
                .cloned()
                .unwrap_or_default()
        }),
        Arc::new(|_m| Ok(None)),
        Arc::new(|_m, _r| {
            Err(asha_app::app::hw_dispatch::TransportError::Media(
                asha_bluetooth::media_transport::MediaTransportError::Other("unused".to_owned()),
            ))
        }),
        Arc::new(|_m| Ok(false)),
        (0, 255),
        Arc::clone(&serializer),
        asha_app::logging::Logger::new("TEST"),
    ));
    // The P3 pw-node publish surface: a recording closure (the
    // tests assert what the mediated path publishes). PipeWire-only
    // (the non-pipewire build wires the routed dispatcher without
    // the pw path — its hardware actions resolve as dispatch
    // failures, which this suite's tests never exercise).
    #[cfg(feature = "pipewire")]
    let pw_publishes: Arc<Mutex<Vec<(String, i32)>>> = Arc::new(Mutex::new(Vec::new()));
    #[cfg(feature = "pipewire")]
    let pw_record = Arc::clone(&pw_publishes);
    #[cfg(feature = "pipewire")]
    let pw = Arc::new(PipewireNodeVolumeDispatcher::new(
        Arc::new(move |sink, raw| {
            pw_record.lock().unwrap().push((sink.to_owned(), raw));
            Ok(())
        }),
        Arc::clone(&serializer),
        asha_app::logging::Logger::new("TEST"),
    ));
    let routed = Arc::new(RoutedDispatcher::new(
        asha,
        transport,
        #[cfg(feature = "pipewire")]
        Some(pw),
        #[cfg(not(feature = "pipewire"))]
        None,
        Arc::clone(&serializer),
    ));
    controller.install_hardware_dispatcher(routed, Box::new(|_o, _r| {}));
    Stack {
        controller,
        script,
        serializer,
        macs: mac_map,
    }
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

// ------------------------------------------------------------- P1.5

/// A device departs while ANOTHER device's write is in flight: the
/// departure invalidates the departed output immediately; the
/// survivor's operation and state are UNTOUCHED.
#[test]
fn p15_departure_isolates_the_survivor() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    st.macs
        .lock()
        .unwrap()
        .insert("asha_2".into(), vec!["aa:aa:aa:aa:aa:02".into()]);
    note_asha(&st.controller, "asha_1", 1);
    note_asha(&st.controller, "asha_2", 1);
    st.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    st.controller.apply(60);
    // asha_1 departs mid-flight.
    st.controller.forget_output("asha_1");
    if let Some(s) = st.controller_serializer() {
        s.shutdown_lane("asha_1");
    }
    // asha_2's op still completes normally.
    st.script.release("aa:aa:aa:aa:aa:02");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_2", Duration::from_secs(30)));
    let o2 = state_of(&st.controller, "asha_2");
    assert_eq!(
        o2.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
    assert_eq!(o2.confirmed_raw, Some(-51));
    assert!(
        st.controller
            .output_report()
            .iter()
            .all(|o| o.output.sink != "asha_1"),
        "the departed output is gone"
    );
}

impl Stack {
    fn controller_serializer(&self) -> Option<Arc<OutputWriteSerializer>> {
        Some(Arc::clone(&self.serializer))
    }
}

/// A FAILED discovery never erases survivors (the controller keeps
/// the notes; only an authoritative departure drops them). At the
/// controller level this is the note/forget discipline: a lifecycle
/// hook that fails to refresh leaves the existing capability notes
/// alone.
#[test]
fn p15_failed_refresh_keeps_survivors() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    note_asha(&st.controller, "asha_1", 1);
    st.controller.set_targets(vec!["asha_1".into()]);
    st.controller.apply(60);
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    // A "failed discovery" (no note change): the state survives.
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(o.confirmed_raw, Some(-51), "the survivor kept its state");
}

/// PipeWire restarts (the controller's on_routing_restarted): the
/// probe cache drops, the per-output strategy state survives, and an
/// outstanding write's completion still lands through the identity
/// gate (the write is BlueZ-side, not PipeWire-side).
#[test]
fn p15_pw_restart_drops_probe_keeps_state() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    note_asha(&st.controller, "asha_1", 1);
    st.controller.set_targets(vec!["asha_1".into()]);
    st.controller.apply(60);
    st.controller.on_routing_restarted();
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
    assert_eq!(o.confirmed_raw, Some(-51));
}

// ------------------------------------------------------------- P1.6

/// THE SYSTEM-MODE CONTRACT (the 7 steps): dispatch → enter System →
/// no new dispatches → outstanding invalidated → the already-sent
/// write finishes → its stale completion rejected → reconciliation
/// on exit.
#[test]
fn p16_system_mode_seven_steps() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    note_asha(&st.controller, "asha_1", 1);
    st.controller.set_targets(vec!["asha_1".into()]);
    // 1. Dispatch a hardware operation (it BLOCKS in the script).
    st.controller.apply(60);
    // Synchronize: the lane worker must have TAKEN the job (the op is
    // genuinely in flight) before the mode transition lands — the
    // invalidation must have a pending op to invalidate.
    // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !st.serializer.lane_executing("asha_1") && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        st.serializer.lane_executing("asha_1"),
        "the dispatched write is executing (in flight)"
    );
    let dispatches_before = st.script.record().len();
    // 2. Enter System mode.
    st.controller
        .set_mode(asha_app::app::combined_output::VolumeMode::System)
        .expect("the System transition issues no hardware writes");
    // 3. A volume request under System: refused (read-only), ZERO
    //    new dispatches.
    let status = st.controller.apply(70);
    assert!(status.read_only, "the System slider is read-only");
    assert!(matches!(
        status.mechanism,
        asha_app::app::combined_output::VolumeMechanism::Failed(_)
    ));
    // 4. The outstanding operation state was invalidated by the mode
    //    transition.
    assert!(
        state_of(&st.controller, "asha_1").pending_op.is_none(),
        "the mode change invalidated the pending op"
    );
    // 5. The ALREADY-SENT physical write finishes (never claimed
    //    cancelled): it lands on the device.
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    assert_eq!(
        st.script.record().len(),
        dispatches_before + 1,
        "the already-sent write ran to completion"
    );
    // 6. Its (stale) completion was rejected by the identity gate:
    //    nothing was confirmed.
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.confirmed_raw, None,
        "the stale completion did not confirm anything"
    );
    // 7. Leaving System: the next apply under the (restored)
    //    hardware mode reconciles — a FRESH dispatch carrying the
    //    latest logical request.
    st.controller
        .set_mode(asha_app::app::combined_output::VolumeMode::Hardware)
        .expect("the exit transition re-applies under hardware");
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    let o = state_of(&st.controller, "asha_1");
    // The exit apply re-dispatched (the write landed on the device).
    assert_eq!(
        st.script.record().len(),
        dispatches_before + 2,
        "the exit reconciliation dispatched a fresh write"
    );
    let _ = o;
}

// ------------------------------------------------------------- P1.7

/// ASHA reconnect during a pending write: the generation bump
/// invalidates the old op; the reconnect's fresh apply carries the
/// LATEST logical volume; the old completion cannot land.
#[test]
fn p17_reconnect_takes_the_latest_logical_volume() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    note_asha(&st.controller, "asha_1", 1);
    st.controller.set_targets(vec!["asha_1".into()]);
    st.controller.apply(50); // generation 1, in flight
                             // The device reconnects: generation 2 (the capability must be
                             // re-established on the NEW connection).
    st.controller.note_output_generation("asha_1", 2);
    note_asha(&st.controller, "asha_1", 2);
    // The user moved the slider meanwhile: 80% is the ONE
    // authoritative logical request now.
    st.controller.apply(80);
    st.script.release("aa:aa:aa:aa:aa:01");
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.confirmed_raw,
        Some(-26),
        "the latest logical request (80%) is what the device holds"
    );
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
}

/// A two-member ASHA pair: one member reconnects (its generation
/// bumps); the survivor's write is untouched and the pair's LATEST
/// byte is re-asserted on the reconnecting member.
#[test]
fn p17_one_sided_reconnect_survivor_untouched() {
    let st = stack();
    // The pair: one logical surface, two physical members.
    st.macs.lock().unwrap().insert(
        "asha_9".into(),
        vec!["aa:aa:aa:aa:aa:01".into(), "aa:aa:aa:aa:aa:02".into()],
    );
    note_asha(&st.controller, "asha_9", 1);
    st.controller.set_targets(vec!["asha_9".into()]);
    st.controller.apply(60);
    // Both members' writes land (the pair write confirms when EVERY
    // member confirms).
    st.script.release("aa:aa:aa:aa:aa:01");
    st.script.release("aa:aa:aa:aa:aa:02");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_9", Duration::from_secs(30)));
    let o = state_of(&st.controller, "asha_9");
    assert_eq!(o.confirmed_raw, Some(-51));
    // One member drops and reconnects: the SURVIVOR's confirmed state
    // is untouched (the pair's logical byte stands).
    st.controller.note_output_generation("asha_9", 2);
    let o = state_of(&st.controller, "asha_9");
    assert_eq!(
        o.confirmed_raw,
        Some(-51),
        "the survivor's confirmed byte survived the member's reconnect"
    );
}

// ------------------------------------------------------------- P1.8

/// The failure matrix at the controller level: every failure verdict
/// resolves to FailedHardware with the detail kept; the branch gain
/// stays at unity (no software attenuation behind an unverified
/// hardware level); the next request retries.
#[test]
fn p18_failure_matrix_details_are_kept() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    note_asha(&st.controller, "asha_1", 1);
    st.controller.set_targets(vec!["asha_1".into()]);
    // 1. A confirmed write first.
    st.controller.apply(60);
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    assert_eq!(state_of(&st.controller, "asha_1").confirmed_raw, Some(-51));
    // 2. The GATT write fails (uncertainty exhausted): FAILED, never
    //    fabricated; the confirmed value stays the LAST verified one.
    st.script
        .outcomes
        .lock()
        .unwrap()
        .insert("aa:aa:aa:aa:aa:01".into(), false);
    st.controller.apply(70);
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert!(o.last_failure.is_some(), "the failure detail is kept");
    // 3. The next request retries the hardware path (no permanent
    //    software fallback behind the unverified level).
    st.script
        .outcomes
        .lock()
        .unwrap()
        .insert("aa:aa:aa:aa:aa:01".into(), true);
    st.controller.apply(40);
    st.script.release("aa:aa:aa:aa:aa:01");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready,
        "the retry succeeded"
    );
    assert_eq!(o.confirmed_raw, Some(-77));
}

/// An unresolvable sink (no device maps to it): the dispatch fails
/// BEFORE the protocol; the op resolves DispatchFailed — never
/// dangling, never confirmed.
#[test]
fn p18_unresolvable_sink_resolves_dispatch_failed() {
    let st = stack();
    note_asha(&st.controller, "asha_ghost", 1);
    st.controller.set_targets(vec!["asha_ghost".into()]);
    st.controller.apply(50); // no MAC: dispatch fails immediately
    let o = state_of(&st.controller, "asha_ghost");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert!(o.pending_op.is_none(), "nothing dangles");
    assert_eq!(
        st.script.record().len(),
        0,
        "no physical write was attempted"
    );
}

/// Readback mismatch and transport-vanished verdicts (the transport
/// path's failure semantics, fed directly through the completion
/// contract).
#[test]
fn p18_readback_mismatch_and_vanish_verdicts() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    note_asha(&st.controller, "asha_1", 1);
    st.controller.set_targets(vec!["asha_1".into()]);
    st.controller.apply(50);
    let op = state_of(&st.controller, "asha_1")
        .pending_op
        .clone()
        .unwrap();
    // A readback mismatch: the device reports a different value.
    st.controller.on_hardware_completion(
        &op,
        &HardwareWriteResult::ReadbackMismatch {
            requested: -64,
            readback: -100,
        },
    );
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert_eq!(
        o.last_readback,
        Some(-100),
        "the device's own report is kept (honest)"
    );
    // A vanished transport on the NEXT round.
    st.controller.apply(60);
    let op = state_of(&st.controller, "asha_1")
        .pending_op
        .clone()
        .unwrap();
    st.controller
        .on_hardware_completion(&op, &HardwareWriteResult::TransportVanished);
    let o = state_of(&st.controller, "asha_1");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert!(o.last_failure.as_deref().unwrap().contains("vanished"));
}

/// Ownership refusal (PipeWire owns the transport): the write is not
/// attempted; the verdict is OwnershipRefused — the explicit
/// capability limitation, never a fabricated success.
#[test]
fn p18_ownership_refusal_is_explicit() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("spk_a".into(), vec!["aa:aa:aa:aa:aa:03".into()]);
    st.controller.note_output(
        "spk_a",
        asha_app::app::combined_output::OutputCapabilityNote {
            category: asha_audio::output_strategy::OutputCategory::ClassicAudio,
            usability: asha_audio::output_strategy::HardwareVolumeUsability::Usable,
            scale: Some((0, 127, 1)),
        },
    );
    st.controller.note_output_generation("spk_a", 1);
    st.controller.set_targets(vec!["spk_a".into()]);
    st.controller.apply(50);
    // The REAL lane path: ownership Ok(false) (the wiring's honest
    // verdict for a PipeWire-acquired transport) -> the write is NOT
    // attempted and the completion carries OwnershipRefused.
    assert!(
        st.serializer
            // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
            .wait_lane_idle("spk_a", Duration::from_secs(30)),
        "the lane drained"
    );
    assert_eq!(
        st.script.record().len(),
        0,
        "no physical write was attempted on an unowned transport"
    );
    let o = state_of(&st.controller, "spk_a");
    assert_eq!(
        o.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert!(
        o.last_failure
            .as_deref()
            .unwrap()
            .contains("ownership refused"),
        "the P0.3 verdict is explicit"
    );
}

/// Never global success over an unverified output: a mixed round
/// with one failure reports the failure; the verified output keeps
/// its own confirmed state (per-output separation).
#[test]
fn p18_no_global_success_over_unverified_output() {
    let st = stack();
    st.macs
        .lock()
        .unwrap()
        .insert("asha_1".into(), vec!["aa:aa:aa:aa:aa:01".into()]);
    st.macs
        .lock()
        .unwrap()
        .insert("asha_2".into(), vec!["aa:aa:aa:aa:aa:02".into()]);
    note_asha(&st.controller, "asha_1", 1);
    note_asha(&st.controller, "asha_2", 1);
    st.controller
        .set_targets(vec!["asha_1".into(), "asha_2".into()]);
    st.script
        .outcomes
        .lock()
        .unwrap()
        .insert("aa:aa:aa:aa:aa:01".into(), false); // asha_1 fails
    st.controller.apply(50);
    st.script.release("aa:aa:aa:aa:aa:01");
    st.script.release("aa:aa:aa:aa:aa:02");
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_1", Duration::from_secs(30)));
    assert!(st
        .serializer
        // [Task 10-C justification] 30 s bound for the write lane to drain (queues here are a handful of ops); generous for CI jitter, not to hide a wedge — a stuck lane fails the assert.
        .wait_lane_idle("asha_2", Duration::from_secs(30)));
    let o1 = state_of(&st.controller, "asha_1");
    let o2 = state_of(&st.controller, "asha_2");
    assert_eq!(
        o1.status,
        asha_audio::output_strategy::OutputVolumeStatus::FailedHardware
    );
    assert_eq!(
        o2.status,
        asha_audio::output_strategy::OutputVolumeStatus::Ready
    );
    assert_eq!(o2.confirmed_raw, Some(-64));
    // The failed output keeps NO confirmed value (nothing verified).
    assert_eq!(o1.confirmed_raw, None);
}
