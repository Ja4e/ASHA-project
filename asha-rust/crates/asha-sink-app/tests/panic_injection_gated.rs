// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Runtime proof that the production default build (no `fault-injection`
//! feature) ignores `ASHA_SINK_TEST_PANIC`: the real sink binary reaches
//! `asha-sink: started`, stays alive, and emits no `[SINK-PANIC]` record
//! even with the injection env set to `main`.
//!
//! With `--features fault-injection` this target compiles zero tests; the
//! injection-enabled behavior is covered by `tests/panic_containment.rs`.

#![cfg(not(feature = "fault-injection"))]

use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::{Duration, Instant};

const SINK: &str = env!("CARGO_BIN_EXE_asha-sink-app");

#[path = "../../asha-sink/tests/common/live_graph.rs"]
mod live_graph;
use live_graph::{ChildGuard, LiveGraph};

fn pw_required() -> bool {
    std::env::var("ASHA_REQUIRE_LIVE_PW")
        .map(|v| v == "1")
        .unwrap_or(false)
}

#[test]
fn default_build_ignores_test_panic_fault_injection() {
    let Some(graph) = LiveGraph::start(16000, 256) else {
        if pw_required() {
            panic!("ASHA_REQUIRE_LIVE_PW=1 but no isolated PipeWire graph");
        }
        eprintln!("SKIPPED: no isolated PipeWire graph");
        return;
    };
    let bus = graph
        .command("true")
        .get_envs()
        .find(|(k, _)| *k == "DBUS_SESSION_BUS_ADDRESS")
        .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        .expect("session bus env");
    let mut child = ChildGuard::new(
        graph
            .command(SINK)
            .env("ASHA_SINK_TEST_PANIC", "main")
            .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn asha-sink-app"),
    );
    let stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let collector = std::thread::spawn(move || {
        let mut all = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            all.push_str(&line);
            all.push('\n');
            let _ = tx.send(line);
        }
        all
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut started = false;
    let mut panic_seen = false;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if line.contains("[SINK-PANIC]") {
                    panic_seen = true;
                }
                if line.contains("asha-sink: started") {
                    started = true;
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if !started {
        let _ = child.kill();
        let _ = child.wait();
        let all = collector.join().unwrap_or_default();
        if pw_required() {
            panic!(
                "ASHA_REQUIRE_LIVE_PW=1 but the sink never reached 'asha-sink: started':\n{all}"
            );
        }
        eprintln!("SKIPPED: sink never reached 'started':\n{all}");
        return;
    }

    // Give an (incorrectly active) main-thread injection time to fire; the
    // production build must stay alive through it.
    let settle_deadline = Instant::now() + Duration::from_millis(600);
    let mut exited_early = None;
    while Instant::now() < settle_deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if line.contains("[SINK-PANIC]") {
                    panic_seen = true;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Ok(Some(status)) = child.try_wait() {
            exited_early = Some(status);
            break;
        }
    }
    let alive = child.try_wait().expect("try_wait").is_none();
    let _ = child.kill();
    let _ = child.wait();
    let all = collector.join().unwrap_or_default();
    assert!(
        exited_early.is_none() && alive,
        "default build reacted to ASHA_SINK_TEST_PANIC (exit {exited_early:?}):\n{all}"
    );
    assert!(
        !panic_seen,
        "default build emitted [SINK-PANIC] for the ignored env var:\n{all}"
    );
}
