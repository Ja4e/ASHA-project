// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Panic-containment integration tests: the REAL `asha-sink-app`
//! binary driven through the REAL panic paths (test-only
//! `ASHA_SINK_TEST_PANIC` env fault injection):
//! 1. main-thread panic → exit 101 + [SINK-PANIC] with thread/payload/location
//! 2. NAMED worker panic → exit 101, thread named in the log
//! 3. UNNAMED worker panic → exit 101, labeled '<unnamed>'
//! 4. CROSS-THREAD EXEMPT (P0 regression): thread A inside an exempt
//!    catch_unwind scope while unrelated thread B panics → B's panic
//!    still terminates the sink (the thread-local exemption depth
//!    must never leak across threads).
//! 5. normal startup never misfires the containment.
//!
//! The sink runs against an isolated PipeWire graph (LiveGraph);
//! absent a graph the tests SKIP (ASHA_REQUIRE_LIVE_PW=1 makes that
//! a failure). Sandbox note: the graph needs ASHA_PW_EXTRA_ENV (see
//! the r18 patch README) for the private-prefix PipeWire.

use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const SINK: &str = env!("CARGO_BIN_EXE_asha-sink-app");
const PANIC_EXIT: i32 = 101;

#[path = "../../asha-sink/tests/common/live_graph.rs"]
mod live_graph;
use live_graph::LiveGraph;

struct SinkRun {
    child: Child,
}

impl Drop for SinkRun {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn run_to_exit(graph: &LiveGraph, panic_mode: &str) -> (i32, String) {
    run_to_exit_with_env(graph, panic_mode, &[])
}

fn run_to_exit_with_env(
    graph: &LiveGraph,
    panic_mode: &str,
    extra_env: &[(&str, &str)],
) -> (i32, String) {
    let bus = graph
        .command("true")
        .get_envs()
        .find(|(k, _)| *k == "DBUS_SESSION_BUS_ADDRESS")
        .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        .expect("session bus env");
    let mut cmd = graph.command(SINK);
    cmd.env("ASHA_SINK_TEST_PANIC", panic_mode)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &bus);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn asha-sink-app");
    let mut run = SinkRun { child };
    let stderr = run.child.stderr.take().expect("piped stderr");
    let mut all = String::new();
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        all.push_str(&line);
        all.push('\n');
    }
    let status = run.child.wait().expect("wait for the sink");
    (status.code().unwrap_or(-1), all)
}

/// The skip gate ALWAYS honors ASHA_REQUIRE_LIVE_PW: a missing graph is
/// a hard failure in required verification runs and an honest skip only
/// on optional dev machines. No caller can opt out of the required check.
fn graph_or_skip() -> Option<LiveGraph> {
    let g = LiveGraph::start(16000, 256);
    if g.is_none() && pw_required() {
        panic!("ASHA_REQUIRE_LIVE_PW=1 but no isolated PipeWire graph");
    }
    g
}

fn pw_required() -> bool {
    std::env::var("ASHA_REQUIRE_LIVE_PW")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// The honest mid-test PipeWire-loss classifier. NOTE the asymmetry
/// [T4 closing]: when ASHA_REQUIRE_LIVE_PW=1 (the CI verification
/// mode that PROMISED a live graph) this function PANICS instead of
/// classifying — a sink that died on a PipeWire startup failure in a
/// required run is a REAL failure of the promised environment, and
/// turning it into a skipped pass is exactly the silent-pass hole
/// the closing review flagged. Only optional (dev-machine) runs keep
/// the honest skip.
fn skipped_no_pw_for(code: i32, stderr: &str, required: bool) -> bool {
    let looks_like_pw_failure = code == 1 && stderr.contains("PipeWire runtime failed to start");
    if looks_like_pw_failure && required {
        panic!(
            "ASHA_REQUIRE_LIVE_PW=1 but the sink exited on a PipeWire              startup failure mid-test (the graph came up, the run did not              survive it) — this is a required run, not a skip"
        );
    }
    looks_like_pw_failure
}

fn skipped_no_pw(code: i32, stderr: &str) -> bool {
    skipped_no_pw_for(code, stderr, pw_required())
}

/// [T4 closing] The negative control for the skip classifier itself:
/// in REQUIRED mode a sink that died on a PipeWire startup failure must
/// be a hard failure, never a skip. Pure parameter: no process-global
/// env mutation, so sibling tests can never race this control.
#[test]
fn required_mode_turns_pw_failure_into_a_hard_failure() {
    let result = std::panic::catch_unwind(|| {
        let skipped = skipped_no_pw_for(1, "Error: PipeWire runtime failed to start", true);
        assert!(!skipped);
    });
    assert!(
        result.is_err(),
        "the classifier must PANIC in required mode instead of returning a skip"
    );
    // And the optional mode keeps the honest skip:
    let skipped = skipped_no_pw_for(1, "Error: PipeWire runtime failed to start", false);
    assert!(skipped, "optional mode classifies as a skip");
    let not_pw = skipped_no_pw_for(1, "some other failure", false);
    assert!(!not_pw, "non-PipeWire failures are never skips");
}

#[test]
fn panic_payload_redaction_never_prints_raw_mac() {
    let Some(graph) = graph_or_skip() else {
        return;
    };
    let (code, stderr) = run_to_exit_with_env(
        &graph,
        "main_redaction",
        &[
            ("ASHA_LOG_REDACT", "1"),
            ("ASHA_LOG_REDACT_SALT", "00000000000000ff"),
        ],
    );
    if skipped_no_pw(code, &stderr) {
        eprintln!("SKIPPED: sink exited before injection (no PipeWire)");
        return;
    }
    assert_eq!(code, PANIC_EXIT, "stderr:\n{stderr}");
    assert!(stderr.contains("[SINK-PANIC]"), "{stderr}");
    assert!(
        stderr.contains("[FAULT-INJECT] redaction probe MAC"),
        "the redacted panic record must still be present: {stderr}"
    );
    assert!(
        !stderr.contains("AA:BB:CC:DD:EE:11"),
        "raw MAC leaked to stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("AA:BB"),
        "raw MAC prefix leaked to stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("[mac-"),
        "the MAC must be replaced by a pseudonym token:\n{stderr}"
    );
}

#[test]
fn main_thread_panic_terminates_with_containment_log() {
    let Some(graph) = graph_or_skip() else {
        return;
    };
    let (code, stderr) = run_to_exit(&graph, "main");
    if skipped_no_pw(code, &stderr) {
        eprintln!("SKIPPED: sink exited before injection (no PipeWire)");
        return;
    }
    assert_eq!(code, PANIC_EXIT, "stderr:\n{stderr}");
    assert!(stderr.contains("[SINK-PANIC]"), "{stderr}");
    assert!(stderr.contains("thread 'main'"), "{stderr}");
    assert!(
        stderr.contains("[FAULT-INJECT] main-thread test panic"),
        "{stderr}"
    );
    assert!(stderr.contains("panic_containment"), "{stderr}");
}

#[test]
fn named_worker_panic_terminates_the_process() {
    let Some(graph) = graph_or_skip() else {
        return;
    };
    let (code, stderr) = run_to_exit(&graph, "named");
    if skipped_no_pw(code, &stderr) {
        eprintln!("SKIPPED: no PipeWire");
        return;
    }
    assert_eq!(code, PANIC_EXIT, "{stderr}");
    assert!(stderr.contains("thread 'asha-sink-test-named'"), "{stderr}");
    assert!(stderr.contains("[SINK-PANIC]"), "{stderr}");
    assert!(
        stderr.contains("[FAULT-INJECT] named-worker test panic"),
        "{stderr}"
    );
}

#[test]
fn unnamed_worker_panic_terminates_the_process() {
    let Some(graph) = graph_or_skip() else {
        return;
    };
    let (code, stderr) = run_to_exit(&graph, "unnamed");
    if skipped_no_pw(code, &stderr) {
        eprintln!("SKIPPED: no PipeWire");
        return;
    }
    assert_eq!(code, PANIC_EXIT, "{stderr}");
    assert!(stderr.contains("thread '<unnamed>'"), "{stderr}");
    assert!(stderr.contains("[SINK-PANIC]"), "{stderr}");
}

#[test]
fn unrelated_panic_terminates_while_another_thread_is_exempt() {
    // THE P0 CONCURRENCY REGRESSION (integration, the REAL binary):
    // thread A sits inside an intentional catch_unwind scope (exempt,
    // on its own thread) while thread B panics with no exemption.
    // With the OLD process-global EXEMPT_DEPTH, A's open scope
    // suppressed the termination and the sink kept running with a
    // dead worker. The thread-local depth MUST let B's panic
    // terminate the process: exit 101, [SINK-PANIC] naming B, and —
    // the discriminating detail — NO exemption for B in sight.
    let Some(graph) = graph_or_skip() else {
        return;
    };
    let (code, stderr) = run_to_exit(&graph, "cross_thread_exempt");
    if skipped_no_pw(code, &stderr) {
        eprintln!("SKIPPED: no PipeWire");
        return;
    }
    assert_eq!(code, PANIC_EXIT, "an unrelated worker panic must terminate the sink even while another thread holds an exempt scope:\n{stderr}");
    assert!(
        stderr.contains("thread 'asha-sink-test-panics-b'"),
        "{stderr}"
    );
    assert!(stderr.contains("[SINK-PANIC]"), "{stderr}");
    assert!(
        stderr.contains("[FAULT-INJECT] unrelated-worker test panic"),
        "{stderr}"
    );
}

#[test]
fn localized_recovery_does_not_terminate() {
    // A sink started normally does NOT exit 101 — it stays up until
    // killed; the containment never misfires on a clean startup.
    let Some(graph) = graph_or_skip() else {
        return;
    };
    let bus = graph
        .command("true")
        .get_envs()
        .find(|(k, _)| *k == "DBUS_SESSION_BUS_ADDRESS")
        .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        .expect("session bus env");
    let mut child = graph
        .command(SINK)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut started = false;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(line) if line.contains("asha-sink: started") => {
                started = true;
                break;
            }
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if !started {
        let _ = child.kill();
        let _ = child.wait();
        if pw_required() {
            panic!("ASHA_REQUIRE_LIVE_PW=1 but the sink never reached 'asha-sink: started'");
        }
        eprintln!("SKIPPED: sink never reached 'started'");
        return;
    }
    std::thread::sleep(Duration::from_millis(500));
    child.kill().expect("kill");
    let code = child.wait().expect("wait").code().unwrap_or(-1);
    assert_ne!(
        code, PANIC_EXIT,
        "no misfiring containment on a clean startup"
    );
}
