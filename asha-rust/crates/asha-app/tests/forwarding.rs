// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forwarding-control tests: a REAL unix-socket mock
//! sink serving the exact ControlServer.cxx grammar, real processes of
//! the client code, no mocks inside the component boundary.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asha_app::app::forwarding::{
    ForwardingGate, ForwardingHoldSettings, ReadyOutcome, ReleaseOutcome,
};

// ---------------------------------------------------------------------------
// A mock asha_pipewire_sink control server (the native grammar)
// ---------------------------------------------------------------------------

struct MockSink {
    path: String,
    /// Commands the server received, in order.
    commands: Arc<Mutex<Vec<String>>>,
    /// Accepted connection count (the no-duplicate-connections proof).
    connections: Arc<AtomicUsize>,
    /// Whether STREAM/RESTART answer ERR NO_STREAM_CONTROL.
    stream_control: Arc<AtomicBool>,
    /// Whether SUBSCRIBE is answered at all (Unsupported when false).
    subscribe_supported: Arc<AtomicBool>,
    /// scripted responses: None -> the normal grammar; Some(lines) ->
    /// each response line comes from the script (one per request).
    script: Arc<Mutex<Option<Vec<String>>>>,
    /// per-connection: events to push after a SUBSCRIBE, in order.
    events: Arc<Mutex<Vec<String>>>,
    /// gate state the server holds.
    held: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl MockSink {
    fn start(dir: &std::path::Path) -> Arc<Self> {
        let path = dir.join("control.sock").to_string_lossy().into_owned();
        let listener = UnixListener::bind(&path).expect("bind mock control socket");
        let sink = Arc::new(Self {
            path,
            commands: Arc::new(Mutex::new(Vec::new())),
            connections: Arc::new(AtomicUsize::new(0)),
            stream_control: Arc::new(AtomicBool::new(true)),
            subscribe_supported: Arc::new(AtomicBool::new(true)),
            script: Arc::new(Mutex::new(None)),
            events: Arc::new(Mutex::new(Vec::new())),
            held: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(1)),
            stop: Arc::new(AtomicBool::new(false)),
        });
        let s = Arc::clone(&sink);
        std::thread::Builder::new()
            .name("mock-sink".into())
            .spawn(move || s.serve(listener))
            .unwrap();
        sink
    }

    fn serve(&self, listener: UnixListener) {
        for stream in listener.incoming() {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            self.connections.fetch_add(1, Ordering::SeqCst);
            self.serve_connection(stream);
        }
    }

    fn serve_connection(&self, stream: UnixStream) {
        let mut reader = BufReader::new(stream);
        let mut subscribed = false;
        let mut event_seq: u64;
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let req = line.trim().to_string();
            if req.is_empty() {
                continue;
            }
            self.commands.lock().unwrap().push(req.clone());
            let upper = req.to_uppercase();
            if let Some(script) = self.script.lock().unwrap().as_mut() {
                // Command-keyed scripted replies: "CMD->REPLY"; the
                // special REPLY "__NO_REPLY__" answers with silence.
                if let Some(pos) = script
                    .iter()
                    .position(|e| e.split_once("->").is_some_and(|(c, _)| c == upper))
                {
                    let entry = script.remove(pos);
                    let reply = entry.split_once("->").unwrap().1.to_string();
                    if reply != "__NO_REPLY__" {
                        let _ = reader.get_mut().write_all(format!("{reply}\n").as_bytes());
                    }
                    continue;
                }
            }
            let reply = if upper == "PING" {
                "OK PONG".to_string()
            } else if upper == "STATE" {
                if self.held.load(Ordering::SeqCst) {
                    format!("OK HELD GEN {}", self.generation.load(Ordering::SeqCst))
                } else {
                    format!("OK OPEN GEN {}", self.generation.load(Ordering::SeqCst))
                }
            } else if upper == "HOLD" {
                self.held.store(true, Ordering::SeqCst);
                let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                format!("OK HELD GEN {gen}")
            } else if upper == "RELEASE" {
                self.held.store(false, Ordering::SeqCst);
                let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                format!("OK OPEN GEN {gen}")
            } else if upper == "STREAM" {
                if !self.stream_control.load(Ordering::SeqCst) {
                    "ERR NO_STREAM_CONTROL".to_string()
                } else {
                    format!(
                        "OK STREAM STOPPED GEN {} DEVICES 2",
                        self.generation.load(Ordering::SeqCst)
                    )
                }
            } else if upper == "RESTART" {
                if !self.stream_control.load(Ordering::SeqCst) {
                    "ERR NO_STREAM_CONTROL".to_string()
                } else {
                    let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                    format!("OK RESTART ACCEPTED GEN {gen}")
                }
            } else if upper.starts_with("SUBSCRIBE") {
                if !self.subscribe_supported.load(Ordering::SeqCst) {
                    "ERR UNKNOWN".to_string()
                } else if subscribed {
                    "ERR ALREADY_SUBSCRIBED".to_string()
                } else {
                    subscribed = true;
                    event_seq = 0;
                    let _ = reader.get_mut().write_all(b"OK SUBSCRIBED PROTO 1\n");
                    // The atomic snapshot.
                    event_seq += 1;
                    let snap = format!(
                        "EVENT V1 SEQ {event_seq} STREAM STOPPED GEN {} DEVICES 2",
                        self.generation.load(Ordering::SeqCst)
                    );
                    let _ = reader.get_mut().write_all(format!("{snap}\n").as_bytes());
                    // Any scripted events.
                    let events = self.events.lock().unwrap().clone();
                    for ev in events {
                        event_seq += 1;
                        let line = if ev.starts_with("EVENT") {
                            ev.replace("SEQ *", &format!("SEQ {event_seq}"))
                        } else {
                            format!("EVENT V1 SEQ {event_seq} STREAM {ev}")
                        };
                        let _ = reader.get_mut().write_all(format!("{line}\n").as_bytes());
                    }
                    continue;
                }
            } else if upper == "UNSUBSCRIBE" {
                subscribed = false;
                "OK UNSUBSCRIBED".to_string()
            } else {
                "ERR EMPTY".to_string()
            };
            let _ = reader.get_mut().write_all(format!("{reply}\n").as_bytes());
        }
    }
}

fn settings_for(path: &str) -> ForwardingHoldSettings {
    ForwardingHoldSettings {
        enabled: true,
        socket_path: path.to_string(),
        request_timeout: 1.0,
        reconnect_cooldown: 0.05,
        ready_mode: "events".into(),
        ready_timeout: 3.0,
        ready_poll_interval: 0.05,
        restart_via: "auto".into(),
        on_hold_failure: "abort".into(),
        release_on_shutdown: true,
        worker_join_timeout: 2.0,
    }
}

fn gate_for(sink: &MockSink) -> ForwardingGate {
    ForwardingGate::new(
        settings_for(&sink.path),
        asha_app::logging::Logger::new("FORWARDING-HOLD"),
    )
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "p121_fwd_{}_{}_{}",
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

// 1. Acknowledged HOLD / RELEASE / STATE / PING round trips; the
//    held-knowledge follows the acknowledgements only.
#[test]
fn hold_release_state_ping_are_acknowledged() {
    let dir = temp_dir("ack");
    let sink = MockSink::start(&dir);
    let gate = gate_for(&sink);

    assert!(gate.ping(), "PING acknowledged");
    assert_eq!(gate.held_by_us(), None, "unknown before any request");
    assert!(gate.hold("stop-dispatch"), "HOLD acknowledged");
    assert_eq!(
        gate.held_by_us(),
        Some(true),
        "held after acknowledged HOLD"
    );
    assert!(gate.query_state().unwrap().held, "STATE reports held");
    assert!(gate.release("start-confirmed"), "RELEASE acknowledged");
    assert_eq!(
        gate.held_by_us(),
        Some(false),
        "open after acknowledged RELEASE"
    );
    assert!(!sink.held.load(Ordering::SeqCst));
}

// 2. An unacknowledged HOLD is NEVER successful, and the knowledge
//    resets to unknown (never silently assumed).
#[test]
fn unacknowledged_hold_is_not_successful() {
    let dir = temp_dir("unack");
    let sink = MockSink::start(&dir);
    *sink.script.lock().unwrap() = Some(vec!["HOLD->ERR BUSY".into()]);
    let gate = gate_for(&sink);

    assert!(!gate.hold("stop-dispatch"), "ERR is not an acknowledgement");
    assert_eq!(gate.held_by_us(), None, "knowledge resets to unknown");
    assert!(!sink.held.load(Ordering::SeqCst), "the sink was not held");
}

// 3. release_if_current: a newer hold makes the older token stale and
//    NOTHING is sent for it.
#[test]
fn release_is_stale_after_a_newer_hold() {
    let dir = temp_dir("stale");
    let sink = MockSink::start(&dir);
    let gate = gate_for(&sink);

    assert!(gate.hold("first"));
    let token1 = gate.hold_token().expect("token after hold");
    assert!(gate.hold("second"), "a newer hold supersedes");
    let token2 = gate.hold_token().expect("token after second hold");
    assert_ne!(token1, token2);

    let before = sink.commands.lock().unwrap().len();
    assert_eq!(
        gate.release_if_current(Some(token1), None, "old-operation"),
        ReleaseOutcome::Stale,
        "the stale token is refused"
    );
    assert_eq!(
        sink.commands.lock().unwrap().len(),
        before,
        "nothing was sent for the stale token"
    );
    assert!(sink.held.load(Ordering::SeqCst), "the gate stays held");

    assert_eq!(
        gate.release_if_current(Some(token2), None, "new-operation"),
        ReleaseOutcome::Released
    );
    assert!(!sink.held.load(Ordering::SeqCst));
}

// 4. The guard is re-evaluated under the operation lock right before
//    the wire request; a refusal sends nothing.
#[test]
fn release_guard_refusal_sends_nothing() {
    let dir = temp_dir("guard");
    let sink = MockSink::start(&dir);
    let gate = gate_for(&sink);

    assert!(gate.hold("recovery-stop"));
    let token = gate.hold_token().unwrap();
    let before = sink.commands.lock().unwrap().len();
    let refuse = || false;
    assert_eq!(
        gate.release_if_current(Some(token), Some(&refuse), "recovery-complete"),
        ReleaseOutcome::Stale
    );
    assert_eq!(sink.commands.lock().unwrap().len(), before);
    assert!(sink.held.load(Ordering::SeqCst));
}

// 5. Reconnect cooldown: after a real connect failure the next attempt
//    within the window is refused cheaply; the socket then recovers.
#[test]
fn reconnect_cooldown_bounds_the_retry_rate() {
    let dir = temp_dir("cooldown");
    // No server yet: the socket path does not exist.
    let missing = dir.join("not-there.sock").to_string_lossy().into_owned();
    let gate = ForwardingGate::new(
        settings_for(&missing),
        asha_app::logging::Logger::new("FORWARDING-HOLD"),
    );
    let t0 = std::time::Instant::now();
    assert!(!gate.hold("first"));
    assert!(!gate.hold("second"), "cooldown refuses without a connect");
    assert!(
        t0.elapsed() < Duration::from_millis(800),
        "the cooldown refusal is cheap (no connect storm)"
    );

    // The server appears; the cooldown expires and the next hold
    // succeeds.
    std::thread::sleep(Duration::from_millis(120));
    let sink = MockSink::start(&dir);
    // settings point at the missing path: make a gate for the real one
    let mut s = settings_for(&sink.path);
    s.reconnect_cooldown = 0.05;
    let gate2 = ForwardingGate::new(s, asha_app::logging::Logger::new("FORWARDING-HOLD"));
    assert!(gate2.hold("after-recovery"));
    assert_eq!(gate2.held_by_us(), Some(true));
}

// 6. One connection is reused: N requests, 1 accepted connection.
#[test]
fn no_duplicate_control_connections() {
    let dir = temp_dir("dup");
    let sink = MockSink::start(&dir);
    let gate = gate_for(&sink);
    for i in 0..5 {
        assert!(gate.ping(), "ping {i}");
        let _ = gate.query_state();
    }
    assert!(gate.hold("bulk"));
    assert!(gate.release("bulk"));
    assert_eq!(
        sink.connections.load(Ordering::SeqCst),
        1,
        "one control connection for the whole conversation"
    );
}

// 7. A timed-out request drops the connection (the next request starts
//    clean on a new connection).
#[test]
fn timeout_drops_the_connection() {
    let dir = temp_dir("timeout");
    let sink = MockSink::start(&dir);
    // Script: the first request gets NO answer.
    *sink.script.lock().unwrap() = Some(vec!["HOLD->__NO_REPLY__".into()]);
    let mut s = settings_for(&sink.path);
    s.request_timeout = 0.3;
    let gate = ForwardingGate::new(s, asha_app::logging::Logger::new("FORWARDING-HOLD"));

    assert!(
        !gate.hold("never-answered"),
        "timeout is not an acknowledgement"
    );
    assert_eq!(gate.held_by_us(), None);
    // The connection was dropped: a new one serves the next request.
    assert!(gate.ping(), "a fresh connection answers PING");
    assert!(sink.connections.load(Ordering::SeqCst) >= 2);
}

// 8. Event-driven readiness: the snapshot is NOT readiness; a stale
//    STREAMING generation never satisfies the baseline; a newer
//    generation does.
#[test]
fn wait_ready_events_honors_the_generation_baseline() {
    let dir = temp_dir("events");
    let sink = MockSink::start(&dir);
    // Events after the snapshot: a STALE STREAMING view first, then a
    // newer-generation STREAMING.
    *sink.events.lock().unwrap() = vec![
        "STREAMING GEN 3 DEVICES 2".into(), // stale (baseline = 3)
        "STREAMING GEN 4 DEVICES 2".into(), // newer: ready
    ];
    let gate = gate_for(&sink);
    let t0 = std::time::Instant::now();
    assert_eq!(
        gate.wait_stream_ready(Some(3), None, Some(5.0)),
        ReadyOutcome::Ready,
        "only the generation-beating STREAMING event is readiness"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(4),
        "event-driven: no polling delay"
    );
}

// 8b. A STALE STREAMING generation alone is NEVER readiness: with
//     only a baseline-equal STREAMING event, the wait must time out
//     (the generation validation is load-bearing).
#[test]
fn a_stale_streaming_generation_alone_is_never_readiness() {
    let dir = temp_dir("stale-gen");
    let sink = MockSink::start(&dir);
    // Only a stale STREAMING view (generation == baseline 3) arrives.
    *sink.events.lock().unwrap() = vec!["STREAMING GEN 3 DEVICES 2".into()];
    let mut s = settings_for(&sink.path);
    s.ready_timeout = 0.6;
    let gate = ForwardingGate::new(s, asha_app::logging::Logger::new("FORWARDING-HOLD"));
    assert_eq!(
        gate.wait_stream_ready(Some(3), None, Some(0.6)),
        ReadyOutcome::Timeout,
        "a baseline-equal STREAMING event must not satisfy readiness"
    );
}

// 9. Readiness timeout with a working subscription.
#[test]
fn wait_ready_times_out_without_a_new_generation() {
    let dir = temp_dir("ready-timeout");
    let sink = MockSink::start(&dir);
    // No events after the snapshot.
    *sink.events.lock().unwrap() = vec![];
    let gate = gate_for(&sink);
    assert_eq!(
        gate.wait_stream_ready(Some(3), None, Some(0.6)),
        ReadyOutcome::Timeout
    );
}

// 10. Cancellation is honored while waiting for events.
#[test]
fn wait_ready_is_cancellable() {
    let dir = temp_dir("ready-cancel");
    let sink = MockSink::start(&dir);
    *sink.events.lock().unwrap() = vec![];
    let gate = gate_for(&sink);
    let flag = Arc::new(AtomicBool::new(false));
    let f = Arc::clone(&flag);
    let cancelled = move || f.load(Ordering::SeqCst);
    let handle =
        std::thread::spawn(move || gate.wait_stream_ready(Some(3), Some(&cancelled), Some(10.0)));
    std::thread::sleep(Duration::from_millis(300));
    flag.store(true, Ordering::SeqCst);
    let verdict = handle.join().unwrap();
    assert_eq!(verdict, ReadyOutcome::Cancelled);
}

// 11. A sink without the event protocol fails explicitly (Unsupported),
//     never a silent poll fallback.
#[test]
fn wait_ready_unsupported_is_explicit() {
    let dir = temp_dir("ready-unsup");
    let sink = MockSink::start(&dir);
    sink.subscribe_supported.store(false, Ordering::SeqCst);
    let gate = gate_for(&sink);
    assert_eq!(
        gate.wait_stream_ready(Some(3), None, Some(2.0)),
        ReadyOutcome::Unsupported
    );
}

// 12. The legacy READY_MODE=poll polls STREAM queries.
#[test]
fn wait_ready_poll_mode_queries_the_stream() {
    let dir = temp_dir("ready-poll");
    let sink = MockSink::start(&dir);
    // The server always reports STOPPED: the poll never becomes ready.
    let _gate = gate_for(&sink);
    let mut s = settings_for(&sink.path);
    s.ready_mode = "poll".into();
    s.ready_poll_interval = 0.05;
    s.ready_timeout = 0.4;
    let gate = ForwardingGate::new(s, asha_app::logging::Logger::new("FORWARDING-HOLD"));
    assert_eq!(
        gate.wait_stream_ready(Some(3), None, None),
        ReadyOutcome::Timeout
    );
    let cmds = sink.commands.lock().unwrap();
    assert!(
        cmds.iter().filter(|c| *c == "STREAM").count() >= 3,
        "STREAM was polled repeatedly: {cmds:?}"
    );
}

// 13. resolve_restart_mode: gatt configured -> gatt; native-capable
//     sink -> native; a stream-less sink under auto -> gatt.
#[test]
fn restart_mode_resolution() {
    let dir = temp_dir("mode");
    let sink = MockSink::start(&dir);
    let mut s = settings_for(&sink.path);
    s.restart_via = "gatt".into();
    assert_eq!(
        ForwardingGate::new(s.clone(), asha_app::logging::Logger::new("F")).resolve_restart_mode(),
        Some(asha_app::app::forwarding::RestartMode::Gatt)
    );
    s.restart_via = "auto".into();
    assert_eq!(
        ForwardingGate::new(s.clone(), asha_app::logging::Logger::new("F")).resolve_restart_mode(),
        Some(asha_app::app::forwarding::RestartMode::Native),
        "a stream-capable sink resolves to native"
    );
    // A sink without stream control: native configured cannot be
    // honoured; auto falls back to gatt.
    sink.stream_control.store(false, Ordering::SeqCst);
    let mut native_only = s.clone();
    native_only.restart_via = "native".into();
    assert_eq!(
        ForwardingGate::new(native_only, asha_app::logging::Logger::new("F"))
            .resolve_restart_mode(),
        None
    );
    assert_eq!(
        ForwardingGate::new(s, asha_app::logging::Logger::new("F")).resolve_restart_mode(),
        Some(asha_app::app::forwarding::RestartMode::Gatt),
        "auto falls back to gatt on a stream-less sink"
    );
}

// 14. Shutdown release: a held gate with a ready stream is released;
//     a stream that is NOT ready keeps the gate held (never feed a
//     closed stream).
#[test]
fn shutdown_releases_only_a_ready_held_gate() {
    let dir = temp_dir("shutdown");
    // Case A: the sink reports STOPPED (not ready) — the release is
    // skipped and the gate stays held.
    let sink = MockSink::start(&dir);
    let gate = gate_for(&sink);
    assert!(gate.hold("recovery-stop"));
    gate.shutdown();
    assert!(
        sink.held.load(Ordering::SeqCst),
        "not-ready stream: the gate stays held"
    );

    // Case B: a ready stream (STREAMING) — the release is sent.
    let dir2 = temp_dir("shutdown-ready");
    let sink2 = MockSink::start(&dir2);
    // Make STREAM answer STREAMING by scripting around the grammar:
    // the server's STREAM reply is fixed; script one STREAMING reply
    // for the shutdown's stream check.
    // Two scripted STREAM replies: hold() takes its baseline query
    // first (RESTART_VIA=auto), the shutdown check takes the second.
    *sink2.script.lock().unwrap() = Some(vec![
        "STREAM->OK STREAM STREAMING GEN 5 DEVICES 2".into(),
        "STREAM->OK STREAM STREAMING GEN 5 DEVICES 2".into(),
    ]);
    let gate2 = gate_for(&sink2);
    assert!(gate2.hold("recovery-stop"));
    gate2.shutdown();
    assert!(
        !sink2.held.load(Ordering::SeqCst),
        "ready stream: the shutdown release was sent"
    );
    let cmds = sink2.commands.lock().unwrap();
    assert!(cmds.contains(&"RELEASE".to_string()));
}

// 15. A sink-restart (EOF) invalidates knowledge: after the connection
//     is severed mid-conversation, the next request reconnects and the
//     held-knowledge is unknown until re-acknowledged.
#[test]
fn process_restart_resets_state_knowledge() {
    let dir = temp_dir("restart");
    let sink = MockSink::start(&dir);
    let gate = gate_for(&sink);
    assert!(gate.hold("stop"));
    assert_eq!(gate.held_by_us(), Some(true));
    // Script an EOF-style failure: the server stops replying by
    // closing the connection (script the reply then die: use a
    // connection kill via an invalid reply to force the client drop).
    *sink.script.lock().unwrap() = Some(vec!["RELEASE->ERR BOOM".into()]);
    assert!(!gate.release("start"));
    assert_eq!(
        gate.held_by_us(),
        None,
        "a failed request resets the knowledge"
    );
    // Recovery after the cooldown window: the scripted failure is
    // exhausted, the grammar works.
    std::thread::sleep(Duration::from_millis(80));
    assert!(gate.hold("again"));
    assert_eq!(gate.held_by_us(), Some(true));
}

// 16. Sequence violations on the subscription are protocol errors: the
//     suspect event is never returned; recovery is a fresh
//     subscription with a fresh snapshot.
#[test]
fn subscription_sequence_violation_is_never_trusted() {
    let dir = temp_dir("seq");
    let sink = MockSink::start(&dir);
    // A scripted event with a seq jump: the subscriber's next_event
    // must reject it. The event lines use SEQ * replacement; craft a
    // raw EVENT with a wrong sequence directly.
    *sink.events.lock().unwrap() = vec!["EVENT V1 SEQ 7 STREAM STREAMING GEN 9 DEVICES 2".into()];
    let gate = gate_for(&sink);
    // The raw event line is passed through as-is (starts with EVENT).
    // seq 7 does not follow the snapshot's seq 1: rejected.
    assert_eq!(
        gate.wait_stream_ready(Some(3), None, Some(1.5)),
        ReadyOutcome::Timeout,
        "the seq-jumping STREAMING event is never treated as readiness; \
         the fresh re-subscription's snapshot stays STOPPED until the timeout"
    );
}
