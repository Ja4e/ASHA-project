// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Manager-side death detection and respawn for a PANICKING sink
//! (VERIFIED 2/2 on 2026-12-14): `AshaProcessManager` treats a sink
//! that dies from a worker-thread panic (exit 101, the containment
//! code) exactly like any other death — `on_death` fires, and
//! `ensure_running` (the recovery poll's action, gate open) brings a
//! fresh session up. With the gate CLOSED (the GUI Kill All
//! suspension) the panicked sink stays down.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use asha_app::app::process_control::ProcessControl;
use asha_app::logging::Logger;
use asha_app::sink::{AshaProcessManager, SpawnEvents};
use asha_config::{ConfigLoader, ConfigResolver};

struct NullEnv;
impl asha_config::EnvLookup for NullEnv {
    fn get(&self, _name: &str) -> Option<String> {
        None
    }
}

fn resolver_with(file: Map<String, Value>) -> ConfigResolver {
    let loader =
        ConfigLoader::with_env(Box::new(NullEnv), None, None, Some(file), None).expect("loader");
    ConfigResolver::new(loader)
}

/// A mock sink that panics a worker thread after startup and dies
/// with 101 — the containment's exit code, so the manager's reader
/// sees exactly what the real panicked binary produces.
fn write_panicking_sink(dir: &std::path::Path) -> std::path::PathBuf {
    let script = r#"#!/usr/bin/env python3
import os, signal, sys, threading, time

marker_dir = MARKER_DIR

with open(os.path.join(marker_dir, "sink.pid"), "w") as f:
    f.write(str(os.getpid()))

def worker():
    time.sleep(0.3)
    sys.stderr.write("[SINK-PANIC] thread 'mock-worker' panicked\n")
    sys.stderr.flush()
    os._exit(101)

t = threading.Thread(target=worker, name="mock-worker")
t.start()

def on_int(_sig, _frame):
    os._exit(0)
signal.signal(signal.SIGINT, on_int)

while True:
    time.sleep(1)
"#;
    let script = script.replace("MARKER_DIR", &format!("{:?}", dir));
    let path = dir.join("mock-panic-sink");
    std::fs::write(&path, script).expect("write mock sink");
    let mut perm = std::fs::metadata(&path).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt;
    perm.set_mode(0o755);
    std::fs::set_permissions(&path, perm).unwrap();
    path
}

fn wait_until(ms: u64, mut check: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    check()
}

fn read_pid(dir: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(dir.join("sink.pid"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

fn pid_alive(pid: u32) -> bool {
    // kill(pid, 0) reports a zombie as alive; the RUNNABLE-state check
    // is the truthful "is executing" probe (Z = gone for good).
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        let state = stat.split(' ').nth(2).unwrap_or("Z");
        return state != "Z";
    }
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn harness(
    tag: &str,
) -> (
    Arc<AshaProcessManager>,
    Arc<ProcessControl>,
    tempfile::TempDir,
) {
    let dir = tempfile::Builder::new()
        .prefix(&format!("asha-panic-respawn-{tag}-"))
        .tempdir()
        .expect("tempdir");
    let sink = write_panicking_sink(dir.path());
    let file = json!({
        "ASHA": {
            "EXECUTABLE_CANDIDATES": [sink.to_str().unwrap()],
            "TARGET_DIR": dir.path().to_str().unwrap(),
            "SHUTDOWN_GRACE_TIMEOUT": 2.0,
            "TERMINATE_WAIT": 2.0,
            "KILL_SETTLE_DELAY": 0.05,
        }
    });
    let file = file.as_object().expect("object").clone();
    let resolver = resolver_with(file);
    let manager = Arc::new(AshaProcessManager::new(
        &resolver,
        Logger::new("PANIC-RESPAWN"),
    ));
    let control = Arc::new(ProcessControl::new());
    (manager, control, dir)
}

fn events_counting(deaths: Arc<std::sync::atomic::AtomicUsize>) -> SpawnEvents {
    SpawnEvents {
        on_line: Arc::new(|_| {}),
        on_death: Arc::new(move || {
            deaths.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }),
        on_timeout: Arc::new(|| {}),
    }
}

fn quiet_events() -> SpawnEvents {
    SpawnEvents {
        on_line: Arc::new(|_| {}),
        on_death: Arc::new(|| {}),
        on_timeout: Arc::new(|| {}),
    }
}

#[test]
fn a_panicking_sink_fires_on_death_and_the_respawn_recovers() {
    let (manager, control, dir) = harness("main");
    let deaths = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let gate = {
        let control = Arc::clone(&control);
        move || control.respawn_allowed()
    };
    assert!(
        manager
            .start_gated(&gate, events_counting(Arc::clone(&deaths)))
            .is_some(),
        "the mock sink must start"
    );
    let first_pid = wait_until(5000, || read_pid(dir.path()).is_some())
        .then(|| read_pid(dir.path()))
        .flatten()
        .expect("the first sink pid marker");

    assert!(
        wait_until(10_000, || !pid_alive(first_pid)),
        "the panicking sink must die (exit 101)"
    );
    assert!(
        wait_until(5000, || deaths.load(std::sync::atomic::Ordering::SeqCst)
            >= 1),
        "on_death must fire for the panicked sink"
    );
    assert!(
        !manager.is_running(),
        "the manager must see the panicked session as gone"
    );

    assert!(
        manager.ensure_running(&gate, quiet_events()).is_some(),
        "the respawn must bring a fresh sink session up"
    );
    assert!(
        wait_until(5000, || read_pid(dir.path())
            .is_some_and(|p| p != first_pid)),
        "the respawned sink must be a NEW process"
    );

    manager.stop_exclusive();
    assert!(
        !manager.is_running(),
        "the respawned session must stop cleanly"
    );
}

#[test]
fn a_panicking_sink_stays_down_while_the_respawn_gate_is_closed() {
    let (manager, control, dir) = harness("gate");

    // The gate is OPEN for the first (user-driven) spawn…
    let open = {
        let control = Arc::clone(&control);
        move || control.respawn_allowed()
    };
    assert!(
        manager.start_gated(&open, quiet_events()).is_some(),
        "the first spawn (gate open) must succeed"
    );
    // …and closes AFTER the session exists (the exact GUI Kill All
    // ordering: suspend, then stop — here the panic does the stop).
    assert!(control.suspend(), "the gate closes");
    let closed = {
        let control = Arc::clone(&control);
        move || control.respawn_allowed()
    };
    let first_pid = wait_until(5000, || read_pid(dir.path()).is_some())
        .then(|| read_pid(dir.path()))
        .flatten()
        .expect("pid marker");
    assert!(
        wait_until(10_000, || !pid_alive(first_pid)),
        "the panic still kills the process"
    );
    assert!(
        manager.ensure_running(&closed, quiet_events()).is_none(),
        "a closed respawn gate must keep the panicked sink down"
    );
    assert!(!manager.is_running());
}
