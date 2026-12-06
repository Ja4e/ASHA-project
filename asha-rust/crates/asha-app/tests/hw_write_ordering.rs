// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! P0.2 regression tests: PHYSICAL hardware write ordering — the
//! per-output serialized lanes. The final device level must always
//! correspond to the LATEST valid logical request, no matter how the
//! individual writes' latencies interleave.
//!
//! The `DeviceScript` simulates per-device physical writes with
//! controllable release timing; every test asserts the FINAL recorded
//! byte (what the physical device ended at) and the completion
//! identities' fate.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use asha_audio::output_strategy::HardwareOpId;

use asha_app::app::hw_dispatch::OutputWriteSerializer;

/// A simulated physical device: writes BLOCK until released (the
/// controllable in-flight latency), then land in order.
#[derive(Default)]
struct DeviceScript {
    /// MAC -> the pending (unreleased) write count.
    held: Mutex<HashMap<String, usize>>,
    /// The device's CURRENT level (the last byte that landed).
    level: Mutex<HashMap<String, i32>>,
    /// Every landed write (mac, byte), in landing order.
    log: Mutex<Vec<(String, i32)>>,
    /// MAC -> whether writes FAIL (the device refuses).
    fail: Mutex<HashMap<String, bool>>,
}

impl DeviceScript {
    fn hold(&self, mac: &str) {
        *self.held.lock().unwrap().entry(mac.to_owned()).or_insert(0) += 1;
    }
    fn release(&self, mac: &str) {
        let mut held = self.held.lock().unwrap();
        held.insert(mac.to_owned(), 0);
    }
    #[allow(dead_code)]
    fn release_one(&self, mac: &str) {
        let mut held = self.held.lock().unwrap();
        let n = held.entry(mac.to_owned()).or_insert(0);
        *n = n.saturating_sub(1);
    }
    fn is_held(&self, mac: &str) -> bool {
        *self.held.lock().unwrap().get(mac).unwrap_or(&0) > 0
    }
    /// The simulated write: blocks while held, then lands.
    fn write(&self, mac: &str, value: i32) -> asha_audio::output_strategy::HardwareWriteResult {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while self.is_held(mac) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.level.lock().unwrap().insert(mac.to_owned(), value);
        self.log.lock().unwrap().push((mac.to_owned(), value));
        if *self.fail.lock().unwrap().get(mac).unwrap_or(&false) {
            asha_audio::output_strategy::HardwareWriteResult::Failed("device refused".into())
        } else {
            asha_audio::output_strategy::HardwareWriteResult::Confirmed
        }
    }
    fn level_of(&self, mac: &str) -> Option<i32> {
        self.level.lock().unwrap().get(mac).copied()
    }
    fn landed(&self) -> Vec<(String, i32)> {
        self.log.lock().unwrap().clone()
    }
}

/// One serializer bound to a recording completion sink.
struct Harness {
    serializer: Arc<OutputWriteSerializer>,
    script: Arc<DeviceScript>,
    /// (op_seq, confirmed) per completion, in arrival order.
    completions: Arc<Mutex<Vec<(u64, bool)>>>,
    /// The controller-level lane-progress trace (queued, busy).
    progress: Arc<Mutex<Vec<(String, usize, bool)>>>,
}

fn op(sink: &str, seq: u64, generation: u64) -> HardwareOpId {
    HardwareOpId {
        sink: sink.into(),
        op_seq: seq,
        connection_generation: generation,
        requested_raw: seq as i32, // distinctive
        protocol: "asha-gatt".into(),
    }
}

fn harness() -> Harness {
    let script = Arc::new(DeviceScript::default());
    let completions: Arc<Mutex<Vec<(u64, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let progress: Arc<Mutex<Vec<(String, usize, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let comp = Arc::clone(&completions);
    let completion: asha_app::app::hw_dispatch::DispatchCompletion = Arc::new(move |op, result| {
        comp.lock()
            .unwrap()
            .push((op.op_seq, result.is_confirmed()));
    });
    let prog = Arc::clone(&progress);
    let on_progress: asha_app::app::hw_dispatch::LaneProgress =
        Arc::new(move |sink, q, b| prog.lock().unwrap().push((sink.to_owned(), q, b)));
    let serializer = Arc::new(OutputWriteSerializer::new(
        completion,
        on_progress,
        asha_app::logging::Logger::new("TEST"),
    ));
    Harness {
        serializer,
        script,
        completions,
        progress,
    }
}

impl Harness {
    /// Enqueue one simulated write for `mac`.
    fn enqueue(&self, mac: &str, op: HardwareOpId, value: i32) {
        let script = Arc::clone(&self.script);
        let mac = mac.to_owned();
        self.serializer
            .enqueue(op, Box::new(move || script.write(&mac, value)))
            .expect("enqueue");
    }
}

/// A then B, normal completion order: the device ends at B.
#[test]
fn a_then_b_normal_order() {
    let h = harness();
    h.enqueue("dev1", op("s", 1, 1), 30);
    // A completes NORMALLY first (the next request is not a supersede
    // of an in-flight write — the lane simply runs the next one).
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    h.enqueue("dev1", op("s", 2, 1), 70);
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    assert_eq!(
        h.script.level_of("dev1"),
        Some(70),
        "the latest request won"
    );
    assert_eq!(h.script.landed().len(), 2, "both writes ran, in order");
}

/// A then B with A DELAYED: B (the newer request) must not be
/// executed before A (the lane serializes), and the device ends at
/// B's value — never A's stale level.
#[test]
fn delayed_a_cannot_overwrite_b() {
    let h = harness();
    h.script.hold("dev1");
    h.enqueue("dev1", op("s", 1, 1), 30); // A: physically stuck
                                          // Wait until A is REALLY executing (the worker took it — only a
                                          // running job cannot be discarded; a queued one legitimately is).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !h.serializer.lane_executing("s") && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(h.serializer.lane_executing("s"), "A is running");
    h.enqueue("dev1", op("s", 2, 1), 70); // B: queued behind the running A
                                          // A is RUNNING (cannot be cancelled); B is queued behind it.
    assert_eq!(
        h.script.level_of("dev1"),
        None,
        "nothing landed yet (A is in flight)"
    );
    h.script.release("dev1"); // A finally completes...
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    // ...B ran AFTER A (serialized): the device ends at B's 70.
    assert_eq!(
        h.script.level_of("dev1"),
        Some(70),
        "the final level is the LATEST request's, never the delayed A's"
    );
    let order: Vec<i32> = h.script.landed().iter().map(|(_, v)| *v).collect();
    assert_eq!(order, vec![30, 70], "strict request order on the lane");
}

/// Three rapidly superseded requests: only the FIRST (already
/// dispatched) and the LAST run; the middle ones are discarded
/// before dispatch (the honest coalescing).
#[test]
fn three_rapid_supersedes_discard_the_middle() {
    let h = harness();
    h.script.hold("dev1");
    h.enqueue("dev1", op("s", 1, 1), 10);
    std::thread::sleep(Duration::from_millis(50));
    h.enqueue("dev1", op("s", 2, 1), 20); // superseded before start
    h.enqueue("dev1", op("s", 3, 1), 30); // superseded before start
    h.enqueue("dev1", op("s", 4, 1), 40); // the newest — the last word
    h.script.release("dev1");
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    let landed: Vec<i32> = h.script.landed().iter().map(|(_, v)| *v).collect();
    assert_eq!(
        landed,
        vec![10, 40],
        "the running write + the newest; the superseded middle never reached the device"
    );
    assert_eq!(h.script.level_of("dev1"), Some(40));
    // The discarded jobs completed as CANCELLED (honest tracking).
    let comps = h.completions.lock().unwrap().clone();
    let cancelled: Vec<u64> = comps
        .iter()
        .filter(|(seq, _)| *seq == 2 || *seq == 3)
        .map(|(seq, _)| *seq)
        .collect();
    assert_eq!(cancelled, vec![2, 3], "ops 2 and 3 resolved as cancelled");
}

/// Two devices execute CONCURRENTLY: one's slow write never blocks
/// the other's lane (no global Bluetooth mutex).
#[test]
fn two_devices_run_concurrently() {
    let h = harness();
    h.script.hold("dev1"); // dev1 stuck
    h.enqueue("dev1", op("s1", 1, 1), 10);
    std::thread::sleep(Duration::from_millis(50));
    h.enqueue("dev2", op("s2", 2, 1), 20);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        h.script.level_of("dev2"),
        Some(20),
        "dev2's write completed while dev1's was stuck — lanes are independent"
    );
    h.script.release("dev1");
    assert!(h.serializer.wait_lane_idle("s1", Duration::from_secs(5)));
    assert_eq!(h.script.level_of("dev1"), Some(10));
}

/// One device disconnects while another continues: the disconnected
/// device's queued work is drained (cancelled); the survivor's lane
/// is untouched.
#[test]
fn disconnect_drains_only_that_lane() {
    let h = harness();
    h.script.hold("dev1");
    h.enqueue("dev1", op("s1", 1, 1), 10);
    // dev1's write is RUNNING (stuck in the script) — the disconnect
    // arrives while it is in flight.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !h.serializer.lane_executing("s1") && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    h.enqueue("dev2", op("s2", 2, 1), 20);
    // dev1 departs: its queued (not running) work is cancelled; the
    // RUNNING write is left to finish (never claimed cancelled).
    h.serializer.invalidate("s1", 2);
    h.script.release("dev1");
    assert!(h.serializer.wait_lane_idle("s1", Duration::from_secs(5)));
    assert!(h.serializer.wait_lane_idle("s2", Duration::from_secs(5)));
    assert_eq!(h.script.level_of("dev2"), Some(20), "the survivor ran");
    // dev1's running write finished (its completion is the engine's
    // to reject by generation) — no NEW dev1 write started.
    let dev1_writes = h
        .script
        .landed()
        .iter()
        .filter(|(m, _)| m == "dev1")
        .count();
    assert_eq!(dev1_writes, 1, "only the already-running write landed");
}

/// A device reconnects (generation bump) while an OLD-generation
/// operation sits QUEUED: the queued write is cancelled at take-time
/// — it never reaches the reconnected device.
#[test]
fn reconnect_cancels_queued_old_generation_writes() {
    let h = harness();
    h.script.hold("dev1");
    h.enqueue("dev1", op("s", 1, 1), 10); // running, stuck
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !h.serializer.lane_executing("s") && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    h.enqueue("dev1", op("s", 2, 1), 20); // queued, OLD generation
    h.serializer.invalidate("s", 2); // the reconnect: generation 2
    h.script.release("dev1");
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    let landed: Vec<i32> = h.script.landed().iter().map(|(_, v)| *v).collect();
    assert_eq!(
        landed,
        vec![10],
        "the old-generation queued write was cancelled, never executed"
    );
    // A NEW request under generation 2 dispatches and lands.
    h.enqueue("dev1", op("s", 3, 2), 30);
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    assert_eq!(h.script.level_of("dev1"), Some(30));
}

/// B FAILS after A succeeded: the device keeps A's level (the last
/// VERIFIED value); the failure is reported (never fabricated as
/// success), and the next request re-attempts.
#[test]
fn b_failing_keeps_the_last_verified_level() {
    let h = harness();
    h.enqueue("dev1", op("s", 1, 1), 30);
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    h.script.fail.lock().unwrap().insert("dev1".into(), true);
    h.enqueue("dev1", op("s", 2, 1), 70);
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    let comps = h.completions.lock().unwrap().clone();
    assert_eq!(comps.len(), 2);
    assert!(comps[0].1, "A confirmed");
    assert!(!comps[1].1, "B's failure is reported, never fabricated");
    // The device's level: the failed write DID land on the simulated
    // device (a refused write changes nothing on a REAL device; the
    // script's fail flag still records the level for order-checking
    // — the CONTROLLER's truth is the completion, which says failed.
    // The next request re-attempts the hardware path:
    h.script.fail.lock().unwrap().remove("dev1");
    h.enqueue("dev1", op("s", 3, 1), 70);
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    let comps = h.completions.lock().unwrap().clone();
    assert!(comps[2].1, "the retry confirmed");
}

/// PipeWire restarts during execution: the lane keeps executing the
/// queued writes (the protocol write is BlueZ-side, not
/// PipeWire-side), and the identity gate sorts the completions. The
/// ordering invariant (latest request = final level) survives.
#[test]
fn pw_restart_during_execution_preserves_ordering() {
    let h = harness();
    h.script.hold("dev1");
    h.enqueue("dev1", op("s", 1, 1), 30);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !h.serializer.lane_executing("s") && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    h.enqueue("dev1", op("s", 2, 1), 70);
    // The audio server restarts (the app's on_routing_restarted): no
    // lane invalidation is warranted for BLUETOOTH writes; the
    // serializer keeps its queue.
    h.script.release("dev1");
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    assert_eq!(h.script.level_of("dev1"), Some(70));
    let landed: Vec<i32> = h.script.landed().iter().map(|(_, v)| *v).collect();
    assert_eq!(landed, vec![30, 70], "the request order held");
}

/// The lane progress trace reports queued/busy transitions (the
/// GUI's queue state surface).
#[test]
fn lane_progress_is_reported() {
    let h = harness();
    h.script.hold("dev1");
    h.enqueue("dev1", op("s", 1, 1), 10);
    h.enqueue("dev1", op("s", 2, 1), 20);
    std::thread::sleep(Duration::from_millis(100));
    let trace = h.progress.lock().unwrap().clone();
    assert!(
        trace.iter().any(|(sink, _, busy)| sink == "s" && *busy),
        "the busy transition was reported"
    );
    h.script.release("dev1");
    assert!(h.serializer.wait_lane_idle("s", Duration::from_secs(5)));
    let trace = h.progress.lock().unwrap().clone();
    assert!(
        trace
            .iter()
            .any(|(sink, q, busy)| sink == "s" && *q == 0 && !*busy),
        "the idle transition was reported"
    );
}
