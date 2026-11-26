// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stream-recovery tests: the recovery
//! Sequence, the readiness-generation invariants, both triggers'
//! Independence, retry budgets and the hold-failure policies — with a
//! Real unix-socket mock sink (forwarding) and scriptable writer
//! Outcomes (GATT).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_app::app::forwarding::{ForwardingGate, ForwardingHoldSettings};
use asha_app::app::stream_control::{
    run_with_retry, AshaWriter, ConnectedDevices, FinalOutcome, OperationRetryPolicy,
    StreamControlEngine, StreamControlSettings, WriteResult,
};

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

/// Scriptable GATT writer: records every (mac, payload); the outcome
/// For each attempt comes from a queue (default Confirmed). A queue
/// Entry "BLOCK:<channel>" parks until the matching channel fires.
/// (mac, payload) of one GATT write.
type WriteCall = (String, Vec<u8>);

#[derive(Clone, Default)]
struct FakeWriter {
    calls: Arc<Mutex<Vec<WriteCall>>>,
    outcomes: Arc<Mutex<Vec<String>>>,
    channels: Arc<Mutex<Vec<(String, crossbeam_test::Oneshot)>>>,
}

mod crossbeam_test {
    // A minimal oneshot channel for test coordination.
    use std::sync::Arc;
    #[derive(Clone)]
    pub struct Oneshot(Arc<std::sync::Mutex<bool>>, Arc<std::sync::Condvar>);
    impl Oneshot {
        pub fn new() -> Self {
            Self(
                Arc::new(std::sync::Mutex::new(false)),
                Arc::new(std::sync::Condvar::new()),
            )
        }
        pub fn fire(&self) {
            *self.0.lock().unwrap() = true;
            self.1.notify_all();
        }
        pub fn wait(&self) {
            let mut g = self.0.lock().unwrap();
            while !*g {
                g = self.1.wait(g).unwrap();
            }
        }
    }
}

impl FakeWriter {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    fn next_outcome(&self) -> String {
        let mut q = self.outcomes.lock().unwrap();
        if q.is_empty() {
            "Confirmed".into()
        } else {
            q.remove(0)
        }
    }
}

impl AshaWriter for FakeWriter {
    fn write_asha(&self, mac: &str, payload: &[u8], _timeout: f64) -> WriteResult {
        let outcome = self.next_outcome();
        if let Some(ch) = outcome.strip_prefix("BLOCK:") {
            let ch: crossbeam_test::Oneshot = self
                .channels
                .lock()
                .unwrap()
                .iter()
                .find(|(name, _)| name == ch)
                .map(|(_, c)| c.clone())
                .expect("channel registered");
            ch.wait();
            self.calls
                .lock()
                .unwrap()
                .push((mac.to_string(), payload.to_vec()));
            return WriteResult::Confirmed;
        }
        self.calls
            .lock()
            .unwrap()
            .push((mac.to_string(), payload.to_vec()));
        match outcome.as_str() {
            "Confirmed" => WriteResult::Confirmed,
            "Failed" => WriteResult::Failed("definitive failure".into()),
            "Uncertain" => WriteResult::Uncertain("timeout".into()),
            other => panic!("unknown scripted outcome {other:?}"),
        }
    }
    fn other_state_for(&self, _mac: &str) -> u8 {
        0
    }
}

#[derive(Default)]
struct FakeDevices {
    connected: Mutex<Vec<(String, String)>>,
}
impl ConnectedDevices for FakeDevices {
    fn list_connected(&self) -> Vec<(String, String)> {
        self.connected.lock().unwrap().clone()
    }
    fn is_connected(&self, mac: &str) -> bool {
        self.connected.lock().unwrap().iter().any(|(m, _)| m == mac)
    }
}

// A mock control sink with the native grammar (minimal but exact for
// The commands the engine drives: HOLD/RELEASE/STATE/STREAM/RESTART).
struct MockSink {
    path: String,
    commands: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    script: Arc<Mutex<Vec<String>>>,
    held: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    stream_control: Arc<AtomicBool>,
}

impl MockSink {
    fn start(dir: &std::path::Path) -> Arc<Self> {
        let path = dir.join("control.sock").to_string_lossy().into_owned();
        let listener = UnixListener::bind(&path).expect("bind");
        let sink = Arc::new(Self {
            path,
            commands: Arc::new(Mutex::new(Vec::new())),
            connections: Arc::new(AtomicUsize::new(0)),
            script: Arc::new(Mutex::new(Vec::new())),
            held: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(1)),
            stream_control: Arc::new(AtomicBool::new(true)),
        });
        let s = Arc::clone(&sink);
        std::thread::Builder::new()
            .name("mock-sink".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    s.connections.fetch_add(1, Ordering::SeqCst);
                    s.serve(stream);
                }
            })
            .unwrap();
        sink
    }

    fn serve(&self, stream: UnixStream) {
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let req = line.trim().to_uppercase();
            self.commands.lock().unwrap().push(req.clone());
            {
                let mut script = self.script.lock().unwrap();
                if let Some(pos) = script
                    .iter()
                    .position(|e| e.split_once("->").is_some_and(|(c, _)| c == req))
                {
                    let entry = script.remove(pos);
                    let reply = entry.split_once("->").unwrap().1.to_string();
                    if reply != "__NO_REPLY__" {
                        let _ = reader.get_mut().write_all(format!("{reply}\n").as_bytes());
                    }
                    continue;
                }
            }
            let reply = if req == "PING" {
                "OK PONG".to_string()
            } else if req == "STATE" {
                if self.held.load(Ordering::SeqCst) {
                    format!("OK HELD GEN {}", self.generation.load(Ordering::SeqCst))
                } else {
                    format!("OK OPEN GEN {}", self.generation.load(Ordering::SeqCst))
                }
            } else if req == "HOLD" {
                self.held.store(true, Ordering::SeqCst);
                let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                format!("OK HELD GEN {gen}")
            } else if req == "RELEASE" {
                self.held.store(false, Ordering::SeqCst);
                let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                format!("OK OPEN GEN {gen}")
            } else if req == "STREAM" {
                if !self.stream_control.load(Ordering::SeqCst) {
                    "ERR NO_STREAM_CONTROL".to_string()
                } else {
                    format!(
                        "OK STREAM STOPPED GEN {} DEVICES 2",
                        self.generation.load(Ordering::SeqCst)
                    )
                }
            } else if req == "RESTART" {
                if !self.stream_control.load(Ordering::SeqCst) {
                    "ERR NO_STREAM_CONTROL".to_string()
                } else {
                    let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                    // The restart transitions the stream; subscribers
                    // See the new state through their snapshots.
                    format!("OK RESTART ACCEPTED GEN {gen}")
                }
            } else {
                "ERR EMPTY".to_string()
            };
            let _ = reader.get_mut().write_all(format!("{reply}\n").as_bytes());
        }
    }
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "p121_rec_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A resolver built from a JSON config: the retry knobs are
/// Deterministic per test.
fn resolver_with(json: serde_json::Value) -> asha_config::resolver::ConfigResolver {
    use std::collections::HashMap;
    let dir = temp_dir("cfg");
    let file = dir.join("config.json");
    std::fs::write(&file, serde_json::to_string(&json).unwrap()).unwrap();
    let mut cli = HashMap::new();
    cli.insert(
        "config_file".to_string(),
        serde_json::json!(file.to_str().unwrap()),
    );
    let loader = asha_config::loader::ConfigLoader::new(Some(cli), None, None, None).unwrap();
    asha_config::resolver::ConfigResolver::new(loader)
}

fn base_config() -> serde_json::Value {
    serde_json::json!({
        "RETRY": {
            "START_ENABLED": true, "START_MAX_RETRIES": 0, "START_DELAY_S": 0.01,
            "STOP_ENABLED": true, "STOP_MAX_RETRIES": 0, "STOP_DELAY_S": 0.01,
        }
    })
}

fn gate_settings(path: &str) -> ForwardingHoldSettings {
    ForwardingHoldSettings {
        enabled: true,
        socket_path: path.to_string(),
        request_timeout: 1.0,
        reconnect_cooldown: 0.05,
        ready_mode: "events".into(),
        ready_timeout: 2.0,
        ready_poll_interval: 0.05,
        restart_via: "gatt".into(),
        on_hold_failure: "abort".into(),
        release_on_shutdown: true,
        worker_join_timeout: 2.0,
    }
}

fn default_settings() -> StreamControlSettings {
    StreamControlSettings {
        stop_min_pause_seconds: 0.0,
        ..StreamControlSettings::default()
    }
}

fn one_device() -> Arc<FakeDevices> {
    let d = Arc::new(FakeDevices::default());
    d.connected
        .lock()
        .unwrap()
        .push(("AA:BB:CC:DD:EE:01".into(), "LeftAid".into()));
    d
}

fn wait_until(deadline_ms: u64, check: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(deadline_ms);
    while std::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    check()
}

// ---------------------------------------------------------------------------
// The recovery sequence
// ---------------------------------------------------------------------------

// 1. Full gatt-mode sequence: acknowledged HOLD -> Stop write -> Start
// Write -> RELEASE acknowledged. The order is exactly the Python
// Engine's.
#[test]
fn recovery_sequence_hold_stop_start_release() {
    let dir = temp_dir("seq");
    let sink = MockSink::start(&dir);
    let gate = Arc::new(ForwardingGate::new(
        gate_settings(&sink.path),
        asha_app::logging::Logger::new("F"),
    ));
    let writer = FakeWriter::new();
    let devices = one_device();
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        Some(gate),
        writer.clone(),
        devices,
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );

    engine.request_stream_recovery("manual");
    assert!(wait_until(3000, || {
        sink.commands
            .lock()
            .unwrap()
            .last()
            .is_some_and(|c| c == "RELEASE")
    }));

    let cmds = sink.commands.lock().unwrap().clone();
    assert_eq!(cmds, vec!["HOLD", "RELEASE"], "HOLD precedes RELEASE");
    let calls = writer.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "one Stop and one Start");
    assert_eq!(
        calls[0].1,
        vec![2u8],
        // B: the registry/Python default ASHA_CONTROL
        // OPCODE_STOP is 2; the old vec![0u8] pinned the pre-fix
        // Struct fallback.
        "the Stop payload is the single opcode byte"
    );
    assert_eq!(
        calls[1].1.len(),
        5,
        "the Start payload is five protocol bytes"
    );
    assert!(!sink.held.load(Ordering::SeqCst), "the gate was released");
    assert!(!engine.recovery_in_flight());
    engine.shutdown();
}

// 2. A failed Start NEVER releases: the gate stays held and the
// Failure is reported (recovery_in_flight cleared).
#[test]
fn no_release_after_a_failed_start() {
    let dir = temp_dir("failstart");
    let sink = MockSink::start(&dir);
    let gate = Arc::new(ForwardingGate::new(
        gate_settings(&sink.path),
        asha_app::logging::Logger::new("F"),
    ));
    let writer = FakeWriter::new();
    //: RETRY.START_MAX_RETRIES resolves to the registry
    // Default 3 (the pre-fix dotted-key bug disabled retries), so a
    // DEFINITIVELY failed Start is 1 + 3 failed attempts — the gate
    // Must stay held through the whole retry budget (a single
    // Transient failure is retried and would legitimately succeed,
    // Queue-exhausted writes answer Confirmed).
    *writer.outcomes.lock().unwrap() = vec![
        "Confirmed".into(),
        "Failed".into(),
        "Failed".into(),
        "Failed".into(),
        "Failed".into(),
    ];
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        Some(gate),
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );

    engine.request_stream_recovery("manual");
    assert!(wait_until(3000, || !engine.recovery_in_flight()));
    assert!(
        sink.held.load(Ordering::SeqCst),
        "the gate stays held after a failed Start"
    );
    let cmds = sink.commands.lock().unwrap().clone();
    assert_eq!(cmds, vec!["HOLD"], "no RELEASE was ever sent");
    engine.shutdown();
}

// 3. A stale recovery never releases: a newer request that supersedes
// Mid-flight owns the gate decision. The older recovery's Start
// Blocks until the newer request exists; its eventual confirmation
// Is completion-isolated (no release, no state publication).
#[test]
fn stale_recovery_never_releases() {
    let dir = temp_dir("stale");
    let sink = MockSink::start(&dir);
    let gate = Arc::new(ForwardingGate::new(
        gate_settings(&sink.path),
        asha_app::logging::Logger::new("F"),
    ));
    let writer = FakeWriter::new();
    let start_gate = crossbeam_test::Oneshot::new();
    writer
        .channels
        .lock()
        .unwrap()
        .push(("older-start".to_string(), start_gate.clone()));
    // Outcomes: older stop (Confirmed), older start (BLOCK), newer
    // Stop (Confirmed), newer start (Confirmed).
    *writer.outcomes.lock().unwrap() = vec![
        "Confirmed".into(),
        "BLOCK:older-start".into(),
        "Confirmed".into(),
        "Confirmed".into(),
    ];
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        Some(gate),
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );

    engine.request_stream_recovery("older");
    // The older recovery reaches its Start and parks there.
    assert!(
        wait_until(3000, || writer.calls.lock().unwrap().len() == 1),
        "the older recovery completed its stop and is parked at the start"
    );
    // A newer request supersedes.
    engine.request_stream_recovery("newer");
    std::thread::sleep(Duration::from_millis(100));
    // Release the parked start: the older recovery finishes but its
    // Generation is stale — no release.
    start_gate.fire();
    assert!(wait_until(4000, || !engine.recovery_in_flight()));

    let cmds = sink.commands.lock().unwrap().clone();
    // The older recovery held the gate and never released (its
    // Generation went stale mid-flight); the newer recovery adopted
    // The still-held gate (the Python contract: held_by_us is True
    // -> held_ok without a second hold) and released it exactly once.
    assert_eq!(
        cmds,
        vec!["HOLD", "RELEASE"],
        "exactly one HOLD and one RELEASE; the stale recovery sent nothing: {cmds:?}"
    );
    assert!(!sink.held.load(Ordering::SeqCst));
    let calls = writer.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 4, "both recoveries wrote stop+start");
    engine.shutdown();
}

// 4. The unacknowledged hold aborts the recovery (ON_HOLD_FAILURE=abort):
// No GATT writes at all.
#[test]
fn unacknowledged_hold_aborts_the_recovery() {
    let dir = temp_dir("holdfail");
    let sink = MockSink::start(&dir);
    *sink.script.lock().unwrap() = vec!["HOLD->ERR BUSY".into()];
    let gate = Arc::new(ForwardingGate::new(
        gate_settings(&sink.path),
        asha_app::logging::Logger::new("F"),
    ));
    let writer = FakeWriter::new();
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        Some(gate),
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );

    engine.request_stream_recovery("manual");
    assert!(wait_until(3000, || !engine.recovery_in_flight()));
    assert!(
        writer.calls.lock().unwrap().is_empty(),
        "an aborted recovery never writes"
    );
    assert!(!sink.held.load(Ordering::SeqCst), "the sink was never held");
    engine.shutdown();
}

// 5. ON_HOLD_FAILURE=proceed: the recovery continues WITHOUT the gate
// (stop + start still happen, no release).
#[test]
fn hold_failure_proceed_policy_continues_without_the_gate() {
    let dir = temp_dir("proceed");
    let sink = MockSink::start(&dir);
    *sink.script.lock().unwrap() = vec!["HOLD->ERR BUSY".into()];
    let mut gs = gate_settings(&sink.path);
    gs.on_hold_failure = "proceed".into();
    let gate = Arc::new(ForwardingGate::new(gs, asha_app::logging::Logger::new("F")));
    let writer = FakeWriter::new();
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        Some(gate),
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );

    engine.request_stream_recovery("manual");
    assert!(wait_until(3000, || writer.calls.lock().unwrap().len() == 2));
    assert!(!sink.held.load(Ordering::SeqCst));
    engine.shutdown();
}

// 6. The native restart path: RESTART through the sink, event-driven
// Readiness against the hold baseline, release after Ready.
#[test]
fn native_restart_path_uses_the_sink_lifecycle() {
    let dir = temp_dir("native");
    let sink = MockSink::start(&dir);
    // After the subscribe snapshot (STOPPED at the post-RESTART
    // Generation), one STREAMING event at that same generation beats
    // The hold baseline.
    let mut gs = gate_settings(&sink.path);
    gs.restart_via = "native".into();
    // Snapshot state depends on the mock's fixed STOPPED; the
    // Generation at subscribe time (post-RESTART) already beats the
    // Baseline, but the state is STOPPED, so one STREAMING event is
    // Scripted.
    // The mock's events arrive only at SUBSCRIBE time: drive them via
    // The script reply stream instead — simplest: rely on the
    // Snapshot itself being STOPPED and give the sink a scripted
    // STREAM reply for the baseline query? No: restart_via=native
    // Takes the baseline from mark_stream_baseline (a STREAM query)
    // At hold time.
    // Baseline query (STREAM) -> the grammar's STOPPED at gen G1.
    // RESTART bumps to G2. The subscription snapshot: STOPPED at G2
    // (generation beats the baseline but the state is not STREAMING).
    // One scripted event at G2 STREAMING makes it ready — but this
    // Minimal sink has no event push; use READY_MODE=poll instead:
    // Poll sees STREAM -> STOPPED forever, which would time out.
    // Instead: extend the script so the POST-restart STREAM query
    // (poll mode) answers STREAMING. Switch to poll mode and script
    // The second STREAM reply.
    gs.ready_mode = "poll".into();
    gs.ready_poll_interval = 0.05;
    gs.ready_timeout = 2.0;
    *sink.script.lock().unwrap() = vec![
        // Resolve_restart_mode's probe and mark_stream_baseline's
        // Query (at hold): LOW generations, so the post-RESTART
        // STREAMING (GEN 99) beats the baseline.
        "STREAM->OK STREAM STOPPED GEN 3 DEVICES 2".into(),
        "STREAM->OK STREAM STOPPED GEN 3 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 99 DEVICES 2".into(),
    ];
    let gate = Arc::new(ForwardingGate::new(gs, asha_app::logging::Logger::new("F")));
    let writer = FakeWriter::new();
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        Some(gate),
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );

    engine.request_stream_recovery("manual");
    assert!(wait_until(4000, || {
        sink.commands
            .lock()
            .unwrap()
            .contains(&"RELEASE".to_string())
    }));
    let cmds = sink.commands.lock().unwrap().clone();
    let hold_pos = cmds.iter().position(|c| c == "HOLD").unwrap();
    let restart_pos = cmds.iter().position(|c| c == "RESTART").unwrap();
    let release_pos = cmds.iter().position(|c| c == "RELEASE").unwrap();
    assert!(
        hold_pos < restart_pos && restart_pos < release_pos,
        "HOLD -> RESTART -> RELEASE"
    );
    assert!(!sink.held.load(Ordering::SeqCst));
    engine.shutdown();
}

// ---------------------------------------------------------------------------
// Triggers (.4) — both independently configurable
// ---------------------------------------------------------------------------

// 7. RESTART_AFTER_STOP only: the deferred stop fires, is confirmed,
// And the recovery follows. No transition trigger involved.
#[test]
fn stop_trigger_fires_after_an_acknowledged_stop() {
    let writer = FakeWriter::new();
    let mut settings = default_settings();
    settings.restart_after_stop = true;
    settings.restart_on_streaming_to_paused = false;
    settings.stop_min_pause_seconds = 0.02;
    let engine = StreamControlEngine::new(
        settings,
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    // Session baseline first.
    engine.on_stream_state("STREAMING");
    engine.on_stream_state("PAUSED");
    assert!(
        wait_until(3000, || writer.calls.lock().unwrap().len() >= 2),
        "the stop dispatched and the recovery's stop+start followed"
    );
    let calls = writer.calls.lock().unwrap().clone();
    // B: registry/Python OPCODE_STOP default is 2 (the old
    // Assertion pinned the pre-fix fallback 0).
    assert_eq!(calls[0].1, vec![2u8], "the deferred stop wrote first");
    assert!(
        calls.len() >= 3,
        "stop + recovery (stop + start): {calls:?}"
    );
    engine.shutdown();
}

// 8. RESTART_ON_STREAMING_TO_PAUSED only: the genuine transition
// Triggers the recovery directly; the recovery's internal stop does
// NOT re-trigger (exactly one cycle).
#[test]
fn paused_trigger_fires_on_the_genuine_transition() {
    let writer = FakeWriter::new();
    let mut settings = default_settings();
    settings.restart_after_stop = false;
    settings.restart_on_streaming_to_paused = true;
    settings.stop_min_pause_seconds = 0.0;
    let engine = StreamControlEngine::new(
        settings,
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    engine.on_stream_state("STREAMING"); // baseline
    engine.on_stream_state("PAUSED"); // genuine transition -> recovery
    assert!(wait_until(3000, || writer.calls.lock().unwrap().len() >= 2));
    std::thread::sleep(Duration::from_millis(150));
    let calls = writer.calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        2,
        "exactly one recovery cycle (stop + start), no re-trigger: {calls:?}"
    );
    engine.shutdown();
}

// 9. Both enabled: still exactly one cycle per transition (the
// Recovery's internal stop is not a trigger source).
#[test]
fn both_triggers_still_one_cycle() {
    let writer = FakeWriter::new();
    let mut settings = default_settings();
    settings.restart_after_stop = true;
    settings.restart_on_streaming_to_paused = true;
    settings.stop_min_pause_seconds = 0.0;
    let engine = StreamControlEngine::new(
        settings,
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    engine.on_stream_state("STREAMING");
    engine.on_stream_state("PAUSED");
    assert!(wait_until(3000, || writer.calls.lock().unwrap().len() >= 2));
    std::thread::sleep(Duration::from_millis(150));
    let calls = writer.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "no nested recovery: {calls:?}");
    engine.shutdown();
}

// 10. Neither trigger: a PAUSED dispatches the stop but no recovery.
#[test]
fn no_triggers_no_recovery() {
    let writer = FakeWriter::new();
    let mut settings = default_settings();
    settings.restart_after_stop = false;
    settings.restart_on_streaming_to_paused = false;
    settings.stop_min_pause_seconds = 0.0;
    let engine = StreamControlEngine::new(
        settings,
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    engine.on_stream_state("STREAMING");
    engine.on_stream_state("PAUSED");
    assert!(wait_until(3000, || !writer
        .calls
        .lock()
        .unwrap()
        .is_empty()));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(writer.calls.lock().unwrap().len(), 1, "the stop only");
    engine.shutdown();
}

// 11. A short pause (< STOP_MIN_PAUSE_SECONDS) never sends the stop.
#[test]
fn short_pause_discards_the_deferred_stop() {
    let writer = FakeWriter::new();
    let mut settings = default_settings();
    settings.stop_min_pause_seconds = 0.4;
    let engine = StreamControlEngine::new(
        settings,
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    engine.on_stream_state("STREAMING");
    engine.on_stream_state("PAUSED");
    std::thread::sleep(Duration::from_millis(60));
    engine.on_stream_state("STREAMING");
    std::thread::sleep(Duration::from_millis(250));
    // /56 contract: the deferred STOP was discarded — it never
    // Fired. The resume itself DOES dispatch its fresh ACP Start (the
    // Resume fix; the zero-writes expectation below predates
    // It), so exactly one Start and no Stop may be on the wire.
    let calls = writer.calls.lock().unwrap().clone();
    assert!(
        !calls.iter().any(|(_, p)| p.as_slice() == [2]),
        "the deferred stop was discarded before it fired; calls: {calls:?}"
    );
    assert_eq!(
        calls.iter().filter(|(_, p)| p.first() == Some(&1)).count(),
        1,
        "the resume dispatches exactly one fresh ACP Start; calls: {calls:?}"
    );
    engine.shutdown();
}

// 12. The first STREAMING of a session is the startup baseline: no
// Start command.
#[test]
fn first_streaming_is_the_startup_baseline() {
    let writer = FakeWriter::new();
    let engine = StreamControlEngine::new(
        default_settings(),
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    engine.on_stream_state("STREAMING");
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        writer.calls.lock().unwrap().is_empty(),
        "no start on the baseline"
    );
    // A later STREAMING after a real pause dispatches.
    engine.on_stream_state("PAUSED");
    engine.on_stream_state("STREAMING");
    assert!(wait_until(3000, || !writer
        .calls
        .lock()
        .unwrap()
        .is_empty()));
    engine.shutdown();
}

// ---------------------------------------------------------------------------
// Retry budgets (prerequisite: the shared engine)
// ---------------------------------------------------------------------------

// 13. Budgets: initial + N retries; disabled = 1 attempt; unlimited is
// Capped only by validity; uncertain is retried only when the
// Policy opted in.
#[test]
fn retry_budgets_follow_the_contract() {
    let stop = Arc::new(AtomicBool::new(false));
    let mut policy = OperationRetryPolicy {
        enabled: true,
        max_retries: Some(2),
        unlimited: false,
        delay_s: 0.01,
        on_uncertain: "never".into(),
    };

    let ok_after = |n: u64| {
        let counter = Arc::new(AtomicU64::new(0));
        let c = Arc::clone(&counter);
        move |_attempt: u64| {
            let seen = c.fetch_add(1, Ordering::SeqCst) + 1;
            if seen >= n {
                WriteResult::Confirmed
            } else {
                WriteResult::Failed("no".into())
            }
        }
    };
    let valid = || true;

    let (outcome, attempts) = run_with_retry(&policy, &stop, ok_after(3), valid);
    assert_eq!(
        (outcome, attempts),
        (FinalOutcome::Confirmed, 3),
        "1 initial + 2 retries"
    );

    let (outcome, attempts) = run_with_retry(&policy, &stop, ok_after(99), valid);
    assert_eq!(
        (outcome, attempts),
        (FinalOutcome::Failed, 3),
        "budget exhausted"
    );

    policy.enabled = false;
    let (outcome, attempts) =
        run_with_retry(&policy, &stop, |_| WriteResult::Failed("x".into()), valid);
    assert_eq!(
        (outcome, attempts),
        (FinalOutcome::Failed, 1),
        "disabled: the initial attempt only"
    );
    policy.enabled = true;

    // Uncertain: not retried by default.
    let (outcome, attempts) = run_with_retry(
        &policy,
        &stop,
        |_| WriteResult::Uncertain("t".into()),
        valid,
    );
    assert_eq!((outcome, attempts), (FinalOutcome::Uncertain, 1));
    //...retried when opted in.
    policy.on_uncertain = "retry".into();
    let (outcome, attempts) = run_with_retry(&policy, &stop, ok_after(2), valid);
    assert_eq!((outcome, attempts), (FinalOutcome::Confirmed, 2));

    // Cancellation during the wait ends the loop without another write.
    policy.delay_s = 5.0;
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel_flag);
    let setter_flag = Arc::clone(&cancel_flag);
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        setter_flag.store(true, Ordering::SeqCst);
    });
    let (outcome, attempts) = run_with_retry(
        &policy,
        &stop,
        |_| WriteResult::Failed("x".into()),
        || !flag.load(Ordering::SeqCst),
    );
    setter.join().unwrap();
    assert_eq!(
        (outcome, attempts),
        (FinalOutcome::Cancelled, 1),
        "an obsolete operation never issues another write"
    );
}

// 14. Shutdown cancels in-flight work promptly.
#[test]
fn shutdown_cancels_outstanding_work() {
    let writer = FakeWriter::new();
    let mut settings = default_settings();
    settings.stop_min_pause_seconds = 0.0;
    let engine = StreamControlEngine::new(
        settings,
        &resolver_with(base_config()),
        None,
        writer.clone(),
        one_device(),
        asha_app::logging::Logger::new("ASHA-CONTROL"),
    );
    engine.on_stream_state("STREAMING");
    engine.on_stream_state("PAUSED");
    engine.begin_shutdown();
    // Shutdown joins the worker: bounded and prompt.
    let t0 = std::time::Instant::now();
    engine.shutdown();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "the worker exits promptly on shutdown"
    );
}
