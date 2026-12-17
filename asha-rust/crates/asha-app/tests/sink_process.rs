// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The manager's OWN forwarding client (`asha_app::app::forwarding::ForwardingGate`,
//! The code recovery actually uses) against the REAL `asha-sink-app` process
//!. The recovery tests in `stream_recovery.rs` use a mock sink
//! Written in the test; the sink's protocol server and this client are two
//! Independent implementations, so their wire compatibility must be shown
//! Against the real binary, not assumed.
//!
//! Needs `cargo build --release -p asha-sink-app` first (like the lifecycle
//! Tests). The sink runs in an isolated PipeWire graph with a D-Bus bus that
//! Has no BlueZ (no device can exist; device-level recovery is covered by
//! `pw_live_pipeline.rs`). `ASHA_REQUIRE_LIVE_PW=1` makes an unavailable graph
//! A failure instead of NOT RUN.
#[path = "../../asha-sink/tests/common/live_graph.rs"]
mod live_graph;

use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use asha_app::app::forwarding::{
    ForwardingGate, ForwardingHoldSettings, ReadyOutcome, ReleaseOutcome,
};
use asha_app::logging::Logger;
use live_graph::LiveGraph;

/// The sink under test: the Rust `asha-sink-app` by default; set
/// `ASHA_SINK_BINARY=<path>` to run the SAME assertions against another
/// Implementation of the control protocol (the C++ `asha_pipewire_sink`
/// Fallback), proving the manager's client works with both.
fn sink_binary() -> String {
    if let Ok(p) = std::env::var("ASHA_SINK_BINARY") {
        assert!(
            std::path::Path::new(&p).exists(),
            "ASHA_SINK_BINARY={p} does not exist"
        );
        return p;
    }
    let target_root = std::env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| format!("{}/../../target", env!("CARGO_MANIFEST_DIR")));
    let p = format!("{target_root}/release/asha-sink-app");
    assert!(
        std::path::Path::new(&p).exists(),
        "{p} missing: this is a PROCESS-LEVEL test that drives the real \
         release sink binary. Fix: `cargo build --release -p asha-sink-app` \
         (or set ASHA_SINK_BINARY to an installed sink path). \
         (CARGO_TARGET_DIR={target_root} was the search root.)"
    );
    p
}

struct Sink {
    child: Child,
    lines: Receiver<String>,
}

impl Sink {
    fn spawn(graph: &LiveGraph, sock: &str) -> Self {
        let bus = format!("unix:path={}", graph.runtime_dir.join("bus").display());
        let mut child = graph
            .command(&sink_binary())
            .args([
                "--control_socket",
                sock,
                "--volume",
                "-64",
                "--buffer_algorithm",
                "threaded",
            ])
            .env("DBUS_SYSTEM_BUS_ADDRESS", bus)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn sink");
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    return;
                }
            }
        });
        let mut me = Self { child, lines: rx };
        me.wait_ready(sock);
        me
    }

    /// Ready = the control socket answers PING (implementation independent).
    fn wait_ready(&mut self, sock: &str) {
        let probe = gate(sock);
        // [Task 10-C justification] 30 s outer bound for a condition that completes in well under a second on this hardware (see docs/TESTING.md); generous because CI runners stall, never to mask slowness — a real regression trips this at 30 s and the suite stays RED.
        let end = Instant::now() + Duration::from_secs(30);
        let mut seen = String::new();
        while Instant::now() < end {
            if probe.ping() {
                probe.shutdown();
                return;
            }
            while let Ok(l) = self.lines.try_recv() {
                seen.push_str(&l);
                seen.push('\n');
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!("the sink exited early ({status:?}):\n{seen}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the control socket never answered PING:\n{seen}");
    }

    fn stop(&mut self, sig: i32) {
        unsafe { libc::kill(self.child.id() as i32, sig) };
        let _ = LiveGraph::wait_exit(&mut self.child, Duration::from_secs(5));
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn gate(sock: &str) -> ForwardingGate {
    ForwardingGate::new(
        ForwardingHoldSettings {
            socket_path: sock.to_owned(),
            request_timeout: 3.0,
            reconnect_cooldown: 0.2,
            ..ForwardingHoldSettings::default()
        },
        Logger::new("TEST"),
    )
}

#[test]
fn the_managers_client_gets_acknowledged_hold_and_release_from_the_real_sink() {
    let Some(graph) = LiveGraph::start(16_000, 1024) else {
        return;
    };
    let sock = graph.path().join("control.sock").display().to_string();
    let _sink = Sink::spawn(&graph, &sock);
    let g = gate(&sock);

    assert!(g.ping(), "PING acknowledged");
    let s0 = g.query_state().expect("STATE");
    assert!(!s0.held);
    // HOLD is acknowledged by the sink (the client treats anything else as failure).
    assert!(g.hold("gate hold"), "HOLD acknowledged by the real sink");
    let token = g
        .hold_token()
        .expect("hold token recorded only after the ack");
    assert!(g.query_state().unwrap().held, "the sink really is held");
    // Stale-epoch protection: a newer hold supersedes an older operation.
    assert_eq!(
        g.release_if_current(Some(token), None, "release #1"),
        ReleaseOutcome::Released
    );
    assert!(!g.query_state().unwrap().held);
    assert!(g.hold("second hold"));
    let newer = g.hold_token().unwrap();
    assert_ne!(newer, token);
    assert_eq!(
        g.release_if_current(Some(token), None, "STALE release"),
        ReleaseOutcome::Stale,
        "an older recovery epoch must never open the gate of a newer one"
    );
    assert!(
        g.query_state().unwrap().held,
        "still held: the stale release sent NOTHING"
    );
    // A guard that says 'superseded' also prevents the wire request.
    assert_eq!(
        g.release_if_current(Some(newer), Some(&|| false), "guarded"),
        ReleaseOutcome::Stale
    );
    assert!(g.query_state().unwrap().held);
    assert_eq!(
        g.release_if_current(Some(newer), Some(&|| true), "current"),
        ReleaseOutcome::Released
    );
    assert!(!g.query_state().unwrap().held);
    g.shutdown();
}

#[test]
fn readiness_is_never_reported_without_a_streaming_device() {
    let Some(graph) = LiveGraph::start(16_000, 1024) else {
        return;
    };
    let sock = graph.path().join("control.sock").display().to_string();
    let _sink = Sink::spawn(&graph, &sock);
    let g = gate(&sock);
    assert!(g.hold("p"));
    let stream = g.query_stream().expect("STREAM answered");
    assert_eq!(stream.devices, 0);
    let baseline = g.mark_stream_baseline();
    // No device => no STREAMING readiness generation: the wait must time out,
    // Never invent readiness (RELEASE is only ever done after a valid Ready).
    let outcome = g.wait_stream_ready(baseline, None, Some(1.0));
    assert!(
        !matches!(outcome, ReadyOutcome::Ready),
        "no device can be ready: {outcome:?}"
    );
    assert!(
        g.query_state().unwrap().held,
        "a failed/absent readiness leaves the gate held (the caller reports it)"
    );
    g.release("cleanup");
}

#[test]
fn a_dead_sink_is_never_mistaken_for_an_acknowledgment_and_restarts_clean() {
    let Some(graph) = LiveGraph::start(16_000, 1024) else {
        return;
    };
    let sock = graph.path().join("control.sock").display().to_string();
    let mut sink = Sink::spawn(&graph, &sock);
    let g = gate(&sock);
    assert!(g.hold("before the crash"));
    sink.stop(libc::SIGKILL);

    // Unacknowledged operations are failures, both directions.
    assert!(
        !g.release("after the crash"),
        "an unacknowledged RELEASE must not count as success"
    );
    assert!(
        g.query_state().is_none(),
        "no state is assumed for a dead sink"
    );
    assert!(
        !g.hold("after the crash"),
        "an unacknowledged HOLD must not count as success"
    );
    assert!(!g.ping());

    // A new sink on the same path: no HOLD survives the restart, and the
    // Client reconnects (after its cooldown) without a duplicate connection.
    let mut again = Sink::spawn(&graph, &sock);
    std::thread::sleep(Duration::from_millis(400)); // > reconnect_cooldown
    let state = g
        .query_state()
        .expect("the client reconnects to the restarted sink");
    assert!(
        !state.held,
        "gate state must not be stale after a process restart: {state:?}"
    );
    assert!(g.hold("after restart"));
    assert!(g.query_state().unwrap().held);
    again.stop(libc::SIGTERM);
    g.shutdown();
}
